//! Multi-backend Open Window Switcher ("Window Walker") & Quick Tiling.
//! Supports GNOME companion D-Bus extension, KDE Plasma 5/6 (KWin D-Bus scripting, zero install),
//! Hyprland, Sway/i3, Niri, wlroots (`wlrctl`: Labwc/Wayfire/River), X11/XWayland, and AT-SPI2.
//! Never self-queries Spotlight's own PID on AT-SPI2 and enforces strict per-app timeouts.

use crate::files::MediaKind;
use crate::fold::fold_text;
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};
use gio::prelude::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, Proxy};
use zbus::interface;
use zbus::zvariant::OwnedObjectPath;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWindow {
    pub backend: String,
    pub id: String,
    pub title: String,
    pub app_name: String,
    pub icon: String,
    pub desktop_id: Option<String>,
    pub pid: Option<u32>,
    pub workspace: Option<String>,
}

const GNOME_EXT_UUID: &str = "spotlight-windows@mmlo.dev";
const GNOME_EXT_METADATA: &str =
    include_str!("../extensions/spotlight-windows@mmlo.dev/metadata.json");
const GNOME_EXT_JS: &str = include_str!("../extensions/spotlight-windows@mmlo.dev/extension.js");

const ATSPI_APP_TIMEOUT: Duration = Duration::from_millis(120);
const ATSPI_ACTION_TIMEOUT: Duration = Duration::from_millis(250);
const ATSPI_TOTAL_BUDGET: Duration = Duration::from_millis(450);
const KWIN_SCRIPT_TIMEOUT: Duration = Duration::from_millis(350);

static KWIN_SEQ: AtomicU64 = AtomicU64::new(1);

fn sway_or_i3_bin() -> &'static str {
    if std::env::var_os("SWAYSOCK").is_some() {
        "swaymsg"
    } else {
        "i3-msg"
    }
}

pub fn is_kwin_active() -> bool {
    let Some(conn) =
        crate::plugins::session_connection_with_timeout(Duration::from_millis(800))
    else {
        return false;
    };
    is_kwin_active_on(&conn)
}

fn is_kwin_active_on(conn: &Connection) -> bool {
    let Ok(bus) = zbus::names::BusName::try_from("org.kde.KWin") else {
        return false;
    };
    let inner = conn.inner().clone();
    let bus_owned = bus.to_owned();
    crate::plugins::block_on_timeout(
        async move {
            let dbus = zbus::fdo::DBusProxy::new(&inner).await.ok()?;
            dbus.name_has_owner(bus_owned).await.ok()
        },
        Duration::from_millis(800),
    )
    .flatten()
    .unwrap_or(false)
}

pub fn is_gnome_wayland() -> bool {
    let wayland = std::env::var("XDG_SESSION_TYPE")
        .is_ok_and(|s| s.eq_ignore_ascii_case("wayland"));
    let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| {
        d.split(':').any(|p| {
            p.eq_ignore_ascii_case("GNOME") || p.to_ascii_lowercase().starts_with("gnome-")
        })
    });
    wayland && gnome
}

pub fn is_gnome_extension_active() -> bool {
    let Some(conn) = gnome_ext_connection() else {
        return false;
    };
    let Ok(bus) = zbus::names::BusName::try_from("org.spotlight.Windows") else {
        return false;
    };
    let inner = conn.inner().clone();
    let bus_owned = bus.to_owned();
    crate::plugins::block_on_timeout(
        async move {
            let dbus = zbus::fdo::DBusProxy::new(&inner).await.ok()?;
            dbus.name_has_owner(bus_owned).await.ok()
        },
        Duration::from_millis(800),
    )
    .flatten()
    .unwrap_or(false)
}

pub fn gnome_wayland_needs_extension_reload() -> bool {
    is_gnome_wayland() && !is_gnome_extension_active()
}

fn merge_x11_and_atspi(x11: Vec<OpenWindow>, atspi: Vec<OpenWindow>) -> Vec<OpenWindow> {
    let x11_seen: HashSet<(Option<u32>, String)> = x11
        .iter()
        .map(|w| (w.pid, fold_text(&w.title)))
        .collect();
    let mut combined = x11;
    for win in atspi {
        if !x11_seen.contains(&(win.pid, fold_text(&win.title))) {
            combined.push(win);
        }
    }
    combined
}

/// List open windows across the active Linux desktop backend.
/// Always invoke from a background worker thread so UI typing never blocks.
pub fn list_open_windows() -> Vec<OpenWindow> {
    if let Some(wins) = list_gnome_extension_windows() {
        return wins;
    }
    if let Some(wins) = list_kwin_windows() {
        return wins;
    }
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        if let Some(wins) = list_hyprland_windows() {
            return wins;
        }
    }
    if std::env::var_os("SWAYSOCK").is_some() || std::env::var_os("I3SOCK").is_some() {
        if let Some(wins) = list_sway_windows() {
            return wins;
        }
    }
    if std::env::var_os("NIRI_SOCKET").is_some() {
        if let Some(wins) = list_niri_windows() {
            return wins;
        }
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        if let Some(wins) = list_wlrctl_windows() {
            if !wins.is_empty() {
                return wins;
            }
        }
    }

    // Merge X11/XWayland + AT-SPI2 Wayland windows (deduplicating X11/AT-SPI overlap while
    // keeping multiple distinct Wayland windows that share a PID and title).
    merge_x11_and_atspi(list_x11_windows(), list_atspi_windows())
}

