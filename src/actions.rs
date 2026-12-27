//! System quick actions and contextual file/result actions for Linux desktops.

use crate::ai;
use crate::devtools;
use crate::fold::fold_text;
use crate::i18n;
use crate::indexer;
use crate::query::{Action, Entry, Kind, Scored};
use crate::quicklinks;
use gio::prelude::*;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Spawn a detached child process and reap it on a lightweight thread so Spotlight never
/// accumulates `<defunct>` zombie processes over a long desktop session.
pub fn spawn_reaped(mut cmd: Command) -> bool {
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let _ = std::thread::Builder::new()
        .name("spot-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    true
}

/// Recursively copy a file or directory without following symlinks and without overwriting.
pub fn copy_path_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to copy symlink",
        ));
    }
    if meta.is_file() {
        let src_file = gio::File::for_path(src);
        let dst_file = gio::File::for_path(dst);
        src_file
            .copy(
                &dst_file,
                gio::FileCopyFlags::NONE,
                None::<&gio::Cancellable>,
                None,
            )
            .map_err(io::Error::other)?;
        return Ok(());
    }
    if meta.is_dir() {
        let src_canon = fs::canonicalize(src)?;
        let dst_canon_target = if dst.exists() {
            fs::canonicalize(dst)?
        } else {
            let parent = dst.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent")
            })?;
            let name = dst.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name")
            })?;
            fs::canonicalize(parent)?.join(name)
        };
        if dst_canon_target == src_canon || dst_canon_target.starts_with(&src_canon) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot copy directory into itself",
            ));
        }

        // Snapshot directory entries BEFORE creating `dst`.
        let entries: Vec<fs::DirEntry> = fs::read_dir(src)?.collect::<io::Result<Vec<_>>>()?;
        fs::create_dir(dst)?;
        for entry in entries {
            let child_src = entry.path();
            if fs::symlink_metadata(&child_src)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true)
            {
                continue;
            }
            let child_dst = dst.join(entry.file_name());
            copy_path_recursive(&child_src, &child_dst)?;
        }
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "unsupported file type",
    ))
}

