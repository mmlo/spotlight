mod portal;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gdk::keys::constants as keys;
use gdk_pixbuf::Pixbuf;
use gio::prelude::*;
use gtk::prelude::*;
use gtk::{
    Align, Application, ApplicationWindow, Box, Entry, IconSize, Image, Label, ListBox, ListBoxRow,
    Orientation, Overlay, SelectionMode, Separator,
};
use pango::EllipsizeMode;
use spotlight::{search, walk_home, Action, IndexedFile, Kind, Scored};

const CARD_WIDTH: i32 = 680;
const PAD: i32 = 22;
const RADIUS: f64 = 20.0;

struct Palette {
    fill: (f64, f64, f64),
    border: (f64, f64, f64, f64),
    title: &'static str,
    detail: &'static str,
    caret: &'static str,
    selected: &'static str,
    hover: &'static str,
    line: &'static str,
}

fn palette() -> Palette {
    if prefers_dark() {
        Palette {
            fill: (32.0 / 255.0, 32.0 / 255.0, 34.0 / 255.0),
            border: (1.0, 1.0, 1.0, 32.0 / 255.0),
            title: "#f2f2f4",
            detail: "rgba(242, 242, 244, 0.55)",
            caret: "#f2f2f4",
            selected: "rgba(255, 255, 255, 0.141)",
            hover: "rgba(255, 255, 255, 0.063)",
            line: "rgba(255, 255, 255, 0.125)",
        }
    } else {
        Palette {
            fill: (246.0 / 255.0, 246.0 / 255.0, 248.0 / 255.0),
            border: (0.0, 0.0, 0.0, 28.0 / 255.0),
            title: "#1c1c1e",
            detail: "rgba(60, 60, 67, 0.62)",
            caret: "#1c1c1e",
            selected: "rgba(0, 0, 0, 0.110)",
            hover: "rgba(0, 0, 0, 0.055)",
            line: "rgba(0, 0, 0, 0.110)",
        }
    }
}

fn prefers_dark() -> bool {
    if let Some(settings) = gtk::Settings::default() {
        if settings.is_gtk_application_prefer_dark_theme() {
            return true;
        }
        if settings
            .gtk_theme_name()
            .map(|name| name.to_lowercase().contains("dark"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).contains("prefer-dark"))
        .unwrap_or(false)
}

fn stylesheet(palette: &Palette) -> String {
    format!(
        r#"
        #spotlight, #root, #field, #results, #results row, #query, #hint, #empty {{
            background-color: transparent;
            background-image: none;
            box-shadow: none;
            border: none;
            outline: none;
        }}
        #search-icon {{
            color: {detail};
        }}
        #query {{
            color: {title};
            font-size: 22px;
            min-height: 0;
            padding: 0;
            margin: 0;
            caret-color: {caret};
        }}
        #query text {{
            color: {title};
        }}
        #query selection {{
            background-color: rgba(10, 132, 255, 0.35);
            color: {title};
        }}
        #hint {{
            color: {detail};
            font-size: 22px;
            padding: 0;
            margin: 0;
        }}
        #query:focus {{
            border: none;
            box-shadow: none;
        }}
        separator {{
            background-color: {line};
            background-image: none;
            min-height: 1px;
            margin: 2px 16px 8px 16px;
            border: none;
        }}
        #empty {{
            color: {detail};
            font-size: 13px;
            margin: 4px 20px 16px 20px;
        }}
        #results {{
            margin: 0 6px 10px 6px;
        }}
        #results row {{
            border-radius: 10px;
            min-height: 50px;
            margin: 0;
            padding: 0;
        }}
        #results row:hover:not(:selected) {{
            background-color: {hover};
            background-image: none;
        }}
        #results row:selected,
        #results row:selected:focus {{
            background-color: {selected};
            background-image: none;
        }}
        #results label.title {{
            color: {title};
            font-size: 14px;
            font-weight: 600;
        }}
        #results label.detail {{
            color: {detail};
            font-size: 12px;
        }}
        "#,
        title = palette.title,
        caret = palette.caret,
        detail = palette.detail,
        line = palette.line,
        hover = palette.hover,
        selected = palette.selected,
    )
}

struct Panel {
    window: ApplicationWindow,
    entry: Entry,
    hint: Label,
    empty: Label,
    list: ListBox,
    apps: Vec<spotlight::Entry>,
    files: Vec<IndexedFile>,
    results: Vec<Scored>,
    seen_focus: Cell<bool>,
}

