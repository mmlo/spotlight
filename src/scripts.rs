//! Drop-in Script Commands compatible with `# @spotlight.*` and `# @raycast.*` headers.

use crate::files::MediaKind;
use crate::fold::{fold_text, strip_folded_prefix, truncate_utf8};
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptMode {
    Silent,
    Compact,
    FullOutput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptCommand {
    pub path: PathBuf,
    pub title: String,
    pub title_folded: String,
    pub description: String,
    pub package_name: String,
    pub icon: String,
    pub mode: ScriptMode,
    pub arg_placeholder: Option<String>,
}

pub fn primary_user_scripts_dir() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local/share"))
        })?;
    Some(data.join("spotlight/scripts"))
}

pub fn script_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    if let Some(primary) = primary_user_scripts_dir() {
        if seen.insert(primary.clone()) {
            dirs.push(primary);
        }
    }
    if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".config")))
    {
        let p = cfg.join("spotlight/scripts");
        if seen.insert(p.clone()) {
            dirs.push(p);
        }
    }
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .unwrap_or_else(|| std::ffi::OsString::from("/usr/local/share:/usr/share"));
    for dir in std::env::split_paths(&data_dirs).filter(|p| p.is_absolute()) {
        let p = dir.join("spotlight/scripts");
        if seen.insert(p.clone()) {
            dirs.push(p);
        }
    }
    dirs
}

/// Create a ready-to-use localized sample script in `~/.local/share/spotlight/scripts/system-status.sh`.
pub fn create_sample_script() -> Option<PathBuf> {
    let dir = primary_user_scripts_dir()?;
    crate::indexer::ensure_private_dir(&dir).ok()?;
    let path = dir.join("system-status.sh");
    if fs::symlink_metadata(&path).is_ok() {
        return Some(path);
    }
    let clean = |s: String| -> String {
        s.chars()
            .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
            .collect()
    };
    let title = clean(i18n::tr("scripts.sample_title"));
    let desc = clean(i18n::tr("scripts.sample_desc"));
    let content = format!(
        "#!/usr/bin/env bash\n# @raycast.title {title}\n# @raycast.description {desc}\n# @raycast.mode fullOutput\n# @raycast.packageName System\nuname -sr\nuptime -p\nfree -h\n"
    );
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&path)
        .and_then(|mut f| {
            use std::io::Write;
            f.write_all(content.as_bytes())
        })
        .ok()?;
    Some(path)
}