pub fn command_entries(filter: &str, context_entry: Option<&Entry>) -> Vec<Scored> {
    let q = fold_text(filter.trim());
    let mut out = Vec::new();

    // 1. Contextual actions if a file/folder or result is active.
    if let Some(ctx) = context_entry {
        out.extend(contextual_actions(ctx, &q));
    }

    // 2. Dynamic parametric commands (volume N, sleep in N min, etc.)
    if let Some(vol) = parse_volume_command(&q) {
        let vol_s = vol.to_string();
        out.push(cmd_entry(
            &i18n::tr_fmt("actions.volume_set", &[("vol", &vol_s)]),
            &i18n::tr("actions.volume_detail"),
            "audio-volume-high-symbolic",
            Action::Command,
            &format!("volume:{vol}"),
            1900,
        ));
    }
    if let Some(mins) = parse_sleep_timer_command(&q) {
        let mins_s = mins.to_string();
        out.push(cmd_entry(
            &i18n::tr_fmt("actions.sleep_timer", &[("mins", &mins_s)]),
            &i18n::tr("actions.sleep_timer_detail"),
            "system-suspend-symbolic",
            Action::Command,
            &format!("sleep:{mins}"),
            1900,
        ));
    }
    if let Some(tag_rest) = q.strip_prefix("tag ").map(str::trim) {
        if let Some(ctx) = context_entry.filter(|e| e.kind == Kind::File) {
            if !tag_rest.is_empty() && !tag_rest.contains(char::is_whitespace) {
                out.push(cmd_entry(
                    &i18n::tr_fmt("actions.add_tag", &[("tag", tag_rest)]),
                    &ctx.title,
                    "tag-symbolic",
                    Action::TagFile,
                    &format!("{tag_rest}\0{}", ctx.target),
                    1950,
                ));
            }
        }
    }

    // 2.5 DevTools & Quicklink/Snippet creation commands
    out.extend(devtools::command_devtools(filter));
    out.extend(quicklinks::command_entries(filter));

    // 3. Built-in quick actions catalog (titles, details & keywords loaded from locales/*.json).
    let builtins: &[(&str, &str, Action, &str)] = &[
        ("windows.list", "preferences-system-windows-symbolic", Action::Command, "windows:list"),
        ("browser.list", "web-browser-symbolic", Action::Command, "browser:list"),
        ("tile.left", "view-dual-symbolic", Action::WindowTile, "left"),
        ("tile.right", "view-dual-symbolic", Action::WindowTile, "right"),
        ("tile.maximize", "window-maximize-symbolic", Action::WindowTile, "maximize"),
        ("tile.center", "view-restore-symbolic", Action::WindowTile, "center"),
        ("windows.install_gnome_ext", "preferences-system-windows-symbolic", Action::Command, "windows:install-gnome-ext"),
        ("emoji.list", "face-smile-symbolic", Action::Command, "emoji:list"),
        ("snippets.list", "document-edit-symbolic", Action::Command, "snippets:list"),
        ("ai.open", "dialog-question-symbolic", Action::Command, "ai:open"),
        ("buffer.open", "mail-attachment-symbolic", Action::Command, "buffer:open"),
        ("scripts.create_sample", "utilities-terminal-symbolic", Action::Command, "scripts:create-sample"),
        ("terminal.open", "utilities-terminal", Action::Command, "terminal:"),
        ("theme.dark", "weather-clear-night-symbolic", Action::Command, "dark:on"),
        ("theme.light", "weather-clear-symbolic", Action::Command, "dark:off"),
        ("wifi.on", "network-wireless-symbolic", Action::Command, "wifi:on"),
        ("wifi.off", "network-wireless-offline-symbolic", Action::Command, "wifi:off"),
        ("audio.mute", "audio-volume-muted-symbolic", Action::Command, "mute:toggle"),
        ("audio.vol30", "audio-volume-medium-symbolic", Action::Command, "volume:30"),
        ("system.lock", "system-lock-screen-symbolic", Action::Command, "lock"),
        ("system.sleep", "system-suspend-symbolic", Action::Command, "sleep:0"),
        ("sleep.cancel", "process-stop-symbolic", Action::Command, "sleep:cancel"),
        ("clipboard.list", "edit-paste-symbolic", Action::Command, "clipboard:list"),
        ("clipboard.clear", "edit-clear-all-symbolic", Action::Command, "clipboard:clear"),
        ("index.reindex", "view-refresh-symbolic", Action::Command, "reindex"),
        ("calc.rates", "accessories-calculator", Action::Command, "rates"),
    ];

    for (id, icon, action, target) in builtins {
        let tr = i18n::action_text(id);
        let score = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords));
        if let Some(score) = score {
            out.push(cmd_entry(&tr.title, &tr.detail, icon, *action, target, score));
        }
    }

    let raw_cmd = filter.trim();
    if !raw_cmd.is_empty() {
        out.push(cmd_entry(
            &i18n::tr_fmt("actions.run_terminal", &[("cmd", raw_cmd)]),
            &i18n::tr("actions.run_terminal_detail"),
            "utilities-terminal",
            Action::RunShellInTerminal,
            raw_cmd,
            320,
        ));
        out.push(cmd_entry(
            &i18n::tr_fmt("actions.run_background", &[("cmd", raw_cmd)]),
            &i18n::tr("actions.run_background_detail"),
            "system-run-symbolic",
            Action::RunShellBackground,
            raw_cmd,
            200,
        ));
    }

    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.title.cmp(&b.entry.title)));
    out
}

