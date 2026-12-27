//! Example native Spotlight plugin (`org.freedesktop.Spotlight.Plugin1`)
//! exposing user-defined shell commands from `$XDG_DATA_HOME/spotlight/commands/*.toml`
//! as well as shell aliases parsed from `~/.bashrc` and `~/.zshrc`.

use spotlight::{actions, fold::fold_text, i18n};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::OwnedValue;

const BUS_NAME: &str = "org.spotlight.Shell";
const OBJECT_PATH: &str = "/org/spotlight/Shell";
const MAX_RC_BYTES: u64 = 512 * 1024;
const MAX_TOML_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandDef {
    id: String,
    name: String,
    description: String,
    command: String,
    icon: String,
    confirm: bool,
    terminal: bool,
    kind_tag: String,
    score_bias: i32,
}

struct ShellPlugin {
    commands_dir: Option<PathBuf>,
    rc_files: Vec<(String, PathBuf)>,
}

fn default_rc_files() -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return files;
    };
    files.push(("bashrc".to_string(), home.join(".bashrc")));
    let zsh_dir = std::env::var_os("ZDOTDIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or(home);
    files.push(("zshrc".to_string(), zsh_dir.join(".zshrc")));
    files
}

fn default_commands_dir() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local/share"))
        })?;
    Some(data.join("spotlight/commands"))
}

fn unquote_toml_value(raw: &str) -> Option<String> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => break,
                }
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    if let Some(inner) = s.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        return Some(inner.to_string());
    }
    None
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_command_toml(id: &str, text: &str) -> Option<CommandDef> {
    let mut name = None;
    let mut description = None;
    let mut command = None;
    let mut icon = None;
    let mut confirm = false;
    let mut terminal = true;

    for raw_line in text.lines() {
        let line = strip_inline_comment(raw_line).trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "name" => name = unquote_toml_value(val),
            "description" => description = unquote_toml_value(val),
            "command" => command = unquote_toml_value(val),
            "icon" => icon = unquote_toml_value(val),
            "confirm" => {
                if let Ok(b) = val.parse::<bool>() {
                    confirm = b;
                }
            }
            "terminal" => {
                if let Ok(b) = val.parse::<bool>() {
                    terminal = b;
                }
            }
            _ => {}
        }
    }

    let command = command.filter(|c| !c.trim().is_empty())?;
    Some(CommandDef {
        id: id.to_string(),
        name: name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| id.to_string()),
        description: description
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| i18n::tr("shell.default_desc")),
        command,
        icon: icon
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "utilities-terminal".to_string()),
        confirm,
        terminal,
        kind_tag: "command".to_string(),
        score_bias: 0,
    })
}

fn is_valid_alias_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Parse one complete POSIX shell alias value word, supporting adjacent concatenated
/// unquoted / `'...'` / `"..."` segments (e.g. `'rm -rf ~/'".cache/app"` or `'git '\''wip'\'''`).
/// Rejects unclosed quotes, unquoted shell control operators, and trailing non-comment tokens.
fn parse_shell_alias_value(raw: &str) -> Option<String> {
    let s = raw.trim_start_matches([' ', '\t']);
    if s.is_empty() || s.starts_with('#') {
        return None;
    }

    let mut out = String::new();
    let mut chars = s.chars().peekable();
    let mut saw_any = false;

    while let Some(&ch) = chars.peek() {
        match ch {
            '\'' => {
                chars.next();
                saw_any = true;
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    out.push(c);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                chars.next();
                saw_any = true;
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        match chars.next() {
                            Some('"') => out.push('"'),
                            Some('\\') => out.push('\\'),
                            Some('$') => out.push('$'),
                            Some('`') => out.push('`'),
                            Some(other) => {
                                out.push('\\');
                                out.push(other);
                            }
                            None => return None,
                        }
                    } else if c == '"' {
                        closed = true;
                        break;
                    } else {
                        out.push(c);
                    }
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                chars.next();
                let next = chars.next()?;
                saw_any = true;
                out.push(next);
            }
            '$' => {
                chars.next();
                if matches!(chars.peek(), Some('\'') | Some('"')) {
                    // Reject ANSI-C `$'...'` / locale `$"..."` quoting instead of mangling into `$var`.
                    return None;
                }
                saw_any = true;
                out.push('$');
            }
            c if c.is_whitespace() => break,
            ';' | '&' | '|' | '<' | '>' | '(' | ')' => return None,
            other => {
                chars.next();
                saw_any = true;
                out.push(other);
            }
        }
    }

    // After the alias word ends, only whitespace and an optional `# comment` may remain.
    let remainder: String = chars.collect();
    let tail = remainder.trim_start_matches([' ', '\t']);
    if !tail.is_empty() && !tail.starts_with('#') {
        return None;
    }

    (saw_any && !out.is_empty()).then_some(out)
}