pub fn parse_script_header(path: &Path, content: &str) -> Option<ScriptCommand> {
    let mut title = None;
    let mut description = String::new();
    let mut package_name = String::new();
    let mut icon = "utilities-terminal-symbolic".to_string();
    let mut mode = ScriptMode::Compact;
    let mut arg_placeholder = None;

    for line in content.lines().take(40) {
        let trimmed = line.trim();
        let body = trimmed
            .strip_prefix('#')
            .or_else(|| trimmed.strip_prefix("//"))
            .or_else(|| trimmed.strip_prefix("--"))
            .map(str::trim);
        let Some(body) = body else {
            continue;
        };
        let rest = body
            .strip_prefix("@spotlight.")
            .or_else(|| body.strip_prefix("@raycast."));
        let Some(rest) = rest else {
            continue;
        };
        let mut parts = rest.splitn(2, char::is_whitespace);
        let Some(key) = parts.next() else {
            continue;
        };
        let val = parts.next().unwrap_or("").trim();
        match key {
            "title" if !val.is_empty() => title = Some(val.to_string()),
            "description" => description = val.to_string(),
            "packageName" => package_name = val.to_string(),
            "icon" if !val.is_empty() => {
                if val.is_ascii() && !val.contains(' ') {
                    icon = val.to_string();
                }
            }
            "mode" => {
                mode = match val {
                    "silent" => ScriptMode::Silent,
                    "fullOutput" | "full" => ScriptMode::FullOutput,
                    _ => ScriptMode::Compact,
                };
            }
            "argument1" => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(val) {
                    if let Some(ph) = v.get("placeholder").and_then(|p| p.as_str()) {
                        arg_placeholder = Some(ph.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    let title = title?;
    Some(ScriptCommand {
        path: path.to_path_buf(),
        title_folded: fold_text(&title),
        title,
        description,
        package_name,
        icon,
        mode,
        arg_placeholder,
    })
}

pub fn load_scripts_from_dirs(dirs: &[PathBuf]) -> Vec<ScriptCommand> {
    let mut out = Vec::new();
    let mut seen_paths = HashSet::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !seen_paths.insert(path.clone()) {
                continue;
            }
            let Ok(file) = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
            else {
                continue;
            };
            if !file.metadata().is_ok_and(|m| m.file_type().is_file()) {
                continue;
            }
            let mut reader = BufReader::new(file.take(16 * 1024));
            let mut header = String::new();
            for _ in 0..40 {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => header.push_str(&line),
                }
                if header.len() > 8192 {
                    break;
                }
            }
            if let Some(cmd) = parse_script_header(&path, &header) {
                out.push(cmd);
            }
        }
    }
    out.sort_by(|a, b| a.title_folded.cmp(&b.title_folded));
    out
}

pub fn load_scripts() -> Vec<ScriptCommand> {
    load_scripts_from_dirs(&script_dirs())
}

pub fn search_scripts(scripts: &[ScriptCommand], query: &str, limit: usize) -> Vec<Scored> {
    let trimmed = query.trim();
    let q = fold_text(trimmed);
    let mut out = Vec::new();

    for (idx, script) in scripts.iter().enumerate() {
        let pkg_f = fold_text(&script.package_name);
        let desc_f = fold_text(&script.description);
        let (score, inline_arg) = if q.is_empty() {
            (720 - idx as i32, String::new())
        } else if script.title_folded == q {
            (1140, String::new())
        } else if script.title_folded.starts_with(&q) {
            (940, String::new())
        } else if let Some(orig_rest) =
            strip_folded_prefix(trimmed, &format!("{} ", script.title_folded))
        {
            (1080, orig_rest.trim().to_string())
        } else if script.title_folded.contains(&q) {
            (760, String::new())
        } else if !pkg_f.is_empty() && pkg_f.contains(&q) {
            (640, String::new())
        } else if !desc_f.is_empty() && desc_f.contains(&q) {
            (600, String::new())
        } else {
            continue;
        };

        let mode_tag = match script.mode {
            ScriptMode::Silent => "silent",
            ScriptMode::Compact => "compact",
            ScriptMode::FullOutput => "full",
        };
        let mut detail_parts = Vec::new();
        if !script.package_name.is_empty() {
            detail_parts.push(script.package_name.clone());
        } else {
            detail_parts.push(i18n::tr("kind.script"));
        }
        if !script.description.is_empty() {
            detail_parts.push(script.description.clone());
        } else if let Some(ph) = &script.arg_placeholder {
            detail_parts.push(format!("arg: <{ph}>"));
        }

        let target = format!("{mode_tag}\0{}\0{inline_arg}", script.path.to_string_lossy());
        let desc_or_hint = if script.description.is_empty() {
            i18n::tr("scripts.preview_run_hint")
        } else {
            script.description.clone()
        };
        let path_disp = script.path.display().to_string();
        out.push(Scored {
            entry: Entry {
                title: if inline_arg.is_empty() {
                    script.title.clone()
                } else {
                    format!("{} ({inline_arg})", script.title)
                },
                keywords: script.package_name.clone(),
                detail: detail_parts.join(" · "),
                icon: script.icon.clone(),
                kind: Kind::Script,
                action: Action::ScriptRun,
                target,
                directory: false,
                last_visit_unix_seconds: None,
                history_browser_id: None,
                media: MediaKind::Other,
                dimensions: None,
                file_size: None,
                plugin_actions: Vec::new(),
                preview_text: Some(i18n::tr_fmt(
                    "scripts.preview_default",
                    &[("mode", mode_tag), ("path", &path_disp), ("desc", &desc_or_hint)],
                )),
                color_rgba: None,
                pinned: false,
            },
            score,
        });
    }

    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.title.cmp(&b.entry.title)));
    out.truncate(limit);
    out
}

#[derive(Clone, Debug)]
pub struct ScriptExecResult {
    pub mode: ScriptMode,
    pub ok: bool,
    pub output: String,
}

fn read_bounded(mut pipe: impl Read, cap: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let _ = (&mut pipe).take(cap as u64).read_to_end(&mut buf);
    buf
}