pub fn contextual_actions(entry: &Entry, filter: &str) -> Vec<Scored> {
    let q = fold_text(filter.trim());
    let mut out = Vec::new();

    match entry.kind {
        Kind::File => {
            let path = Path::new(&entry.target);
            let dir = if entry.directory {
                path
            } else {
                path.parent().unwrap_or(path)
            };

            let candidates = [
                ("ctx.file.open", entry.target.as_str(), "document-open-symbolic", Action::OpenPath, entry.target.as_str(), 1850),
                ("ctx.file.terminal", dir.to_str().unwrap_or(""), "utilities-terminal", Action::OpenInTerminal, dir.to_str().unwrap_or(""), 1820),
                ("ctx.file.copy_path", entry.target.as_str(), "edit-copy-symbolic", Action::Copy, entry.target.as_str(), 1800),
                ("ctx.file.buffer", entry.target.as_str(), "mail-attachment-symbolic", Action::BufferToggle, entry.target.as_str(), 1790),
                ("ctx.file.reveal", dir.to_str().unwrap_or(""), "folder-open-symbolic", Action::RevealInFolder, entry.target.as_str(), 1780),
                ("ctx.file.duplicate", entry.target.as_str(), "edit-copy", Action::DuplicateFile, entry.target.as_str(), 1740),
                ("ctx.file.trash", entry.target.as_str(), "user-trash-symbolic", Action::TrashFile, entry.target.as_str(), 1720),
            ];
            for (id, detail, icon, action, target, base) in candidates {
                let tr = i18n::action_text(id);
                if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                    out.push(cmd_entry(&tr.title, detail, icon, action, target, base + s));
                }
            }

            if let Some(raw_tag) = q
                .strip_prefix("tag ")
                .or_else(|| q.strip_prefix("etiqueta "))
                .map(|s| s.trim().trim_start_matches('#'))
            {
                if !raw_tag.is_empty() && !raw_tag.contains(char::is_whitespace) {
                    out.push(cmd_entry(
                        &i18n::tr_fmt("actions.add_tag", &[("tag", raw_tag)]),
                        &entry.title,
                        "tag-symbolic",
                        Action::TagFile,
                        &format!("{raw_tag}\0{}", entry.target),
                        1950,
                    ));
                }
            }

            if !entry.directory {
                for (app_name, app_id, icon) in apps_for_file(path) {
                    let title = i18n::tr_fmt("actions.open_with", &[("app", &app_name)]);
                    let kw = format!("open with abrir com {}", fold_text(&app_name));
                    if let Some(s) = score_action(&q, &fold_text(&title), &kw) {
                        out.push(cmd_entry(
                            &title,
                            &entry.title,
                            &icon,
                            Action::OpenWith,
                            &format!("{app_id}\0{}", entry.target),
                            1760 + s,
                        ));
                    }
                }
            }
        }
        Kind::Application | Kind::Settings => {
            let tr = i18n::action_text("ctx.file.open");
            if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                out.push(cmd_entry(
                    &i18n::tr_fmt("actions.open_app", &[("title", &entry.title)]),
                    &entry.detail,
                    &entry.icon,
                    Action::Launch,
                    &entry.target,
                    1850 + s,
                ));
            }
        }
        Kind::Web | Kind::History => {
            let open_tr = i18n::action_text("ctx.web.open");
            if let Some(s) = score_action(&q, &fold_text(&open_tr.title), &fold_text(&open_tr.keywords)) {
                let mut open_item = cmd_entry(
                    &open_tr.title,
                    &entry.target,
                    &entry.icon,
                    Action::OpenUrl,
                    &entry.target,
                    1850 + s,
                );
                open_item.entry.history_browser_id = entry.history_browser_id.clone();
                out.push(open_item);
            }
            let copy_tr = i18n::action_text("ctx.web.copy");
            if let Some(s) = score_action(&q, &fold_text(&copy_tr.title), &fold_text(&copy_tr.keywords)) {
                out.push(cmd_entry(
                    &copy_tr.title,
                    &entry.target,
                    "edit-copy-symbolic",
                    Action::Copy,
                    &entry.target,
                    1800 + s,
                ));
            }
        }
        Kind::Plugin => {
            if entry.action == Action::PluginActivate {
                let mut parts = entry.target.splitn(4, '\0');
                if let (Some(bus), Some(path), Some(result_id)) =
                    (parts.next(), parts.next(), parts.next())
                {
                    let base = format!("{bus}\0{path}\0{result_id}");
                    for (idx, (action_key, label)) in entry.plugin_actions.iter().enumerate() {
                        if let Some(s) = score_action(&q, &fold_text(label), action_key) {
                            let mut scored = cmd_entry(
                                label,
                                &entry.title,
                                &entry.icon,
                                Action::PluginActivate,
                                &format!("{base}\0{action_key}"),
                                1850 - (idx as i32 * 10) + s,
                            );
                            scored.entry.kind = Kind::Plugin;
                            out.push(scored);
                        }
                    }
                }
            }
        }
        Kind::Window => {
            let win_actions = [
                ("ctx.win.focus", Action::FocusWindow, entry.target.clone(), 1900),
                ("ctx.win.close", Action::CloseWindow, entry.target.clone(), 1860),
                ("tile.left", Action::WindowTile, format!("left\0{}", entry.target), 1830),
                ("tile.right", Action::WindowTile, format!("right\0{}", entry.target), 1820),
                ("tile.maximize", Action::WindowTile, format!("maximize\0{}", entry.target), 1810),
                ("tile.center", Action::WindowTile, format!("center\0{}", entry.target), 1800),
            ];
            for (id, action, target, base) in win_actions {
                let tr = i18n::action_text(id);
                if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                    out.push(cmd_entry(&tr.title, &entry.title, &entry.icon, action, &target, base + s));
                }
            }
        }
        Kind::Clipboard => {
            if entry.action == Action::Copy {
                let tr = i18n::action_text("ctx.clip.paste");
                if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                    out.push(cmd_entry(
                        &tr.title,
                        &entry.title,
                        "edit-paste-symbolic",
                        Action::PasteText,
                        &entry.target,
                        1900 + s,
                    ));
                }
            }
            if !entry.keywords.is_empty() {
                let pin_id = if entry.pinned { "ctx.clip.unpin" } else { "ctx.clip.pin" };
                let pin_tr = i18n::action_text(pin_id);
                if let Some(s) = score_action(&q, &fold_text(&pin_tr.title), &fold_text(&pin_tr.keywords)) {
                    out.push(cmd_entry(
                        &pin_tr.title,
                        &entry.title,
                        "view-pin-symbolic",
                        Action::ClipboardPin,
                        &entry.keywords,
                        1860 + s,
                    ));
                }
                let del_tr = i18n::action_text("ctx.clip.delete");
                if let Some(s) = score_action(&q, &fold_text(&del_tr.title), &fold_text(&del_tr.keywords)) {
                    out.push(cmd_entry(
                        &del_tr.title,
                        &entry.title,
                        "user-trash-symbolic",
                        Action::ClipboardDelete,
                        &entry.keywords,
                        1800 + s,
                    ));
                }
            }
        }
        Kind::DevTool => {
            if entry.action == Action::KillProcess {
                if let Some(pid_spec) = entry.target.strip_prefix("term:") {
                    let pid_only = pid_spec.split(':').next().unwrap_or(pid_spec);
                    let kill_tr = i18n::action_text("ctx.proc.sigkill");
                    if let Some(s) = score_action(&q, &fold_text(&kill_tr.title), &fold_text(&kill_tr.keywords)) {
                        out.push(cmd_entry(
                            &kill_tr.title,
                            &entry.title,
                            "process-stop-symbolic",
                            Action::KillProcess,
                            &format!("kill:{pid_spec}"),
                            1900 + s,
                        ));
                    }
                    let copy_pid = i18n::tr_fmt("actions.copy_pid", &[("pid", pid_only)]);
                    if let Some(s) = score_action(&q, &fold_text(&copy_pid), "copy copiar pid") {
                        out.push(cmd_entry(
                            &copy_pid,
                            &entry.title,
                            "edit-copy-symbolic",
                            Action::Copy,
                            pid_only,
                            1840 + s,
                        ));
                    }
                }
            } else {
                let tr = i18n::action_text("ctx.dev.copy");
                if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                    out.push(cmd_entry(
                        &tr.title,
                        &entry.title,
                        "edit-copy-symbolic",
                        Action::Copy,
                        &entry.target,
                        1850 + s,
                    ));
                }
            }
        }
        Kind::Snippet | Kind::Emoji => {
            let paste_tr = i18n::action_text("ctx.clip.paste");
            if let Some(s) = score_action(&q, &fold_text(&paste_tr.title), &fold_text(&paste_tr.keywords)) {
                out.push(cmd_entry(
                    &paste_tr.title,
                    &entry.title,
                    "edit-paste-symbolic",
                    Action::PasteText,
                    &entry.target,
                    1900 + s,
                ));
            }
            if entry.kind == Kind::Snippet && !entry.keywords.is_empty() {
                let rm = i18n::tr_fmt("actions.remove_snippet", &[("key", &entry.keywords)]);
                if let Some(s) = score_action(&q, &fold_text(&rm), "remove delete remover apagar") {
                    out.push(cmd_entry(
                        &rm,
                        &entry.title,
                        "user-trash-symbolic",
                        Action::QuicklinkManage,
                        &format!("sn:rm\0{}", entry.keywords),
                        1780 + s,
                    ));
                }
            }
        }
        Kind::Quicklink => {
            let copy_tr = i18n::action_text("ctx.web.copy");
            if let Some(s) = score_action(&q, &fold_text(&copy_tr.title), &fold_text(&copy_tr.keywords)) {
                out.push(cmd_entry(
                    &copy_tr.title,
                    &entry.target,
                    "edit-copy-symbolic",
                    Action::Copy,
                    &entry.target,
                    1850 + s,
                ));
            }
            if !entry.keywords.is_empty() {
                let rm = i18n::tr_fmt("actions.remove_quicklink", &[("key", &entry.keywords)]);
                if let Some(s) = score_action(&q, &fold_text(&rm), "remove delete remover apagar") {
                    out.push(cmd_entry(
                        &rm,
                        &entry.title,
                        "user-trash-symbolic",
                        Action::QuicklinkManage,
                        &format!("ql:rm\0{}", entry.keywords),
                        1780 + s,
                    ));
                }
            }
        }
        Kind::Ai => {
            if let Some(body) = &entry.preview_text {
                if let Some(code) = ai::extract_first_code_block(body) {
                    let tr = i18n::action_text("ctx.ai.copy_code");
                    if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                        out.push(cmd_entry(
                            &tr.title,
                            &code,
                            "utilities-terminal-symbolic",
                            Action::Copy,
                            &code,
                            1920 + s,
                        ));
                    }
                }
                let tr = i18n::action_text("ctx.ai.copy_all");
                if let Some(s) = score_action(&q, &fold_text(&tr.title), &fold_text(&tr.keywords)) {
                    out.push(cmd_entry(
                        &tr.title,
                        &entry.title,
                        "edit-copy-symbolic",
                        Action::Copy,
                        body,
                        1880 + s,
                    ));
                }
            }
        }
        _ => {}
    }

    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.title.cmp(&b.entry.title)));
    out
}

