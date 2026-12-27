//! Result list row construction, bounded icon caching, visit badges, and multi-file drag-and-drop.

use gdk_pixbuf::Pixbuf;
use gtk::prelude::*;
use gtk::{Align, Box, IconSize, Image, Label, ListBoxRow, Orientation};
use pango::EllipsizeMode;
use spotlight::{i18n, Kind, Scored};
use std::cell::RefCell;
use std::collections::HashMap;

fn decode_png(bytes: &[u8]) -> Option<Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::with_type("png").ok()?;
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    let pixbuf = loader.pixbuf()?;
    let width = pixbuf.width();
    let height = pixbuf.height();
    if width <= 0 || height <= 0 {
        return Some(pixbuf);
    }
    let edge = 26i32;
    let (scaled_width, scaled_height) = if width >= height {
        (
            edge,
            (i64::from(height) * i64::from(edge) / i64::from(width)).max(1) as i32,
        )
    } else {
        (
            (i64::from(width) * i64::from(edge) / i64::from(height)).max(1) as i32,
            edge,
        )
    };
    pixbuf.scale_simple(
        scaled_width,
        scaled_height,
        gdk_pixbuf::InterpType::Bilinear,
    )
}

fn site_asset(name: &str, dark: bool) -> Option<(&'static str, &'static [u8])> {
    Some(match (name, dark) {
        ("google", _) => ("google", include_bytes!("../../data/sites/google.png")),
        ("google-gemini", _) => (
            "google-gemini",
            include_bytes!("../../data/sites/google-gemini.png"),
        ),
        ("chatgpt", _) => ("chatgpt", include_bytes!("../../data/sites/chatgpt.png")),
        ("claude-ai", _) => ("claude-ai", include_bytes!("../../data/sites/claude-ai.png")),
        ("deepseek", _) => ("deepseek", include_bytes!("../../data/sites/deepseek.png")),
        ("qwen", _) => ("qwen", include_bytes!("../../data/sites/qwen.png")),
        ("grok", true) => ("grok-dark", include_bytes!("../../data/sites/grok-dark.png")),
        ("grok", false) => ("grok", include_bytes!("../../data/sites/grok.png")),
        _ => return None,
    })
}

fn path_icon_pixbuf(path: &str) -> Option<Pixbuf> {
    thread_local! {
        static CACHE: RefCell<HashMap<String, Option<Pixbuf>>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(path) {
            return cached.clone();
        }
        if cache.len() >= 256 {
            cache.clear();
        }
        // Use `fs::metadata` (follows symlinks cleanly for Flatpak/NixOS/theme icon symlinks)
        // while `file_type().is_file()` still rejects FIFOs, sockets, and device nodes.
        let valid_file = std::fs::metadata(path)
            .is_ok_and(|m| m.file_type().is_file() && m.len() <= 4 * 1024 * 1024);
        let scaled = if valid_file {
            Pixbuf::from_file_at_scale(path, 26, 26, true).ok()
        } else {
            None
        };
        cache.insert(path.to_string(), scaled.clone());
        scaled
    })
}

fn site_pixbuf(name: &str, dark: bool) -> Option<Pixbuf> {
    let (key, bytes) = site_asset(name, dark)?;
    thread_local! {
        static CACHE: RefCell<HashMap<&'static str, Pixbuf>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(pixbuf) = cache.get(key) {
            return Some(pixbuf.clone());
        }
        let pixbuf = decode_png(bytes)?;
        cache.insert(key, pixbuf.clone());
        Some(pixbuf)
    })
}

pub fn relative_visit_time(visited: i64, now: i64) -> Option<String> {
    let age = now.checked_sub(visited)?;
    let (value, singular, plural) = match age {
        0 => return Some(i18n::tr("time.now")),
        1..=59 => (age, "time.second_singular", "time.second_plural"),
        60..=3599 => (age / 60, "time.minute_singular", "time.minute_plural"),
        3600..=86399 => (age / 3600, "time.hour_singular", "time.hour_plural"),
        _ => return None,
    };
    let key = if value == 1 { singular } else { plural };
    Some(i18n::tr_fmt(key, &[("n", &value.to_string())]))
}

pub fn local_visit_time(visited: i64) -> Option<String> {
    let fmt = i18n::tr("time.format");
    glib::DateTime::from_unix_local(visited)
        .ok()?
        .format(&fmt)
        .ok()
        .map(String::from)
}

fn visit_badge(visited: i64) -> Option<Box> {
    let absolute = local_visit_time(visited)?;
    let badge = Box::new(Orientation::Vertical, 1);
    badge.set_valign(Align::Center);
    badge.set_tooltip_text(Some(&i18n::tr_fmt(
        "row.last_visit_tooltip",
        &[("time", &absolute)],
    )));
    let relative = Label::new(None);
    relative.set_widget_name("history-relative-time");
    relative.set_halign(Align::End);
    relative.set_no_show_all(true);
    relative.style_context().add_class("detail");
    badge.add(&relative);

    let exact = Label::new(Some(&absolute));
    exact.set_widget_name("history-absolute-time");
    exact.set_halign(Align::End);
    exact.style_context().add_class("detail");
    badge.add(&exact);

    let update = move |label: &Label| {
        let age = glib::DateTime::now_utc()
            .ok()
            .and_then(|now| relative_visit_time(visited, now.to_unix()));
        if let Some(text) = age.as_deref() {
            if label.text().as_str() != text {
                label.set_text(text);
            }
        }
        label.set_visible(age.is_some());
        age.is_some()
    };
    if update(&relative) {
        let label = relative.downgrade();
        glib::timeout_add_seconds_local(1, move || match label.upgrade() {
            Some(label) if update(&label) => glib::ControlFlow::Continue,
            _ => glib::ControlFlow::Break,
        });
    }
    Some(badge)
}

