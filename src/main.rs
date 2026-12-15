mod portal;
mod preferences;
mod recents;

use preferences::Preferences;
use recents::Recents;
use spotlight::{
    actions, clipboard::ClipboardHistory, history, history_bridge, indexer, parse_mode, plugins,
    preview, refresh_currency_rates_sync, search_prepared, sort_and_limit, Action, CalcContext,
    Entry as SpotEntry, IndexedFile, Kind, MediaKind, PreparedEntry, QueryMode, Scored,
    RESULT_LIMIT,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gdk::keys::constants as keys;
use gdk_pixbuf::Pixbuf;
use gio::prelude::*;
use gtk::prelude::*;
use gtk::{
    Align, Application, ApplicationWindow, Box, Entry, IconSize, Image, Label, ListBox, ListBoxRow,
    Orientation, Overlay, SelectionMode, Separator,
};
use pango::EllipsizeMode;

const CARD_WIDTH: i32 = 680;
const PREVIEW_PANE_WIDTH: i32 = 316;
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
    preview_bg: &'static str,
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
            preview_bg: "rgba(255, 255, 255, 0.045)",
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
            preview_bg: "rgba(0, 0, 0, 0.04)",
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
        #spotlight, #root, #field, #results, #results row, #query, #hint, #empty, #body, #preview-box {{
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
        separator.vertical {{
            min-width: 1px;
            min-height: 0;
            margin: 4px 10px 12px 6px;
        }}
        #empty {{
            color: {detail};
            font-size: 13px;
            margin: 4px 20px 10px 20px;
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
        #preview-frame {{
            background-color: {preview_bg};
            border-radius: 12px;
            padding: 8px;
        }}
        #preview-title {{
            color: {title};
            font-size: 13px;
            font-weight: 600;
        }}
        #preview-meta {{
            color: {detail};
            font-size: 11.5px;
        }}
        #mode-pill {{
            color: {detail};
            font-size: 11px;
            padding: 2px 8px;
            border-radius: 6px;
            background-color: {preview_bg};
        }}
        "#,
        title = palette.title,
        caret = palette.caret,
        detail = palette.detail,
        line = palette.line,
        hover = palette.hover,
        selected = palette.selected,
        preview_bg = palette.preview_bg,
    )
}

struct AsyncQueryState<T> {
    generation: Arc<AtomicU64>,
    sender: Option<mpsc::Sender<(u64, String)>>,
    last_query: Option<String>,
    hits: Vec<T>,
}

impl<T> Default for AsyncQueryState<T> {
    fn default() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            sender: None,
            last_query: None,
            hits: Vec::new(),
        }
    }
}

impl<T> AsyncQueryState<T> {
    fn clear(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.last_query = None;
        self.hits.clear();
    }

    fn request(&mut self, query: String) {
        self.hits.clear();
        self.last_query = Some(query.clone());
        let gen = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(sender) = &self.sender {
            let _ = sender.send((gen, query));
        }
    }
}

struct Panel {
    window: ApplicationWindow,
    entry: Entry,
    hint: Label,
    mode_pill: Label,
    empty: Label,
    list: ListBox,
    preview_sep: Separator,
    preview_box: Box,
    preview_image: Image,
    preview_title: Label,
    preview_meta: Label,
    preview_ctrl: preview::PreviewController,
    apps: Vec<SpotEntry>,
    prepared_apps: Vec<PreparedEntry>,
    vscode_recents: Vec<PreparedEntry>,
    user_plugins: Vec<plugins::UserPluginSpec>,
    files: Vec<IndexedFile>,
    results: Vec<Scored>,
    options: gtk::Box,
    plugins_box: gtk::Box,
    history_check: gtk::CheckButton,
    history_bridge_help: Label,
    recents_check: gtk::CheckButton,
    lite_check: gtk::CheckButton,
    preference_error: Label,
    prefs: Preferences,
    recents: Recents,
    history: HistoryState,
    fts: AsyncQueryState<IndexedFile>,
    providers: Vec<plugins::SearchProviderSpec>,
    plugin_registry: plugins::PluginRegistry,
    plugin_async: AsyncQueryState<plugins::PluginHit>,
    calc: CalcContext,
    calc_notice: Option<String>,
    clipboard: Rc<RefCell<ClipboardHistory>>,
    action_context: Option<SpotEntry>,
    saved_query: Option<String>,
    index_cancel: Arc<AtomicBool>,
    file_monitors: Vec<gio::FileMonitor>,
    plugin_monitors: Vec<gio::FileMonitor>,
    seen_focus: Cell<bool>,
}

fn main() {
    if let Some(status) = history_bridge::run_cli() {
        std::process::exit(status);
    }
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
        start_file_monitors(&panel);
        *slot.borrow_mut() = Some(panel.clone());
        show_panel(&panel.borrow());
        refresh_on_show(&panel);
        return;
    }
    let panel = slot.borrow().as_ref().unwrap().clone();
    if panel.borrow().window.is_visible() {
        hide_panel(&panel);
    } else {
        show_panel(&panel.borrow());
        refresh_on_show(&panel);
    }
}

fn build(app: &Application) -> Panel {
    let colors = palette();
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Spotlight")
        .decorated(false)
        .resizable(true)
        .default_width(window_width(false))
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
    let hint = Label::new(Some("Buscar apps, arquivos, > ações, = cálculos"));
    hint.set_widget_name("hint");
    hint.set_halign(Align::Start);
    hint.set_valign(Align::Center);
    hint.set_ellipsize(EllipsizeMode::End);
    hint.set_sensitive(false);
    query.add(&entry);
    query.add_overlay(&hint);
    query.set_overlay_pass_through(&hint, true);

    let mode_pill = Label::new(None);
    mode_pill.set_widget_name("mode-pill");
    mode_pill.set_valign(Align::Center);
    mode_pill.set_no_show_all(true);

    field.add(&search_icon);
    field.add(&query);
    field.add(&mode_pill);
    let gear = gtk::ToggleButton::new();
    gear.set_image(Some(&Image::from_icon_name(
        Some("emblem-system-symbolic"),
        IconSize::Button,
    )));
    gear.set_relief(gtk::ReliefStyle::None);
    gear.set_tooltip_text(Some("Configurações do Spotlight"));
    gear.set_focus_on_click(false);
    field.add(&gear);

    let prefs = Preferences::load();
    let options = Box::new(Orientation::Vertical, 4);
    options.set_no_show_all(true);
    options.set_margin_start(20);
    options.set_margin_bottom(8);
    let history_check = gtk::CheckButton::with_label("Buscar no histórico do navegador");
    history_check.set_active(prefs.history);
    let history_bridge_help = Label::new(None);
    history_bridge_help.set_xalign(0.0);
    history_bridge_help.set_line_wrap(true);
    history_bridge_help.set_max_width_chars(72);
    history_bridge_help.set_no_show_all(true);
    history_bridge_help.set_widget_name("history-extension-notice");
    let recents_check = gtk::CheckButton::with_label("Mostrar apps recentes");
    recents_check.set_active(prefs.recents);
    let lite_check = gtk::CheckButton::with_label("Spotlight Lite (economia máxima de CPU/RAM)");
    lite_check.set_active(prefs.lite_mode);
    let plugins_box = Box::new(Orientation::Vertical, 2);
    plugins_box.set_no_show_all(true);
    let preference_error = Label::new(None);
    preference_error.set_halign(Align::Start);
    preference_error.set_no_show_all(true);
    options.add(&history_check);
    options.add(&history_bridge_help);
    options.add(&recents_check);
    options.add(&lite_check);
    options.add(&plugins_box);
    options.add(&preference_error);
    history_check.show();
    recents_check.show();
    lite_check.show();
    let options_for_gear = options.clone();
    let window_for_gear = window.clone();
    gear.connect_toggled(move |gear| {
        options_for_gear.set_visible(gear.is_active());
        window_for_gear.resize(window_width(false), 1);
    });

    let separator = Separator::new(Orientation::Horizontal);
    let empty = Label::new(Some("No results"));
    empty.set_widget_name("empty");
    empty.set_halign(Align::Start);
    empty.set_xalign(0.0);
    empty.set_line_wrap(true);
    empty.set_max_width_chars(75);
    empty.hide();

    let body = Box::new(Orientation::Horizontal, 0);
    body.set_widget_name("body");
    let list = ListBox::new();
    list.set_widget_name("results");
    list.set_selection_mode(SelectionMode::Single);
    list.set_activate_on_single_click(true);
    list.set_size_request(CARD_WIDTH - 12, -1);
    list.set_hexpand(true);

    let preview_sep = Separator::new(Orientation::Vertical);
    preview_sep.set_no_show_all(true);
    let preview_box = Box::new(Orientation::Vertical, 8);
    preview_box.set_widget_name("preview-box");
    preview_box.set_no_show_all(true);
    preview_box.set_width_request(PREVIEW_PANE_WIDTH - 16);
    preview_box.set_margin_end(14);
    preview_box.set_margin_bottom(12);
    preview_box.set_valign(Align::Start);

    let preview_frame = Box::new(Orientation::Vertical, 0);
    preview_frame.set_widget_name("preview-frame");
    preview_frame.set_valign(Align::Center);
    preview_frame.set_halign(Align::Center);
    preview_frame.set_size_request(preview::PREVIEW_WIDTH + 16, preview::PREVIEW_HEIGHT + 16);
    let preview_image = Image::new();
    preview_image.set_halign(Align::Center);
    preview_image.set_valign(Align::Center);
    preview_frame.add(&preview_image);
    preview_frame.show_all();

    let preview_title = Label::new(None);
    preview_title.set_widget_name("preview-title");
    preview_title.set_halign(Align::Start);
    preview_title.set_ellipsize(EllipsizeMode::Middle);
    preview_title.set_max_width_chars(34);
    preview_title.show();

    let preview_meta = Label::new(None);
    preview_meta.set_widget_name("preview-meta");
    preview_meta.set_halign(Align::Start);
    preview_meta.set_ellipsize(EllipsizeMode::End);
    preview_meta.set_max_width_chars(36);
    preview_meta.show();

    preview_box.add(&preview_frame);
    preview_box.add(&preview_title);
    preview_box.add(&preview_meta);

    let preview_ctrl = preview::PreviewController::new(preview_image.clone(), preview_meta.clone());

    body.add(&list);
    body.add(&preview_sep);
    body.add(&preview_box);

    root.add(&field);
    root.add(&options);
    root.add(&separator);
    root.add(&empty);
    root.add(&body);
    window.add(&root);

    let apps = load_applications();
    let prepared_apps: Vec<PreparedEntry> = apps.iter().cloned().map(PreparedEntry::from_entry).collect();
    let vscode_recents = if prefs.lite_mode {
        Vec::new()
    } else {
        plugins::load_vscode_recents()
            .into_iter()
            .map(PreparedEntry::from_entry)
            .collect()
    };
    let user_plugins = plugins::load_user_plugins();
    let providers = if prefs.lite_mode {
        Vec::new()
    } else {
        plugins::discover_search_providers()
    };
    let plugin_registry = if prefs.lite_mode {
        plugins::PluginRegistry::default()
    } else {
        let reg = plugins::PluginRegistry::load();
        reg.set_disabled_plugins(&prefs.disabled_plugins);
        reg.warm_autostart_plugins();
        reg
    };

    let recents = Recents::load(prefs.recents);
    Panel {
        window,
        entry,
        hint,
        mode_pill,
        empty,
        list,
        preview_sep,
        preview_box,
        preview_image,
        preview_title,
        preview_meta,
        preview_ctrl,
        apps,
        prepared_apps,
        vscode_recents,
        user_plugins,
        files: Vec::new(),
        results: Vec::new(),
        options,
        plugins_box,
        history_check,
        history_bridge_help,
        recents_check,
        lite_check,
        preference_error,
        prefs,
        recents,
        history: HistoryState::default(),
        fts: AsyncQueryState::default(),
        providers,
        plugin_registry,
        plugin_async: AsyncQueryState::default(),
        calc: CalcContext::with_cached_rates(),
        calc_notice: None,
        clipboard: Rc::new(RefCell::new(ClipboardHistory::default())),
        action_context: None,
        saved_query: None,
        index_cancel: Arc::new(AtomicBool::new(false)),
        file_monitors: Vec::new(),
        plugin_monitors: Vec::new(),
        seen_focus: Cell::new(false),
    }
}

