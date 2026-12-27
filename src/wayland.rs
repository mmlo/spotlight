//! Dynamic Wayland `zwlr_layer_shell_v1` (`libgtk-layer-shell.so.0`) loader with X11/XWayland fallback.
//! Uses `libc::dlopen` so Spotlight has zero hard link-time dependency on `gtk-layer-shell`.

use glib::object::ObjectType;
use gtk::prelude::*;
use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::OnceLock;

const GTK_LAYER_SHELL_LAYER_OVERLAY: c_int = 3;
const GTK_LAYER_SHELL_EDGE_TOP: c_int = 2;
const GTK_LAYER_SHELL_KEYBOARD_MODE_EXCLUSIVE: c_int = 1;
const GTK_LAYER_SHELL_KEYBOARD_MODE_ON_DEMAND: c_int = 2;

static LAYER_SHELL_HANDLE: OnceLock<usize> = OnceLock::new();

fn is_known_layer_shell_desktop() -> bool {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        || std::env::var_os("SWAYSOCK").is_some()
        || std::env::var_os("NIRI_SOCKET").is_some()
    {
        return true;
    }
    std::env::var("XDG_CURRENT_DESKTOP").ok().is_some_and(|d| {
        d.split(':').any(|part| {
            let lower = part.trim().to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "kde"
                    | "plasma"
                    | "hyprland"
                    | "sway"
                    | "niri"
                    | "cosmic"
                    | "river"
                    | "wayfire"
                    | "labwc"
                    | "wlroots"
            )
        })
    })
}

fn layer_shell_handle() -> *mut c_void {
    let addr = *LAYER_SHELL_HANDLE.get_or_init(|| {
        for lib in [c"libgtk-layer-shell.so.0", c"libgtk-layer-shell.so"] {
            let handle =
                unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                return handle as usize;
            }
        }
        0
    });
    addr as *mut c_void
}

pub fn has_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
}

pub fn is_layer_shell_library_available() -> bool {
    !layer_shell_handle().is_null()
}

/// Choose the optimal GDK backend before `gtk::init()` without mutating `GDK_BACKEND` in the
/// process environment (so child apps launched by Spotlight stay on native Wayland):
/// - Native Wayland when `WAYLAND_DISPLAY` is set and either `gtk-layer-shell` is available on a
///   known layer-shell Wayland compositor (Hyprland, Sway, Niri, COSMIC, KDE, wlroots) OR `DISPLAY` is absent.
/// - X11 / XWayland when `DISPLAY` is set on GNOME/Cinnamon/XFCE or compositors lacking `zwlr_layer_shell_v1`.
pub fn configure_backend_before_gtk_init() {
    if std::env::var_os("GDK_BACKEND").is_some() {
        return;
    }
    let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let has_x11 = std::env::var_os("DISPLAY").is_some();
    if has_wayland
        && ((is_known_layer_shell_desktop() && is_layer_shell_library_available()) || !has_x11)
    {
        gdk::set_allowed_backends("wayland");
    } else if has_x11 {
        gdk::set_allowed_backends("x11");
    }
}