fn main() {
    if std::env::var_os("GDK_BACKEND").is_none() && std::env::var_os("DISPLAY").is_some() {
        // A Wayland client cannot place its own window. XWayland still can.
        std::env::set_var("GDK_BACKEND", "x11");
    }
    gtk::init().expect("GTK failed to start");
    gdk::set_program_class("Spotlight");

    let bind_shortcut = std::env::args().any(|arg| arg == "--bind");
    let args: Vec<String> = std::env::args().filter(|arg| arg != "--bind").collect();
    let app = Application::builder()
        .application_id("dev.mmlo.Spotlight")
        .build();
    let slot: Rc<std::cell::RefCell<Option<Rc<std::cell::RefCell<Panel>>>>> =
        Rc::new(std::cell::RefCell::new(None));

    if bind_shortcut {
        #[allow(deprecated)]
        let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
        let app_for_keys = app.clone();
        let slot_for_keys = slot.clone();
        receiver.attach(None, move |_| {
            toggle(&app_for_keys, &slot_for_keys);
            glib::ControlFlow::Continue
        });
        portal::bind_in_background(sender);
    }

    let slot_for_activate = slot.clone();
    app.connect_activate(move |app| toggle(app, &slot_for_activate));
    app.run_with_args(&args);
}

fn toggle(app: &Application, slot: &Rc<std::cell::RefCell<Option<Rc<std::cell::RefCell<Panel>>>>>) {
    if slot.borrow().is_none() {
        let panel = Rc::new(std::cell::RefCell::new(build(app)));
        connect(&panel);
        start_file_index(&panel);
        *slot.borrow_mut() = Some(panel.clone());
        refresh(&panel);
        show_panel(&panel.borrow());
        return;
    }
    let panel = slot.borrow().as_ref().unwrap().clone();
    if panel.borrow().window.is_visible() {
        hide_panel(&panel.borrow());
    } else {
        refresh(&panel);
        show_panel(&panel.borrow());
    }
}

fn build(app: &Application) -> Panel {
    let colors = palette();
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Spotlight")
        .decorated(false)
        .resizable(false)
        .default_width(window_width())
        .build();
    window.set_widget_name("spotlight");
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_keep_above(true);
    window.set_type_hint(gdk::WindowTypeHint::Utility);
    enable_transparency(&window);
    window.connect_screen_changed(|window, _| enable_transparency(window));
    window.connect_size_allocate(|window, _| center(window));
    let fill = colors.fill;
    let border = colors.border;
    window.connect_draw(move |widget, context| {
        paint_card(widget, context, fill, border);
        glib::Propagation::Proceed
    });

    let provider = gtk::CssProvider::new();
    let style = stylesheet(&colors);
    let _ = provider.load_from_data(style.as_bytes());
    if let Some(screen) = gtk::prelude::WidgetExt::screen(&window) {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
    }

    let root = Box::new(Orientation::Vertical, 0);
    root.set_widget_name("root");
    root.set_margin_top(PAD);
    root.set_margin_bottom(PAD);
    root.set_margin_start(PAD);
    root.set_margin_end(PAD);
    let field = Box::new(Orientation::Horizontal, 10);
    field.set_widget_name("field");
    field.set_margin_top(16);
    field.set_margin_bottom(8);
    field.set_margin_start(16);
    field.set_margin_end(16);
    let search_icon = Image::from_icon_name(Some("edit-find-symbolic"), IconSize::Button);
    search_icon.set_widget_name("search-icon");
    search_icon.set_pixel_size(18);
    search_icon.set_valign(Align::Center);
    let query = Overlay::new();
    query.set_hexpand(true);
    query.set_valign(Align::Center);
    let entry = Entry::new();
    entry.set_widget_name("query");
    entry.set_has_frame(false);
    entry.set_valign(Align::Center);
    let hint = Label::new(Some("Search applications, settings and files"));
    hint.set_widget_name("hint");
    hint.set_halign(Align::Start);
    hint.set_valign(Align::Center);
    hint.set_ellipsize(EllipsizeMode::End);
    hint.set_sensitive(false);
    query.add(&entry);
    query.add_overlay(&hint);
    query.set_overlay_pass_through(&hint, true);
    field.add(&search_icon);
    field.add(&query);
    let separator = Separator::new(Orientation::Horizontal);
    let empty = Label::new(Some("No results"));
    empty.set_widget_name("empty");
    empty.set_halign(Align::Start);
    empty.set_xalign(0.0);
    empty.hide();
    let list = ListBox::new();
    list.set_widget_name("results");
    list.set_selection_mode(SelectionMode::Single);
    list.set_activate_on_single_click(true);
    root.add(&field);
    root.add(&separator);
    root.add(&empty);
    root.add(&list);
    window.add(&root);

    let apps = load_applications();
    Panel {
        window,
        entry,
        hint,
        empty,
        list,
        apps,
        files: Vec::new(),
        results: Vec::new(),
        seen_focus: Cell::new(false),
    }
}