fn apps_for_file(path: &Path) -> Vec<(String, String, String)> {
    let (ctype, _) = gio::content_type_guess(Some(path), &[]);
    let mut seen = std::collections::HashSet::new();
    let mut apps = Vec::new();
    for info in gio::AppInfo::all_for_type(ctype.as_str()) {
        if let Some(id) = info.id() {
            let id_s = id.to_string();
            if seen.insert(id_s.clone()) {
                let icon = info
                    .icon()
                    .and_then(|i| i.downcast::<gio::ThemedIcon>().ok())
                    .and_then(|t| t.names().into_iter().next())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "application-x-executable".to_string());
                apps.push((info.name().to_string(), id_s, icon));
                if apps.len() >= 5 {
                    break;
                }
            }
        }
    }
    // Always offer VS Code if installed and not already listed.
    for vscode_id in ["code.desktop", "com.visualstudio.code.desktop", "codium.desktop"] {
        if !seen.contains(vscode_id) {
            if let Some(info) = gio::DesktopAppInfo::new(vscode_id) {
                apps.push((
                    info.name().to_string(),
                    vscode_id.to_string(),
                    "visual-studio-code".to_string(),
                ));
                break;
            }
        }
    }
    apps
}

fn score_action(query: &str, title: &str, keywords: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(500);
    }
    if title == query {
        return Some(1000);
    }
    if title.starts_with(query) {
        return Some(850);
    }
    if title.contains(query) {
        return Some(650);
    }
    if keywords.contains(query) {
        return Some(500);
    }
    None
}

