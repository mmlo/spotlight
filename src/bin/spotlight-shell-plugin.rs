//! Example native Spotlight plugin (`org.freedesktop.Spotlight.Plugin1`)
//! exposing user-defined shell commands from `$XDG_DATA_HOME/spotlight/commands/*.toml`
//! as well as shell aliases parsed from `~/.bashrc` and `~/.zshrc`.

use spotlight::actions;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::OwnedValue;

const BUS_NAME: &str = "org.spotlight.Shell";
const OBJECT_PATH: &str = "/org/spotlight/Shell";
const MAX_RC_BYTES: u64 = 512 * 1024;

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
    commands_dir: PathBuf,
    rc_files: Vec<(String, PathBuf)>,
}

fn default_rc_files() -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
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

fn default_commands_dir() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".local/share"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    data.join("spotlight/commands")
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
            .unwrap_or_else(|| "Shell command".to_string()),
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

fn parse_shell_quoted_value(raw: &str) -> Option<String> {
    let s = raw.trim_start();
    if let Some(rest) = s.strip_prefix('\'') {
        let mut out = String::new();
        let mut idx = 0;
        let bytes = rest.as_bytes();
        while idx < bytes.len() {
            if rest[idx..].starts_with("'\\''") {
                out.push('\'');
                idx += 4;
                continue;
            }
            let ch = rest[idx..].chars().next()?;
            if ch == '\'' {
                return Some(out);
            }
            out.push(ch);
            idx += ch.len_utf8();
        }
        return None;
    }
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('$') => out.push('$'),
                    Some('`') => out.push('`'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => return None,
                }
            } else if ch == '"' {
                return Some(out);
            } else {
                out.push(ch);
            }
        }
        return None;
    }
    // Unquoted value: read up to unescaped whitespace or `#`.
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else if ch.is_whitespace() || ch == '#' {
            break;
        } else {
            out.push(ch);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn preview_snippet(cmd: &str) -> String {
    let single_line = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let taken: String = chars.by_ref().take(56).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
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
        let Some(cmd) = parse_shell_quoted_value(val_raw) else {
            continue;
        };
        let cmd_trimmed = cmd.trim();
        if cmd_trimmed.is_empty() {
            continue;
        }

        let def = CommandDef {
            id: format!("alias:{source_label}:{name}"),
            name: name.to_string(),
            description: format!("Alias (.{source_label}) · {}", preview_snippet(cmd_trimmed)),
            command: cmd_trimmed.to_string(),
            icon: "utilities-terminal".to_string(),
            confirm: false,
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
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_RC_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        out.extend(parse_shell_aliases(label, &content));
    }
    out
}

fn load_all_commands(dir: &Path, rc_files: &[(String, PathBuf)]) -> Vec<CommandDef> {
    let mut defs = load_commands(dir);
    let mut seen_names: HashSet<String> = defs.iter().map(|d| d.name.to_lowercase()).collect();
    for alias in load_rc_aliases(rc_files) {
        if seen_names.insert(alias.name.to_lowercase()) {
            defs.push(alias);
        }
    }
    defs
}

fn resolve_command_by_id(
    dir: &Path,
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
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_RC_BYTES {
            return None;
        }
        let content = fs::read_to_string(path).ok()?;
        return parse_shell_aliases(source, &content)
            .into_iter()
            .find(|d| d.id == id);
    }
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let path = dir.join(format!("{id}.toml"));
    let content = fs::read_to_string(path).ok()?;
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
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(def) = parse_command_toml(stem, &content) {
            defs.push(def);
        }
    }
    defs
}

fn score_command(query: &str, def: &CommandDef) -> Option<i32> {
    let base = if query.is_empty() {
        Some(600)
    } else {
        let name = def.name.to_lowercase();
        let desc = def.description.to_lowercase();
        let id = def.id.to_lowercase();
        if name == query || id == query {
            Some(980)
        } else if name.starts_with(query) || id.starts_with(query) {
            Some(840)
        } else if name.contains(query) || id.contains(query) {
            Some(680)
        } else if desc.contains(query) {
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
            "Confirmar e executar".to_string()
        } else {
            "Executar comando".to_string()
        },
    );
    map.insert("copy".to_string(), "Copiar comando".to_string());
    OwnedValue::from(map)
}

fn copy_to_clipboard(text: &str) -> bool {
    for (bin, args) in [("wl-copy", &[][..]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])] {
        if let Ok(mut child) = Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().is_ok_and(|s| s.success()) {
                return true;
            }
        }
    }
    false
}

fn execute_command_def(def: &CommandDef, action: &str) -> bool {
    if action == "copy" {
        return copy_to_clipboard(&def.command);
    }
    if !def.terminal && !def.confirm {
        return actions::run_shell_background(&def.command);
    }
    if def.confirm {
        let escaped_title = def.name.replace('\'', "'\\''");
        let script = format!(
            "printf 'Executar \"%s\"? [s/N] ' '{}'; read -r ans; case \"$ans\" in [sSyY]*) {} ;; *) echo 'Cancelado.' ;; esac",
            escaped_title, def.command
        );
        return actions::run_shell_in_terminal(&script);
    }
    actions::run_shell_in_terminal(&def.command)
}

#[interface(name = "org.freedesktop.Spotlight.Plugin1")]
impl ShellPlugin {
    fn search(&self, query: &str, limit: u32) -> Vec<HashMap<String, OwnedValue>> {
        let q = query.trim().to_lowercase();
        let cap = limit.clamp(1, 50) as usize;
        let mut matched: Vec<(i32, CommandDef)> =
            load_all_commands(&self.commands_dir, &self.rc_files)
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
        let Some(def) = resolve_command_by_id(&self.commands_dir, &self.rc_files, id) else {
            return false;
        };
        execute_command_def(&def, action)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let commands_dir = default_commands_dir();
    fs::create_dir_all(&commands_dir)?;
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
alias bad/name='echo no'
"#;
        let aliases = parse_shell_aliases("bashrc", rc);
        assert_eq!(aliases.len(), 4);
        assert_eq!(aliases[0].id, "alias:bashrc:ll");
        assert_eq!(aliases[0].command, "ls -la --color=auto");
        assert!(aliases[0].description.starts_with("Alias (.bashrc)"));
        assert_eq!(aliases[1].command, "git status");
        assert_eq!(aliases[2].command, "git commit -m 'wip'");
        assert_eq!(aliases[3].command, "clear");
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
        let all = load_all_commands(&cmd_dir, &rc_files);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "gs");
        assert_eq!(all[0].command, "git status -sb");
        assert_eq!(all[1].id, "alias:bashrc:ll");

        assert!(resolve_command_by_id(&cmd_dir, &rc_files, "alias:bashrc:ll").is_some());
        assert!(resolve_command_by_id(&cmd_dir, &rc_files, "alias:bashrc:../bad").is_none());
        assert!(resolve_command_by_id(&cmd_dir, &rc_files, "../etc/passwd").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }
}