/// Initialize `zwlr_layer_shell_v1` overlay surface on `window` if running under Wayland
/// and the compositor + `libgtk-layer-shell.so.0` support it.
/// Returns `true` when layer-shell was activated (meaning centering is handled natively by Wayland).
pub fn try_init_layer_shell(window: &gtk::ApplicationWindow) -> bool {
    let handle = layer_shell_handle();
    if handle.is_null() {
        return false;
    }

    unsafe {
        let sym_supported = libc::dlsym(handle, c"gtk_layer_is_supported".as_ptr());
        let sym_init = libc::dlsym(handle, c"gtk_layer_init_for_window".as_ptr());
        let sym_layer = libc::dlsym(handle, c"gtk_layer_set_layer".as_ptr());
        let sym_kbd = libc::dlsym(handle, c"gtk_layer_set_keyboard_mode".as_ptr());
        let sym_ver = libc::dlsym(handle, c"gtk_layer_get_protocol_version".as_ptr());
        let sym_ns = libc::dlsym(handle, c"gtk_layer_set_namespace".as_ptr());
        let sym_anchor = libc::dlsym(handle, c"gtk_layer_set_anchor".as_ptr());
        let sym_margin = libc::dlsym(handle, c"gtk_layer_set_margin".as_ptr());

        if sym_supported.is_null() || sym_init.is_null() || sym_layer.is_null() {
            return false;
        }

        let is_supported: extern "C" fn() -> c_int = std::mem::transmute(sym_supported);
        if is_supported() == 0 {
            return false;
        }

        let init_for_window: extern "C" fn(*mut c_void) = std::mem::transmute(sym_init);
        let set_layer: extern "C" fn(*mut c_void, c_int) = std::mem::transmute(sym_layer);

        let win_ptr = window.upcast_ref::<gtk::Window>().as_ptr().cast::<c_void>();
        init_for_window(win_ptr);
        set_layer(win_ptr, GTK_LAYER_SHELL_LAYER_OVERLAY);

        // Anchor to TOP edge only so the compositor centers horizontally while keeping the
        // search bar vertically stable as result count and preview height change.
        if !sym_anchor.is_null() {
            let set_anchor: extern "C" fn(*mut c_void, c_int, c_int) =
                std::mem::transmute(sym_anchor);
            set_anchor(win_ptr, GTK_LAYER_SHELL_EDGE_TOP, 1);
        }
        if !sym_margin.is_null() {
            let set_margin: extern "C" fn(*mut c_void, c_int, c_int) =
                std::mem::transmute(sym_margin);
            set_margin(win_ptr, GTK_LAYER_SHELL_EDGE_TOP, 120);
        }

        if !sym_kbd.is_null() {
            let proto_ver = if !sym_ver.is_null() {
                let get_ver: extern "C" fn() -> u32 = std::mem::transmute(sym_ver);
                get_ver()
            } else {
                0
            };
            let mode = if proto_ver >= 4 {
                GTK_LAYER_SHELL_KEYBOARD_MODE_ON_DEMAND
            } else {
                GTK_LAYER_SHELL_KEYBOARD_MODE_EXCLUSIVE
            };
            let set_kbd: extern "C" fn(*mut c_void, c_int) = std::mem::transmute(sym_kbd);
            set_kbd(win_ptr, mode);
        }
        if !sym_ns.is_null() {
            if let Ok(ns) = CString::new("spotlight") {
                let set_ns: extern "C" fn(*mut c_void, *const c_char) = std::mem::transmute(sym_ns);
                set_ns(win_ptr, ns.as_ptr());
            }
        }
        true
    }
}

/// Dynamically update the top margin of an initialized `gtk-layer-shell` surface (e.g. workarea / 5).
pub fn update_layer_shell_top_margin(window: &gtk::ApplicationWindow, top_margin: i32) {
    let handle = layer_shell_handle();
    if handle.is_null() {
        return;
    }
    unsafe {
        let sym_margin = libc::dlsym(handle, c"gtk_layer_set_margin".as_ptr());
        if !sym_margin.is_null() {
            let set_margin: extern "C" fn(*mut c_void, c_int, c_int) =
                std::mem::transmute(sym_margin);
            let win_ptr = window.upcast_ref::<gtk::Window>().as_ptr().cast::<c_void>();
            set_margin(win_ptr, GTK_LAYER_SHELL_EDGE_TOP, top_margin.max(16));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_backend_does_not_leak_gdk_backend_env_var() {
        if std::env::var_os("GDK_BACKEND").is_some() {
            return;
        }
        configure_backend_before_gtk_init();
        assert!(
            std::env::var_os("GDK_BACKEND").is_none(),
            "Spotlight must not export GDK_BACKEND into child app environments"
        );
    }
}