fn cmd_entry(
    title: &str,
    detail: &str,
    icon: &str,
    action: Action,
    target: &str,
    score: i32,
) -> Scored {
    Scored {
        entry: Entry {
            title: title.to_string(),
            keywords: String::new(),
            detail: detail.to_string(),
            icon: icon.to_string(),
            kind: Kind::Command,
            action,
            target: target.to_string(),
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: crate::MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: Vec::new(),
            preview_text: None,
            color_rgba: None,
            pinned: false,
        },
        score,
    }
}

pub fn parse_volume_command(q: &str) -> Option<u32> {
    let rest = q
        .strip_prefix("volume ")
        .or_else(|| q.strip_prefix("vol "))?
        .trim()
        .trim_end_matches('%');
    let val: u32 = rest.parse().ok()?;
    (val <= 150).then_some(val)
}

pub fn parse_sleep_timer_command(q: &str) -> Option<u64> {
    let mut rest = None;
    for prefix in i18n::triggers("cmd_sleep") {
        if let Some(r) = q.strip_prefix(&prefix) {
            rest = Some(r.trim());
            break;
        }
    }
    let rest = rest?;
    let num_part = rest
        .split_whitespace()
        .next()?
        .trim_end_matches("min")
        .trim_end_matches('m');
    let mins: u64 = num_part.parse().ok()?;
    (1..=1440).contains(&mins).then_some(mins)
}

fn configured_terminal_exec() -> Option<(String, Vec<String>)> {
    let schema = gio::SettingsSchemaSource::default()?
        .lookup("org.gnome.desktop.default-applications.terminal", true)?;
    if !schema.has_key("exec") {
        return None;
    }
    let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
    let raw = settings.string("exec").trim().to_string();
    if raw.is_empty() {
        return None;
    }
    let argv = glib::shell_parse_argv(&raw).ok()?;
    let mut iter = argv.into_iter().map(|s| s.to_string_lossy().into_owned());
    let bin = iter.next()?;
    Some((bin, iter.collect()))
}

fn user_shell_bin() -> String {
    std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| {
            let p = Path::new(s);
            p.is_absolute() && p.is_file()
        })
        .unwrap_or_else(|| "/bin/sh".to_string())
}