fn window_width(with_preview: bool) -> i32 {
    let base = CARD_WIDTH + PAD * 2;
    if with_preview {
        base + PREVIEW_PANE_WIDTH
    } else {
        base
    }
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

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn connect(panel: &Rc<RefCell<Panel>>) {
    connect_history_worker(panel);
    connect_fts_worker(panel);
    connect_plugin_worker(panel);
    connect_clipboard_listener(panel);
    start_plugin_monitors(panel);
    rebuild_plugin_toggles(panel);

    let monitor = gio::AppInfoMonitor::get();
    let weak = Rc::downgrade(panel);
    monitor.connect_changed(move |_| {
        if let Some(panel) = weak.upgrade() {
            {
                let mut state = panel.borrow_mut();
                state.history.sources = history_sources();
                state.apps = load_applications();
                state.prepared_apps = state
                    .apps
                    .iter()
                    .cloned()
                    .map(PreparedEntry::from_entry)
                    .collect();
            }
            if panel.borrow().window.is_visible() {
                sync_history(&panel);
                refresh(&panel);
            }
        }
    });
    panel.borrow().window.connect_destroy(move |_| {
        let _ = &monitor;
    });

    let history_check = panel.borrow().history_check.clone();
    let recents_check = panel.borrow().recents_check.clone();
    let lite_check = panel.borrow().lite_check.clone();
    let panel_check = Rc::downgrade(panel);
    history_check.connect_toggled(move |check| {
        let Some(panel) = panel_check.upgrade() else {
            return;
        };
        {
            let mut state = panel.borrow_mut();
            state.prefs.history = check.is_active();
            state.history.clear();
            let result = state.prefs.save();
            pref_result(&state, result);
        }
        sync_history(&panel);
        refresh(&panel);
    });
    let panel_check = Rc::downgrade(panel);
    recents_check.connect_toggled(move |check| {
        let Some(panel) = panel_check.upgrade() else {
            return;
        };
        {
            let mut state = panel.borrow_mut();
            state.prefs.recents = check.is_active();
            let recent_result = state.recents.set_enabled(check.is_active());
            let result = state.prefs.save().and(recent_result);
            pref_result(&state, result);
        }
        refresh(&panel);
    });
    let panel_check = Rc::downgrade(panel);
    lite_check.connect_toggled(move |check| {
        let Some(panel) = panel_check.upgrade() else {
            return;
        };
        {
            let mut state = panel.borrow_mut();
            state.prefs.lite_mode = check.is_active();
            state.index_cancel.store(true, Ordering::Relaxed);
            state.file_monitors.clear();
            state.plugin_monitors.clear();
            state.fts.clear();
            state.plugin_async.clear();
            if check.is_active() {
                state.vscode_recents.clear();
                state.providers.clear();
                state.plugin_registry.clear();
            } else {
                state.vscode_recents = plugins::load_vscode_recents()
                    .into_iter()
                    .map(PreparedEntry::from_entry)
                    .collect();
                state.providers = plugins::discover_search_providers();
                state.plugin_registry.reload();
                let disabled = state.prefs.disabled_plugins.clone();
                state.plugin_registry.set_disabled_plugins(&disabled);
                state.plugin_registry.warm_autostart_plugins();
            }
            let result = state.prefs.save();
            pref_result(&state, result);
        }
        start_file_index(&panel);
        start_file_monitors(&panel);
        start_plugin_monitors(&panel);
        rebuild_plugin_toggles(&panel);
        refresh(&panel);
    });

    let panel_changed = panel.clone();
    panel.borrow().entry.connect_changed(move |_| {
        sync_history(&panel_changed);
        sync_async_queries(&panel_changed);
        refresh(&panel_changed);
    });

    let panel_sel = panel.clone();
    panel.borrow().list.connect_row_selected(move |_, row| {
        update_preview_for_row(&panel_sel, row.map(|r| r.index()));
    });

    let panel_keys = panel.clone();
    panel
        .borrow()
        .entry
        .connect_key_press_event(move |_, event| {
            let key = event.keyval();
            if key == keys::Escape {
                if exit_action_mode(&panel_keys) {
                    return glib::Propagation::Stop;
                }
                hide_panel(&panel_keys);
                return glib::Propagation::Stop;
            }
            if key == keys::Tab || (key == keys::Return && event.state().contains(gdk::ModifierType::CONTROL_MASK)) {
                if toggle_action_mode(&panel_keys) {
                    return glib::Propagation::Stop;
                }
            }
            if key == keys::Left && event.state().contains(gdk::ModifierType::MOD1_MASK) {
                if exit_action_mode(&panel_keys) {
                    return glib::Propagation::Stop;
                }
                if step_history(&panel_keys, false) {
                    return glib::Propagation::Stop;
                }
            }
            if key == keys::F5 && retry_history(&panel_keys) {
                return glib::Propagation::Stop;
            }
            if key == keys::Return || key == keys::KP_Enter {
                open_selected(&panel_keys);
                return glib::Propagation::Stop;
            }
            if key == keys::Up {
                nudge_panel(&panel_keys, -1);
                return glib::Propagation::Stop;
            }
            if key == keys::Down {
                nudge_panel(&panel_keys, 1);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

    let panel_row = panel.clone();
    panel
        .borrow()
        .list
        .connect_row_activated(move |_, row| activate_row(&panel_row, row.index()));

    let panel_focus = panel.clone();
    panel.borrow().window.connect_focus_in_event(move |_, _| {
        panel_focus.borrow().seen_focus.set(true);
        glib::Propagation::Proceed
    });
    let panel_blur = panel.clone();
    panel.borrow().window.connect_focus_out_event(move |_, _| {
        if panel_blur.borrow().seen_focus.get() {
            hide_panel(&panel_blur);
        }
        glib::Propagation::Proceed
    });
    let weak = Rc::downgrade(panel);
    panel.borrow().window.connect_delete_event(move |_, _| {
        if let Some(panel) = weak.upgrade() {
            hide_panel(&panel);
        }
        glib::Propagation::Stop
    });
}

fn connect_clipboard_listener(panel: &Rc<RefCell<Panel>>) {
    let cb = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
    let weak = Rc::downgrade(panel);
    if let Some(initial) = cb.wait_for_text() {
        panel
            .borrow()
            .clipboard
            .borrow_mut()
            .push(initial.as_str(), now_unix_secs());
    }
    cb.connect_local("owner-change", false, move |values| {
        if let Some(panel) = weak.upgrade() {
            if let Ok(clipboard) = values[0].get::<gtk::Clipboard>() {
                let store = panel.borrow().clipboard.clone();
                clipboard.request_text(move |_, text| {
                    if let Some(text) = text {
                        store.borrow_mut().push(text, now_unix_secs());
                    }
                });
            }
        }
        None
    });
}

fn exit_action_mode(panel: &RefCell<Panel>) -> bool {
    let restore = {
        let mut state = panel.borrow_mut();
        if state.action_context.is_none() {
            return false;
        }
        state.action_context = None;
        let query = state.saved_query.take().unwrap_or_default();
        let entry = state.entry.clone();
        Some((entry, query))
    };
    if let Some((entry, query)) = restore {
        entry.set_text(&query);
        entry.set_position(-1);
        refresh(panel);
    }
    true
}

fn toggle_action_mode(panel: &RefCell<Panel>) -> bool {
    if exit_action_mode(panel) {
        return true;
    }
    let enter = {
        let mut state = panel.borrow_mut();
        let idx = state.list.selected_row().map(|r| r.index()).unwrap_or(0);
        let selected = usize::try_from(idx)
            .ok()
            .and_then(|i| state.results.get(i))
            .map(|s| s.entry.clone());
        let Some(entry) = selected else {
            return false;
        };
        if !matches!(
            entry.kind,
            Kind::File | Kind::Application | Kind::Settings | Kind::Web | Kind::History
        ) && !(entry.kind == Kind::Plugin && !entry.plugin_actions.is_empty())
        {
            return false;
        }
        state.saved_query = Some(state.entry.text().to_string());
        state.action_context = Some(entry);
        state.entry.clone()
    };
    enter.set_text("");
    refresh(panel);
    true
}

#[allow(deprecated)]
fn start_file_index(panel: &Rc<std::cell::RefCell<Panel>>) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let lite = panel.borrow().prefs.lite_mode;
    let cancel = Arc::new(AtomicBool::new(false));
    panel.borrow_mut().index_cancel = cancel.clone();

    let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT_IDLE);
    if lite {
        std::thread::spawn(move || {
            indexer::lower_background_priority();
            let _ = sender.send(spotlight::walk_home(&home, 2, 2_000));
        });
    } else {
        let db_path = indexer::default_db_path();
        indexer::start_background_indexer(db_path, home, cancel, move |files| {
            let _ = sender.send(files);
        });
    }

    let weak = Rc::downgrade(panel);
    receiver.attach(None, move |files| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        panel.borrow_mut().files = files;
        if panel.borrow().window.is_visible() {
            refresh(&panel);
        }
        glib::ControlFlow::Continue
    });
}

fn start_file_monitors(panel: &Rc<RefCell<Panel>>) {
    let mut state = panel.borrow_mut();
    state.file_monitors.clear();
    if state.prefs.lite_mode {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let mut dirs = indexer::priority_roots(&home);
    dirs.push(home);

    let db_path = indexer::default_db_path();
    let weak = Rc::downgrade(panel);
    for dir in dirs {
        let gfile = gio::File::for_path(&dir);
        let Ok(monitor) =
            gfile.monitor_directory(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>)
        else {
            continue;
        };
        let db = db_path.clone();
        let weak_p = weak.clone();
        monitor.connect_changed(move |_, file, _, event| {
            let Some(path) = file.path() else { return };
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') {
                return;
            }
            let removed = matches!(
                event,
                gio::FileMonitorEvent::Deleted | gio::FileMonitorEvent::MovedOut
            );
            let db_bg = db.clone();
            let path_bg = path.clone();
            std::thread::spawn(move || {
                if let Ok(conn) = indexer::open_db(&db_bg) {
                    if removed {
                        let _ = indexer::remove_path(&conn, &path_bg);
                    } else {
                        let xbel = HashMap::new();
                        let _ = indexer::upsert_path(&conn, &path_bg, &xbel, true);
                    }
                }
            });
            if let Some(panel) = weak_p.upgrade() {
                let mut st = panel.borrow_mut();
                let p_str = path.to_string_lossy().into_owned();
                if removed {
                    st.files.retain(|f| f.path != p_str);
                } else if !st.files.iter().any(|f| f.path == p_str) {
                    let is_dir = path.is_dir();
                    st.files
                        .insert(0, IndexedFile::basic(name.to_string(), p_str, is_dir));
                }
            }
        });
        state.file_monitors.push(monitor);
    }
}

fn start_plugin_monitors(panel: &Rc<RefCell<Panel>>) {
    let mut state = panel.borrow_mut();
    state.plugin_monitors.clear();
    if state.prefs.lite_mode {
        return;
    }
    let weak = Rc::downgrade(panel);
    for dir in plugins::plugin_manifest_dirs() {
        let gfile = gio::File::for_path(&dir);
        let Ok(monitor) =
            gfile.monitor_directory(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>)
        else {
            continue;
        };
        let weak_p = weak.clone();
        monitor.connect_changed(move |_, file, _, _| {
            let is_json = file
                .path()
                .is_none_or(|p| p.extension().and_then(|e| e.to_str()) == Some("json"));
            if !is_json {
                return;
            }
            if let Some(panel) = weak_p.upgrade() {
                {
                    let mut st = panel.borrow_mut();
                    if st.prefs.lite_mode {
                        return;
                    }
                    st.plugin_registry.reload();
                    let disabled = st.prefs.disabled_plugins.clone();
                    st.plugin_registry.set_disabled_plugins(&disabled);
                    st.plugin_async.clear();
                    st.plugin_registry.warm_autostart_plugins();
                }
                rebuild_plugin_toggles(&panel);
                sync_async_queries(&panel);
                if panel.borrow().window.is_visible() {
                    refresh(&panel);
                }
            }
        });
        state.plugin_monitors.push(monitor);
    }
}

fn rebuild_plugin_toggles(panel: &Rc<RefCell<Panel>>) {
    let (plugins_box, manifests, prefs_snapshot) = {
        let state = panel.borrow();
        (
            state.plugins_box.clone(),
            state.plugin_registry.snapshot_manifests(),
            state.prefs.clone(),
        )
    };
    for child in plugins_box.children() {
        plugins_box.remove(&child);
    }
    if manifests.is_empty() {
        plugins_box.hide();
        return;
    }

    let heading = Label::new(Some("Plugins:"));
    heading.set_halign(Align::Start);
    heading.set_margin_top(4);
    plugins_box.add(&heading);

    for manifest in manifests {
        let check = gtk::CheckButton::with_label(&format!("Plugin: {}", manifest.name));
        check.set_tooltip_text(Some(&manifest.id));
        check.set_active(prefs_snapshot.is_plugin_enabled(&manifest.id));
        let plugin_id = manifest.id.clone();
        let weak = Rc::downgrade(panel);
        check.connect_toggled(move |btn| {
            let Some(panel) = weak.upgrade() else {
                return;
            };
            let active = btn.is_active();
            {
                let mut state = panel.borrow_mut();
                state.prefs.set_plugin_enabled(&plugin_id, active);
                let disabled = state.prefs.disabled_plugins.clone();
                state.plugin_registry.set_disabled_plugins(&disabled);
                state.plugin_async.clear();
                if active && !state.prefs.lite_mode {
                    state.plugin_registry.warm_autostart_plugins();
                }
                let result = state.prefs.save();
                pref_result(&state, result);
            }
            sync_async_queries(&panel);
            refresh(&panel);
        });
        plugins_box.add(&check);
    }
    plugins_box.show_all();
}

#[allow(deprecated)]
fn connect_fts_worker(panel: &Rc<RefCell<Panel>>) {
    let (jobs, worker) = mpsc::channel::<(u64, String)>();
    let (completed, receiver) =
        glib::MainContext::channel::<(u64, Vec<IndexedFile>)>(glib::Priority::DEFAULT_IDLE);
    let generation = panel.borrow().fts.generation.clone();
    panel.borrow_mut().fts.sender = Some(jobs);
    let db_path = indexer::default_db_path();

    std::thread::spawn(move || {
        let mut conn: Option<rusqlite::Connection> = None;
        while let Ok(mut job) = worker.recv() {
            loop {
                match worker.recv_timeout(Duration::from_millis(90)) {
                    Ok(newer) => job = newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if generation.load(Ordering::Relaxed) != job.0 {
                continue;
            }
            if conn.is_none() {
                conn = indexer::open_db(&db_path).ok();
            }
            let Some(ref c) = conn else { continue };
            if let Ok(hits) = indexer::query_fts(c, &job.1, RESULT_LIMIT) {
                if generation.load(Ordering::Relaxed) == job.0
                    && completed.send((job.0, hits)).is_err()
                {
                    return;
                }
            }
        }
    });

    let weak = Rc::downgrade(panel);
    receiver.attach(None, move |(gen, hits)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        {
            let mut st = panel.borrow_mut();
            if !st.window.is_visible()
                || st.prefs.lite_mode
                || st.fts.generation.load(Ordering::Relaxed) != gen
            {
                return glib::ControlFlow::Continue;
            }
            st.fts.hits = hits;
        }
        refresh(&panel);
        glib::ControlFlow::Continue
    });
}

#[allow(deprecated)]
fn connect_plugin_worker(panel: &Rc<RefCell<Panel>>) {
    let (jobs, worker) = mpsc::channel::<(u64, String)>();
    let (completed, receiver) =
        glib::MainContext::channel::<(u64, Vec<plugins::PluginHit>)>(glib::Priority::DEFAULT_IDLE);
    let generation = panel.borrow().plugin_async.generation.clone();
    panel.borrow_mut().plugin_async.sender = Some(jobs);
    let providers = panel.borrow().providers.clone();
    let plugin_registry = panel.borrow().plugin_registry.clone();

    std::thread::spawn(move || {
        while let Ok(mut job) = worker.recv() {
            loop {
                match worker.recv_timeout(Duration::from_millis(120)) {
                    Ok(newer) => job = newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if generation.load(Ordering::Relaxed) != job.0
                || (providers.is_empty() && plugin_registry.is_empty())
            {
                continue;
            }
            let (mode, body) = parse_mode(&job.1);
            let mut hits = plugins::query_native_plugins(
                &plugin_registry,
                &job.1,
                mode,
                &generation,
                job.0,
            );
            if mode == QueryMode::All && !providers.is_empty() {
                hits.extend(plugins::query_search_providers(
                    &providers,
                    body.trim(),
                    &generation,
                    job.0,
                ));
            }
            if generation.load(Ordering::Relaxed) == job.0
                && completed.send((job.0, hits)).is_err()
            {
                return;
            }
        }
    });

    let weak = Rc::downgrade(panel);
    receiver.attach(None, move |(gen, hits)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        {
            let mut st = panel.borrow_mut();
            if !st.window.is_visible()
                || st.prefs.lite_mode
                || st.plugin_async.generation.load(Ordering::Relaxed) != gen
            {
                return glib::ControlFlow::Continue;
            }
            st.plugin_async.hits = hits;
        }
        refresh(&panel);
        glib::ControlFlow::Continue
    });
}

fn sync_async_queries(panel: &RefCell<Panel>) {
    let mut st = panel.borrow_mut();
    if !st.window.is_visible() || st.prefs.lite_mode || st.action_context.is_some() {
        st.fts.clear();
        st.plugin_async.clear();
        return;
    }
    let query = st.entry.text().to_string();
    let (mode, body) = parse_mode(&query);
    let trimmed = body.trim();

    let want_fts = match mode {
        QueryMode::Tags => true,
        QueryMode::Files | QueryMode::All => {
            trimmed.chars().count() >= 2 && history::domain_query(trimmed).is_none()
        }
        _ => false,
    };
    let fts_key = if want_fts {
        Some(if mode == QueryMode::Tags {
            format!("#{trimmed}")
        } else {
            trimmed.to_string()
        })
    } else {
        None
    };
    if fts_key != st.fts.last_query {
        if let Some(k) = fts_key {
            st.fts.request(k);
        } else {
            st.fts.clear();
        }
    }

    let has_native_match = st.plugin_registry.has_matching_query(&query, mode);
    let has_gnome_match = mode == QueryMode::All
        && trimmed.chars().count() >= 2
        && !st.providers.is_empty();
    let want_plugins = (has_native_match || has_gnome_match)
        && history::domain_query(trimmed).is_none()
        && spotlight::browser_url(trimmed).is_none();
    let plugin_key = want_plugins.then(|| query.clone());
    if plugin_key != st.plugin_async.last_query {
        if let Some(k) = plugin_key {
            st.plugin_async.request(k);
        } else {
            st.plugin_async.clear();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistorySource {
    id: String,
    name: String,
    icon: String,
}

#[derive(Clone, Debug)]
struct HistoryHit {
    source: HistorySource,
    entry: history::HistoryEntry,
}

#[derive(Clone, PartialEq, Eq)]
struct HistoryKey {
    sources: Vec<HistorySource>,
    host: String,
}

struct HistoryJob {
    generation: u64,
    key: HistoryKey,
}

type HistoryPage = Result<Vec<history::HistoryEntry>, history::HistoryError>;
type HistoryReply = (u64, HistorySnapshot);

struct HistorySnapshot {
    hits: Vec<HistoryHit>,
    statuses: Vec<BrowserStatus>,
}

struct BrowserStatus {
    source: HistorySource,
    notice: HistoryNotice,
    error: Option<history::HistoryError>,
    limited: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryNotice {
    None,
    ExtensionRequired,
    SandboxUnsupported,
    MultipleProfiles,
    BridgeUnavailable,
    ResultLimit,
    Connected,
}

const EXTENSION_REQUIRED: &str =
    "Para buscar com o navegador aberto, instale a extensão Spotlight Histórico e conecte seu perfil.";
const SANDBOX_UNSUPPORTED: &str =
    "A ponte de histórico não está disponível para navegadores instalados via Flatpak ou Snap.";
const MULTIPLE_PROFILES: &str =
    "Mais de um perfil conectado. Na extensão, deixe conectado apenas o perfil desejado e pressione F5.";
const BRIDGE_UNAVAILABLE: &str =
    "A extensão não respondeu. Confira a conexão do perfil e pressione F5.";

#[derive(Default)]
struct HistoryState {
    generation: Arc<AtomicU64>,
    sender: Option<mpsc::Sender<HistoryJob>>,
    sources: Vec<HistorySource>,
    key: Option<HistoryKey>,
    offset: usize,
    page: Option<HistorySnapshot>,
    launch_error: bool,
}

impl HistoryState {
    fn clear(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.key = None;
        self.offset = 0;
        self.page = None;
        self.launch_error = false;
    }

    fn request(&mut self) {
        let Some(key) = self.key.clone() else { return };
        self.offset = 0;
        self.page = None;
        self.launch_error = false;
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        if self
            .sender
            .as_ref()
            .is_none_or(|sender| sender.send(HistoryJob { generation, key }).is_err())
        {
            self.page = Some(HistorySnapshot {
                hits: Vec::new(),
                statuses: Vec::new(),
            });
        }
    }

    fn hits(&self) -> &[HistoryHit] {
        self.page
            .as_ref()
            .and_then(|page| page.hits.get(self.offset..))
            .unwrap_or_default()
    }
}

const MAX_HISTORY: usize = spotlight::RESULT_LIMIT - 1;
const HISTORY_STEP: usize = MAX_HISTORY - 1;
const QUERY_CAP: usize = 120;
const CONCURRENT_BROWSERS: usize = 4;

fn retrieve_history(
    browser: &str,
    host: &str,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> (HistoryPage, HistoryNotice) {
    use history_bridge::BridgeResult::*;
    let direct = || {
        let current = generation.clone();
        history::search_cancellable(browser, host, 0, QUERY_CAP + 1, move || {
            current.load(Ordering::Relaxed) != wanted
        })
    };
    match history_bridge::search(browser, host, 0, QUERY_CAP + 1, || {
        generation.load(Ordering::Relaxed) != wanted
    }) {
        NotChromium => (direct(), HistoryNotice::None),
        Disconnected => (direct(), HistoryNotice::ExtensionRequired),
        SandboxUnsupported => (direct(), HistoryNotice::SandboxUnsupported),
        MultipleProfiles => (
            Err(history::HistoryError::HistoryUnavailable),
            HistoryNotice::MultipleProfiles,
        ),
        Unavailable => (
            Err(history::HistoryError::HistoryUnavailable),
            HistoryNotice::BridgeUnavailable,
        ),
        Page { entries, limited } => (
            Ok(entries),
            if limited {
                HistoryNotice::ResultLimit
            } else {
                HistoryNotice::Connected
            },
        ),
    }
}

fn collect_history(job: &HistoryJob, generation: &Arc<AtomicU64>) -> HistorySnapshot {
    let cursor = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..job.key.sources.len().min(CONCURRENT_BROWSERS) {
            let tx = tx.clone();
            let cursor = &cursor;
            scope.spawn(move || {
                while generation.load(Ordering::Relaxed) == job.generation {
                    let i = cursor.fetch_add(1, Ordering::Relaxed);
                    let Some(browser) = job.key.sources.get(i) else {
                        break;
                    };
                    let (page, notice) =
                        retrieve_history(&browser.id, &job.key.host, generation, job.generation);
                    let _ = tx.send((i, page, notice));
                }
            });
        }
    });
    drop(tx);
    let mut result = HistorySnapshot {
        hits: Vec::new(),
        statuses: Vec::new(),
    };
    let mut received: Vec<_> = rx.into_iter().collect();
    received.sort_by_key(|(index, _, _)| *index);
    for (index, page, notice) in received {
        let source = &job.key.sources[index];
        let limited = notice == HistoryNotice::ResultLimit
            || page.as_ref().is_ok_and(|entries| entries.len() > QUERY_CAP);
        let error = match page {
            Ok(entries) => {
                result
                    .hits
                    .extend(entries.into_iter().take(QUERY_CAP).map(|entry| HistoryHit {
                        source: source.clone(),
                        entry,
                    }));
                None
            }
            Err(error) => Some(error),
        };
        result.statuses.push(BrowserStatus {
            source: source.clone(),
            notice,
            error,
            limited,
        });
    }
    result
        .hits
        .sort_by_key(|hit| std::cmp::Reverse(hit.entry.last_visit_unix_seconds));
    result
}

#[allow(deprecated)]
fn connect_history_worker(panel: &Rc<RefCell<Panel>>) {
    let (jobs, worker) = mpsc::channel::<HistoryJob>();
    let (completed, receiver) = glib::MainContext::channel::<HistoryReply>(glib::Priority::DEFAULT);
    let generation = panel.borrow().history.generation.clone();
    panel.borrow_mut().history.sender = Some(jobs);
    std::thread::spawn(move || {
        while let Ok(mut job) = worker.recv() {
            loop {
                match worker.recv_timeout(Duration::from_millis(120)) {
                    Ok(newer) => job = newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if generation.load(Ordering::Relaxed) != job.generation {
                continue;
            }
            let result = collect_history(&job, &generation);
            if generation.load(Ordering::Relaxed) == job.generation
                && completed.send((job.generation, result)).is_err()
            {
                return;
            }
        }
    });
    let weak = Rc::downgrade(panel);
    receiver.attach(None, move |(generation, result)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        sync_history(&panel);
        {
            let mut state = panel.borrow_mut();
            if !state.window.is_visible()
                || !state.prefs.history
                || state.history.generation.load(Ordering::Relaxed) != generation
            {
                return glib::ControlFlow::Continue;
            }
            state.history.page = Some(result);
        }
        refresh(&panel);
        glib::ControlFlow::Continue
    });
}

fn default_browser_id() -> Option<String> {
    gio::AppInfo::default_for_uri_scheme("https")
        .and_then(|info| info.id())
        .map(String::from)
}

fn history_sources() -> Vec<HistorySource> {
    let default = default_browser_id();
    let mut infos = gio::AppInfo::all();
    if let Some(info) = gio::AppInfo::default_for_uri_scheme("https") {
        infos.push(info);
    }
    let mut sources: Vec<_> = infos
        .into_iter()
        .filter_map(|info| {
            let id = info.id()?.to_string();
            let mut identity = history::browser_identity(&id)?;
            let desktop = info.downcast::<gio::DesktopAppInfo>().ok()?;
            if desktop.is_hidden() || desktop.string("Exec").is_none_or(|cmd| cmd.is_empty()) {
                return None;
            }
            if id == "org.mozilla.firefox.desktop" && desktop.string("X-Flatpak").is_none() {
                identity = history::browser_identity("firefox.desktop")?;
            }
            let name = desktop.display_name().to_string();
            let icon = desktop
                .string("Icon")
                .map(String::from)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "web-browser".into());
            Some((identity, HistorySource { id, name, icon }))
        })
        .collect();
    sources.sort_by(|(_, a), (_, b)| {
        (Some(&a.id) != default.as_ref())
            .cmp(&(Some(&b.id) != default.as_ref()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen = HashSet::new();
    sources
        .into_iter()
        .filter_map(|(identity, source)| seen.insert(identity).then_some(source))
        .collect()
}

fn sync_history(panel: &RefCell<Panel>) {
    let mut state = panel.borrow_mut();
    let key =
        if state.window.is_visible() && state.prefs.history && !state.history.sources.is_empty() {
            let query = state.entry.text();
            history::domain_query(query.as_str())
                .filter(|_| spotlight::browser_url(query.trim()).is_some())
                .map(|host| HistoryKey {
                    sources: state.history.sources.clone(),
                    host,
                })
        } else {
            None
        };
    if key != state.history.key {
        state.history.clear();
        state.history.key = key;
        if state.history.key.is_some() {
            state.history.request();
        }
    }
}

fn retry_history(panel: &RefCell<Panel>) -> bool {
    panel.borrow_mut().history.sources = history_sources();
    sync_history(panel);
    {
        let mut state = panel.borrow_mut();
        if state.history.key.is_none() {
            return false;
        }
        if state.history.page.is_some() {
            state.history.request();
        }
    }
    refresh(panel);
    true
}

fn step_history(panel: &RefCell<Panel>, forward: bool) -> bool {
    sync_history(panel);
    {
        let mut state = panel.borrow_mut();
        if forward && state.history.hits().len() > MAX_HISTORY {
            state.history.offset += HISTORY_STEP;
        } else if !forward && state.history.offset > 0 {
            state.history.offset = state.history.offset.saturating_sub(HISTORY_STEP);
        } else {
            return false;
        }
    }
    refresh(panel);
    true
}

fn refresh_on_show(panel: &Rc<RefCell<Panel>>) {
    let reloaded = {
        let mut state = panel.borrow_mut();
        state.recents.refresh();
        state.history.sources = history_sources();
        if !state.prefs.lite_mode {
            state.plugin_registry.reload();
            let disabled = state.prefs.disabled_plugins.clone();
            state.plugin_registry.set_disabled_plugins(&disabled);
            true
        } else {
            false
        }
    };
    if reloaded {
        rebuild_plugin_toggles(panel);
    }
    sync_history(panel);
    sync_async_queries(panel);
    refresh(panel);
}

fn pref_result(panel: &Panel, result: std::io::Result<()>) {
    panel
        .preference_error
        .set_text("Não foi possível salvar as preferências.");
    panel.preference_error.set_visible(result.is_err());
}

fn history_row(hit: &HistoryHit) -> Scored {
    let link = &hit.entry;
    Scored {
        entry: SpotEntry {
            title: if link.title.trim().is_empty() {
                link.url.clone()
            } else {
                link.title.clone()
            },
            detail: format!("{} · {}", hit.source.name, link.url),
            target: link.url.clone(),
            action: Action::OpenUrl,
            keywords: String::new(),
            icon: hit.source.icon.clone(),
            kind: Kind::History,
            directory: false,
            last_visit_unix_seconds: link.last_visit_unix_seconds,
            history_browser_id: Some(hit.source.id.clone()),
            media: MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: Vec::new(),
        },
        score: 0,
    }
}

fn history_rows(page: &[HistoryHit]) -> impl Iterator<Item = Scored> + '_ {
    let more = page.len() > MAX_HISTORY;
    page.iter()
        .take(if more { HISTORY_STEP } else { MAX_HISTORY })
        .map(history_row)
        .chain(more.then(|| Scored {
            entry: SpotEntry {
                title: "Ver mais".into(),
                detail: "Mais páginas do histórico · Alt+← volta à página anterior".into(),
                target: String::new(),
                action: Action::HistoryNext,
                keywords: String::new(),
                icon: "go-next-symbolic".into(),
                kind: Kind::History,
                directory: false,
                last_visit_unix_seconds: None,
                history_browser_id: None,
                media: MediaKind::Other,
                dimensions: None,
                file_size: None,
                plugin_actions: Vec::new(),
            },
            score: 0,
        }))
}

fn history_status(h: &HistoryState) -> Option<String> {
    use history::HistoryError::*;
    h.key.as_ref()?;
    if h.launch_error {
        return Some("Não foi possível abrir no navegador de origem.".into());
    }
    let Some(page) = &h.page else {
        return Some("Buscando no histórico…".into());
    };
    let mut messages = Vec::new();
    for status in &page.statuses {
        let message = match (status.notice, status.error) {
            (HistoryNotice::ExtensionRequired, Some(BrowserBusy)) => {
                Some("histórico em uso; instale ou conecte a extensão")
            }
            (HistoryNotice::SandboxUnsupported, Some(BrowserBusy)) => {
                Some("histórico em uso; ponte indisponível neste pacote")
            }
            (HistoryNotice::BridgeUnavailable, _) => Some("extensão sem resposta"),
            (HistoryNotice::MultipleProfiles, _) => Some("escolha apenas um perfil na extensão"),
            (_, Some(BrowserBusy)) => Some("histórico em uso; feche o navegador e pressione F5"),
            (_, Some(NeedsBrowserRecovery)) => {
                Some("reabra e feche normalmente; depois pressione F5")
            }
            (_, Some(TimedOut)) => Some("busca demorada; pressione F5 para tentar de novo"),
            (_, Some(HistoryUnavailable)) => Some("histórico indisponível"),
            (_, Some(ProfileUnavailable)) => Some("perfil ou histórico não encontrado"),
            _ if status.limited && h.hits().len() <= MAX_HISTORY => {
                Some("limite de visitas atingido")
            }
            _ => None,
        };
        if let Some(message) = message {
            messages.push(format!("{}: {message}", status.source.name));
        }
    }
    if h.offset > 0 {
        messages.push("Alt+← volta à página anterior".into());
    }
    if messages.is_empty() && h.hits().is_empty() {
        messages.push("Nenhuma visita disponível nos navegadores detectados.".into());
    }
    (!messages.is_empty()).then(|| messages.join(" · "))
}

fn mode_label(mode: QueryMode, has_action_context: bool) -> Option<&'static str> {
    if has_action_context {
        return Some("Ações");
    }
    match mode {
        QueryMode::All => None,
        QueryMode::Command => Some("Comandos >"),
        QueryMode::Shell => Some("Shell !"),
        QueryMode::Files => Some("Arquivos /"),
        QueryMode::Apps => Some("Apps @"),
        QueryMode::Calc => Some("Cálculo ="),
        QueryMode::Tags => Some("Tags #"),
        QueryMode::Clipboard => Some("Clipboard"),
    }
}

fn refresh(panel: &RefCell<Panel>) {
    let mut panel = panel.borrow_mut();
    let query = panel.entry.text();
    let typed = !query.trim().is_empty();
    let (mode, body) = parse_mode(query.as_str());
    let chromium_default =
        panel.prefs.history && default_browser_id().is_some_and(|id| history::is_chromium(&id));
    panel.history_bridge_help.set_visible(chromium_default);
    if chromium_default {
        panel.history_bridge_help.set_text(
            match panel.history.page.as_ref().and_then(|page| {
                let default = default_browser_id()?;
                page.statuses
                    .iter()
                    .find(|status| status.source.id == default)
                    .map(|status| status.notice)
            }) {
                Some(HistoryNotice::Connected | HistoryNotice::ResultLimit) => {
                    "Spotlight Histórico conectado ao perfil do navegador."
                }
                Some(HistoryNotice::SandboxUnsupported) => SANDBOX_UNSUPPORTED,
                Some(HistoryNotice::MultipleProfiles) => MULTIPLE_PROFILES,
                Some(HistoryNotice::BridgeUnavailable) => BRIDGE_UNAVAILABLE,
                _ => EXTENSION_REQUIRED,
            },
        );
    }

    if let Some(pill_text) = mode_label(mode, panel.action_context.is_some()) {
        panel.mode_pill.set_text(pill_text);
        panel.mode_pill.show();
    } else {
        panel.mode_pill.hide();
    }

    let mut note = None;
    let mut results = if let Some(ctx) = panel.action_context.clone() {
        let filter = if mode == QueryMode::Command {
            body
        } else {
            query.as_str()
        };
        note = Some(format!("Ações para “{}” · Alt+← volta", ctx.title));
        let mut r = actions::contextual_actions(&ctx, filter);
        r.truncate(RESULT_LIMIT);
        r
    } else {
        match mode {
            QueryMode::Command => {
                let mut r = actions::command_entries(body, None);
                if !panel.plugin_async.hits.is_empty() {
                    plugins::merge_plugin_hits(&mut r, &panel.plugin_async.hits, RESULT_LIMIT);
                } else {
                    r.truncate(RESULT_LIMIT);
                }
                r
            }
            QueryMode::Shell => {
                let mut r = Vec::new();
                plugins::merge_plugin_hits(&mut r, &panel.plugin_async.hits, RESULT_LIMIT);
                r
            }
            QueryMode::Clipboard => panel.clipboard.borrow().search(body, RESULT_LIMIT),
            _ => {
                // Check user custom JSON plugins first if matching `<prefix> <arg>`
                let plugin_match = panel.user_plugins.iter().find_map(|p| {
                    query
                        .trim()
                        .strip_prefix(&p.prefix)
                        .map(|rest| (p.clone(), rest.trim().to_string()))
                });
                if let Some((plugin, arg)) = plugin_match {
                    plugins::run_user_plugin(&plugin, &arg)
                } else {
                    let mut combined_catalog = panel.prepared_apps.clone();
                    if mode == QueryMode::All && !panel.prefs.lite_mode {
                        combined_catalog.extend(panel.vscode_recents.iter().cloned());
                    }
                    let mut r = search_prepared(
                        &combined_catalog,
                        &panel.files,
                        query.as_str(),
                        &panel.calc,
                    );

                    // Merge FTS5 hits (content / tags / deep files) without duplicating paths.
                    if matches!(mode, QueryMode::All | QueryMode::Files | QueryMode::Tags)
                        && !panel.fts.hits.is_empty()
                        && history::domain_query(query.as_str()).is_none()
                    {
                        let mut existing: HashSet<String> = r
                            .iter()
                            .filter(|s| s.entry.kind == Kind::File)
                            .map(|s| s.entry.target.clone())
                            .collect();
                        for (idx, file) in panel.fts.hits.iter().enumerate() {
                            if existing.insert(file.path.clone()) {
                                let base = if mode == QueryMode::Tags { 850 } else { 420 };
                                r.push(spotlight::file_to_scored(
                                    file,
                                    base + (file.usage_score / 4).min(120) - idx as i32,
                                ));
                            }
                        }
                        sort_and_limit(&mut r);
                    }

                    // Merge async native plugins + GNOME SearchProvider2 deterministically by score.
                    if mode == QueryMode::All
                        && !panel.plugin_async.hits.is_empty()
                        && history::domain_query(query.as_str()).is_none()
                    {
                        plugins::merge_plugin_hits(&mut r, &panel.plugin_async.hits, RESULT_LIMIT);
                    }
                    r
                }
            }
        }
    };

    if panel.action_context.is_none() && !typed {
        let recent: Vec<_> = panel
            .recents
            .ids()
            .iter()
            .filter_map(|id| {
                panel
                    .apps
                    .iter()
                    .find(|entry| entry.target == *id)
                    .map(|entry| Scored {
                        entry: entry.clone(),
                        score: 0,
                    })
            })
            .take(RESULT_LIMIT)
            .collect();
        if !recent.is_empty() {
            results = recent;
            note = panel.recents.label().map(str::to_string);
        }
    } else if panel.action_context.is_none() && mode == QueryMode::All {
        if let Some(host) = history::domain_query(query.as_str()) {
            if let Some(web) = results
                .first_mut()
                .filter(|row| row.entry.kind == Kind::Web)
            {
                web.entry.detail = web.entry.target.clone();
                if query
                    .trim()
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(&host)
                {
                    web.entry.title = format!("Abrir {host}");
                } else {
                    web.entry.title = format!("Abrir {}", query.trim());
                }
                note = history_status(&panel.history);
                if !panel.history.hits().is_empty() {
                    results.truncate(1);
                    results.extend(history_rows(panel.history.hits()));
                }
            }
        }
    }

    let count = results.len();
    let mut selected_idx = 0usize;
    if panel.results != results || panel.list.children().len() != count {
        let selected = panel
            .list
            .selected_row()
            .and_then(|row| {
                panel.results.get(row.index() as usize).map(|old| {
                    (
                        &old.entry.target,
                        old.entry.action,
                        &old.entry.history_browser_id,
                    )
                })
            })
            .and_then(|(target, action, origin)| {
                (action != Action::HistoryNext)
                    .then(|| {
                        results.iter().position(|row| {
                            row.entry.target == *target
                                && row.entry.action == action
                                && row.entry.history_browser_id == *origin
                        })
                    })
                    .flatten()
            });
        selected_idx = selected.unwrap_or(0);
        rebuild(&panel.list, &results, selected_idx);
        panel.results = results;
    } else if let Some(row) = panel.list.selected_row() {
        selected_idx = row.index().max(0) as usize;
    }

    let show_preview = apply_preview(&mut panel, (count > 0).then_some(selected_idx));

    let note = if mode == QueryMode::Calc && body.trim().is_empty() {
        note.or_else(|| panel.calc_notice.clone())
            .or_else(|| Some("Digite uma expressão, variável (a = 15) ou conversão (10 usd em brl)".to_string()))
    } else if mode == QueryMode::Shell && body.trim().is_empty() && count == 0 {
        panel.calc_notice = None;
        note.or_else(|| {
            Some(if panel.plugin_registry.is_empty() {
                "Nenhum plugin de shell ativo (~/.local/share/spotlight/plugins/)".to_string()
            } else {
                "Digite para buscar comandos (!)".to_string()
            })
        })
    } else {
        panel.calc_notice = None;
        note.or((typed && count == 0).then(|| "No results".to_string()))
    };
    panel.empty.set_text(note.as_deref().unwrap_or(""));
    panel.empty.set_visible(note.is_some());
    let options_h = if panel.options.is_visible() {
        panel.options.preferred_height().1.max(94)
    } else {
        0
    };
    let base_h = panel_height(count, typed)
        + if note.is_some() && count > 0 { 34 } else { 0 }
        + options_h;
    let target_h = if show_preview {
        base_h.max(330 + PAD * 2)
    } else {
        base_h
    };
    panel.window.resize(window_width(show_preview), target_h);
    panel.hint.set_visible(!typed);
    panel.list.set_visible(count > 0);
    center(&panel.window);
}

fn update_preview_for_row(panel: &RefCell<Panel>, row_index: Option<i32>) {
    // `rebuild()` and `hide_panel()` mutate `list` while holding a mutable borrow of `Panel`
    // and update preview explicitly; ignore synchronous `row-selected` re-entry during those.
    let Ok(mut state) = panel.try_borrow_mut() else {
        return;
    };
    let idx = row_index.and_then(|i| usize::try_from(i).ok());
    let show_preview = apply_preview(&mut state, idx);
    let count = state.results.len();
    let typed = !state.entry.text().trim().is_empty();
    let note_vis = state.empty.is_visible();
    let options_h = if state.options.is_visible() {
        state.options.preferred_height().1.max(94)
    } else {
        0
    };
    let base_h = panel_height(count, typed)
        + if note_vis && count > 0 { 34 } else { 0 }
        + options_h;
    let target_h = if show_preview {
        base_h.max(330 + PAD * 2)
    } else {
        base_h
    };
    state.window.resize(window_width(show_preview), target_h);
    center(&state.window);
}

fn apply_preview(panel: &mut Panel, idx: Option<usize>) -> bool {
    let media_entry = idx
        .and_then(|i| panel.results.get(i))
        .map(|s| &s.entry)
        .filter(|e| {
            e.kind == Kind::File
                && !e.directory
                && matches!(e.media, MediaKind::Image | MediaKind::Video)
        })
        .cloned();

    let Some(entry) = media_entry else {
        panel.preview_ctrl.stop();
        panel.preview_sep.hide();
        panel.preview_box.hide();
        return false;
    };

    panel.preview_sep.show();
    panel.preview_box.show();
    panel.preview_ctrl.show_media(
        &entry.target,
        entry.media,
        entry.dimensions,
        entry.file_size,
        &panel.preview_image,
        &panel.preview_title,
        &panel.preview_meta,
    );
    true
}

fn rebuild(list: &ListBox, results: &[Scored], selected: usize) {
    for child in list.children() {
        list.remove(&child);
    }
    for result in results {
        list.add(&result_row(result));
    }
    list.show_all();
    if results.is_empty() {
        list.unselect_all();
    } else if let Some(row) = list.row_at_index(selected as i32) {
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

fn path_icon_pixbuf(path: &str) -> Option<Pixbuf> {
    thread_local! {
        static CACHE: RefCell<HashMap<String, Option<Pixbuf>>> = RefCell::new(HashMap::new());
    }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(path) {
            return cached.clone();
        }
        let scaled = Pixbuf::from_file_at_scale(path, 26, 26, true).ok();
        cache.insert(path.to_string(), scaled.clone());
        scaled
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

fn relative_visit_time(visited: i64, now: i64) -> Option<String> {
    let age = now.checked_sub(visited)?;
    let (value, singular, plural) = match age {
        0 => return Some("agora".into()),
        1..=59 => (age, "segundo", "segundos"),
        60..=3599 => (age / 60, "minuto", "minutos"),
        3600..=86399 => (age / 3600, "hora", "horas"),
        _ => return None,
    };
    Some(format!(
        "há {value} {}",
        if value == 1 { singular } else { plural }
    ))
}

fn local_visit_time(visited: i64) -> Option<String> {
    glib::DateTime::from_unix_local(visited)
        .ok()?
        .format("%d/%m/%Y às %H:%M:%S")
        .ok()
        .map(String::from)
}

fn visit_badge(visited: i64) -> Option<Box> {
    let absolute = local_visit_time(visited)?;
    let badge = Box::new(Orientation::Vertical, 1);
    badge.set_valign(Align::Center);
    badge.set_tooltip_text(Some(&format!("Última visita: {absolute}")));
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
    if result.entry.kind == Kind::History {
        if let Some(badge) = result.entry.last_visit_unix_seconds.and_then(visit_badge) {
            outer.add(&badge);
        }
    } else if result.entry.kind == Kind::File {
        let hint_lbl = Label::new(Some("Tab ▸ ações"));
        hint_lbl.style_context().add_class("detail");
        hint_lbl.set_valign(Align::Center);
        outer.add(&hint_lbl);

        // Enable drag-and-drop of file results to desktop/apps.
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
        let file_path = result.entry.target.clone();
        row.connect_drag_data_get(move |_, _, selection_data, _, _| {
            if let Ok(uri) = glib::filename_to_uri(&file_path, None) {
                selection_data.set_uris(&[uri.as_str()]);
            }
        });
    }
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
        Kind::History => "Histórico do navegador",
        Kind::Command => "Comando",
        Kind::Clipboard => "Clipboard",
        Kind::Plugin => "Plugin",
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
    panel.empty.set_visible(!panel.empty.text().is_empty());
    panel.list.set_visible(has_rows);
    panel.window.present();
    panel.entry.grab_focus();
    panel.entry.select_region(0, -1);
    center(&panel.window);
}

fn hide_panel(panel: &RefCell<Panel>) {
    let (window, entry) = {
        let mut state = panel.borrow_mut();
        state.seen_focus.set(false);
        state.action_context = None;
        state.saved_query = None;
        state.calc_notice = None;
        state.preview_ctrl.stop();
        state.preview_sep.hide();
        state.preview_box.hide();
        state.history.clear();
        state.fts.clear();
        state.plugin_async.clear();
        state.results.retain(|row| row.entry.kind != Kind::History);
        for child in state.list.children() {
            state.list.remove(&child);
        }
        (state.window.clone(), state.entry.clone())
    };
    window.hide();
    entry.set_text("");
}

fn open_selected(panel: &RefCell<Panel>) {
    let index = panel
        .borrow()
        .list
        .selected_row()
        .map(|row| row.index())
        .unwrap_or(-1);
    activate_row(panel, index);
}

fn activate_row(panel: &RefCell<Panel>, index: i32) {
    let Some(entry) = usize::try_from(index).ok().and_then(|index| {
        panel
            .borrow()
            .results
            .get(index)
            .map(|row| row.entry.clone())
    }) else {
        return;
    };

    if entry.kind == Kind::History {
        sync_history(panel);
        let valid = {
            let state = panel.borrow();
            state.prefs.history
                && state.history.page.is_some()
                && state.results.iter().any(|row| row.entry == entry)
        };
        if !valid {
            refresh(panel);
            return;
        }
        if entry.action == Action::HistoryNext {
            step_history(panel, true);
        } else if open_entry(panel, &entry) {
            hide_panel(panel);
        } else {
            panel.borrow_mut().history.launch_error = true;
            refresh(panel);
        }
        return;
    }

    if entry.action == Action::Command && entry.target == "clipboard:list" {
        panel.borrow_mut().action_context = None;
        panel.borrow().entry.set_text("clipboard ");
        panel.borrow().entry.set_position(-1);
        return;
    }

    if entry.action == Action::Command && entry.target == "reindex" {
        panel.borrow_mut().index_cancel.store(true, Ordering::Relaxed);
        panel.borrow_mut().action_context = None;
        start_file_index_rc(panel);
        hide_panel(panel);
        return;
    }

    if entry.action == Action::AssignVar {
        if open_entry(panel, &entry) {
            let notice = entry
                .target
                .split_once('=')
                .map(|(n, v)| format!("Variável {n} = {v} salva · digite ex: {n} * 3.5"))
                .unwrap_or_else(|| "Variável salva".to_string());
            let entry_widget = {
                let mut st = panel.borrow_mut();
                st.calc_notice = Some(notice);
                st.entry.clone()
            };
            entry_widget.set_text("= ");
            entry_widget.set_position(-1);
        }
        return;
    }

    if open_entry(panel, &entry) {
        if entry.action == Action::Launch {
            if let Err(error) = panel.borrow_mut().recents.record_launch(&entry.target) {
                eprintln!("Spotlight: could not save recent app: {}", error.kind());
            }
        } else if entry.kind == Kind::File && entry.action == Action::OpenPath {
            let path = entry.target.clone();
            let lite = panel.borrow().prefs.lite_mode;
            if !lite {
                std::thread::spawn(move || {
                    if let Ok(conn) = indexer::open_db(&indexer::default_db_path()) {
                        let _ = indexer::record_file_open(&conn, &path);
                    }
                });
            }
        }
        hide_panel(panel);
    }
}

fn start_file_index_rc(panel: &RefCell<Panel>) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let lite = panel.borrow().prefs.lite_mode;
    let cancel = Arc::new(AtomicBool::new(false));
    panel.borrow_mut().index_cancel = cancel.clone();
    if lite {
        std::thread::spawn(move || {
            let _ = spotlight::walk_home(&home, 2, 2_000);
        });
    } else {
        let db = indexer::default_db_path();
        indexer::start_background_indexer(db, home, cancel, |_| {});
    }
}

fn open_entry(panel: &RefCell<Panel>, entry: &SpotEntry) -> bool {
    match entry.action {
        Action::HistoryNext => false,
        Action::Copy => {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&entry.target);
            if entry.kind == Kind::Calculator || entry.kind == Kind::Converter {
                if let Ok(val) = entry.title.split_whitespace().next().unwrap_or("").parse::<f64>() {
                    panel.borrow_mut().calc.set_var("ans", val);
                }
            }
            true
        }
        Action::AssignVar => {
            if let Some((name, val_str)) = entry.target.split_once('=') {
                if let Ok(val) = val_str.parse::<f64>() {
                    let mut st = panel.borrow_mut();
                    st.calc.set_var(name, val);
                    st.calc.set_var("ans", val);
                }
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(val_str);
            }
            true
        }
        Action::OpenUrl => {
            if let Some(id) = &entry.history_browser_id {
                if history::browser_identity(id).is_none() {
                    return false;
                }
                return gio::DesktopAppInfo::new(id).is_some_and(|browser| {
                    browser
                        .launch_uris(&[entry.target.as_str()], None::<&gio::AppLaunchContext>)
                        .is_ok()
                });
            }
            if entry.kind == Kind::History {
                return false;
            }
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
        Action::OpenInTerminal => actions::open_terminal(std::path::Path::new(&entry.target)),
        Action::RevealInFolder => actions::reveal_in_file_manager(&entry.target),
        Action::OpenWith => actions::open_with_app(&entry.target),
        Action::TrashFile => {
            let ok = actions::trash_file(&entry.target);
            if ok {
                panel.borrow_mut().files.retain(|f| f.path != entry.target);
            }
            ok
        }
        Action::DuplicateFile => {
            if let Some(copy_path) = actions::duplicate_file(&entry.target) {
                let title = copy_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let path_str = copy_path.to_string_lossy().into_owned();
                let is_dir = copy_path.is_dir();
                panel
                    .borrow_mut()
                    .files
                    .insert(0, IndexedFile::basic(title, path_str, is_dir));
                true
            } else {
                false
            }
        }
        Action::TagFile => actions::tag_file_action(&entry.target),
        Action::PluginActivate => plugins::activate_native_plugin(&entry.target),
        Action::SearchProviderActivate => plugins::activate_search_provider(&entry.target),
        Action::RunShellInTerminal => actions::run_shell_in_terminal(&entry.target),
        Action::RunShellBackground => actions::run_shell_background(&entry.target),
        Action::Command => execute_command(panel, &entry.target),
    }
}

fn execute_command(panel: &RefCell<Panel>, cmd: &str) -> bool {
    if let Some(path) = cmd.strip_prefix("terminal:") {
        let dir = if path.is_empty() {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"))
        } else {
            PathBuf::from(path)
        };
        return actions::open_terminal(&dir);
    }
    match cmd {
        "dark:on" => actions::set_dark_mode(true),
        "dark:off" => actions::set_dark_mode(false),
        "wifi:on" => actions::set_wifi(true),
        "wifi:off" => actions::set_wifi(false),
        "mute:toggle" => actions::toggle_mute(),
        "lock" => actions::lock_screen(),
        "clipboard:clear" => {
            panel.borrow().clipboard.borrow_mut().clear();
            true
        }
        "rates" => {
            std::thread::spawn(|| {
                let _ = refresh_currency_rates_sync();
            });
            true
        }
        _ if cmd.starts_with("volume:") => {
            let val = cmd.trim_start_matches("volume:").parse::<u32>().unwrap_or(30);
            actions::set_volume(val)
        }
        _ if cmd.starts_with("sleep:") => {
            let mins = cmd.trim_start_matches("sleep:").parse::<u64>().unwrap_or(0);
            if mins == 0 {
                actions::suspend_system()
            } else {
                glib::timeout_add_seconds_local_once((mins * 60) as u32, || {
                    let _ = actions::suspend_system();
                });
                true
            }
        }
        _ => false,
    }
}

fn nudge_panel(panel: &RefCell<Panel>, delta: i32) {
    // Drop the `Panel` borrow before `select_row` synchronously fires `row-selected`.
    let list = panel.borrow().list.clone();
    nudge(&list, delta);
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

fn load_applications() -> Vec<SpotEntry> {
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
        apps.push(SpotEntry {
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
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: Vec::new(),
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

#[cfg(test)]
mod ui_tests {
    use super::*;

    fn fixture_page(len: usize) -> Vec<HistoryHit> {
        (0..len)
            .map(|n| HistoryHit {
                source: HistorySource {
                    id: "firefox.desktop".into(),
                    name: "Firefox".into(),
                    icon: "firefox".into(),
                },
                entry: history::HistoryEntry {
                    url: format!("https://x.com/{n}"),
                    title: format!("Page {n}"),
                    last_visit_unix_seconds: Some(1_787_645_123 - n as i64),
                },
            })
            .collect()
    }

    #[test]
    fn relative_visit_time_uses_pt_br_units_and_stops_after_24_hours() {
        for (age, expected) in [
            (-1, None),
            (0, Some("agora")),
            (1, Some("há 1 segundo")),
            (59, Some("há 59 segundos")),
            (60, Some("há 1 minuto")),
            (3599, Some("há 59 minutos")),
            (3600, Some("há 1 hora")),
            (7200, Some("há 2 horas")),
            (86399, Some("há 23 horas")),
            (86400, None),
        ] {
            assert_eq!(
                relative_visit_time(1_000_000, 1_000_000 + age).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn seven_links_fit_but_eight_reserve_the_last_row_for_pagination() {
        let fitting = fixture_page(7);
        let shown: Vec<_> = history_rows(&fitting).collect();
        assert_eq!(shown.len(), 7);
        assert!(shown.iter().all(|row| row.entry.action == Action::OpenUrl));
        let bigger = fixture_page(8);
        let shown: Vec<_> = history_rows(&bigger).collect();
        assert_eq!(shown.len(), 7);
        assert_eq!(shown[5].entry.target, "https://x.com/5");
        assert_eq!(shown[6].entry.action, Action::HistoryNext);
    }

    #[test]
    #[ignore = "use tests/ui-smoke.sh with Xvfb and synthetic data"]
    fn browser_history_and_app_recents_through_panel() {
        let home = std::env::var("SPOTLIGHT_TEST_HOME").unwrap();
        assert_eq!(std::env::var("HOME").unwrap(), home);
        assert!(PathBuf::from(&home).join("synthetic-fixture").is_file());
        #[track_caller]
        fn wait_for(mut done: impl FnMut() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            loop {
                for _ in 0..64 {
                    if !gtk::events_pending() {
                        break;
                    }
                    gtk::main_iteration_do(false);
                }
                if done() {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "GTK smoke check timed out"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let app = Application::builder()
            .application_id("dev.mmlo.Spotlight.Test")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        gtk::init().unwrap();
        app.register(None::<&gio::Cancellable>).unwrap();
        let panel = Rc::new(RefCell::new(build(&app)));
        connect(&panel);
        show_panel(&panel.borrow());
        refresh_on_show(&panel);
        wait_for(|| panel.borrow().window.is_visible());
        assert_eq!(
            default_browser_id().as_deref(),
            Some("google-chrome.desktop")
        );
        assert_eq!(
            gio::AppInfo::default_for_uri_scheme("https")
                .and_then(|info| info.downcast::<gio::DesktopAppInfo>().ok())
                .and_then(|app| app.filename())
                .as_deref(),
            Some(
                PathBuf::from(&home)
                    .join("data/applications/google-chrome.desktop")
                    .as_path()
            ),
            "the fixture must not launch a real browser"
        );

        let entry = panel.borrow().entry.clone();
        let fixture_db = PathBuf::from(&home).join("config/google-chrome/Default/History");
        let writer = rusqlite::Connection::open(fixture_db).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        entry.set_text("x.com");
        assert_eq!(
            panel.borrow().empty.text().as_str(),
            "Buscando no histórico…"
        );
        assert_eq!(panel.borrow().results[0].entry.title, "Abrir x.com");
        wait_for(|| {
            panel.borrow().history.page.as_ref().is_some_and(|page| {
                page.statuses.iter().any(|status| {
                    status.source.id == "google-chrome.desktop"
                        && status.error == Some(history::HistoryError::BrowserBusy)
                })
            })
        });
        assert!(panel.borrow().empty.text().contains("histórico em uso"));
        assert!(panel
            .borrow()
            .empty
            .text()
            .contains("instale ou conecte a extensão"));
        assert!(panel
            .borrow()
            .history_bridge_help
            .property::<bool>("visible"));
        entry.set_text("https://fixture.test");
        wait_for(|| panel.borrow().history.page.is_some());
        assert_eq!(
            panel.borrow().results[1]
                .entry
                .history_browser_id
                .as_deref(),
            Some("org.mozilla.firefox.desktop")
        );
        entry.set_text("x.com");
        wait_for(|| panel.borrow().history.page.is_some());
        writer.execute_batch("COMMIT").unwrap();
        drop(writer);
        assert!(retry_history(&panel));
        assert_eq!(
            panel.borrow().empty.text().as_str(),
            "Buscando no histórico…"
        );
        wait_for(|| panel.borrow().results.len() == 8);
        {
            let state = panel.borrow();
            assert_eq!(state.results[0].entry.title, "Abrir x.com");
            assert_eq!(state.results[1].entry.target, "https://x.com/page/9");
            assert_eq!(state.results[6].entry.target, "https://x.com/page/4");
            assert_eq!(state.results[7].entry.action, Action::HistoryNext);
            let visit = state.results[1].entry.last_visit_unix_seconds.unwrap();
            assert!(visit > state.results[2].entry.last_visit_unix_seconds.unwrap());
            let badges = |index| {
                let child = state
                    .list
                    .row_at_index(index)
                    .unwrap()
                    .child()
                    .unwrap()
                    .downcast::<gtk::Box>()
                    .unwrap();
                let badge = child
                    .children()
                    .last()
                    .unwrap()
                    .clone()
                    .downcast::<gtk::Box>()
                    .unwrap();
                badge
                    .children()
                    .into_iter()
                    .map(|w| w.downcast::<Label>().unwrap())
                    .collect::<Vec<_>>()
            };
            let labels = badges(1);
            assert!(labels[0].is_visible() && labels[0].text().starts_with("há "));
            assert_eq!(labels[1].text().as_str(), local_visit_time(visit).unwrap());
            assert!(
                !badges(6)[0].is_visible(),
                "old visits show only the exact local time"
            );
        }
        activate_row(&panel, 7);
        wait_for(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.target == "https://x.com/page/3")
        });
        assert_eq!(
            panel.borrow().results[1].entry.target,
            "https://x.com/page/3"
        );
        assert!(step_history(&panel, false));
        wait_for(|| panel.borrow().results.len() == 8);
        let check = panel.borrow().history_check.clone();
        check.set_active(false);
        assert_eq!(panel.borrow().results.len(), 1);
        assert!(!Preferences::load().history);
        assert!(!panel
            .borrow()
            .history_bridge_help
            .property::<bool>("visible"));
        check.set_active(true);
        entry.set_text("https://fixture.test");
        wait_for(|| panel.borrow().history.page.is_some());
        {
            let state = panel.borrow();
            assert_eq!(state.results.len(), 3);
            assert_eq!(state.results[0].entry.history_browser_id, None);
            assert_eq!(state.results[1].entry.target, "https://fixture.test/page");
            assert_eq!(state.results[2].entry.target, "https://fixture.test/page");
            assert_eq!(
                state.results[1].entry.history_browser_id.as_deref(),
                Some("org.mozilla.firefox.desktop")
            );
            assert_eq!(
                state.results[2].entry.history_browser_id.as_deref(),
                Some("google-chrome.desktop")
            );
            assert_eq!(state.results[1].entry.icon, "firefox");
            assert!(state.results[1].entry.detail.starts_with("Firefox Fixture"));
        }
        activate_row(&panel, 1);
        assert!(
            !panel.borrow().window.is_visible(),
            "Firefox did not accept its visit"
        );
        let opened = PathBuf::from(&home).join("opened-firefox-url");
        wait_for(|| {
            std::fs::read_to_string(&opened).is_ok_and(|s| s.trim() == "https://fixture.test/page")
        });
        assert!(
            !PathBuf::from(&home).join("opened-url").exists(),
            "the history visit opened in the default browser"
        );
        let panel = Rc::new(RefCell::new(build(&app)));
        connect(&panel);
        let entry = panel.borrow().entry.clone();
        show_panel(&panel.borrow());
        refresh_on_show(&panel);
        entry.set_text("Spotlight Test Zebra");
        wait_for(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.target == "spotlight-test-zebra.desktop")
        });
        open_selected(&panel);
        assert!(!panel.borrow().window.is_visible());
        entry.set_text("");
        show_panel(&panel.borrow());
        refresh_on_show(&panel);
        assert_eq!(
            panel.borrow().results[0].entry.target,
            "spotlight-test-zebra.desktop"
        );
        assert_eq!(
            panel.borrow().empty.text().as_str(),
            "Recentes no Spotlight"
        );

        let privacy = gio::Settings::new("org.gnome.desktop.privacy");
        privacy.set_boolean("remember-app-usage", true).unwrap();
        let gnome = glib::user_data_dir().join("gnome-shell");
        std::fs::create_dir_all(&gnome).unwrap();
        std::fs::write(
            gnome.join("application_state"),
            r#"<application-state>
          <context id="">
            <application id="spotlight-test-zebra.desktop" score="50" last-seen="10"/>
            <application id="google-chrome.desktop" score="1" last-seen="20"/>
          </context>
        </application-state>"#,
        )
        .unwrap();
        refresh_on_show(&panel);
        assert_eq!(
            panel.borrow().results[0].entry.target,
            "google-chrome.desktop"
        );
        assert_eq!(panel.borrow().empty.text().as_str(), "Recentes no GNOME");

        privacy.set_boolean("remember-app-usage", false).unwrap();
        refresh_on_show(&panel);
        assert_eq!(
            panel.borrow().results[0].entry.target,
            "spotlight-test-zebra.desktop"
        );
        assert_eq!(
            panel.borrow().empty.text().as_str(),
            "Recentes no Spotlight"
        );

        let check = panel.borrow().recents_check.clone();
        check.set_active(false);
        assert_ne!(
            panel.borrow().empty.text().as_str(),
            "Recentes no Spotlight"
        );
        assert!(!Preferences::load().recents);
    }

    #[test]
    #[ignore = "run under xvfb-run to exercise image & video preview and command modes"]
    fn image_and_silent_video_preview_and_modes_work() {
        #[track_caller]
        fn pump(mut done: impl FnMut() -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(6);
            loop {
                for _ in 0..64 {
                    if !gtk::events_pending() {
                        break;
                    }
                    gtk::main_iteration_do(false);
                }
                if done() {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "preview smoke check timed out"
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("spotlight-preview-{nanos}"));
        std::fs::create_dir_all(&tmp).unwrap();

        // Create a valid 64x64 PNG via Pixbuf.
        let png_path = tmp.join("sample_photo.png");
        let pb = Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 64, 64).unwrap();
        pb.fill(0x33_88_ff_ff);
        pb.savev(&png_path, "png", &[]).unwrap();

        // Create a short 1s MP4 via ffmpeg if available.
        let mp4_path = tmp.join("sample_clip.mp4");
        let has_ffmpeg = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=160x120:d=1",
                "-pix_fmt",
                "yuv420p",
                mp4_path.to_str().unwrap(),
            ])
            .status()
            .is_ok_and(|s| s.success());

        let app = Application::builder()
            .application_id("dev.mmlo.Spotlight.PreviewTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        gtk::init().unwrap();
        app.register(None::<&gio::Cancellable>).unwrap();
        let panel = Rc::new(RefCell::new(build(&app)));
        connect(&panel);

        let mut files = vec![
            IndexedFile {
                title: "sample_doc.md".into(),
                title_folded: "sample_doc.md".into(),
                path: tmp.join("sample_doc.md").to_string_lossy().into_owned(),
                directory: false,
                size: 128,
                mtime: 300,
                media: MediaKind::Document,
                dimensions: None,
                usage_score: 200,
                tags: Vec::new(),
                recent_app: None,
            },
            IndexedFile {
                title: "sample_photo.png".into(),
                title_folded: "sample_photo.png".into(),
                path: png_path.to_string_lossy().into_owned(),
                directory: false,
                size: 1024,
                mtime: 100,
                media: MediaKind::Image,
                dimensions: Some((64, 64)),
                usage_score: 50,
                tags: Vec::new(),
                recent_app: None,
            },
        ];
        if has_ffmpeg {
            files.push(IndexedFile {
                title: "sample_clip.mp4".into(),
                title_folded: "sample_clip.mp4".into(),
                path: mp4_path.to_string_lossy().into_owned(),
                directory: false,
                size: 4096,
                mtime: 200,
                media: MediaKind::Video,
                dimensions: None,
                usage_score: 50,
                tags: Vec::new(),
                recent_app: None,
            });
        }
        panel.borrow_mut().files = files;

        show_panel(&panel.borrow());
        let entry = panel.borrow().entry.clone();

        // 1. Test Image Preview
        entry.set_text("sample_photo");
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().preview_image.pixbuf().is_some()
                && panel.borrow().window.allocated_width() >= 950
                && panel.borrow().preview_box.allocated_width() >= 250
        });
        assert_eq!(panel.borrow().preview_title.text().as_str(), "sample_photo.png");
        assert!(panel.borrow().preview_meta.text().contains("64×64"));

        // 2. Test Action Mode (Tab) on the selected file
        assert!(toggle_action_mode(&panel));
        assert!(panel.borrow().action_context.is_some());
        assert!(!panel.borrow().preview_box.is_visible());
        assert!(panel
            .borrow()
            .results
            .iter()
            .any(|r| r.entry.action == Action::OpenInTerminal));
        assert!(toggle_action_mode(&panel));
        assert!(panel.borrow().action_context.is_none());

        // 3. Test Silent Looping Video Preview
        if has_ffmpeg {
            entry.set_text("sample_clip");
            pump(|| {
                panel.borrow().preview_box.is_visible()
                    && panel.borrow().preview_meta.text().contains("Sem áudio (loop)")
                    && panel.borrow().preview_image.pixbuf().is_some()
            });
        }

        // 3b. Moving from a non-media row (row 0) to a media row via Up/Down opens preview
        entry.set_text("sample_doc");
        pump(|| {
            panel.borrow().results.len() == 1 && !panel.borrow().preview_box.is_visible()
        });
        entry.set_text("sample_");
        pump(|| {
            panel.borrow().results.len() >= 2
                && !panel.borrow().preview_box.is_visible()
        });
        nudge_panel(&panel, 1);
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().window.allocated_width() >= 950
        });
        nudge_panel(&panel, -1);
        pump(|| !panel.borrow().preview_box.is_visible());

        // 4. Switching to calculator mode hides preview & stops ffmpeg cleanly
        entry.set_text("= a = 15");
        pump(|| {
            !panel.borrow().preview_box.is_visible()
                && panel
                    .borrow()
                    .results
                    .first()
                    .is_some_and(|r| r.entry.action == Action::AssignVar)
        });
        open_selected(&panel);
        assert_eq!(panel.borrow().calc.vars.get("a"), Some(&15.0));
        assert!(panel.borrow().window.is_visible());
        assert_eq!(panel.borrow().entry.text().as_str(), "= ");
        entry.set_text("= a * 3.5");
        pump(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.title == "52.5")
        });

        // 5. Command mode (built-in + arbitrary shell command like > id)
        entry.set_text("> wifi");
        pump(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.target == "wifi:off")
        });
        entry.set_text("> id");
        pump(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.action == Action::RunShellInTerminal && r.entry.target == "id")
        });

        hide_panel(&panel);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