fn window_width() -> i32 {
    CARD_WIDTH + PAD * 2
}

fn rounded_rect(context: &cairo::Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    let radius = radius.min(width / 2.0).min(height / 2.0).max(0.0);
    context.new_sub_path();
    context.arc(
        x + width - radius,
        y + radius,
        radius,
        -std::f64::consts::FRAC_PI_2,
        0.0,
    );
    context.arc(
        x + width - radius,
        y + height - radius,
        radius,
        0.0,
        std::f64::consts::FRAC_PI_2,
    );
    context.arc(
        x + radius,
        y + height - radius,
        radius,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    context.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        3.0 * std::f64::consts::FRAC_PI_2,
    );
    context.close_path();
}

fn paint_card(
    widget: &ApplicationWindow,
    context: &cairo::Context,
    fill: (f64, f64, f64),
    border: (f64, f64, f64, f64),
) {
    let width = f64::from(widget.allocated_width());
    let height = f64::from(widget.allocated_height());
    context.set_operator(cairo::Operator::Source);
    context.set_source_rgba(0.0, 0.0, 0.0, 0.0);
    let _ = context.paint();
    context.set_operator(cairo::Operator::Over);

    let pad = f64::from(PAD);
    let card_width = (width - pad * 2.0).max(1.0);
    let card_height = (height - pad * 2.0).max(1.0);
    for step in (1..=6).rev() {
        let spread = f64::from(step) * 3.0;
        let alpha = 0.045 * (7.0 - f64::from(step)) / 6.0;
        rounded_rect(
            context,
            pad - spread,
            pad - spread * 0.35,
            card_width + spread * 2.0,
            card_height + spread * 2.0,
            RADIUS + spread * 0.6,
        );
        context.set_source_rgba(0.0, 0.0, 0.0, alpha);
        let _ = context.fill();
    }

    rounded_rect(
        context,
        pad + 0.5,
        pad + 0.5,
        card_width - 1.0,
        card_height - 1.0,
        RADIUS,
    );
    context.set_source_rgb(fill.0, fill.1, fill.2);
    let _ = context.fill_preserve();
    context.set_source_rgba(border.0, border.1, border.2, border.3);
    context.set_line_width(1.0);
    let _ = context.stroke();
}