fn dir_flag_for_terminal(bin: &str) -> Option<&'static str> {
    let base = Path::new(bin).file_name().and_then(|n| n.to_str()).unwrap_or(bin);
    Some(match base {
        "ghostty" | "ptyxis" | "kgx" | "gnome-terminal" | "xfce4-terminal" | "alacritty"
        | "foot" => "--working-directory",
        "konsole" => "--workdir",
        "kitty" => "--directory",
        _ => return None,
    })
}

/// Open the user's default terminal emulator in `dir`.
pub fn open_terminal(dir: &Path) -> bool {
    let target = if dir.is_dir() {
        dir
    } else {
        dir.parent().unwrap_or_else(|| Path::new("/"))
    };

    if let Some((exec, extra_args)) = configured_terminal_exec() {
        if exec == "xdg-terminal-exec" {
            let dir_arg = format!("--dir={}", target.display());
            let mut cmd = Command::new("xdg-terminal-exec");
            cmd.args(&extra_args).arg(&dir_arg).current_dir(target);
            if spawn_reaped(cmd) {
                return true;
            }
        } else if let Some(flag) = dir_flag_for_terminal(&exec) {
            let mut cmd = Command::new(&exec);
            cmd.args(&extra_args).arg(flag).arg(target);
            if spawn_reaped(cmd) {
                return true;
            }
        } else {
            let mut cmd = Command::new(&exec);
            cmd.args(&extra_args).current_dir(target);
            if spawn_reaped(cmd) {
                return true;
            }
        }
    }

    // Standard freedesktop default-terminal specification (honors ~/.config/xdg-terminals.list).
    let dir_arg = format!("--dir={}", target.display());
    let mut xdg_cmd = Command::new("xdg-terminal-exec");
    xdg_cmd.arg(&dir_arg).current_dir(target);
    if spawn_reaped(xdg_cmd) {
        return true;
    }

    let candidates: &[(&str, &[&str])] = &[
        ("ghostty", &["--working-directory"]),
        ("alacritty", &["--working-directory"]),
        ("kitty", &["--directory"]),
        ("foot", &["--working-directory"]),
        ("wezterm", &["start", "--cwd"]),
        ("ptyxis", &["--working-directory"]),
        ("kgx", &["--working-directory"]),
        ("gnome-terminal", &["--working-directory"]),
        ("konsole", &["--workdir"]),
        ("xfce4-terminal", &["--working-directory"]),
    ];
    for (bin, args) in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(*args).arg(target);
        if spawn_reaped(cmd) {
            return true;
        }
    }
    false
}

fn spawn_terminal_sh(home: &Path, sh_script: &str, sh_args: &[&str]) -> bool {
    let mut xdg = Command::new("xdg-terminal-exec");
    xdg.args(["--", "sh", "-c", sh_script])
        .args(sh_args)
        .current_dir(home);
    if spawn_reaped(xdg) {
        return true;
    }

    if let Some((exec, extra_args)) = configured_terminal_exec() {
        let base = Path::new(&exec)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&exec);
        let mut cmd = Command::new(&exec);
        cmd.args(&extra_args);
        match base {
            "gnome-terminal" | "ptyxis" | "kgx" => {
                cmd.args(["--", "sh", "-c", sh_script]).args(sh_args);
            }
            "xfce4-terminal" => {
                cmd.args(["-x", "sh", "-c", sh_script]).args(sh_args);
            }
            "wezterm" => {
                cmd.args(["start", "--", "sh", "-c", sh_script]).args(sh_args);
            }
            "kitty" => {
                cmd.args(["sh", "-c", sh_script]).args(sh_args);
            }
            _ => {
                cmd.args(["-e", "sh", "-c", sh_script]).args(sh_args);
            }
        }
        cmd.current_dir(home);
        if spawn_reaped(cmd) {
            return true;
        }
    }

    let candidates: &[(&str, &[&str])] = &[
        ("ghostty", &["-e"]),
        ("alacritty", &["-e"]),
        ("kitty", &[]),
        ("foot", &["-e"]),
        ("wezterm", &["start", "--"]),
        ("ptyxis", &["--"]),
        ("kgx", &["--"]),
        ("gnome-terminal", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-x"]),
    ];
    for (bin, prefix) in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(*prefix)
            .args(["sh", "-c", sh_script])
            .args(sh_args)
            .current_dir(home);
        if spawn_reaped(cmd) {
            return true;
        }
    }
    false
}