fn is_potentially_destructive(cmd: &str) -> bool {
    cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`'))
        .any(|tok| {
            let clean = tok.trim_matches(|c| matches!(c, '\\' | '\'' | '"'));
            let base = clean
                .rsplit('/')
                .next()
                .unwrap_or(clean)
                .trim_matches(|c| matches!(c, '\\' | '\'' | '"'));
            matches!(
                base,
                "rm" | "dd" | "mkfs" | "shred" | "reboot" | "shutdown" | "poweroff"
            ) || base.starts_with("mkfs.")
        })
}

fn parse_shell_aliases(source_label: &str, text: &str) -> Vec<CommandDef> {
    let mut by_name: HashMap<String, CommandDef> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for raw_line in text.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("alias ") else {
            continue;
        };
        let rest = rest.trim_start();
        // Skip zsh global/suffix flags like `alias -g` or `alias -s`.
        if rest.starts_with('-') {
            continue;
        }
        let Some((name_raw, val_raw)) = rest.split_once('=') else {
            continue;
        };
        let name = name_raw.trim();
        if !is_valid_alias_name(name) {
            continue;
        }
        let Some(cmd) = parse_shell_alias_value(val_raw) else {
            continue;
        };
        let cmd_trimmed = cmd.trim();
        if cmd_trimmed.is_empty() {
            continue;
        }

        let def = CommandDef {
            id: format!("alias:{source_label}:{name}"),
            name: name.to_string(),
            // Never broadcast raw alias command bodies over session D-Bus (may contain inline tokens/hosts).
            description: format!("Alias (.{source_label})"),
            command: cmd_trimmed.to_string(),
            icon: "utilities-terminal".to_string(),
            confirm: is_potentially_destructive(cmd_trimmed),
            terminal: true,
            kind_tag: "alias".to_string(),
            score_bias: -20,
        };
        if !by_name.contains_key(name) {
            order.push(name.to_string());
        }
        by_name.insert(name.to_string(), def);
    }

    order
        .into_iter()
        .filter_map(|name| by_name.remove(&name))
        .collect()
}

fn load_rc_aliases(rc_files: &[(String, PathBuf)]) -> Vec<CommandDef> {
    let mut out = Vec::new();
    for (label, path) in rc_files {
        let Some(content) = read_bounded_regular_file(path, MAX_RC_BYTES) else {
            continue;
        };
        out.extend(parse_shell_aliases(label, &content));
    }
    out
}

fn load_all_commands(dir: Option<&Path>, rc_files: &[(String, PathBuf)]) -> Vec<CommandDef> {
    let mut defs = dir.map(load_commands).unwrap_or_default();
    let mut seen_names: HashSet<String> = defs.iter().map(|d| d.name.to_lowercase()).collect();
    for alias in load_rc_aliases(rc_files) {
        if seen_names.insert(alias.name.to_lowercase()) {
            defs.push(alias);
        }
    }
    defs
}

fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Option<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > max_bytes {
        return None;
    }
    let mut buf = String::new();
    file.take(max_bytes + 1).read_to_string(&mut buf).ok()?;
    (buf.len() as u64 <= max_bytes).then_some(buf)
}

fn resolve_command_by_id(
    dir: Option<&Path>,
    rc_files: &[(String, PathBuf)],
    id: &str,
) -> Option<CommandDef> {
    if let Some(rest) = id.strip_prefix("alias:") {
        let (source, name) = rest.split_once(':')?;
        if !is_valid_alias_name(name) {
            return None;
        }
        let path = rc_files
            .iter()
            .find(|(label, _)| label == source)
            .map(|(_, p)| p)?;
        let content = read_bounded_regular_file(path, MAX_RC_BYTES)?;
        return parse_shell_aliases(source, &content)
            .into_iter()
            .find(|d| d.id == id);
    }
    let dir = dir?;
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let path = dir.join(format!("{id}.toml"));
    let content = read_bounded_regular_file(&path, MAX_TOML_BYTES)?;
    parse_command_toml(id, &content)
}

fn load_commands(dir: &Path) -> Vec<CommandDef> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    paths.sort();

    let mut defs = Vec::new();
    for path in paths {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(content) = read_bounded_regular_file(&path, MAX_TOML_BYTES) else {
            continue;
        };
        if let Some(def) = parse_command_toml(stem, &content) {
            defs.push(def);
        }
    }
    defs
}

fn score_command(query: &str, def: &CommandDef) -> Option<i32> {
    let q = fold_text(query.trim());
    let base = if q.is_empty() {
        Some(600)
    } else {
        let name = fold_text(&def.name);
        let desc = fold_text(&def.description);
        let id = fold_text(&def.id);
        if name == q || id == q {
            Some(980)
        } else if name.starts_with(&q) || id.starts_with(&q) {
            Some(840)
        } else if name.contains(&q) || id.contains(&q) {
            Some(680)
        } else if desc.contains(&q) {
            Some(520)
        } else {
            None
        }
    };
    base.map(|s| s + def.score_bias)
}

fn owned_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(zbus::zvariant::Value::from(s)).expect("string to OwnedValue")
}

fn owned_i32(v: i32) -> OwnedValue {
    OwnedValue::from(v)
}

fn owned_actions(confirm: bool) -> OwnedValue {
    let mut map: HashMap<String, String> = HashMap::new();
    map.insert(
        "run".to_string(),
        if confirm {
            i18n::tr("shell.action_confirm_run")
        } else {
            i18n::tr("shell.action_run")
        },
    );
    map.insert("copy".to_string(), i18n::tr("shell.action_copy"));
    OwnedValue::from(map)
}

fn copy_to_clipboard(text: &str) -> bool {
    for (bin, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ] {
        if let Ok(mut child) = Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let bytes = text.as_bytes().to_vec();
                let _ = std::thread::Builder::new()
                    .name("spot-clip-write".into())
                    .spawn(move || {
                        use std::io::Write;
                        let _ = stdin.write_all(&bytes);
                    });
            }
            let started = Instant::now();
            loop {
                match child.try_wait() {
                    Ok(Some(st)) if st.success() => return true,
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) if started.elapsed() >= Duration::from_millis(500) => {
                        let _ = std::thread::Builder::new()
                            .name("spot-clip-reap".into())
                            .spawn(move || {
                                let _ = child.wait();
                            });
                        return true;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(15)),
                }
            }
        }
    }
    false
}

fn execute_command_def(def: &CommandDef, action: &str) -> bool {
    match action {
        "copy" => copy_to_clipboard(&def.command),
        "run" | "" => {
            if !def.terminal && !def.confirm {
                return actions::run_shell_background(&def.command);
            }
            if def.confirm {
                return actions::run_shell_in_terminal_confirmed(&def.name, &def.command);
            }
            actions::run_shell_in_terminal(&def.command)
        }
        _ => false,
    }
}

#[interface(name = "org.freedesktop.Spotlight.Plugin1")]
impl ShellPlugin {
    fn search(&self, query: &str, limit: u32) -> Vec<HashMap<String, OwnedValue>> {
        let q = fold_text(query.trim());
        let cap = limit.clamp(1, 50) as usize;
        let mut matched: Vec<(i32, CommandDef)> =
            load_all_commands(self.commands_dir.as_deref(), &self.rc_files)
                .into_iter()
                .filter_map(|def| score_command(&q, &def).map(|score| (score, def)))
                .collect();
        matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));

        matched
            .into_iter()
            .take(cap)
            .map(|(score, def)| {
                let mut map = HashMap::new();
                map.insert("id".to_string(), owned_str(&def.id));
                map.insert("title".to_string(), owned_str(&def.name));
                map.insert("subtitle".to_string(), owned_str(&def.description));
                map.insert("icon".to_string(), owned_str(&def.icon));
                map.insert("score".to_string(), owned_i32(score));
                map.insert("kind".to_string(), owned_str(&def.kind_tag));
                map.insert("actions".to_string(), owned_actions(def.confirm));
                map
            })
            .collect()
    }

    fn activate(&self, id: &str, action: &str) -> bool {
        let Some(def) = resolve_command_by_id(self.commands_dir.as_deref(), &self.rc_files, id) else {
            return false;
        };
        execute_command_def(&def, action)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let commands_dir = default_commands_dir();
    if let Some(ref dir) = commands_dir {
        let _ = spotlight::indexer::ensure_private_dir(dir);
    }
    let rc_files = default_rc_files();

    let connection = Connection::session()?;
    connection.object_server().at(
        OBJECT_PATH,
        ShellPlugin {
            commands_dir,
            rc_files,
        },
    )?;
    connection.request_name(BUS_NAME)?;

    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_command_toml_safely() {
        let toml = r#"
# Deploy script
name = "Deploy App"
description = "Faz deploy da aplicação"
command = "cd ~/projetos/app && ./deploy.sh" # inline comment
icon = "utilities-terminal"
confirm = true
terminal = true
"#;
        let def = parse_command_toml("deploy", toml).unwrap();
        assert_eq!(def.id, "deploy");
        assert_eq!(def.name, "Deploy App");
        assert_eq!(def.description, "Faz deploy da aplicação");
        assert_eq!(def.command, "cd ~/projetos/app && ./deploy.sh");
        assert!(def.confirm);
        assert!(def.terminal);
    }

    #[test]
    fn rejects_empty_command_and_scores_matches() {
        assert!(parse_command_toml("empty", "name = \"x\"\n").is_none());
        let def = parse_command_toml("status", "name = \"Git Status\"\ncommand = \"git status\"\n").unwrap();
        assert_eq!(score_command("status", &def), Some(980));
        assert_eq!(score_command("git", &def), Some(840));
        assert_eq!(score_command("nope", &def), None);
    }

    #[test]
    fn parses_shell_aliases_from_bashrc_and_zshrc() {
        let rc = r#"
# comment
alias ll='ls -la --color=auto'
alias gs="git status" # inline comment
alias -g L='| less'
alias wip='git commit -m '\''wip'\'''
alias c=clear
alias clean='rm -rf ~/'".cache/myapp"
alias purge='rm -rf /tmp/build_'"$USER"
alias secret='curl -H "Authorization: Bearer super_secret_token" https://internal.corp'
alias unclosed='rm -rf ~/
alias multi='echo ok' second='echo nope'
alias bad/name='echo no'
"#;
        let aliases = parse_shell_aliases("bashrc", rc);
        assert_eq!(aliases.len(), 7);
        assert_eq!(aliases[0].id, "alias:bashrc:ll");
        assert_eq!(aliases[0].command, "ls -la --color=auto");
        assert_eq!(aliases[0].description, "Alias (.bashrc)");
        assert!(!aliases[0].confirm);
        assert_eq!(aliases[1].command, "git status");
        assert_eq!(aliases[2].command, "git commit -m 'wip'");
        assert_eq!(aliases[3].command, "clear");
        // Concatenated quoted alias segments must NOT be silently truncated to `rm -rf ~/`!
        assert_eq!(aliases[4].command, "rm -rf ~/.cache/myapp");
        assert!(aliases[4].confirm, "destructive alias must require confirmation");
        assert_eq!(aliases[5].command, "rm -rf /tmp/build_$USER");
        assert!(aliases[5].confirm);
        // Alias description exposed over D-Bus must never leak inline tokens/URLs.
        assert!(!aliases[6].description.contains("super_secret_token"));
        assert!(!aliases[6].description.contains("internal.corp"));
        // Reject unknown actions.
        assert!(!execute_command_def(&aliases[0], "bogus-action"));
        // Mid-word `#` is literal in POSIX shell; ANSI-C `$'...'` is rejected instead of mangled;
        // backslash-escaped and quoted destructive commands still require confirmation.
        assert_eq!(
            parse_shell_alias_value("'echo v1'#notcomment").as_deref(),
            Some("echo v1#notcomment")
        );
        assert_eq!(parse_shell_alias_value("'rm -rf ~/'$'cache'"), None);
        assert!(is_potentially_destructive("\\rm -rf /tmp/x"));
        assert!(is_potentially_destructive("'rm' -rf /tmp/x"));
    }

    #[test]
    fn toml_commands_override_aliases_and_resolve_safely() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("spotlight-alias-test-{nanos}"));
        let cmd_dir = tmp.join("commands");
        fs::create_dir_all(&cmd_dir).unwrap();
        fs::write(
            cmd_dir.join("gs.toml"),
            "name = \"gs\"\ncommand = \"git status -sb\"\n",
        )
        .unwrap();
        let bashrc = tmp.join(".bashrc");
        fs::write(&bashrc, "alias gs='git status'\nalias ll='ls -la'\n").unwrap();

        let rc_files = vec![("bashrc".to_string(), bashrc)];
        let all = load_all_commands(Some(&cmd_dir), &rc_files);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "gs");
        assert_eq!(all[0].command, "git status -sb");
        assert_eq!(all[1].id, "alias:bashrc:ll");

        assert!(resolve_command_by_id(Some(&cmd_dir), &rc_files, "alias:bashrc:ll").is_some());
        assert!(resolve_command_by_id(Some(&cmd_dir), &rc_files, "alias:bashrc:../bad").is_none());
        assert!(resolve_command_by_id(Some(&cmd_dir), &rc_files, "../etc/passwd").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }
}