fn connect(panel: &Rc<std::cell::RefCell<Panel>>) {
    let panel_changed = panel.clone();
    panel
        .borrow()
        .entry
        .connect_changed(move |_| refresh(&panel_changed));

    let panel_keys = panel.clone();
    panel
        .borrow()
        .entry
        .connect_key_press_event(move |_, event| {
            let key = event.keyval();
            if key == keys::Escape {
                hide_panel(&panel_keys.borrow());
                return glib::Propagation::Stop;
            }
            if key == keys::Return || key == keys::KP_Enter {
                open_selected(&panel_keys);
                return glib::Propagation::Stop;
            }
            if key == keys::Up {
                nudge(&panel_keys.borrow().list, -1);
                return glib::Propagation::Stop;
            }
            if key == keys::Down {
                nudge(&panel_keys.borrow().list, 1);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

    let panel_row = panel.clone();
    panel
        .borrow()
        .list
        .connect_row_activated(move |_, _| open_selected(&panel_row));

    let panel_focus = panel.clone();
    panel.borrow().window.connect_focus_in_event(move |_, _| {
        panel_focus.borrow().seen_focus.set(true);
        glib::Propagation::Proceed
    });
    let panel_blur = panel.clone();
    panel.borrow().window.connect_focus_out_event(move |_, _| {
        if panel_blur.borrow().seen_focus.get() {
            hide_panel(&panel_blur.borrow());
        }
        glib::Propagation::Proceed
    });
    panel.borrow().window.connect_delete_event(|window, _| {
        window.hide();
        glib::Propagation::Stop
    });
}

#[allow(deprecated)]
fn start_file_index(panel: &Rc<std::cell::RefCell<Panel>>) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
    std::thread::spawn(move || {
        let _ = sender.send(walk_home(&home, 4, 20_000));
    });
    let panel = panel.clone();
    receiver.attach(None, move |files| {
        panel.borrow_mut().files = files;
        if panel.borrow().window.is_visible() {
            refresh(&panel);
        }
        glib::ControlFlow::Break
    });
}

fn refresh(panel: &std::cell::RefCell<Panel>) {
    let results = {
        let panel = panel.borrow();
        search(&panel.apps, &panel.files, panel.entry.text().as_str())
    };
    let count = results.len();
    let typed = !panel.borrow().entry.text().is_empty();
    {
        let mut panel = panel.borrow_mut();
        panel.results = results;
        rebuild(&panel.list, &panel.results);
        panel
            .window
            .resize(window_width(), panel_height(count, typed));
        panel.hint.set_visible(!typed);
        panel.empty.set_visible(typed && count == 0);
        panel.list.set_visible(count > 0);
    }
    center(&panel.borrow().window);
}

fn rebuild(list: &ListBox, results: &[Scored]) {
    for child in list.children() {
        list.remove(&child);
    }
    for result in results {
        list.add(&result_row(result));
    }
    list.show_all();
    if results.is_empty() {
        list.unselect_all();
    } else if let Some(row) = list.row_at_index(0) {
        list.select_row(Some(&row));
    }
}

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

// Logos from https://dashboardicons.com. Grok's mark is black or white, so the
// row uses the one that stays visible on the current card.
fn site_asset(name: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match (name, prefers_dark()) {
        ("google", _) => ("google", include_bytes!("../data/sites/google.png")),
        ("google-gemini", _) => (
            "google-gemini",
            include_bytes!("../data/sites/google-gemini.png"),
        ),
        ("chatgpt", _) => ("chatgpt", include_bytes!("../data/sites/chatgpt.png")),
        ("claude-ai", _) => ("claude-ai", include_bytes!("../data/sites/claude-ai.png")),
        ("deepseek", _) => ("deepseek", include_bytes!("../data/sites/deepseek.png")),
        ("qwen", _) => ("qwen", include_bytes!("../data/sites/qwen.png")),
        ("grok", true) => ("grok-dark", include_bytes!("../data/sites/grok-dark.png")),
        ("grok", false) => ("grok", include_bytes!("../data/sites/grok.png")),
        _ => return None,
    })
}

fn site_pixbuf(name: &str) -> Option<Pixbuf> {
    let (key, bytes) = site_asset(name)?;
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

fn result_row(result: &Scored) -> ListBoxRow {
    let row = ListBoxRow::new();
    let outer = Box::new(Orientation::Horizontal, 12);
    outer.set_vexpand(true);
    outer.set_valign(Align::Center);
    outer.set_margin_start(10);
    outer.set_margin_end(12);
    let image = if let Some(name) = result.entry.icon.strip_prefix("site:") {
        let image = Image::new();
        if let Some(pixbuf) = site_pixbuf(name) {
            image.set_from_pixbuf(Some(&pixbuf));
        } else {
            image.set_from_icon_name(Some("web-browser"), IconSize::Dnd);
            image.set_pixel_size(26);
        }
        image
    } else if result.entry.icon.contains('/') {
        let image = Image::from_file(&result.entry.icon);
        image.set_pixel_size(26);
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
    let title = Label::new(Some(&result.entry.title));
    title.set_halign(Align::Start);
    title.set_ellipsize(EllipsizeMode::End);
    title.style_context().add_class("title");
    text.add(&title);
    let detail_text = if result.entry.detail.is_empty() {
        kind_name(result.entry.kind, result.entry.directory).to_string()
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
    row.add(&outer);
    row
}

fn kind_name(kind: Kind, directory: bool) -> &'static str {
    match kind {
        Kind::Application => "Application",
        Kind::Settings => "Settings",
        Kind::File if directory => "Folder",
        Kind::File => "File",
        Kind::Calculator => "Calculator",
        Kind::Converter => "Converter",
        Kind::Web => "Web",
    }
}

fn panel_height(rows: usize, typed: bool) -> i32 {
    let body = if rows == 0 && typed {
        118
    } else {
        86 + rows as i32 * 50
    };
    body + PAD * 2
}

fn show_panel(panel: &Panel) {
    panel.seen_focus.set(false);
    panel.window.show_all();
    let typed = !panel.entry.text().is_empty();
    let has_rows = !panel.results.is_empty();
    panel.hint.set_visible(!typed);
    panel.empty.set_visible(typed && !has_rows);
    panel.list.set_visible(has_rows);
    panel.window.present();
    panel.entry.grab_focus();
    panel.entry.select_region(0, -1);
    center(&panel.window);
}

fn hide_panel(panel: &Panel) {
    panel.seen_focus.set(false);
    panel.window.hide();
}

fn open_selected(panel: &std::cell::RefCell<Panel>) {
    let index = panel
        .borrow()
        .list
        .selected_row()
        .map(|row| row.index())
        .unwrap_or(-1);
    if index < 0 {
        return;
    }
    let entry = panel
        .borrow()
        .results
        .get(index as usize)
        .map(|scored| scored.entry.clone());
    let Some(entry) = entry else {
        return;
    };
    if open_entry(&entry) {
        hide_panel(&panel.borrow());
    }
}

fn open_entry(entry: &spotlight::Entry) -> bool {
    match entry.action {
        Action::Copy => {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&entry.target);
            true
        }
        Action::OpenUrl => {
            gio::AppInfo::launch_default_for_uri(&entry.target, None::<&gio::AppLaunchContext>)
                .is_ok()
        }
        Action::OpenPath => {
            let Ok(uri) = glib::filename_to_uri(&entry.target, None) else {
                return false;
            };
            gio::AppInfo::launch_default_for_uri(uri.as_str(), None::<&gio::AppLaunchContext>)
                .is_ok()
        }
        Action::Launch => {
            let Some(info) = gio::DesktopAppInfo::new(&entry.target) else {
                return false;
            };
            info.launch(&[], None::<&gio::AppLaunchContext>).is_ok()
        }
    }
}

fn nudge(list: &ListBox, delta: i32) {
    let count = list.children().len() as i32;
    if count == 0 {
        return;
    }
    let current = list.selected_row().map(|row| row.index()).unwrap_or(0);
    let next = (current + delta).clamp(0, count - 1);
    if let Some(row) = list.row_at_index(next) {
        list.select_row(Some(&row));
    }
}

fn center(window: &ApplicationWindow) {
    let Some(gdk_window) = window.window() else {
        return;
    };
    let Some(monitor) = window.display().monitor_at_window(&gdk_window) else {
        return;
    };
    let geometry = monitor.geometry();
    let width = window.allocated_width();
    let height = window.allocated_height();
    if width <= 1 || height <= 1 {
        return;
    }
    let x = geometry.x() + (geometry.width() - width) / 2;
    let y = geometry.y() + (geometry.height() - height) / 2;
    window.move_(x, y);
}

fn enable_transparency(window: &ApplicationWindow) {
    if let Some(visual) =
        gtk::prelude::WidgetExt::screen(window).and_then(|screen| screen.rgba_visual())
    {
        window.set_visual(Some(&visual));
    }
    window.set_app_paintable(true);
}

fn load_applications() -> Vec<spotlight::Entry> {
    let mut apps = Vec::new();
    for info in gio::AppInfo::all() {
        if !info.should_show() {
            continue;
        }
        let Some(id) = info.id() else {
            continue;
        };
        if id == "spotlight.desktop" {
            continue;
        }
        let title = info.name().to_string();
        if title.is_empty() {
            continue;
        }
        let desktop = info.clone().downcast::<gio::DesktopAppInfo>().ok();
        let keywords = desktop
            .as_ref()
            .map(|item| {
                item.keywords()
                    .iter()
                    .map(|word| word.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let categories = desktop
            .as_ref()
            .and_then(|item| item.categories())
            .map(|text| text.to_string())
            .unwrap_or_default();
        let settings = categories.split(';').any(|part| part.contains("Settings"));
        apps.push(spotlight::Entry {
            title,
            keywords,
            detail: info
                .description()
                .map(|text| text.to_string())
                .unwrap_or_default(),
            icon: icon_name(info.icon()),
            kind: if settings {
                Kind::Settings
            } else {
                Kind::Application
            },
            action: Action::Launch,
            target: id.to_string(),
            directory: false,
        });
    }
    apps.sort_by(|left, right| left.title.to_lowercase().cmp(&right.title.to_lowercase()));
    apps
}

fn icon_name(icon: Option<gio::Icon>) -> String {
    let Some(icon) = icon else {
        return "application-x-executable".to_string();
    };
    if let Some(themed) = icon.downcast_ref::<gio::ThemedIcon>() {
        if let Some(name) = themed.names().into_iter().next() {
            return name.to_string();
        }
    }
    if let Some(file) = icon.downcast_ref::<gio::FileIcon>() {
        if let Some(path) = file.file().path() {
            return path.to_string_lossy().into_owned();
        }
    }
    "application-x-executable".to_string()
}
