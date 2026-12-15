//! System quick actions and contextual file/result actions for Linux desktops.

use crate::indexer;
use crate::query::{Action, Entry, Kind, Scored};
use gio::prelude::*;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn command_entries(filter: &str, context_entry: Option<&Entry>) -> Vec<Scored> {
    let q = filter.trim().to_lowercase();
    let mut out = Vec::new();

    // 1. Contextual actions if a file/folder or result is active.
    if let Some(ctx) = context_entry {
        out.extend(contextual_actions(ctx, &q));
    }

    // 2. Dynamic parametric commands (volume N, sleep em N min, etc.)
    if let Some(vol) = parse_volume_command(&q) {
        out.push(cmd_entry(
            &format!("Definir volume para {vol}%"),
            "Áudio do sistema",
            "audio-volume-high-symbolic",
            Action::Command,
            &format!("volume:{vol}"),
            1900,
        ));
    }
    if let Some(mins) = parse_sleep_timer_command(&q) {
        out.push(cmd_entry(
            &format!("Suspender computador em {mins} min"),
            "Temporizador de suspensão",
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
                    &format!("Adicionar tag #{tag_rest}"),
                    &ctx.title,
                    "tag-symbolic",
                    Action::TagFile,
                    &format!("{tag_rest}\0{}", ctx.target),
                    1950,
                ));
            }
        }
    }

    // 3. Built-in quick actions catalog.
    let builtins: &[(&str, &str, &str, &str, &str)] = &[
        (
            "Abrir Terminal",
            "Abre o emulador de terminal na pasta inicial",
            "utilities-terminal",
            "terminal:",
            "terminal shell console bash zsh ptyxis",
        ),
        (
            "Modo escuro",
            "Ativa a aparência escura do desktop",
            "weather-clear-night-symbolic",
            "dark:on",
            "modo escuro dark mode tema noite",
        ),
        (
            "Modo claro",
            "Ativa a aparência clara do desktop",
            "weather-clear-symbolic",
            "dark:off",
            "modo claro light mode tema dia",
        ),
        (
            "Wi-Fi ativar",
            "Liga o adaptador Wi-Fi via NetworkManager",
            "network-wireless-symbolic",
            "wifi:on",
            "wifi on ligar ativar rede",
        ),
        (
            "Wi-Fi desativar",
            "Desliga o adaptador Wi-Fi via NetworkManager",
            "network-wireless-offline-symbolic",
            "wifi:off",
            "wifi off desligar desativar rede",
        ),
        (
            "Silenciar áudio (Mute)",
            "Alterna mudo na saída de áudio padrão",
            "audio-volume-muted-symbolic",
            "mute:toggle",
            "mudo mute silencio audio volume",
        ),
        (
            "Volume 30%",
            "Ajusta o volume padrão para 30%",
            "audio-volume-medium-symbolic",
            "volume:30",
            "volume 30 som audio",
        ),
        (
            "Bloquear tela",
            "Bloqueia a sessão atual do usuário",
            "system-lock-screen-symbolic",
            "lock",
            "bloquear lock screen tela",
        ),
        (
            "Suspender agora (Sleep)",
            "Coloca o computador em suspensão",
            "system-suspend-symbolic",
            "sleep:0",
            "sleep suspender dormir standby",
        ),
        (
            "Histórico do Clipboard",
            "Lista os últimos textos copiados",
            "edit-paste-symbolic",
            "clipboard:list",
            "clipboard copiar colar historico area transferencia",
        ),
        (
            "Limpar histórico do Clipboard",
            "Remove itens salvos em memória",
            "edit-clear-all-symbolic",
            "clipboard:clear",
            "limpar clipboard apagar historico",
        ),
        (
            "Reindexar arquivos agora",
            "Atualiza o índice incremental SQLite em segundo plano",
            "view-refresh-symbolic",
            "reindex",
            "reindexar arquivos atualizar indice",
        ),
        (
            "Atualizar cotações de moedas",
            "Baixa taxas recentes em cache local",
            "accessories-calculator",
            "rates",
            "moedas dolar euro cambio cotacao",
        ),
    ];

    for (title, detail, icon, target, keywords) in builtins {
        let score = score_action(&q, &title.to_lowercase(), keywords);
        if let Some(score) = score {
            out.push(cmd_entry(title, detail, icon, Action::Command, target, score));
        }
    }

    let raw_cmd = filter.trim();
    if !raw_cmd.is_empty() {
        out.push(cmd_entry(
            &format!("Executar “{raw_cmd}” no Terminal"),
            "Abre o terminal padrão executando este comando",
            "utilities-terminal",
            Action::RunShellInTerminal,
            raw_cmd,
            320,
        ));
        out.push(cmd_entry(
            &format!("Executar em segundo plano: {raw_cmd}"),
            "Executa via sh -c sem abrir janela",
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
    let q = filter.trim().to_lowercase();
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
                (
                    "Abrir",
                    entry.target.as_str(),
                    "document-open-symbolic",
                    Action::OpenPath,
                    entry.target.as_str(),
                    "abrir open executar",
                    1850,
                ),
                (
                    "Terminal aqui",
                    dir.to_str().unwrap_or(""),
                    "utilities-terminal",
                    Action::OpenInTerminal,
                    dir.to_str().unwrap_or(""),
                    "terminal aqui abrir pasta shell console",
                    1820,
                ),
                (
                    "Copiar caminho",
                    entry.target.as_str(),
                    "edit-copy-symbolic",
                    Action::Copy,
                    entry.target.as_str(),
                    "copiar caminho path copy",
                    1800,
                ),
                (
                    "Revelar na pasta",
                    dir.to_str().unwrap_or(""),
                    "folder-open-symbolic",
                    Action::RevealInFolder,
                    entry.target.as_str(),
                    "revelar mostrar pasta finder files nautilus",
                    1780,
                ),
                (
                    "Duplicar",
                    entry.target.as_str(),
                    "edit-copy",
                    Action::DuplicateFile,
                    entry.target.as_str(),
                    "duplicar duplicate copia",
                    1740,
                ),
                (
                    "Mover para Lixeira",
                    entry.target.as_str(),
                    "user-trash-symbolic",
                    Action::TrashFile,
                    entry.target.as_str(),
                    "lixeira apagar remover trash delete",
                    1720,
                ),
            ];
            for (title, detail, icon, action, target, kw, base) in candidates {
                if let Some(s) = score_action(&q, &title.to_lowercase(), kw) {
                    out.push(cmd_entry(title, detail, icon, action, target, base + s));
                }
            }

            // "Abrir com <app>" options (for files)
            if !entry.directory {
                for (app_name, app_id, icon) in apps_for_file(path) {
                    let title = format!("Abrir com {app_name}");
                    let kw = format!("abrir com open with {}", app_name.to_lowercase());
                    if let Some(s) = score_action(&q, &title.to_lowercase(), &kw) {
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
            if let Some(s) = score_action(&q, "abrir aplicativo", "abrir launch open") {
                out.push(cmd_entry(
                    &format!("Abrir {}", entry.title),
                    &entry.detail,
                    &entry.icon,
                    Action::Launch,
                    &entry.target,
                    1850 + s,
                ));
            }
        }
        Kind::Web | Kind::History => {
            if let Some(s) = score_action(&q, "abrir link", "abrir open url") {
                out.push(cmd_entry(
                    "Abrir no navegador",
                    &entry.target,
                    &entry.icon,
                    Action::OpenUrl,
                    &entry.target,
                    1850 + s,
                ));
            }
            if let Some(s) = score_action(&q, "copiar url", "copiar link url copy") {
                out.push(cmd_entry(
                    "Copiar URL",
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
                        if let Some(s) = score_action(&q, &label.to_lowercase(), action_key) {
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
    let rest = q
        .strip_prefix("sleep em ")
        .or_else(|| q.strip_prefix("suspender em "))?
        .trim();
    let num_part = rest
        .split_whitespace()
        .next()?
        .trim_end_matches("min")
        .trim_end_matches('m');
    let mins: u64 = num_part.parse().ok()?;
    (1..=1440).contains(&mins).then_some(mins)
}

fn configured_terminal_exec() -> Option<String> {
    let schema = gio::SettingsSchemaSource::default()?
        .lookup("org.gnome.desktop.default-applications.terminal", true)?;
    if !schema.has_key("exec") {
        return None;
    }
    let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
    let exec = settings.string("exec").trim().to_string();
    (!exec.is_empty()).then_some(exec)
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

    if let Some(exec) = configured_terminal_exec() {
        if exec == "xdg-terminal-exec" {
            let dir_arg = format!("--dir={}", target.display());
            if Command::new("xdg-terminal-exec")
                .arg(&dir_arg)
                .current_dir(target)
                .spawn()
                .is_ok()
            {
                return true;
            }
        } else if let Some(flag) = dir_flag_for_terminal(&exec) {
            if Command::new(&exec).arg(flag).arg(target).spawn().is_ok() {
                return true;
            }
        } else if Command::new(&exec).current_dir(target).spawn().is_ok() {
            return true;
        }
    }

    // Standard freedesktop default-terminal specification (honors ~/.config/xdg-terminals.list).
    let dir_arg = format!("--dir={}", target.display());
    if Command::new("xdg-terminal-exec")
        .arg(&dir_arg)
        .current_dir(target)
        .spawn()
        .is_ok()
    {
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
        if Command::new(bin)
            .args(*args)
            .arg(target)
            .spawn()
            .is_ok()
        {
            return true;
        }
    }
    false
}

pub fn run_shell_in_terminal(cmd: &str) -> bool {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    if Command::new("xdg-terminal-exec")
        .args(["--hold", "--", "sh", "-c", cmd])
        .current_dir(&home)
        .spawn()
        .is_ok()
    {
        return true;
    }
    let wrapped = format!("{cmd}; printf '\\n[Pressione Enter para fechar]'; read -r _");
    for bin in ["ghostty", "alacritty", "kitty", "ptyxis", "gnome-terminal"] {
        if Command::new(bin)
            .args(["-e", "sh", "-c", &wrapped])
            .current_dir(&home)
            .spawn()
            .is_ok()
        {
            return true;
        }
    }
    false
}

pub fn run_shell_background(cmd: &str) -> bool {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    Command::new("sh")
        .args(["-c", cmd])
        .current_dir(&home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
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
    let mut candidate = if let Some(ext) = ext {
        parent.join(format!("{stem} (cópia).{ext}"))
    } else {
        parent.join(format!("{stem} (cópia)"))
    };
    let mut idx = 2;
    while candidate.exists() && idx < 100 {
        candidate = if let Some(ext) = ext {
            parent.join(format!("{stem} (cópia {idx}).{ext}"))
        } else {
            parent.join(format!("{stem} (cópia {idx})"))
        };
        idx += 1;
    }
    let src_file = gio::File::for_path(src);
    let dst_file = gio::File::for_path(&candidate);
    src_file
        .copy(&dst_file, gio::FileCopyFlags::NONE, None::<&gio::Cancellable>, None)
        .ok()?;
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
        if let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        ) {
            if proxy.call::<_, _, ()>("LockSessions", &()).is_ok() {
                return true;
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
        assert_eq!(parse_volume_command("volume 30"), Some(30));
        assert_eq!(parse_volume_command("vol 75%"), Some(75));
        assert_eq!(parse_volume_command("volume 200"), None);
        assert_eq!(parse_sleep_timer_command("sleep em 30 min"), Some(30));
        assert_eq!(parse_sleep_timer_command("suspender em 15m"), Some(15));
        assert_eq!(parse_sleep_timer_command("sleep em 0 min"), None);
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