pub fn search_windows(windows: &[OpenWindow], query: &str, limit: usize) -> Vec<Scored> {
    let q = fold_text(query.trim());
    let mut out = Vec::new();
    for (idx, w) in windows.iter().enumerate() {
        let title_f = fold_text(&w.title);
        let app_f = fold_text(&w.app_name);
        let score = if q.is_empty() {
            1000 - idx as i32
        } else if title_f == q || app_f == q {
            1300
        } else if title_f.starts_with(&q) || app_f.starts_with(&q) {
            1150
        } else if title_f.contains(&q) || app_f.contains(&q) {
            950
        } else {
            continue;
        };
        let mut detail_parts = vec![w.app_name.clone()];
        if let Some(ws) = &w.workspace {
            detail_parts.push(i18n::tr_fmt("windows.workspace", &[("ws", ws)]));
        }
        detail_parts.push(i18n::tr("windows.detail_hint"));
        let desktop = w.desktop_id.as_deref().unwrap_or("");
        let pid_s = w.pid.map(|p| p.to_string()).unwrap_or_default();
        let target = format!("{}\0{}\0{desktop}\0{pid_s}", w.backend, w.id);

        let mut preview = i18n::tr_fmt(
            "windows.preview",
            &[
                ("title", &w.title),
                ("app", &w.app_name),
                ("backend", &w.backend),
            ],
        );
        if let Some(ws) = &w.workspace {
            preview.push_str(&i18n::tr_fmt("windows.preview_ws", &[("ws", ws)]));
        }
        if let Some(p) = w.pid {
            preview.push_str(&i18n::tr_fmt("windows.preview_pid", &[("pid", &p.to_string())]));
        }

        out.push(Scored {
            entry: Entry {
                title: w.title.clone(),
                keywords: w.app_name.clone(),
                detail: detail_parts.join(" · "),
                icon: w.icon.clone(),
                kind: Kind::Window,
                action: Action::FocusWindow,
                target,
                directory: false,
                last_visit_unix_seconds: None,
                history_browser_id: None,
                media: MediaKind::Other,
                dimensions: None,
                file_size: None,
                plugin_actions: Vec::new(),
                preview_text: Some(preview),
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

pub fn focus_window(target: &str) -> bool {
    let mut parts = target.splitn(4, '\0');
    let backend = parts.next().unwrap_or("");
    let id = parts.next().unwrap_or("");

    match backend {
        "gnome-ext" => is_safe_window_id(id) && call_gnome_ext_str("Focus", id),
        "kwin" => kwin_window_op(id, "focus"),
        "hyprland" => is_safe_window_id(id)
            && Command::new("hyprctl")
                .args(["dispatch", "focuswindow", &format!("address:{id}")])
                .status()
                .is_ok_and(|s| s.success()),
        "sway" => is_safe_window_id(id)
            && Command::new(sway_or_i3_bin())
                .arg(format!("[con_id={id}] focus"))
                .status()
                .is_ok_and(|s| s.success()),
        "niri" => is_safe_window_id(id)
            && Command::new("niri")
                .args(["msg", "action", "focus-window", "--id", id])
                .status()
                .is_ok_and(|s| s.success()),
        "wlrctl" => run_wlrctl_toplevel("focus", id),
        "x11" => is_safe_window_id(id)
            && Command::new("xdotool")
                .args(["windowactivate", id])
                .status()
                .is_ok_and(|s| s.success()),
        "atspi" => {
            if gnome_wayland_needs_extension_reload() {
                return false;
            }
            trigger_atspi_action(id, &["default.activate", "activate", "raise"])
                || focus_atspi_window(id)
        }
        _ => false,
    }
}

pub fn close_window(target: &str) -> bool {
    let mut parts = target.splitn(4, '\0');
    let backend = parts.next().unwrap_or("");
    let id = parts.next().unwrap_or("");

    match backend {
        "gnome-ext" => is_safe_window_id(id) && call_gnome_ext_str("Close", id),
        "kwin" => kwin_window_op(id, "close"),
        "hyprland" => is_safe_window_id(id)
            && Command::new("hyprctl")
                .args(["dispatch", "closewindow", &format!("address:{id}")])
                .status()
                .is_ok_and(|s| s.success()),
        "sway" => is_safe_window_id(id)
            && Command::new(sway_or_i3_bin())
                .arg(format!("[con_id={id}] kill"))
                .status()
                .is_ok_and(|s| s.success()),
        "niri" => is_safe_window_id(id)
            && Command::new("niri")
                .args(["msg", "action", "close-window", "--id", id])
                .status()
                .is_ok_and(|s| s.success()),
        "wlrctl" => run_wlrctl_toplevel("close", id),
        "x11" => is_safe_window_id(id)
            && Command::new("xdotool")
                .args(["windowclose", id])
                .status()
                .is_ok_and(|s| s.success()),
        "atspi" => trigger_atspi_action(id, &["window.close", "win.close"]),
        _ => false,
    }
}

pub fn tile_window(action: &str, optional_target: Option<&str>) -> bool {
    let backend_opt = optional_target.and_then(|t| t.split('\0').next());
    let win_id = optional_target
        .and_then(|t| t.split('\0').nth(1))
        .unwrap_or("");

    if backend_opt == Some("gnome-ext") || (optional_target.is_none() && is_gnome_extension_active())
    {
        if !win_id.is_empty() && !is_safe_window_id(win_id) {
            return false;
        }
        return call_gnome_ext_tile(win_id, action);
    }

    if backend_opt == Some("kwin") || (optional_target.is_none() && is_kwin_active()) {
        return kwin_window_op(win_id, action);
    }

    if backend_opt == Some("wlrctl") {
        return action == "maximize" && run_wlrctl_toplevel("maximize", win_id);
    }

    if backend_opt == Some("atspi") {
        return action == "maximize"
            && trigger_atspi_action(win_id, &["window.toggle-maximized", "win.toggle-maximized"]);
    }

    if backend_opt == Some("niri")
        || (optional_target.is_none() && std::env::var_os("NIRI_SOCKET").is_some())
    {
        if !win_id.is_empty() {
            if !is_safe_window_id(win_id) {
                return false;
            }
            let _ = Command::new("niri")
                .args(["msg", "action", "focus-window", "--id", win_id])
                .status();
        }
        let niri_action = match action {
            "left" => "move-column-left",
            "right" => "move-column-right",
            "maximize" => "maximize-column",
            "center" => "center-column",
            _ => return false,
        };
        return Command::new("niri")
            .args(["msg", "action", niri_action])
            .status()
            .is_ok_and(|s| s.success());
    }

    if backend_opt == Some("hyprland")
        || (optional_target.is_none() && std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some())
    {
        if !win_id.is_empty() {
            if !is_safe_window_id(win_id) {
                return false;
            }
            let _ = Command::new("hyprctl")
                .args(["dispatch", "focuswindow", &format!("address:{win_id}")])
                .status();
        }
        if action == "center" {
            let is_floating = Command::new("hyprctl")
                .args(["-j", "activewindow"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
                .and_then(|v| v.get("floating").and_then(Value::as_bool))
                .unwrap_or(true);
            if !is_floating {
                let _ = Command::new("hyprctl")
                    .args(["dispatch", "togglefloating"])
                    .status();
            }
            return Command::new("hyprctl")
                .args(["dispatch", "centerwindow"])
                .status()
                .is_ok_and(|s| s.success());
        }
        let args: &[&str] = match action {
            "left" => &["dispatch", "movewindow", "l"],
            "right" => &["dispatch", "movewindow", "r"],
            "maximize" => &["dispatch", "fullscreen", "1"],
            _ => return false,
        };
        return Command::new("hyprctl")
            .args(args)
            .status()
            .is_ok_and(|s| s.success());
    }

    if backend_opt == Some("sway")
        || (optional_target.is_none()
            && (std::env::var_os("SWAYSOCK").is_some() || std::env::var_os("I3SOCK").is_some()))
    {
        let cmd = match action {
            "left" => "move left",
            "right" => "move right",
            "maximize" => "fullscreen toggle",
            "center" => "floating enable, resize set 72 ppt 78 ppt, move position center",
            _ => return false,
        };
        let full_cmd = if !win_id.is_empty() {
            if !is_safe_window_id(win_id) {
                return false;
            }
            format!("[con_id={win_id}] focus, {cmd}")
        } else {
            cmd.to_string()
        };
        return Command::new(sway_or_i3_bin())
            .arg(full_cmd)
            .status()
            .is_ok_and(|s| s.success());
    }

    if optional_target.is_none() && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        if gnome_wayland_needs_extension_reload() {
            return false;
        }
        if action == "maximize" && run_wlrctl_toplevel("maximize", "") {
            return true;
        }
    }

    if optional_target.is_some() && backend_opt != Some("x11") {
        return false;
    }

    let x11_win = optional_target
        .filter(|t| t.starts_with("x11\0"))
        .and_then(|t| t.split('\0').nth(1))
        .map(String::from)
        .or_else(|| {
            Command::new("xdotool")
                .arg("getactivewindow")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let Some(wid) = x11_win else {
        return false;
    };
    if !is_safe_window_id(&wid) {
        return false;
    }
    // Clear maximized state before moving/resizing so X11 WMs honor the new geometry.
    let _ = Command::new("wmctrl")
        .args(["-i", "-r", &wid, "-b", "remove,maximized_vert,maximized_horz"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let (mx, my, sw, sh) = x11_monitor_workarea(&wid)
        .or_else(|| x11_screen_size().map(|(w, h)| (0, 0, w, h)))
        .unwrap_or((0, 0, 1920, 1080));
    match action {
        "left" => {
            let _ = Command::new("xdotool")
                .args(["windowsize", &wid, &(sw / 2).to_string(), &sh.to_string()])
                .status();
            Command::new("xdotool")
                .args(["windowmove", &wid, &mx.to_string(), &my.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        }
        "right" => {
            let half = sw / 2;
            let _ = Command::new("xdotool")
                .args([
                    "windowsize",
                    &wid,
                    &(sw - half).to_string(),
                    &sh.to_string(),
                ])
                .status();
            Command::new("xdotool")
                .args(["windowmove", &wid, &(mx + half).to_string(), &my.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        }
        "maximize" => {
            if Command::new("wmctrl")
                .args(["-i", "-r", &wid, "-b", "add,maximized_vert,maximized_horz"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                return true;
            }
            let _ = Command::new("xdotool")
                .args(["windowsize", &wid, &sw.to_string(), &sh.to_string()])
                .status();
            Command::new("xdotool")
                .args(["windowmove", &wid, &mx.to_string(), &my.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        }
        "center" => {
            let w = (sw * 72) / 100;
            let h = (sh * 78) / 100;
            let x = mx + (sw - w) / 2;
            let y = my + (sh - h) / 2;
            let _ = Command::new("xdotool")
                .args(["windowsize", &wid, &w.to_string(), &h.to_string()])
                .status();
            Command::new("xdotool")
                .args(["windowmove", &wid, &x.to_string(), &y.to_string()])
                .status()
                .is_ok_and(|s| s.success())
        }
        _ => false,
    }
}

fn write_if_changed(path: &PathBuf, content: &str) -> bool {
    if fs::read_to_string(path).is_ok_and(|existing| existing == content) {
        return true;
    }
    fs::write(path, content).is_ok()
}

fn enable_gnome_extension_in_gsettings() {
    let Some(schema) = gio::SettingsSchemaSource::default()
        .and_then(|src| src.lookup("org.gnome.shell", true))
    else {
        return;
    };
    let settings = gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None);
    if schema.has_key("enabled-extensions") {
        let mut enabled: Vec<String> = settings
            .strv("enabled-extensions")
            .into_iter()
            .map(String::from)
            .collect();
        if !enabled.iter().any(|u| u == GNOME_EXT_UUID) {
            enabled.push(GNOME_EXT_UUID.to_string());
            let refs: Vec<&str> = enabled.iter().map(String::as_str).collect();
            let _ = settings.set_strv("enabled-extensions", refs);
        }
    }
    if schema.has_key("disabled-extensions") {
        let disabled: Vec<String> = settings
            .strv("disabled-extensions")
            .into_iter()
            .map(String::from)
            .collect();
        if disabled.iter().any(|u| u == GNOME_EXT_UUID) {
            let filtered: Vec<&str> = disabled
                .iter()
                .filter(|u| u.as_str() != GNOME_EXT_UUID)
                .map(String::as_str)
                .collect();
            let _ = settings.set_strv("disabled-extensions", filtered);
        }
    }
    gio::Settings::sync();
}

pub fn install_gnome_extension() -> bool {
    let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local/share"))
        })
    else {
        return false;
    };
    let dir = data_home.join("gnome-shell/extensions").join(GNOME_EXT_UUID);
    if fs::create_dir_all(&dir).is_err() {
        return false;
    }
    if !write_if_changed(&dir.join("metadata.json"), GNOME_EXT_METADATA)
        || !write_if_changed(&dir.join("extension.js"), GNOME_EXT_JS)
    {
        return false;
    }
    enable_gnome_extension_in_gsettings();
    let _ = Command::new("gnome-extensions")
        .args(["enable", GNOME_EXT_UUID])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    true
}

fn call_gnome_ext_str(method: &str, arg: &str) -> bool {
    let Some(conn) = gnome_ext_connection() else {
        return false;
    };
    let inner = conn.inner().clone();
    let method_owned = method.to_string();
    let arg_owned = arg.to_string();
    crate::plugins::block_on_timeout(
        async move {
            let proxy = crate::plugins::bare_proxy(
                &inner,
                "org.spotlight.Windows",
                "/org/spotlight/Windows",
                "org.spotlight.Windows",
            )
            .await?;
            proxy
                .call::<_, _, bool>(method_owned.as_str(), &(arg_owned.as_str(),))
                .await
                .ok()
        },
        Duration::from_millis(800),
    )
    .flatten()
    .unwrap_or(false)
}

fn is_safe_window_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'x' || b == b'X')
}

fn is_spotlight_window(pid: Option<u32>, app_id: &str, wm_class: &str) -> bool {
    pid == Some(std::process::id())
        || app_id.eq_ignore_ascii_case("dev.mmlo.Spotlight")
        || app_id.eq_ignore_ascii_case("dev.mmlo.Spotlight.desktop")
        || app_id.eq_ignore_ascii_case("spotlight.desktop")
        || wm_class.eq_ignore_ascii_case("Spotlight")
        || wm_class.eq_ignore_ascii_case("dev.mmlo.Spotlight")
}

fn gnome_ext_connection() -> Option<Connection> {
    crate::plugins::session_connection_with_timeout(Duration::from_millis(800))
}

fn call_gnome_ext_tile(win_id: &str, action: &str) -> bool {
    let Some(conn) = gnome_ext_connection() else {
        return false;
    };
    let inner = conn.inner().clone();
    let win_id_owned = win_id.to_string();
    let action_owned = action.to_string();
    crate::plugins::block_on_timeout(
        async move {
            let proxy = crate::plugins::bare_proxy(
                &inner,
                "org.spotlight.Windows",
                "/org/spotlight/Windows",
                "org.spotlight.Windows",
            )
            .await?;
            proxy
                .call::<_, _, bool>("Tile", &(win_id_owned.as_str(), action_owned.as_str()))
                .await
                .ok()
        },
        Duration::from_millis(800),
    )
    .flatten()
    .unwrap_or(false)
}

fn list_gnome_extension_windows() -> Option<Vec<OpenWindow>> {
    let conn = gnome_ext_connection()?;
    let bus = zbus::names::BusName::try_from("org.spotlight.Windows")
        .ok()?
        .to_owned();
    let inner = conn.inner().clone();
    let json_str = crate::plugins::block_on_timeout(
        async move {
            // Fast check against dbus-daemon before calling to avoid activation wait.
            let dbus = zbus::fdo::DBusProxy::new(&inner).await.ok()?;
            if !dbus.name_has_owner(bus).await.ok()? {
                return None;
            }
            let proxy = crate::plugins::bare_proxy(
                &inner,
                "org.spotlight.Windows",
                "/org/spotlight/Windows",
                "org.spotlight.Windows",
            )
            .await?;
            proxy.call::<_, _, String>("List", &()).await.ok()
        },
        Duration::from_millis(800),
    )
    .flatten()?;
    parse_gnome_ext_json(&json_str)
}

fn parse_gnome_ext_json(raw: &str) -> Option<Vec<OpenWindow>> {
    let Value::Array(arr) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let app_map = desktop_app_lookup();
    let mut out = Vec::new();
    for item in arr {
        let id = item.get("id")?.as_u64()?.to_string();
        let title = item.get("title")?.as_str()?.trim().to_string();
        let wm_class = item
            .get("wm_class")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let app_id = item
            .get("app_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let pid = item.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32);
        if title.is_empty() || is_spotlight_window(pid, &app_id, &wm_class) {
            continue;
        }
        let json_app_name = item
            .get("app_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let ws = item
            .get("workspace")
            .and_then(|v| v.as_i64())
            .map(|n| (n + 1).to_string());
        let lookup_hint = if !app_id.is_empty() {
            app_id.trim_end_matches(".desktop")
        } else {
            wm_class.as_str()
        };
        let (mut app_name, icon, mut desktop_id) = resolve_app_meta(lookup_hint, pid, &app_map);
        if !json_app_name.is_empty()
            && (app_name.eq_ignore_ascii_case(lookup_hint)
                || app_name == i18n::tr("windows.fallback_name"))
        {
            app_name = json_app_name;
        }
        if desktop_id.is_none() && !app_id.is_empty() {
            desktop_id = Some(app_id);
        }
        out.push(OpenWindow {
            backend: "gnome-ext".to_string(),
            id,
            title,
            app_name,
            icon,
            desktop_id,
            pid,
            workspace: ws,
        });
    }
    Some(out)
}

fn list_hyprland_windows() -> Option<Vec<OpenWindow>> {
    let out = Command::new("hyprctl")
        .args(["-j", "clients"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_hyprland_json(&String::from_utf8_lossy(&out.stdout))
}

fn parse_hyprland_json(raw: &str) -> Option<Vec<OpenWindow>> {
    let Value::Array(arr) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let app_map = desktop_app_lookup();
    let mut wins = Vec::new();
    for item in arr {
        let address = item.get("address")?.as_str()?.to_string();
        let title = item.get("title")?.as_str()?.trim().to_string();
        let class = item
            .get("class")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let pid = item.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32);
        if title.is_empty() || is_spotlight_window(pid, &class, &class) {
            continue;
        }
        let ws = item
            .get("workspace")
            .and_then(|w| w.get("name"))
            .and_then(|v| v.as_str())
            .map(String::from);
        let (app_name, icon, desktop_id) = resolve_app_meta(&class, pid, &app_map);
        wins.push(OpenWindow {
            backend: "hyprland".to_string(),
            id: address,
            title,
            app_name,
            icon,
            desktop_id,
            pid,
            workspace: ws,
        });
    }
    Some(wins)
}


fn list_sway_windows() -> Option<Vec<OpenWindow>> {
    let out = Command::new(sway_or_i3_bin())
        .args(["-t", "get_tree"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: Value = serde_json::from_slice(&out.stdout).ok()?;
    let app_map = desktop_app_lookup();
    let mut wins = Vec::new();
    collect_sway_nodes(&val, None, &app_map, &mut wins);
    Some(wins)
}


fn collect_sway_nodes(
    node: &Value,
    workspace: Option<&str>,
    app_map: &HashMap<String, (String, String, String)>,
    out: &mut Vec<OpenWindow>,
) {
    let current_ws = if node.get("type").and_then(|t| t.as_str()) == Some("workspace") {
        node.get("name").and_then(|n| n.as_str()).or(workspace)
    } else {
        workspace
    };
    if let (Some(id), Some(name)) = (
        node.get("id").and_then(|v| v.as_i64()),
        node.get("name").and_then(|v| v.as_str()),
    ) {
        let pid = node.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32);
        let has_app = pid.is_some()
            || node.get("app_id").and_then(|v| v.as_str()).is_some()
            || node.get("window_properties").is_some();
        let class = node
            .get("app_id")
            .and_then(|v| v.as_str())
            .or_else(|| {
                node.get("window_properties")
                    .and_then(|wp| wp.get("class"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        if has_app && !name.trim().is_empty() && !is_spotlight_window(pid, class, class) {
            let (app_name, icon, desktop_id) = resolve_app_meta(class, pid, app_map);
            out.push(OpenWindow {
                backend: "sway".to_string(),
                id: id.to_string(),
                title: name.to_string(),
                app_name,
                icon,
                desktop_id,
                pid,
                workspace: current_ws.map(String::from),
            });
        }
    }
    for field in ["nodes", "floating_nodes"] {
        if let Some(arr) = node.get(field).and_then(|v| v.as_array()) {
            for child in arr {
                collect_sway_nodes(child, current_ws, app_map, out);
            }
        }
    }
}

fn list_niri_windows() -> Option<Vec<OpenWindow>> {
    let out = Command::new("niri")
        .args(["msg", "-j", "windows"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let Value::Array(arr) = serde_json::from_slice::<Value>(&out.stdout).ok()? else {
        return None;
    };
    let app_map = desktop_app_lookup();
    let mut wins = Vec::new();
    for item in arr {
        let id = item.get("id")?.as_u64()?.to_string();
        let title = item.get("title")?.as_str()?.trim().to_string();
        let app_id = item.get("app_id").and_then(|v| v.as_str()).unwrap_or("");
        let pid = item.get("pid").and_then(|v| v.as_u64()).map(|p| p as u32);
        if title.is_empty() || is_spotlight_window(pid, app_id, app_id) {
            continue;
        }
        let ws = item
            .get("workspace_id")
            .and_then(|v| v.as_u64())
            .map(|n| n.to_string());
        let (app_name, icon, desktop_id) = resolve_app_meta(app_id, pid, &app_map);
        wins.push(OpenWindow {
            backend: "niri".to_string(),
            id,
            title,
            app_name,
            icon,
            desktop_id,
            pid,
            workspace: ws,
        });
    }
    Some(wins)
}

struct KWinReplyReceiver {
    expected_nonce: String,
    tx: mpsc::Sender<String>,
}

#[interface(name = "org.spotlight.KWinReply")]
impl KWinReplyReceiver {
    #[zbus(name = "Deliver")]
    fn deliver(&self, nonce: String, payload: String) {
        if nonce == self.expected_nonce {
            let _ = self.tx.send(payload);
        }
    }
}

fn kwin_temp_script_path(seq: u64, nonce: &str) -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && crate::indexer::ensure_private_dir(p).is_ok())
        .or_else(|| {
            let fallback = std::env::temp_dir().join(format!("spotlight-run-{uid}"));
            crate::indexer::ensure_private_dir(&fallback).ok()?;
            Some(fallback)
        })?;
    let dir = base.join("spotlight-kwin");
    crate::indexer::ensure_private_dir(&dir).ok()?;
    let short_nonce: String = nonce.chars().filter(|c| c.is_ascii_alphanumeric()).take(12).collect();
    Some(dir.join(format!(
        "kwin-{}-{seq}-{short_nonce}.js",
        std::process::id()
    )))
}

fn kwin_list_js(bus_name: &str, reply_path: &str, nonce: &str) -> String {
    let bus_lit = serde_json::to_string(bus_name).unwrap_or_else(|_| "\"\"".to_string());
    let path_lit = serde_json::to_string(reply_path).unwrap_or_else(|_| "\"\"".to_string());
    let nonce_lit = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(function() {{
    var bus = {bus_lit};
    var path = {path_lit};
    var nonce = {nonce_lit};
    var toArr = function(x) {{
        if (!x || typeof x.length !== "number") return [];
        var a = [];
        for (var k = 0; k < x.length; k++) a.push(x[k]);
        return a;
    }};
    var raw = toArr(workspace.stackingOrder).reverse();
    if (raw.length === 0 && typeof workspace.windowList === "function") {{
        raw = toArr(workspace.windowList());
    }} else if (raw.length === 0 && typeof workspace.clientList === "function") {{
        raw = toArr(workspace.clientList());
    }}
    var allDesktops = toArr(workspace.desktops);
    var out = [];
    for (var i = 0; i < raw.length; i++) {{
        var w = raw[i];
        if (!w || w.deleted || !w.normalWindow || w.skipTaskbar || w.skipSwitcher) continue;
        var title = String(w.caption || "").trim();
        var cls = String(w.resourceClass || w.resourceName || "");
        var appId = String(w.desktopFileName || "");
        if (!title || cls.toLowerCase() === "spotlight" || appId === "dev.mmlo.Spotlight" || appId === "dev.mmlo.Spotlight.desktop") continue;
        var ws = "";
        if (!w.onAllDesktops) {{
            var wDesktops = toArr(w.desktops);
            if (wDesktops.length > 0) {{
                var d = wDesktops[0];
                var idx = allDesktops.indexOf(d);
                ws = idx >= 0 ? String(idx + 1) : String(d.name || "");
            }} else if (typeof w.desktop === "number" && w.desktop > 0) {{
                ws = String(w.desktop);
            }}
        }}
        out.push({{
            id: String(w.internalId),
            title: title,
            wm_class: cls,
            app_id: appId,
            pid: Number(w.pid || 0),
            workspace: ws
        }});
    }}
    callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, JSON.stringify(out));
}})();
"#
    )
}

fn kwin_action_js(
    bus_name: &str,
    reply_path: &str,
    nonce: &str,
    target_id: &str,
    op: &str,
) -> String {
    let bus_lit = serde_json::to_string(bus_name).unwrap_or_else(|_| "\"\"".to_string());
    let path_lit = serde_json::to_string(reply_path).unwrap_or_else(|_| "\"\"".to_string());
    let nonce_lit = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_string());
    let target_lit = serde_json::to_string(target_id).unwrap_or_else(|_| "\"\"".to_string());
    let op_lit = serde_json::to_string(op).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(function() {{
    var bus = {bus_lit};
    var path = {path_lit};
    var nonce = {nonce_lit};
    var targetId = {target_lit};
    var op = {op_lit};
    var toArr = function(x) {{
        if (!x || typeof x.length !== "number") return [];
        var a = [];
        for (var k = 0; k < x.length; k++) a.push(x[k]);
        return a;
    }};
    var list = toArr(workspace.stackingOrder).reverse();
    if (list.length === 0 && typeof workspace.windowList === "function") {{
        list = toArr(workspace.windowList());
    }} else if (list.length === 0 && typeof workspace.clientList === "function") {{
        list = toArr(workspace.clientList());
    }}
    var win = null;
    if (targetId) {{
        for (var i = 0; i < list.length; i++) {{
            if (list[i] && String(list[i].internalId) === targetId) {{
                win = list[i];
                break;
            }}
        }}
    }} else {{
        var active = ("activeWindow" in workspace) ? workspace.activeWindow : workspace.activeClient;
        if (active && active.normalWindow && String(active.resourceClass || "").toLowerCase() !== "spotlight" && String(active.desktopFileName || "") !== "dev.mmlo.Spotlight") {{
            win = active;
        }} else {{
            for (var j = 0; j < list.length; j++) {{
                var cand = list[j];
                if (cand && !cand.deleted && cand.normalWindow && !cand.skipTaskbar && String(cand.resourceClass || "").toLowerCase() !== "spotlight" && String(cand.desktopFileName || "") !== "dev.mmlo.Spotlight") {{
                    win = cand;
                    break;
                }}
            }}
        }}
    }}
    if (!win) {{
        callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "err");
        return;
    }}
    var activate = function(w) {{
        if (w.minimized) w.minimized = false;
        if (!w.onAllDesktops) {{
            var wDesktops = toArr(w.desktops);
            if (wDesktops.length > 0) {{
                var cur = workspace.currentDesktop;
                if (wDesktops.indexOf(cur) === -1) workspace.currentDesktop = wDesktops[0];
            }} else if (typeof w.desktop === "number" && w.desktop > 0 && workspace.currentDesktop !== w.desktop) {{
                workspace.currentDesktop = w.desktop;
            }}
        }}
        if ("activeWindow" in workspace) {{
            workspace.activeWindow = w;
        }} else {{
            workspace.activeClient = w;
        }}
    }};
    if (op === "focus") {{
        activate(win);
        callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "ok");
        return;
    }}
    if (op === "close") {{
        win.closeWindow();
        callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "ok");
        return;
    }}
    if (win.fullScreen) win.fullScreen = false;
    activate(win);
    if (op === "maximize") {{
        if (typeof win.setMaximize === "function") win.setMaximize(true, true);
        callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "ok");
        return;
    }}
    var area = null;
    try {{
        var opt = (typeof KWin !== "undefined" && KWin.MaximizeArea !== undefined) ? KWin.MaximizeArea : 2;
        area = workspace.clientArea(opt, win);
    }} catch (_e) {{
        try {{
            area = workspace.clientArea(2, workspace.activeScreen || 0, workspace.currentDesktop);
        }} catch (_e2) {{}}
    }}
    if (!area || !area.width || !area.height) {{
        callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "err");
        return;
    }}
    if (typeof win.setMaximize === "function") win.setMaximize(false, false);
    var x = area.x, y = area.y, w = area.width, h = area.height;
    if (op === "left") {{
        w = Math.floor(area.width / 2);
    }} else if (op === "right") {{
        var half = Math.floor(area.width / 2);
        x = area.x + half;
        w = area.width - half;
    }} else if (op === "center") {{
        w = Math.floor(area.width * 0.72);
        h = Math.floor(area.height * 0.78);
        x = area.x + Math.floor((area.width - w) / 2);
        y = area.y + Math.floor((area.height - h) / 2);
    }} else {{
        callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "err");
        return;
    }}
    win.frameGeometry = {{ x: Math.round(x), y: Math.round(y), width: Math.round(w), height: Math.round(h) }};
    callDBus(bus, path, "org.spotlight.KWinReply", "Deliver", nonce, "ok");
}})();
"#
    )
}

fn run_kwin_script_on(
    conn: &Connection,
    build_js: impl FnOnce(&str, &str, &str) -> String,
    timeout: Duration,
) -> Option<String> {
    if !is_kwin_active_on(conn) {
        return None;
    }
    let unique_bus = conn.unique_name()?.as_str().to_string();
    let seq = KWIN_SEQ.fetch_add(1, Ordering::Relaxed);
    let nonce = crate::devtools::generate_uuid_v4();
    let reply_path = format!("/org/spotlight/KWinReply/{seq}");
    let plugin_name = format!("spotlight_kwin_{}_{seq}", std::process::id());
    let script_path = kwin_temp_script_path(seq, &nonce)?;

    let (tx, rx) = mpsc::channel();
    conn.object_server()
        .at(
            reply_path.as_str(),
            KWinReplyReceiver {
                expected_nonce: nonce.clone(),
                tx,
            },
        )
        .ok()?;

    let js = build_js(&unique_bus, &reply_path, &nonce);
    let write_ok = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&script_path)
        .and_then(|mut f| f.write_all(js.as_bytes()))
        .is_ok();
    if !write_ok {
        let _ = conn
            .object_server()
            .remove::<KWinReplyReceiver, _>(reply_path.as_str());
        let _ = fs::remove_file(&script_path);
        return None;
    }

    struct KWinCleanup<'a> {
        conn: &'a Connection,
        plugin_name: String,
        reply_path: String,
        script_path: PathBuf,
        loaded: bool,
    }
    impl Drop for KWinCleanup<'_> {
        fn drop(&mut self) {
            if self.loaded {
                let inner = self.conn.inner().clone();
                let name = self.plugin_name.clone();
                let _ = crate::plugins::block_on_timeout(
                    async move {
                        let proxy = crate::plugins::bare_proxy(
                            &inner,
                            "org.kde.KWin",
                            "/Scripting",
                            "org.kde.kwin.Scripting",
                        )
                        .await?;
                        proxy
                            .call::<_, _, bool>("unloadScript", &(name.as_str(),))
                            .await
                            .ok()
                    },
                    Duration::from_millis(800),
                );
            }
            let _ = self
                .conn
                .object_server()
                .remove::<KWinReplyReceiver, _>(self.reply_path.as_str());
            let _ = fs::remove_file(&self.script_path);
        }
    }

    let mut cleanup = KWinCleanup {
        conn,
        plugin_name,
        reply_path,
        script_path,
        loaded: false,
    };

    let script_path_str = cleanup.script_path.to_str()?.to_string();
    let script_id: i32 = {
        let inner = conn.inner().clone();
        let p_str = script_path_str.clone();
        let p_name = cleanup.plugin_name.clone();
        crate::plugins::block_on_timeout(
            async move {
                let proxy = crate::plugins::bare_proxy(
                    &inner,
                    "org.kde.KWin",
                    "/Scripting",
                    "org.kde.kwin.Scripting",
                )
                .await?;
                proxy
                    .call::<_, _, i32>("loadScript", &(p_str.as_str(), p_name.as_str()))
                    .await
                    .ok()
            },
            Duration::from_millis(800),
        )
        .flatten()?
    };
    if script_id < 0 {
        return None;
    }
    cleanup.loaded = true;

    let run_script_path = |obj_path: String| -> bool {
        let inner = conn.inner().clone();
        crate::plugins::block_on_timeout(
            async move {
                let proxy = crate::plugins::bare_proxy(
                    &inner,
                    "org.kde.KWin",
                    obj_path.as_str(),
                    "org.kde.kwin.Script",
                )
                .await?;
                proxy.call::<_, _, ()>("run", &()).await.ok().map(|()| true)
            },
            Duration::from_millis(800),
        )
        .flatten()
        .unwrap_or(false)
    };

    if !run_script_path(format!("/Scripting/Script{script_id}"))
        && !run_script_path(format!("/{script_id}"))
    {
        let inner = conn.inner().clone();
        let _ = crate::plugins::block_on_timeout(
            async move {
                let proxy = crate::plugins::bare_proxy(
                    &inner,
                    "org.kde.KWin",
                    "/Scripting",
                    "org.kde.kwin.Scripting",
                )
                .await?;
                proxy.call::<_, _, ()>("start", &()).await.ok()
            },
            Duration::from_millis(800),
        );
    }

    rx.recv_timeout(timeout).ok()
}

fn parse_kwin_json(raw: &str) -> Option<Vec<OpenWindow>> {
    let Value::Array(arr) = serde_json::from_str::<Value>(raw).ok()? else {
        return None;
    };
    let app_map = desktop_app_lookup();
    let mut out = Vec::new();
    for item in arr {
        let id = item.get("id")?.as_str()?.trim().to_string();
        let title = item.get("title")?.as_str()?.trim().to_string();
        let wm_class = item
            .get("wm_class")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let app_id = item
            .get("app_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let pid = item
            .get("pid")
            .and_then(|v| v.as_u64())
            .filter(|&p| p > 0)
            .map(|p| p as u32);
        if id.is_empty() || title.is_empty() || is_spotlight_window(pid, &app_id, &wm_class) {
            continue;
        }
        let ws = item
            .get("workspace")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let lookup_hint = if !app_id.is_empty() {
            app_id.trim_end_matches(".desktop")
        } else {
            wm_class.as_str()
        };
        let (app_name, icon, mut desktop_id) = resolve_app_meta(lookup_hint, pid, &app_map);
        if desktop_id.is_none() && !app_id.is_empty() {
            desktop_id = Some(if app_id.ends_with(".desktop") {
                app_id
            } else {
                format!("{app_id}.desktop")
            });
        }
        out.push(OpenWindow {
            backend: "kwin".to_string(),
            id,
            title,
            app_name,
            icon,
            desktop_id,
            pid,
            workspace: ws,
        });
    }
    Some(out)
}

fn list_kwin_windows_on(conn: &Connection) -> Option<Vec<OpenWindow>> {
    let raw = run_kwin_script_on(conn, kwin_list_js, KWIN_SCRIPT_TIMEOUT)?;
    parse_kwin_json(&raw)
}

fn list_kwin_windows() -> Option<Vec<OpenWindow>> {
    let conn = crate::plugins::session_connection_with_timeout(Duration::from_millis(800))?;
    list_kwin_windows_on(&conn)
}

fn kwin_window_op_on(conn: &Connection, id: &str, op: &str) -> bool {
    run_kwin_script_on(
        conn,
        |bus, path, nonce| kwin_action_js(bus, path, nonce, id, op),
        KWIN_SCRIPT_TIMEOUT,
    )
    .as_deref()
        == Some("ok")
}

fn kwin_window_op(id: &str, op: &str) -> bool {
    let Some(conn) = crate::plugins::session_connection_with_timeout(Duration::from_millis(800))
    else {
        return false;
    };
    kwin_window_op_on(&conn, id, op)
}

fn parse_wlrctl_list(
    raw: &str,
    app_map: &HashMap<String, (String, String, String)>,
) -> Vec<OpenWindow> {
    let mut wins = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (app_id, title) = if let Some((a, t)) = trimmed.split_once(": ") {
            (a.trim(), t.trim())
        } else if let Some(rest) = trimmed.strip_prefix(':') {
            ("", rest.trim())
        } else {
            continue;
        };
        if title.is_empty()
            || is_spotlight_window(None, app_id, app_id)
            || app_id.eq_ignore_ascii_case("spotlight")
        {
            continue;
        }
        let (app_name, icon, desktop_id) = resolve_app_meta(app_id, None, app_map);
        let id = format!("{}\t{}", app_id.replace('\t', " "), title.replace('\t', " "));
        wins.push(OpenWindow {
            backend: "wlrctl".to_string(),
            id,
            title: title.to_string(),
            app_name,
            icon,
            desktop_id,
            pid: None,
            workspace: None,
        });
    }
    wins
}

fn list_wlrctl_windows() -> Option<Vec<OpenWindow>> {
    let out = Command::new("wlrctl")
        .args(["toplevel", "list"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let app_map = desktop_app_lookup();
    Some(parse_wlrctl_list(&String::from_utf8_lossy(&out.stdout), &app_map))
}

fn wlrctl_match_args(id: &str) -> Vec<String> {
    let mut args = Vec::new();
    if id.is_empty() {
        args.push("state:focused".to_string());
        return args;
    }
    let (app_id, title) = id.split_once('\t').unwrap_or((id, ""));
    if !app_id.is_empty() {
        args.push(format!("app_id:{app_id}"));
    }
    if !title.is_empty() {
        args.push(format!("title:{title}"));
    }
    args
}

fn run_wlrctl_toplevel(subcmd: &str, id: &str) -> bool {
    let match_args = wlrctl_match_args(id);
    if match_args.is_empty() {
        return false;
    }
    Command::new("wlrctl")
        .args(["toplevel", subcmd])
        .args(&match_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn list_x11_windows() -> Vec<OpenWindow> {
    let Ok(out) = Command::new("xprop")
        .args(["-root", "_NET_CLIENT_LIST"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let Some((_, ids_part)) = raw.split_once('#') else {
        return Vec::new();
    };
    let app_map = desktop_app_lookup();
    let mut wins = Vec::new();
    for tok in ids_part.split(',').map(str::trim).filter(|s| s.starts_with("0x")) {
        let Ok(props) = Command::new("xprop")
            .args([
                "-id",
                tok,
                "_NET_WM_NAME",
                "WM_NAME",
                "WM_CLASS",
                "_NET_WM_PID",
                "_NET_WM_DESKTOP",
                "_NET_WM_STATE",
                "_NET_WM_WINDOW_TYPE",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&props.stdout);
        let mut title = String::new();
        let mut class = String::new();
        let mut pid = None;
        let mut ws = None;
        let mut skip = false;
        for line in text.lines() {
            if line.starts_with("_NET_WM_STATE(") && line.contains("_NET_WM_STATE_SKIP_TASKBAR") {
                skip = true;
            }
            if line.starts_with("_NET_WM_WINDOW_TYPE(")
                && (line.contains("_NET_WM_WINDOW_TYPE_DOCK")
                    || line.contains("_NET_WM_WINDOW_TYPE_DESKTOP")
                    || line.contains("_NET_WM_WINDOW_TYPE_UTILITY"))
            {
                skip = true;
            }
            if let Some(rest) = line.strip_prefix("_NET_WM_NAME(UTF8_STRING) = ") {
                title = rest.trim().trim_matches('"').to_string();
            } else if title.is_empty() {
                if let Some(rest) = line.strip_prefix("WM_NAME(STRING) = ") {
                    title = rest.trim().trim_matches('"').to_string();
                }
            }
            if let Some(rest) = line.strip_prefix("WM_CLASS(STRING) = ") {
                class = rest
                    .split(',')
                    .next_back()
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .to_string();
            }
            if let Some(rest) = line.strip_prefix("_NET_WM_PID(CARDINAL) = ") {
                pid = rest.trim().parse::<u32>().ok();
            }
            if let Some(rest) = line.strip_prefix("_NET_WM_DESKTOP(CARDINAL) = ") {
                ws = rest
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|&n| n >= 0)
                    .map(|n| (n + 1).to_string());
            }
        }
        if skip || title.is_empty() || is_spotlight_window(pid, &class, &class) {
            continue;
        }
        let (app_name, icon, desktop_id) = resolve_app_meta(&class, pid, &app_map);
        wins.push(OpenWindow {
            backend: "x11".to_string(),
            id: tok.to_string(),
            title,
            app_name,
            icon,
            desktop_id,
            pid,
            workspace: ws,
        });
    }
    wins
}

fn atspi_connection() -> Option<Connection> {
    let session = Connection::session().ok()?;
    let bus_proxy = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus").ok()?;
    let addr: String = bus_proxy.call("GetAddress", &()).ok()?;
    if addr.is_empty() {
        return None;
    }
    Builder::address(addr.as_str()).ok()?.build().ok()
}

type AtspiAppWindows = (String, Vec<(String, String, String)>);

fn query_atspi_app_bounded(
    conn: Connection,
    bus_name: String,
    path: String,
    pid: Option<u32>,
) -> Option<AtspiAppWindows> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let Ok(app_proxy) = Proxy::new(
            &conn,
            bus_name.as_str(),
            path.as_str(),
            "org.a11y.atspi.Accessible",
        ) else {
            return;
        };
        let app_raw = app_proxy
            .get_property::<String>("Name")
            .unwrap_or_default();
        if matches!(
            app_raw.as_str(),
            "gnome-shell"
                | "spotlight"
                | "ibus-extension-gtk3"
                | "xdg-desktop-portal-gtk"
                | "mutter-x11-frames"
                | "warp-taskbar"
        ) {
            return;
        }
        let Ok(children): Result<Vec<(String, OwnedObjectPath)>, _> =
            app_proxy.call("GetChildren", &())
        else {
            return;
        };
        if children.is_empty() {
            return;
        }
        let mut wins = Vec::new();
        for (w_bus, w_path) in children.into_iter().take(12) {
            let Ok(w_proxy) = Proxy::new(
                &conn,
                w_bus.as_str(),
                w_path.as_str(),
                "org.a11y.atspi.Accessible",
            ) else {
                continue;
            };
            let title = w_proxy.get_property::<String>("Name").unwrap_or_default();
            drop(w_proxy);
            let trimmed = title.trim();
            if trimmed.is_empty() {
                continue;
            }
            wins.push((w_bus, w_path.to_string(), trimmed.to_string()));
        }
        let _ = pid;
        if !wins.is_empty() {
            let _ = tx.send((app_raw, wins));
        }
    });
    rx.recv_timeout(ATSPI_APP_TIMEOUT).ok()
}

fn list_atspi_windows() -> Vec<OpenWindow> {
    let started = Instant::now();
    let Some(conn) = atspi_connection() else {
        return Vec::new();
    };
    let Ok(root) = Proxy::new(
        &conn,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
        "org.a11y.atspi.Accessible",
    ) else {
        return Vec::new();
    };
    let Ok(apps): Result<Vec<(String, OwnedObjectPath)>, _> = root.call("GetChildren", &()) else {
        return Vec::new();
    };
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn).ok();
    let my_pid = std::process::id();
    let app_map = desktop_app_lookup();
    let mut out = Vec::new();

    for (bus_name, path) in apps {
        if started.elapsed() >= ATSPI_TOTAL_BUDGET {
            break;
        }
        // ALWAYS query dbus-daemon for PID FIRST so Spotlight NEVER sends a D-Bus call to itself!
        let pid = dbus.as_ref().and_then(|d| {
            zbus::names::BusName::try_from(bus_name.as_str())
                .ok()
                .and_then(|bn| d.get_connection_unix_process_id(bn).ok())
        });
        if pid == Some(my_pid) {
            continue;
        }
        // Skip known non-window daemons via /proc/<pid>/comm before making any AT-SPI RPC.
        if let Some(p) = pid {
            if let Ok(comm) = fs::read_to_string(format!("/proc/{p}/comm")) {
                let c = comm.trim();
                if matches!(
                    c,
                    "spotlight"
                        | "gnome-shell"
                        | "ibus-extension-"
                        | "xdg-desktop-por"
                        | "mutter-x11-fram"
                        | "gnome-software"
                        | "at-spi2-registr"
                ) {
                    continue;
                }
            }
        }

        let Some((app_raw, wins)) =
            query_atspi_app_bounded(conn.clone(), bus_name, path.to_string(), pid)
        else {
            continue;
        };
        let (app_name, icon, desktop_id) = resolve_app_meta(&app_raw, pid, &app_map);
        for (w_bus, w_path, title) in wins {
            out.push(OpenWindow {
                backend: "atspi".to_string(),
                id: format!("{w_bus}|{w_path}"),
                title,
                app_name: app_name.clone(),
                icon: icon.clone(),
                desktop_id: desktop_id.clone(),
                pid,
                workspace: None,
            });
        }
    }
    out
}

fn trigger_atspi_action(id: &str, accepted_names: &[&str]) -> bool {
    let Some((bus, path)) = id.split_once('|') else {
        return false;
    };
    let bus = bus.to_string();
    let path = path.to_string();
    let accepted: Vec<String> = accepted_names.iter().map(|s| (*s).to_string()).collect();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ok = (|| -> Option<bool> {
            let conn = atspi_connection()?;
            let proxy = Proxy::new(&conn, bus.as_str(), path.as_str(), "org.a11y.atspi.Action").ok()?;
            let actions: Vec<(String, String, String)> = proxy.call("GetActions", &()).ok()?;
            for (idx, (name, _, _)) in actions.iter().enumerate() {
                if accepted
                    .iter()
                    .any(|wanted| name.eq_ignore_ascii_case(wanted))
                {
                    return Some(
                        proxy
                            .call::<_, _, bool>("DoAction", &(idx as i32))
                            .unwrap_or(false),
                    );
                }
            }
            Some(false)
        })()
        .unwrap_or(false);
        let _ = tx.send(ok);
    });
    rx.recv_timeout(ATSPI_ACTION_TIMEOUT).unwrap_or(false)
}

fn focus_atspi_window(id: &str) -> bool {
    let Some((bus, path)) = id.split_once('|') else {
        return false;
    };
    let bus = bus.to_string();
    let path = path.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ok = atspi_connection()
            .and_then(|conn| {
                Proxy::new(&conn, bus.as_str(), path.as_str(), "org.a11y.atspi.Component").ok()
            })
            .is_some_and(|proxy| proxy.call::<_, _, bool>("GrabFocus", &()).unwrap_or(false));
        let _ = tx.send(ok);
    });
    rx.recv_timeout(ATSPI_ACTION_TIMEOUT).unwrap_or(false)
}

/// Thread-safe X11 workarea lookup via `xprop -root _NET_WORKAREA` (zero GDK calls,
/// safe to execute from background worker threads).
fn x11_monitor_workarea(_wid: &str) -> Option<(i32, i32, i32, i32)> {
    let out = Command::new("xprop")
        .args(["-root", "_NET_WORKAREA"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (_, rhs) = text.split_once('=')?;
    let nums: Vec<i32> = rhs
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<i32>().ok())
        .collect();
    if nums.len() >= 4 && nums[2] > 0 && nums[3] > 0 {
        return Some((nums[0], nums[1], nums[2], nums[3]));
    }
    None
}

fn x11_screen_size() -> Option<(i32, i32)> {
    let out = Command::new("xdotool")
        .arg("getdisplaygeometry")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let mut parts = s.split_whitespace();
    let w = parts.next()?.parse::<i32>().ok()?;
    let h = parts.next()?.parse::<i32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn desktop_app_lookup() -> HashMap<String, (String, String, String)> {
    let mut map = HashMap::new();
    for info in gio::AppInfo::all() {
        let Some(id) = info.id() else { continue };
        let id_s = id.to_string();
        let name = info.name().to_string();
        let icon = info
            .icon()
            .and_then(|i| i.downcast::<gio::ThemedIcon>().ok())
            .and_then(|t| t.names().into_iter().next())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "preferences-system-windows-symbolic".to_string());
        let val = (name.clone(), icon, id_s.clone());
        let stem = id_s.trim_end_matches(".desktop").to_ascii_lowercase();
        map.insert(stem.clone(), val.clone());
        if let Some(last) = stem.rsplit('.').next() {
            map.entry(last.to_string()).or_insert_with(|| val.clone());
        }
        map.entry(fold_text(&name)).or_insert(val);
    }
    map
}

fn resolve_app_meta(
    raw_name: &str,
    pid: Option<u32>,
    app_map: &HashMap<String, (String, String, String)>,
) -> (String, String, Option<String>) {
    let mut candidates = Vec::new();
    let trimmed = raw_name.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("unnamed") {
        candidates.push(fold_text(trimmed));
    }
    if let Some(p) = pid {
        if let Ok(comm) = fs::read_to_string(format!("/proc/{p}/comm")) {
            let c = comm.trim();
            if !c.is_empty() {
                candidates.push(fold_text(c));
            }
        }
    }
    for key in &candidates {
        if let Some((name, icon, id)) = app_map.get(key) {
            return (name.clone(), icon.clone(), Some(id.clone()));
        }
    }
    let fallback_name = if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("unnamed") {
        trimmed.to_string()
    } else if let Some(p) = pid {
        fs::read_to_string(format!("/proc/{p}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| i18n::tr("windows.fallback_name"))
    } else {
        i18n::tr("windows.fallback_name")
    };
    (
        fallback_name,
        "preferences-system-windows-symbolic".to_string(),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hyprland_and_gnome_ext_windows_and_filters() {
        let hypr = r#"[{"address":"0x123","title":"Cargo.toml - Code","class":"code","pid":42,"workspace":{"name":"2"}}]"#;
        let wins = parse_hyprland_json(hypr).unwrap();
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].backend, "hyprland");
        assert_eq!(wins[0].workspace.as_deref(), Some("2"));

        let gnome = r#"[{"id":77,"title":"Documentos","wm_class":"org.gnome.Nautilus","app_id":"org.gnome.Nautilus.desktop","app_name":"Arquivos","pid":99,"workspace":0}]"#;
        let gwins = parse_gnome_ext_json(gnome).unwrap();
        assert_eq!(gwins.len(), 1);
        assert_eq!(gwins[0].workspace.as_deref(), Some("1"));
        assert_eq!(gwins[0].desktop_id.as_deref(), Some("org.gnome.Nautilus.desktop"));

        let hits = search_windows(&wins, "cargo", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.action, Action::FocusWindow);
    }

    #[test]
    fn dedup_keeps_two_wayland_windows_with_same_title_and_dedups_x11_overlap() {
        let mk = |backend: &str, id: &str, title: &str, pid: u32| OpenWindow {
            backend: backend.into(),
            id: id.into(),
            title: title.into(),
            app_name: "Ghostty".into(),
            icon: "com.mitchellh.ghostty".into(),
            desktop_id: Some("com.mitchellh.ghostty.desktop".into()),
            pid: Some(pid),
            workspace: None,
        };
        let x11 = vec![mk("x11", "0x1", "Overlap", 10)];
        let atspi = vec![
            mk("atspi", ":1.1|/a", "Overlap", 10),
            mk("atspi", ":1.2|/w1", "agy", 20),
            mk("atspi", ":1.2|/w2", "agy", 20),
        ];
        let merged = merge_x11_and_atspi(x11, atspi);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged.iter().filter(|w| w.title == "agy").count(), 2);
        assert_eq!(merged.iter().filter(|w| w.title == "Overlap").count(), 1);
    }

    #[test]
    fn focus_atspi_never_launches_desktop_app() {
        assert!(!focus_window(
            "atspi\0:1.9999|/org/a11y/atspi/accessible/999\0firefox.desktop\0999999"
        ));
    }

    #[test]
    fn parses_wlrctl_toplevel_list_and_builds_matchspecs() {
        let raw = "\
firefox: GitHub: PR #42 — Mozilla Firefox
org.pwmt.zathura: paper.pdf
: Untitled Scratchpad
dev.mmlo.Spotlight: Spotlight
";
        let map = HashMap::new();
        let wins = parse_wlrctl_list(raw, &map);
        assert_eq!(wins.len(), 3);
        assert_eq!(wins[0].backend, "wlrctl");
        assert_eq!(wins[0].title, "GitHub: PR #42 — Mozilla Firefox");
        assert_eq!(
            wlrctl_match_args(&wins[0].id),
            vec![
                "app_id:firefox".to_string(),
                "title:GitHub: PR #42 — Mozilla Firefox".to_string()
            ]
        );
        assert_eq!(
            wlrctl_match_args(&wins[1].id),
            vec![
                "app_id:org.pwmt.zathura".to_string(),
                "title:paper.pdf".to_string()
            ]
        );
        assert_eq!(
            wlrctl_match_args(&wins[2].id),
            vec!["title:Untitled Scratchpad".to_string()]
        );
        assert_eq!(wlrctl_match_args(""), vec!["state:focused".to_string()]);
    }

    #[test]
    fn generated_kwin_js_has_valid_syntax() {
        let list_js = kwin_list_js(":1.42", "/org/spotlight/KWinReply/1", "nonce-1");
        let act_js = kwin_action_js(
            ":1.42",
            "/org/spotlight/KWinReply/2",
            "nonce-2",
            "{uuid-1}",
            "left",
        );
        for js in [&list_js, &act_js] {
            let Ok(mut child) = Command::new("node")
                .arg("--check")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            else {
                return;
            };
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(js.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "KWin JS syntax check failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn kwin_dbus_scripting_roundtrip_lists_and_operates_cleanly() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};

        let Ok(mut daemon) = Command::new("dbus-daemon")
            .args(["--session", "--print-address=1", "--nopidfile"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        let mut line = String::new();
        let read_ok = daemon
            .stdout
            .take()
            .and_then(|s| BufReader::new(s).read_line(&mut line).ok())
            .is_some();
        let addr = line.trim().to_string();
        if !read_ok || addr.is_empty() {
            let _ = daemon.kill();
            let _ = daemon.wait();
            return;
        }

        #[derive(Default)]
        struct MockState {
            last_script_path: Option<PathBuf>,
            unloaded: Vec<String>,
            seen_modes: Vec<u32>,
        }
        let state = Arc::new(Mutex::new(MockState::default()));

        struct MockScripting {
            state: Arc<Mutex<MockState>>,
        }
        #[interface(name = "org.kde.kwin.Scripting")]
        impl MockScripting {
            #[zbus(name = "loadScript")]
            fn load_script(&self, file_path: String, _plugin_name: String) -> i32 {
                let p = PathBuf::from(&file_path);
                let mode = fs::metadata(&p)
                    .map(|m| m.permissions().mode() & 0o777)
                    .unwrap_or(0);
                let mut guard = self.state.lock().unwrap();
                guard.last_script_path = Some(p);
                guard.seen_modes.push(mode);
                7
            }
            #[zbus(name = "unloadScript")]
            fn unload_script(&self, plugin_name: String) -> bool {
                self.state.lock().unwrap().unloaded.push(plugin_name);
                true
            }
        }

        struct MockScript {
            addr: String,
            state: Arc<Mutex<MockState>>,
        }
        #[interface(name = "org.kde.kwin.Script")]
        impl MockScript {
            #[zbus(name = "run")]
            fn run(&self) {
                let path = self.state.lock().unwrap().last_script_path.clone();
                let addr = self.addr.clone();
                std::thread::spawn(move || {
                    let Some(p) = path else { return };
                    let Ok(js) = fs::read_to_string(&p) else { return };
                    let extract = |prefix: &str| -> Option<String> {
                        let rest = js.split(prefix).nth(1)?;
                        let end = rest.find(';')?;
                        serde_json::from_str::<String>(rest[..end].trim()).ok()
                    };
                    let (Some(bus), Some(reply_path), Some(nonce)) = (
                        extract("var bus = "),
                        extract("var path = "),
                        extract("var nonce = "),
                    ) else {
                        return;
                    };
                    let payload = if js.contains("var op = ") {
                        "ok".to_string()
                    } else {
                        r#"[{"id":"{kwin-uuid-1}","title":"Dolphin — Home","wm_class":"dolphin","app_id":"org.kde.dolphin","pid":4321,"workspace":"2"}]"#.to_string()
                    };
                    if let Ok(c) = Builder::address(addr.as_str()).and_then(|b| b.build()) {
                        if let Ok(proxy) = Proxy::new(
                            &c,
                            bus.as_str(),
                            reply_path.as_str(),
                            "org.spotlight.KWinReply",
                        ) {
                            let _ = proxy.call::<_, _, ()>("Deliver", &(nonce, payload));
                        }
                    }
                });
            }
        }

        let kwin_conn = Builder::address(addr.as_str()).unwrap().build().unwrap();
        kwin_conn
            .object_server()
            .at(
                "/Scripting",
                MockScripting {
                    state: state.clone(),
                },
            )
            .unwrap();
        kwin_conn
            .object_server()
            .at(
                "/Scripting/Script7",
                MockScript {
                    addr: addr.clone(),
                    state: state.clone(),
                },
            )
            .unwrap();
        kwin_conn.request_name("org.kde.KWin").unwrap();

        let client_conn = Builder::address(addr.as_str()).unwrap().build().unwrap();
        assert!(is_kwin_active_on(&client_conn));

        let wins = list_kwin_windows_on(&client_conn).expect("KWin list should succeed");
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].backend, "kwin");
        assert_eq!(wins[0].id, "{kwin-uuid-1}");
        assert_eq!(wins[0].title, "Dolphin — Home");
        assert_eq!(wins[0].workspace.as_deref(), Some("2"));
        assert_eq!(wins[0].pid, Some(4321));

        for op in ["focus", "close", "left", "right", "maximize", "center"] {
            assert!(
                kwin_window_op_on(&client_conn, "{kwin-uuid-1}", op),
                "KWin op {op} failed"
            );
        }

        let snap = state.lock().unwrap();
        assert_eq!(snap.unloaded.len(), 7);
        assert!(snap.seen_modes.iter().all(|&m| m == 0o600));
        if let Some(last_path) = &snap.last_script_path {
            assert!(!last_path.exists(), "temp KWin script was not cleaned up");
        }
        drop(snap);

        let _ = daemon.kill();
        let _ = daemon.wait();
    }
}