fn kill_process_group(child: &mut std::process::Child) {
    let pgid = child.id() as libc::pid_t;
    if pgid > 1 {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn execute_script_payload(payload: &str) -> ScriptExecResult {
    let mut parts = payload.splitn(3, '\0');
    let mode = match parts.next() {
        Some("silent") => ScriptMode::Silent,
        Some("full") => ScriptMode::FullOutput,
        _ => ScriptMode::Compact,
    };
    let path_str = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("");
    let path = Path::new(path_str);
    if !path.is_file() {
        return ScriptExecResult {
            mode,
            ok: false,
            output: i18n::tr_fmt("scripts.not_found", &[("path", path_str)]),
        };
    }

    let is_exec = fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false);
    let abs_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut cmd = if is_exec {
        Command::new(&abs_path)
    } else {
        let interp = match abs_path.extension().and_then(|e| e.to_str()) {
            Some("py") => "python3",
            Some("js") | Some("mjs") => "node",
            Some("rb") => "ruby",
            _ => "bash",
        };
        let mut c = Command::new(interp);
        if interp == "bash" {
            c.arg("--");
        }
        c.arg(&abs_path);
        c
    };
    if !arg.is_empty() {
        cmd.arg(arg);
    }

    if mode == ScriptMode::Silent {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        return ScriptExecResult {
            mode,
            ok: crate::actions::spawn_reaped(cmd),
            output: String::new(),
        };
    }

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let Ok(mut child) = cmd.spawn() else {
        return ScriptExecResult {
            mode,
            ok: false,
            output: i18n::tr("scripts.spawn_error"),
        };
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let data = stdout_pipe
            .map(|p| read_bounded(p, MAX_OUTPUT_BYTES + 1))
            .unwrap_or_default();
        let _ = out_tx.send(data);
    });
    std::thread::spawn(move || {
        let data = stderr_pipe
            .map(|p| read_bounded(p, MAX_OUTPUT_BYTES + 1))
            .unwrap_or_default();
        let _ = err_tx.send(data);
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if started.elapsed() >= SCRIPT_TIMEOUT {
                    kill_process_group(&mut child);
                    return ScriptExecResult {
                        mode,
                        ok: false,
                        output: i18n::tr("scripts.timeout"),
                    };
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                kill_process_group(&mut child);
                break None;
            }
        }
    };

    let stdout_bytes = out_rx
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();
    let stderr_bytes = err_rx
        .recv_timeout(Duration::from_millis(200))
        .unwrap_or_default();
    let Some(status) = status else {
        return ScriptExecResult {
            mode,
            ok: false,
            output: i18n::tr("scripts.read_error"),
        };
    };

    let raw = if String::from_utf8_lossy(&stdout_bytes).trim().is_empty() && !stderr_bytes.is_empty()
    {
        &stderr_bytes
    } else {
        &stdout_bytes
    };
    let was_truncated = raw.len() > MAX_OUTPUT_BYTES;
    let mut text = String::from_utf8_lossy(raw).into_owned();
    if was_truncated || text.len() > MAX_OUTPUT_BYTES {
        truncate_utf8(&mut text, MAX_OUTPUT_BYTES);
        text.push_str(&i18n::tr("scripts.truncated"));
    }
    // Wait briefly if truncated child exited via SIGPIPE; either way report ok when output was produced cleanly.
    let ok = status.success() || (was_truncated && !stdout_bytes.is_empty());
    ScriptExecResult {
        mode,
        ok,
        output: text.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_raycast_and_spotlight_headers_and_executes() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-scripts-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("greet.sh");
        fs::write(
            &script,
            "#!/usr/bin/env bash\n# @raycast.title Saudar Usuario\n# @raycast.mode fullOutput\n# @raycast.packageName DevTools\n# @raycast.argument1 { \"type\": \"text\", \"placeholder\": \"nome\" }\necho \"Ola $1\"\n",
        )
        .unwrap();

        let loaded = load_scripts_from_dirs(std::slice::from_ref(&dir));
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].title, "Saudar Usuario");
        assert_eq!(loaded[0].mode, ScriptMode::FullOutput);
        assert_eq!(loaded[0].arg_placeholder.as_deref(), Some("nome"));

        let hits = search_scripts(&loaded, "saudar usuario mundo", 5);
        assert_eq!(hits.len(), 1);
        let res = execute_script_payload(&hits[0].entry.target);
        assert!(res.ok);
        assert_eq!(res.output, "Ola mundo");

        // Accented script title + accented inline arg must never panic on UTF-8 boundaries.
        let accented = dir.join("accent.sh");
        fs::write(
            &accented,
            "#!/usr/bin/env bash\n# @raycast.title Ação Rápida\n# @raycast.mode fullOutput\necho \"Arg:$1\"\n",
        )
        .unwrap();
        let loaded2 = load_scripts_from_dirs(std::slice::from_ref(&dir));
        let acc_hits = search_scripts(&loaded2, "ação rápida café", 5);
        assert_eq!(acc_hits.len(), 1);
        let acc_res = execute_script_payload(&acc_hits[0].entry.target);
        assert!(acc_res.ok);
        assert_eq!(acc_res.output, "Arg:café");

        // > 64 KiB multi-byte UTF-8 output must not deadlock pipes or panic on truncation.
        let large = dir.join("large.sh");
        fs::write(
            &large,
            "#!/usr/bin/env bash\n# @raycast.title Large UTF8\n# @raycast.mode fullOutput\npython3 -c 'print(\"café 🚀 1234567890\\n\" * 12000)'\n",
        )
        .unwrap();
        let loaded3 = load_scripts_from_dirs(std::slice::from_ref(&dir));
        let large_hits = search_scripts(&loaded3, "large utf8", 5);
        let started = Instant::now();
        let large_res = execute_script_payload(&large_hits[0].entry.target);
        assert!(large_res.ok);
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(large_res.output.contains(i18n::tr("scripts.truncated").trim()));

        let _ = fs::remove_dir_all(&dir);
    }
}