pub fn run_shell_in_terminal(cmd: &str) -> bool {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let shell = user_shell_bin();
    let close_msg = i18n::tr("actions.press_enter_close");
    const HOLD_SH: &str = "\"$1\" -c \"$2\"\nprintf '\\n[%s]' \"$3\"\nread -r _";
    spawn_terminal_sh(&home, HOLD_SH, &["spotlight-sh", &shell, cmd, &close_msg])
}

pub fn run_shell_in_terminal_confirmed(title: &str, cmd: &str) -> bool {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let shell = user_shell_bin();
    let prompt_msg = i18n::tr_fmt("shell.confirm_prompt", &[("name", title)]);
    let cancel_msg = i18n::tr("shell.cancelled");
    let close_msg = i18n::tr("actions.press_enter_close");
    const CONFIRM_SH: &str = "printf '%s ' \"$1\"\nread -r ans\ncase \"$ans\" in\n  [sSyY]*) \"$2\" -c \"$3\" ;;\n  *) printf '%s\\n' \"$4\" ;;\nesac\nprintf '\\n[%s]' \"$5\"\nread -r _";
    spawn_terminal_sh(
        &home,
        CONFIRM_SH,
        &["spotlight-sh", &prompt_msg, &shell, cmd, &cancel_msg, &close_msg],
    )
}

pub fn run_shell_background(cmd: &str) -> bool {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let mut command = Command::new("sh");
    command
        .args(["-c", cmd])
        .current_dir(&home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spawn_reaped(command)
}

pub fn open_with_app(payload: &str) -> bool {
    let Some((desktop_id, path)) = payload.split_once('\0') else {
        return false;
    };
    let Some(app) = gio::DesktopAppInfo::new(desktop_id) else {
        return false;
    };
    let Ok(uri) = glib::filename_to_uri(path, None) else {
        return false;
    };
    app.launch_uris(&[uri.as_str()], None::<&gio::AppLaunchContext>)
        .is_ok()
}

pub fn reveal_in_file_manager(path: &str) -> bool {
    if let Ok(uri) = glib::filename_to_uri(path, None) {
        if let Ok(conn) = zbus::blocking::Connection::session() {
            if let Ok(proxy) = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.FileManager1",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1",
            ) {
                let uris = vec![uri.as_str()];
                if proxy.call::<_, _, ()>("ShowItems", &(uris, "")).is_ok() {
                    return true;
                }
            }
        }
    }
    let parent = Path::new(path).parent().unwrap_or_else(|| Path::new("/"));
    if let Ok(uri) = glib::filename_to_uri(parent, None) {
        return gio::AppInfo::launch_default_for_uri(uri.as_str(), None::<&gio::AppLaunchContext>)
            .is_ok();
    }
    false
}

pub fn trash_file(path: &str) -> bool {
    let file = gio::File::for_path(path);
    file.trash(None::<&gio::Cancellable>).is_ok()
}

pub fn duplicate_file(path: &str) -> Option<PathBuf> {
    let src = Path::new(path);
    let parent = src.parent()?;
    let stem = src.file_stem()?.to_string_lossy();
    let ext = src.extension().and_then(|e| e.to_str());
    let copy_word = i18n::tr("actions.copy_suffix");
    let mut candidate = if let Some(ext) = ext {
        parent.join(format!("{stem} ({copy_word}).{ext}"))
    } else {
        parent.join(format!("{stem} ({copy_word})"))
    };
    let mut idx = 2;
    while candidate.exists() && idx < 100 {
        candidate = if let Some(ext) = ext {
            parent.join(format!("{stem} ({copy_word} {idx}).{ext}"))
        } else {
            parent.join(format!("{stem} ({copy_word} {idx})"))
        };
        idx += 1;
    }
    if candidate.exists() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        candidate = if let Some(ext) = ext {
            parent.join(format!("{stem} ({copy_word} {nanos}).{ext}"))
        } else {
            parent.join(format!("{stem} ({copy_word} {nanos})"))
        };
    }
    copy_path_recursive(src, &candidate).ok()?;
    Some(candidate)
}

