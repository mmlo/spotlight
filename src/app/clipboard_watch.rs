//! Non-blocking GTK clipboard capture (startup + owner-change with password-manager exclusion)
//! plus optional native Wayland background capture via `wl-paste --watch`.

use super::{now_unix_secs, Panel};
use glib::ObjectExt;
use spotlight::clipboard::{self, ClipboardHistory};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

enum WaylandClipEvent {
    Text(String),
    Png(Vec<u8>),
}

fn request_payload(cb: &gtk::Clipboard, store: Rc<RefCell<ClipboardHistory>>, has_text: bool, has_image: bool) {
    if has_text {
        let store_txt = store.clone();
        cb.request_text(move |_, text| {
            if let Some(text) = text {
                store_txt.borrow_mut().push(text, now_unix_secs());
            }
        });
    } else if has_image {
        let store_img = store;
        cb.request_image(move |_, pixbuf| {
            if let Some(pb) = pixbuf {
                store_img.borrow_mut().push_image(pb, now_unix_secs());
            }
        });
    }
}

/// Asynchronously inspect clipboard target atoms before reading text or image payload.
/// Used both at startup and on every `owner-change` so password-manager secrets are never captured
/// and the GTK main loop never blocks on slow/frozen clipboard owners.
fn capture_gtk_clipboard_async(clipboard: &gtk::Clipboard, store: Rc<RefCell<ClipboardHistory>>) {
    clipboard.request_contents(&gdk::Atom::intern("TARGETS"), move |cb, sel| {
        let Some(atoms) = sel.targets() else {
            return;
        };
        let mut has_text = false;
        let mut has_image = false;
        let mut kde_hint: Option<gdk::Atom> = None;

        for atom in &atoms {
            let name = atom.name();
            if clipboard::is_secret_target_name(name.as_str()) {
                if name.as_str().eq_ignore_ascii_case("x-kde-passwordManagerHint") {
                    kde_hint = Some(*atom);
                } else {
                    return;
                }
            }
            match name.as_str() {
                "UTF8_STRING" | "TEXT" | "STRING" | "text/plain" | "text/plain;charset=utf-8" => {
                    has_text = true;
                }
                "image/png" | "image/jpeg" | "image/bmp" | "image/webp" => {
                    has_image = true;
                }
                _ => {}
            }
        }

        if let Some(kde_atom) = kde_hint {
            let store_kde = store.clone();
            cb.request_contents(&kde_atom, move |cb2, sel| {
                // Fail closed whenever x-kde-passwordManagerHint is advertised and cannot be read
                // as an explicit non-secret value (e.g. timeout, empty data, or "secret").
                if sel.length() <= 0 {
                    return;
                }
                let raw = sel.data();
                let hint = String::from_utf8_lossy(&raw);
                let trimmed = hint.trim_matches(|c: char| c.is_whitespace() || c == '\0');
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("secret") {
                    return;
                }
                request_payload(cb2, store_kde.clone(), has_text, has_image);
            });
            return;
        }

        request_payload(cb, store.clone(), has_text, has_image);
    });
}

pub(crate) fn connect_clipboard_listener(panel: &Rc<RefCell<Panel>>) {
    let wl_watcher_running = Arc::new(AtomicBool::new(false));
    if crate::wayland::has_wayland_session() {
        start_wayland_clipboard_watcher(panel, wl_watcher_running.clone());
    }

    let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let initial_store = panel.borrow().clipboard.clone();
    capture_gtk_clipboard_async(&cb, initial_store);

    let weak = Rc::downgrade(panel);
    cb.connect_local("owner-change", false, move |values| {
        // When native Wayland `wl-paste --watch` is active, suppress redundant XWayland
        // `owner-change` captures (avoids double 4K PNG decode/re-encode on the GTK main thread).
        if wl_watcher_running.load(Ordering::Acquire) {
            return None;
        }
        if let Some(panel) = weak.upgrade() {
            if let Ok(clipboard) = values[0].get::<gtk::Clipboard>() {
                let store = panel.borrow().clipboard.clone();
                capture_gtk_clipboard_async(&clipboard, store);
            }
        }
        None
    });
}