pub fn kind_name(kind: Kind, directory: bool) -> String {
    let key = match kind {
        Kind::Application => "kind.application",
        Kind::Settings => "kind.settings",
        Kind::File if directory => "kind.folder",
        Kind::File => "kind.file",
        Kind::Calculator => "kind.calculator",
        Kind::Converter => "kind.converter",
        Kind::Web => "kind.web",
        Kind::History => "kind.history",
        Kind::Command => "kind.command",
        Kind::Clipboard => "kind.clipboard",
        Kind::Plugin => "kind.plugin",
        Kind::Emoji => "kind.emoji",
        Kind::DevTool => "kind.devtool",
        Kind::Window => "kind.window",
        Kind::Quicklink => "kind.quicklink",
        Kind::Snippet => "kind.snippet",
        Kind::Ai => "kind.ai",
        Kind::Script => "kind.script",
        Kind::Buffer => "kind.buffer",
    };
    i18n::tr(key)
}

pub fn result_row(result: &Scored, dark: bool, buffer_paths: &[String]) -> ListBoxRow {
    let row = ListBoxRow::new();
    let outer = Box::new(Orientation::Horizontal, 12);
    outer.set_vexpand(true);
    outer.set_valign(Align::Center);
    outer.set_margin_start(10);
    outer.set_margin_end(12);

    let image = if let Some(rgba) = result.entry.color_rgba {
        let pb = spotlight::preview::build_color_swatch_pixbuf(rgba, 26, 26);
        let image = Image::new();
        image.set_from_pixbuf(Some(&pb));
        image
    } else if let Some(name) = result.entry.icon.strip_prefix("site:") {
        let image = Image::new();
        if let Some(pixbuf) = site_pixbuf(name, dark) {
            image.set_from_pixbuf(Some(&pixbuf));
        } else {
            image.set_from_icon_name(Some("web-browser"), IconSize::Dnd);
            image.set_pixel_size(26);
        }
        image
    } else if result.entry.icon.contains('/') {
        let image = Image::new();
        if let Some(pixbuf) = path_icon_pixbuf(&result.entry.icon) {
            image.set_from_pixbuf(Some(&pixbuf));
        } else {
            image.set_from_icon_name(Some("application-x-executable"), IconSize::Dnd);
            image.set_pixel_size(26);
        }
        image
    } else {
        let image = Image::from_icon_name(Some(&result.entry.icon), IconSize::Dnd);
        image.set_pixel_size(26);
        image
    };
    image.set_valign(Align::Center);

    let text = Box::new(Orientation::Vertical, 1);
    text.set_hexpand(true);
    text.set_valign(Align::Center);
    let title_str = if result.entry.pinned {
        format!("📌 {}", result.entry.title)
    } else {
        result.entry.title.clone()
    };
    let title = Label::new(Some(&title_str));
    title.set_halign(Align::Start);
    title.set_ellipsize(EllipsizeMode::End);
    title.style_context().add_class("title");
    text.add(&title);

    let detail_text = if result.entry.detail.is_empty() {
        kind_name(result.entry.kind, result.entry.directory)
    } else {
        result.entry.detail.clone()
    };
    let detail = Label::new(Some(&detail_text));
    detail.set_halign(Align::Start);
    detail.set_ellipsize(EllipsizeMode::Middle);
    detail.style_context().add_class("detail");
    text.add(&detail);

    outer.add(&image);
    outer.add(&text);

    if result.entry.kind == Kind::History {
        if let Some(badge) = result.entry.last_visit_unix_seconds.and_then(visit_badge) {
            outer.add(&badge);
        }
    } else if result.entry.kind == Kind::File {
        let in_buffer = buffer_paths.iter().any(|p| p == &result.entry.target);
        let hint_text = if in_buffer {
            i18n::tr("row.in_buffer_hint")
        } else {
            i18n::tr("row.file_actions_hint")
        };
        let hint_lbl = Label::new(Some(&hint_text));
        hint_lbl.style_context().add_class("detail");
        hint_lbl.set_valign(Align::Center);
        outer.add(&hint_lbl);

        // Enable single-file or multi-file (when file is in FileBuffer) drag-and-drop.
        let targets = [gtk::TargetEntry::new(
            "text/uri-list",
            gtk::TargetFlags::OTHER_APP,
            0,
        )];
        row.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &targets,
            gdk::DragAction::COPY,
        );
        let drag_paths: Vec<String> = if in_buffer && buffer_paths.len() > 1 {
            buffer_paths.to_vec()
        } else {
            vec![result.entry.target.clone()]
        };
        row.connect_drag_data_get(move |_, _, selection_data, _, _| {
            let uris: Vec<String> = drag_paths
                .iter()
                .filter_map(|p| glib::filename_to_uri(p, None).ok().map(String::from))
                .collect();
            let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
            if !refs.is_empty() {
                selection_data.set_uris(&refs);
            }
        });
    } else if result.entry.kind == Kind::Buffer && !buffer_paths.is_empty() {
        let targets = [gtk::TargetEntry::new(
            "text/uri-list",
            gtk::TargetFlags::OTHER_APP,
            0,
        )];
        row.drag_source_set(
            gdk::ModifierType::BUTTON1_MASK,
            &targets,
            gdk::DragAction::COPY,
        );
        let drag_paths = buffer_paths.to_vec();
        row.connect_drag_data_get(move |_, _, selection_data, _, _| {
            let uris: Vec<String> = drag_paths
                .iter()
                .filter_map(|p| glib::filename_to_uri(p, None).ok().map(String::from))
                .collect();
            let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
            if !refs.is_empty() {
                selection_data.set_uris(&refs);
            }
        });
    }
    row.add(&outer);
    row
}