pub fn set_dark_mode(dark: bool) -> bool {
    let value = if dark { "prefer-dark" } else { "prefer-light" };
    if let Some(schema) =
        gio::SettingsSchemaSource::default().and_then(|s| s.lookup("org.gnome.desktop.interface", true))
    {
        if schema.has_key("color-scheme") {
            let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
            if settings.set_string("color-scheme", value).is_ok() {
                return true;
            }
        }
    }
    Command::new("gsettings")
        .args(["set", "org.gnome.desktop.interface", "color-scheme", value])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn set_wifi(enabled: bool) -> bool {
    if let Ok(conn) = zbus::blocking::Connection::system() {
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        ) {
            if proxy.set_property("WirelessEnabled", enabled).is_ok() {
                return true;
            }
        }
    }
    Command::new("nmcli")
        .args(["radio", "wifi", if enabled { "on" } else { "off" }])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn set_volume(percent: u32) -> bool {
    let clamped = percent.min(150);
    let decimal = format!("{:.2}", f64::from(clamped) / 100.0);
    if Command::new("wpctl")
        .args(["set-volume", "@DEFAULT_AUDIO_SINK@", &decimal])
        .status()
        .is_ok_and(|s| s.success())
    {
        return true;
    }
    Command::new("pactl")
        .args(["set-sink-volume", "@DEFAULT_SINK@", &format!("{clamped}%")])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn toggle_mute() -> bool {
    if Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])
        .status()
        .is_ok_and(|s| s.success())
    {
        return true;
    }
    Command::new("pactl")
        .args(["set-sink-mute", "@DEFAULT_SINK@", "toggle"])
        .status()
        .is_ok_and(|s| s.success())
}

pub fn lock_screen() -> bool {
    if let Ok(conn) = zbus::blocking::Connection::system() {
        for path in [
            "/org/freedesktop/login1/session/auto",
            "/org/freedesktop/login1/session/self",
        ] {
            if let Ok(proxy) = zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.login1",
                path,
                "org.freedesktop.login1.Session",
            ) {
                if proxy.call::<_, _, ()>("Lock", &()).is_ok() {
                    return true;
                }
            }
        }
    }
    Command::new("loginctl")
        .arg("lock-session")
        .status()
        .is_ok_and(|s| s.success())
}

pub fn suspend_system() -> bool {
    if let Ok(conn) = zbus::blocking::Connection::system() {
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        ) {
            if proxy.call::<_, _, ()>("Suspend", &(true,)).is_ok() {
                return true;
            }
        }
    }
    Command::new("systemctl")
        .arg("suspend")
        .status()
        .is_ok_and(|s| s.success())
}

pub fn tag_file_action(payload: &str) -> bool {
    let Some((tag, path)) = payload.split_once('\0') else {
        return false;
    };
    let db = indexer::default_db_path();
    let Ok(conn) = indexer::open_db(&db) else {
        return false;
    };
    indexer::add_tag(&conn, path, tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_volume_and_sleep_timers() {
        i18n::set_locale_override(Some("pt-BR"));
        assert_eq!(parse_volume_command("volume 30"), Some(30));
        assert_eq!(parse_volume_command("vol 75%"), Some(75));
        assert_eq!(parse_volume_command("volume 200"), None);
        assert_eq!(parse_sleep_timer_command("sleep in 20 min"), Some(20));
        assert_eq!(parse_sleep_timer_command("sleep em 30 min"), Some(30));
        assert_eq!(parse_sleep_timer_command("suspender em 15m"), Some(15));
        assert_eq!(parse_sleep_timer_command("sleep em 0 min"), None);
        i18n::reload_from_env();
    }

    #[test]
    fn builds_contextual_actions_for_file() {
        let entry = Entry {
            title: "notes.txt".into(),
            keywords: String::new(),
            detail: "/tmp/notes.txt".into(),
            icon: "text-x-generic".into(),
            kind: Kind::File,
            action: Action::OpenPath,
            target: "/tmp/notes.txt".into(),
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: crate::MediaKind::Document,
            dimensions: None,
            file_size: Some(12),
            plugin_actions: Vec::new(),
            preview_text: None,
            color_rgba: None,
            pinned: false,
        };
        let actions = contextual_actions(&entry, "terminal");
        assert!(actions.iter().any(|s| s.entry.action == Action::OpenInTerminal));
    }

    #[test]
    fn builds_contextual_actions_for_plugin_entry() {
        let entry = Entry {
            title: "Deploy App".into(),
            keywords: String::new(),
            detail: "Shell".into(),
            icon: "utilities-terminal".into(),
            kind: Kind::Plugin,
            action: Action::PluginActivate,
            target: "org.spotlight.Shell\0/org/spotlight/Shell\0deploy\0run".into(),
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: crate::MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: vec![
                ("copy".into(), "Copiar comando".into()),
                ("run".into(), "Executar comando".into()),
            ],
            preview_text: None,
            color_rgba: None,
            pinned: false,
        };
        let actions = contextual_actions(&entry, "copiar");
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].entry.action, Action::PluginActivate);
        assert_eq!(
            actions[0].entry.target,
            "org.spotlight.Shell\0/org/spotlight/Shell\0deploy\0copy"
        );
    }
}