#[allow(deprecated)]
fn start_wayland_clipboard_watcher(panel: &Rc<RefCell<Panel>>, running: Arc<AtomicBool>) {
    let stop = panel.borrow().wl_paste_stop.clone();
    let child_slot = panel.borrow().wl_paste_child.clone();
    let store = panel.borrow().clipboard.clone();
    let (tx, rx) = glib::MainContext::channel::<WaylandClipEvent>(glib::Priority::DEFAULT_IDLE);

    rx.attach(None, move |ev| {
        match ev {
            WaylandClipEvent::Text(text) => {
                store.borrow_mut().push(&text, now_unix_secs());
            }
            WaylandClipEvent::Png(bytes) => {
                store.borrow_mut().push_png_bytes(&bytes, now_unix_secs());
            }
        }
        glib::ControlFlow::Continue
    });

    std::thread::spawn(move || {
        let mut cmd = Command::new("wl-paste");
        cmd.args(["--watch", "sh", "-c", "cat >/dev/null; printf '1\\n'"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Ensure wl-paste exits immediately if Spotlight terminates.
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let Ok(mut child) = cmd.spawn() else {
            return;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };
        if let Ok(mut guard) = child_slot.lock() {
            if stop.load(Ordering::Acquire) {
                drop(guard);
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            *guard = Some(child);
        } else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        running.store(true, Ordering::Release);
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while !stop.load(Ordering::Acquire) {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if let Some(ev) = poll_wl_paste_safe() {
                        if tx.send(ev).is_err() {
                            break;
                        }
                    }
                }
            }
        }
        running.store(false, Ordering::Release);
        if let Ok(mut guard) = child_slot.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    });
}

fn read_cmd_bounded(mut cmd: Command, cap: u64) -> Option<Vec<u8>> {
    const CMD_TIMEOUT: Duration = Duration::from_millis(500);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout).take(cap + 1).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if started.elapsed() >= CMD_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let buf = rx.recv_timeout(Duration::from_millis(150)).ok()?;
    if buf.len() as u64 > cap {
        return None;
    }
    status.is_some_and(|s| s.success()).then_some(buf)
}

/// Inspect Wayland clipboard MIME types fail-closed.
/// Returns `None` if any password-manager secret atom is advertised (or if `x-kde-passwordManagerHint`
/// fails to read, times out, is empty, or equals `"secret"`).
fn check_wl_mimes() -> Option<(bool, bool)> {
    let mut types_cmd = Command::new("wl-paste");
    types_cmd.arg("--list-types");
    let types_raw = read_cmd_bounded(types_cmd, 32 * 1024)?;
    let types_str = String::from_utf8_lossy(&types_raw);

    let mut has_text = false;
    let mut has_png = false;
    let mut has_kde_hint = false;
    for raw_line in types_str.lines() {
        let mime = raw_line.trim();
        if mime.is_empty() {
            continue;
        }
        if clipboard::is_secret_target_name(mime) {
            if mime.eq_ignore_ascii_case("x-kde-passwordManagerHint") {
                has_kde_hint = true;
            } else {
                return None;
            }
        }
        match mime {
            "text/plain;charset=utf-8" | "text/plain" | "UTF8_STRING" | "TEXT" => has_text = true,
            "image/png" => has_png = true,
            _ => {}
        }
    }

    if has_kde_hint {
        let mut hint_cmd = Command::new("wl-paste");
        hint_cmd.args(["--no-newline", "--type", "x-kde-passwordManagerHint"]);
        let raw = read_cmd_bounded(hint_cmd, 256)?;
        let hint = String::from_utf8_lossy(&raw);
        let trimmed = hint.trim_matches(|c: char| c.is_whitespace() || c == '\0');
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("secret") {
            return None;
        }
    }

    Some((has_text, has_png))
}

fn poll_wl_paste_safe() -> Option<WaylandClipEvent> {
    let (has_text, has_png) = check_wl_mimes()?;

    if has_text {
        let mut txt_cmd = Command::new("wl-paste");
        txt_cmd.args(["--no-newline", "--type", "text/plain;charset=utf-8"]);
        let bytes = read_cmd_bounded(txt_cmd, 64 * 1024).or_else(|| {
            let mut fallback = Command::new("wl-paste");
            fallback.args(["--no-newline", "--type", "text/plain"]);
            read_cmd_bounded(fallback, 64 * 1024)
        })?;
        // Post-read re-validation closes the multi-process TOCTOU window if a password manager
        // copied a secret between `--list-types` and `--type text/plain`.
        let (still_text, _) = check_wl_mimes()?;
        if !still_text {
            return None;
        }
        let text = String::from_utf8(bytes).ok()?;
        return (!text.trim().is_empty()).then_some(WaylandClipEvent::Text(text));
    }

    if has_png {
        let mut img_cmd = Command::new("wl-paste");
        img_cmd.args(["--type", "image/png"]);
        let bytes = read_cmd_bounded(img_cmd, 8 * 1024 * 1024)?;
        let (_, still_png) = check_wl_mimes()?;
        if !still_png {
            return None;
        }
        return (!bytes.is_empty()).then_some(WaylandClipEvent::Png(bytes));
    }

    None
}
