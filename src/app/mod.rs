pub(crate) mod clipboard_watch;
pub(crate) mod dispatch;
pub(crate) mod monitors;

pub(crate) use dispatch::{
    activate_row, clear_file_buffer, exit_action_mode, exit_buffer_mode, nudge_panel,
    open_selected, paste_selected_direct, refresh, refresh_on_show, retry_history, step_history,
    sync_async_queries, sync_history, toggle_action_mode, toggle_buffer_mode,
    toggle_buffer_selected, update_preview_for_row,
};
pub(crate) use monitors::{start_file_index, start_file_monitors};

use crate::preferences::Preferences;
use crate::recents::Recents;
use crate::ui::row::result_row;
use crate::ui::style::{self, Palette, CARD_WIDTH, PAD, PREVIEW_PANE_WIDTH};
use crate::workers::{history_sources, AsyncQueryState, HistoryState};
use gdk::keys::constants as keys;
use gio::prelude::*;
use gtk::prelude::*;
use gtk::{
    Align, Application, ApplicationWindow, Box, Entry, IconSize, Image, Label, ListBox,
    Orientation, Overlay, SelectionMode, Separator, Stack,
};
use pango::EllipsizeMode;
use spotlight::{
    ai,
    clipboard::ClipboardHistory,
    file_buffer::FileBuffer,
    frecency::FrecencyStore,
    i18n, parse_mode, plugins, preview,
    quicklinks::{QuicklinkStore, SnippetStore},
    scripts, windows, Action, CalcContext, Entry as SpotEntry, IndexedFile, Kind, MediaKind,
    PreparedEntry, QueryMode, Scored, VISIBLE_RESULTS,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::Child;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc, Arc, Mutex, RwLock,
};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const ROW_HEIGHT: i32 = 50;
pub(crate) const PEEK_HEIGHT: i32 = 22;
pub(crate) const FOOTER_HEIGHT: i32 = 26;
pub(crate) const INITIAL_RENDER_BATCH: usize = 12;
pub(crate) const RENDER_BATCH_STEP: usize = 16;
pub(crate) const FTS_QUERY_LIMIT: usize = 32;
pub(crate) const RECENT_APPS_LIMIT: usize = 24;

pub(crate) type BufferOpReply = (String, Option<PathBuf>, Vec<String>);

#[derive(Default)]
pub(crate) struct AiSessionState {
    pub(crate) generation: Arc<AtomicU64>,
    pub(crate) active_child: ai::ActiveAiChild,
    pub(crate) prompt: String,
    pub(crate) backend_label: String,
    pub(crate) response: String,
    pub(crate) streaming: bool,
}

impl AiSessionState {
    pub(crate) fn cancel(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.streaming = false;
        ai::cancel_active_child(&self.active_child);
    }
}

pub(crate) struct Panel {
    pub(crate) window: ApplicationWindow,
    pub(crate) layer_shell: bool,
    pub(crate) css_provider: gtk::CssProvider,
    pub(crate) theme_palette: Rc<Cell<Palette>>,
    pub(crate) gnome_theme_settings: Option<gio::Settings>,
    pub(crate) entry: Entry,
    pub(crate) hint: Label,
    pub(crate) buffer_pill: Label,
    pub(crate) mode_pill: Label,
    pub(crate) empty: Label,
    pub(crate) scroller: gtk::ScrolledWindow,
    pub(crate) list: ListBox,
    pub(crate) footer: Box,
    pub(crate) footer_count: Label,
    pub(crate) preview_sep: Separator,
    pub(crate) preview_box: Box,
    pub(crate) preview_image: Image,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) preview_text: Label,
    pub(crate) preview_title: Label,
    pub(crate) preview_meta: Label,
    pub(crate) preview_ctrl: preview::PreviewController,
    pub(crate) apps: Vec<SpotEntry>,
    pub(crate) prepared_apps: Vec<PreparedEntry>,
    pub(crate) vscode_recents: Vec<PreparedEntry>,
    pub(crate) combined_catalog: Vec<PreparedEntry>,
    pub(crate) user_plugins: Arc<RwLock<Vec<plugins::UserPluginSpec>>>,
    pub(crate) script_commands: Vec<scripts::ScriptCommand>,
    pub(crate) files: Vec<IndexedFile>,
    pub(crate) windows_async: AsyncQueryState<windows::OpenWindow>,
    pub(crate) needs_gnome_ext_notice: bool,
    pub(crate) results: Vec<Scored>,
    pub(crate) rendered_count: usize,
    pub(crate) gear: gtk::ToggleButton,
    pub(crate) options: gtk::Box,
    pub(crate) plugins_box: gtk::Box,
    pub(crate) history_check: gtk::CheckButton,
    pub(crate) recents_check: gtk::CheckButton,
    pub(crate) clipboard_persist_check: gtk::CheckButton,
    pub(crate) lite_check: gtk::CheckButton,
    pub(crate) preference_error: Label,
    pub(crate) prefs: Preferences,
    pub(crate) recents: Recents,
    pub(crate) frecency: FrecencyStore,
    pub(crate) quicklinks: QuicklinkStore,
    pub(crate) snippets: SnippetStore,
    pub(crate) file_buffer: FileBuffer,
    pub(crate) buffer_mode: bool,
    pub(crate) ai_state: AiSessionState,
    #[allow(deprecated)]
    pub(crate) ai_tx: Option<glib::Sender<(u64, String, String, bool)>>,
    #[allow(deprecated)]
    pub(crate) script_out_tx: Option<glib::Sender<(u64, String, scripts::ScriptExecResult)>>,
    pub(crate) script_generation: u64,
    #[allow(deprecated)]
    pub(crate) rates_tx: Option<glib::Sender<bool>>,
    #[allow(deprecated)]
    pub(crate) buffer_tx: Option<glib::Sender<BufferOpReply>>,
    pub(crate) script_preview: Option<(String, String, bool, bool)>,
    pub(crate) history: HistoryState,
    pub(crate) fts: AsyncQueryState<IndexedFile>,
    pub(crate) providers: Arc<RwLock<Vec<plugins::SearchProviderSpec>>>,
    pub(crate) plugin_registry: plugins::PluginRegistry,
    pub(crate) plugin_async: AsyncQueryState<plugins::PluginHit>,
    pub(crate) calc: CalcContext,
    pub(crate) calc_notice: Option<String>,
    pub(crate) window_notice: Option<String>,
    pub(crate) clipboard: Rc<RefCell<ClipboardHistory>>,
    pub(crate) action_context: Option<SpotEntry>,
    pub(crate) saved_query: Option<String>,
    pub(crate) index_cancel: Arc<AtomicBool>,
    pub(crate) index_generation: Arc<AtomicU64>,
    pub(crate) file_event_tx: Option<mpsc::Sender<(PathBuf, bool)>>,
    pub(crate) file_monitors: Vec<gio::FileMonitor>,
    pub(crate) plugin_monitors: Vec<gio::FileMonitor>,
    pub(crate) script_monitors: Vec<gio::FileMonitor>,
    pub(crate) sleep_timer: Option<glib::SourceId>,
    pub(crate) wl_paste_stop: Arc<AtomicBool>,
    pub(crate) wl_paste_child: Arc<Mutex<Option<Child>>>,
    pub(crate) hiding: bool,
    pub(crate) seen_focus: Cell<bool>,
    pub(crate) in_drag: Rc<Cell<bool>>,
    pub(crate) weak_self: Option<std::rc::Weak<RefCell<Panel>>>,
}

pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn build(app: &Application) -> Panel {
    let colors = style::palette();
    let theme_palette = Rc::new(Cell::new(colors));

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Spotlight")
        .decorated(false)
        .resizable(true)
        .default_width(style::window_width(false))
        .build();
    window.set_widget_name("spotlight");
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_keep_above(true);
    window.set_type_hint(gdk::WindowTypeHint::Utility);
    let layer_shell = crate::wayland::try_init_layer_shell(&window);
    enable_transparency(&window);
    window.connect_screen_changed(|window, _| enable_transparency(window));
    if !layer_shell {
        window.connect_size_allocate(|window, _| center(window, false, None));
    }
    let draw_palette = theme_palette.clone();
    window.connect_draw(move |widget, context| {
        style::paint_card(widget, context, draw_palette.get());
        glib::Propagation::Proceed
    });

    let css_provider = gtk::CssProvider::new();
    let _ = css_provider.load_from_data(style::stylesheet(&colors).as_bytes());
    if let Some(screen) = gtk::prelude::WidgetExt::screen(&window) {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &css_provider,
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
    let hint = Label::new(Some(&i18n::tr("search.placeholder")));
    hint.set_widget_name("hint");
    hint.set_halign(Align::Start);
    hint.set_valign(Align::Center);
    hint.set_ellipsize(EllipsizeMode::End);
    hint.set_sensitive(false);
    query.add(&entry);
    query.add_overlay(&hint);
    query.set_overlay_pass_through(&hint, true);

    let buffer_pill = Label::new(None);
    buffer_pill.set_widget_name("buffer-pill");
    buffer_pill.set_valign(Align::Center);
    buffer_pill.set_no_show_all(true);

    let mode_pill = Label::new(None);
    mode_pill.set_widget_name("mode-pill");
    mode_pill.set_valign(Align::Center);
    mode_pill.set_no_show_all(true);

    field.add(&search_icon);
    field.add(&query);
    field.add(&buffer_pill);
    field.add(&mode_pill);

    let gear = gtk::ToggleButton::new();
    gear.set_image(Some(&Image::from_icon_name(
        Some("emblem-system-symbolic"),
        IconSize::Button,
    )));
    gear.set_relief(gtk::ReliefStyle::None);
    gear.set_tooltip_text(Some(&i18n::tr("settings.tooltip")));
    gear.set_focus_on_click(false);
    field.add(&gear);

    let prefs = Preferences::load();
    let options = Box::new(Orientation::Vertical, 4);
    options.set_no_show_all(true);
    options.set_margin_start(20);
    options.set_margin_bottom(8);
    let history_check = gtk::CheckButton::with_label(&i18n::tr("settings.history"));
    history_check.set_active(prefs.history);
    let recents_check = gtk::CheckButton::with_label(&i18n::tr("settings.recents"));
    recents_check.set_active(prefs.recents);
    let clipboard_persist_check =
        gtk::CheckButton::with_label(&i18n::tr("settings.persist_clipboard"));
    clipboard_persist_check.set_active(prefs.persist_clipboard);
    clipboard_persist_check.set_sensitive(!prefs.lite_mode);
    let lite_check = gtk::CheckButton::with_label(&i18n::tr("settings.lite_mode"));
    lite_check.set_active(prefs.lite_mode);
    let plugins_box = Box::new(Orientation::Vertical, 2);
    plugins_box.set_no_show_all(true);
    let preference_error = Label::new(None);
    preference_error.set_halign(Align::Start);
    preference_error.set_no_show_all(true);
    options.add(&history_check);
    options.add(&recents_check);
    options.add(&clipboard_persist_check);
    options.add(&lite_check);
    options.add(&plugins_box);
    options.add(&preference_error);
    history_check.show();
    recents_check.show();
    clipboard_persist_check.show();
    lite_check.show();

    let separator = Separator::new(Orientation::Horizontal);
    let empty = Label::new(Some(&i18n::tr("search.no_results")));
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
    list.set_hexpand(true);

    let scroller = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    scroller.set_widget_name("results-scroll");
    scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroller.set_overlay_scrolling(true);
    scroller.set_propagate_natural_height(false);
    scroller.set_hexpand(true);
    scroller.set_size_request(CARD_WIDTH - 12, -1);
    scroller.add(&list);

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

    let preview_stack = Stack::new();
    preview_stack.set_homogeneous(false);
    preview_stack.set_hexpand(true);
    preview_stack.set_vexpand(true);

    let preview_image = Image::new();
    preview_image.set_halign(Align::Center);
    preview_image.set_valign(Align::Center);
    preview_stack.add_named(&preview_image, "image");

    let preview_scroll =
        gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    preview_scroll.set_widget_name("preview-scroll");
    preview_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    preview_scroll.set_overlay_scrolling(true);
    preview_scroll.set_size_request(preview::PREVIEW_WIDTH, preview::PREVIEW_HEIGHT);
    let preview_text = Label::new(None);
    preview_text.set_widget_name("preview-text");
    preview_text.set_xalign(0.0);
    preview_text.set_yalign(0.0);
    preview_text.set_halign(Align::Start);
    preview_text.set_valign(Align::Start);
    preview_text.set_line_wrap(true);
    preview_text.set_line_wrap_mode(pango::WrapMode::WordChar);
    preview_text.set_max_width_chars(38);
    preview_text.set_selectable(false);
    preview_scroll.add(&preview_text);
    preview_stack.add_named(&preview_scroll, "text");

    preview_frame.add(&preview_stack);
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

    let preview_ctrl = preview::PreviewController::new(
        preview_stack,
        preview_image.clone(),
        preview_text.clone(),
        preview_meta.clone(),
    );

    body.add(&scroller);
    body.add(&preview_sep);
    body.add(&preview_box);

    let footer = Box::new(Orientation::Horizontal, 8);
    footer.set_widget_name("results-footer");
    footer.set_no_show_all(true);
    let footer_count = Label::new(None);
    footer_count.set_halign(Align::Start);
    footer_count.set_hexpand(true);
    footer_count.show();
    let footer_hint = Label::new(Some(&i18n::tr("footer.hint")));
    footer_hint.set_halign(Align::End);
    footer_hint.show();
    footer.add(&footer_count);
    footer.add(&footer_hint);

    root.add(&field);
    root.add(&options);
    root.add(&separator);
    root.add(&empty);
    root.add(&body);
    root.add(&footer);
    window.add(&root);

    let apps = load_applications();
    let prepared_apps: Vec<PreparedEntry> =
        apps.iter().cloned().map(PreparedEntry::from_entry).collect();
    // VS Code recents are loaded asynchronously off the GTK main thread in `connect()`.
    let vscode_recents = Vec::new();
    let combined_catalog = build_combined_catalog(&prepared_apps, &vscode_recents, prefs.lite_mode);
    let user_plugins = Arc::new(RwLock::new(plugins::load_user_plugins()));
    let script_commands = scripts::load_scripts();
    let providers = Arc::new(RwLock::new(if prefs.lite_mode {
        Vec::new()
    } else {
        plugins::discover_search_providers()
    }));
    let plugin_registry = if prefs.lite_mode {
        plugins::PluginRegistry::default()
    } else {
        let reg = plugins::PluginRegistry::load();
        reg.set_disabled_plugins(&prefs.disabled_plugins);
        reg.warm_autostart_plugins();
        reg
    };

    let recents = Recents::load(prefs.recents);
    let frecency = FrecencyStore::load(prefs.recents);
    let quicklinks = QuicklinkStore::load();
    let snippets = SnippetStore::load();
    let clipboard = Rc::new(RefCell::new(ClipboardHistory::open_persistent(
        prefs.persist_clipboard && !prefs.lite_mode,
    )));
    let gnome_theme_settings = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup("org.gnome.desktop.interface", true))
        .filter(|s| s.has_key("color-scheme"))
        .map(|s| gio::Settings::new_full(&s, gio::SettingsBackend::NONE, None));

    Panel {
        window,
        layer_shell,
        css_provider,
        theme_palette,
        gnome_theme_settings,
        entry,
        hint,
        buffer_pill,
        mode_pill,
        empty,
        scroller,
        list,
        footer,
        footer_count,
        preview_sep,
        preview_box,
        preview_image,
        preview_text,
        preview_title,
        preview_meta,
        preview_ctrl,
        apps,
        prepared_apps,
        vscode_recents,
        combined_catalog,
        user_plugins,
        script_commands,
        files: Vec::new(),
        windows_async: AsyncQueryState::default(),
        needs_gnome_ext_notice: false,
        results: Vec::new(),
        rendered_count: 0,
        gear,
        options,
        plugins_box,
        history_check,
        recents_check,
        clipboard_persist_check,
        lite_check,
        preference_error,
        prefs,
        recents,
        frecency,
        quicklinks,
        snippets,
        file_buffer: FileBuffer::default(),
        buffer_mode: false,
        ai_state: AiSessionState::default(),
        ai_tx: None,
        script_out_tx: None,
        script_generation: 0,
        rates_tx: None,
        buffer_tx: None,
        script_preview: None,
        history: HistoryState::default(),
        fts: AsyncQueryState::default(),
        providers,
        plugin_registry,
        plugin_async: AsyncQueryState::default(),
        calc: CalcContext::with_cached_rates(),
        calc_notice: None,
        window_notice: None,
        clipboard,
        action_context: None,
        saved_query: None,
        index_cancel: Arc::new(AtomicBool::new(false)),
        index_generation: Arc::new(AtomicU64::new(0)),
        file_event_tx: None,
        file_monitors: Vec::new(),
        plugin_monitors: Vec::new(),
        script_monitors: Vec::new(),
        sleep_timer: None,
        wl_paste_stop: Arc::new(AtomicBool::new(false)),
        wl_paste_child: Arc::new(Mutex::new(None)),
        hiding: false,
        seen_focus: Cell::new(false),
        in_drag: Rc::new(Cell::new(false)),
        weak_self: None,
    }
}

pub(crate) fn apply_theme(panel: &RefCell<Panel>, dark: bool) {
    let should_refresh = {
        let Ok(mut state) = panel.try_borrow_mut() else {
            return;
        };
        let next = style::palette_for(dark);
        if state.theme_palette.get() == next {
            return;
        }
        state.theme_palette.set(next);
        let _ = state
            .css_provider
            .load_from_data(style::stylesheet(&next).as_bytes());
        state.rendered_count = 0;
        state.window.queue_draw();
        state.window.is_visible()
    };
    if should_refresh {
        refresh(panel);
    }
}

fn connect_theme_watchers(panel: &Rc<RefCell<Panel>>) {
    if let Some(settings) = gtk::Settings::default() {
        let weak = Rc::downgrade(panel);
        settings.connect_notify_local(Some("gtk-application-prefer-dark-theme"), move |_, _| {
            if let Some(p) = weak.upgrade() {
                apply_theme(&p, style::prefers_dark());
            }
        });
        let weak = Rc::downgrade(panel);
        settings.connect_notify_local(Some("gtk-theme-name"), move |_, _| {
            if let Some(p) = weak.upgrade() {
                apply_theme(&p, style::prefers_dark());
            }
        });
    }
    let gnome_settings = panel.borrow().gnome_theme_settings.clone();
    if let Some(gs) = gnome_settings {
        let weak = Rc::downgrade(panel);
        gs.connect_changed(Some("color-scheme"), move |settings, _| {
            if let Some(p) = weak.upgrade() {
                let scheme = settings.string("color-scheme");
                let dark = if scheme.contains("prefer-dark") {
                    true
                } else if scheme.contains("prefer-light") {
                    false
                } else {
                    style::prefers_dark()
                };
                apply_theme(&p, dark);
            }
        });
    }
}

pub(crate) fn cancel_monitors(list: &mut Vec<gio::FileMonitor>) {
    for monitor in list.drain(..) {
        monitor.cancel();
    }
}

pub(crate) fn connect(panel: &Rc<RefCell<Panel>>) {
    panel.borrow_mut().weak_self = Some(Rc::downgrade(panel));
    monitors::connect_history_worker(panel);
    monitors::connect_fts_worker(panel);
    monitors::connect_plugin_worker(panel);
    monitors::connect_windows_worker(panel);
    monitors::connect_file_event_worker(panel);
    monitors::connect_ai_script_rates_buffer_channels(panel);
    clipboard_watch::connect_clipboard_listener(panel);
    connect_theme_watchers(panel);
    monitors::start_plugin_monitors(panel);
    monitors::start_script_monitors(panel);
    monitors::start_vscode_recents_loader(panel);
    monitors::rebuild_plugin_toggles(panel);

    let gear = panel.borrow().gear.clone();
    let weak_gear = Rc::downgrade(panel);
    gear.connect_toggled(move |gear| {
        let Some(panel) = weak_gear.upgrade() else {
            return;
        };
        panel.borrow().options.set_visible(gear.is_active());
        refresh(&panel);
    });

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
                state.combined_catalog = build_combined_catalog(
                    &state.prepared_apps,
                    &state.vscode_recents,
                    state.prefs.lite_mode,
                );
            }
            if panel.borrow().window.is_visible() {
                sync_history(&panel);
                refresh(&panel);
            }
        }
    });
    let stop_wl = panel.borrow().wl_paste_stop.clone();
    let wl_child = panel.borrow().wl_paste_child.clone();
    panel.borrow().window.connect_destroy(move |_| {
        stop_wl.store(true, Ordering::Release);
        if let Ok(mut guard) = wl_child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = std::thread::Builder::new()
                    .name("spot-wl-reap".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
            }
        }
        let _ = &monitor;
    });

    let history_check = panel.borrow().history_check.clone();
    let recents_check = panel.borrow().recents_check.clone();
    let clipboard_persist_check = panel.borrow().clipboard_persist_check.clone();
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
            state.frecency.set_enabled(check.is_active());
            let result = state.prefs.save().and(recent_result);
            pref_result(&state, result);
        }
        refresh(&panel);
    });

    let panel_check = Rc::downgrade(panel);
    clipboard_persist_check.connect_toggled(move |check| {
        let Some(panel) = panel_check.upgrade() else {
            return;
        };
        {
            let mut state = panel.borrow_mut();
            state.prefs.persist_clipboard = check.is_active();
            state
                .clipboard
                .borrow_mut()
                .set_persistent(check.is_active() && !state.prefs.lite_mode);
            let result = state.prefs.save();
            pref_result(&state, result);
        }
        refresh(&panel);
    });

    let panel_check = Rc::downgrade(panel);
    lite_check.connect_toggled(move |check| {
        let Some(panel) = panel_check.upgrade() else {
            return;
        };
        let is_lite = check.is_active();
        {
            let mut state = panel.borrow_mut();
            state.prefs.lite_mode = is_lite;
            state.clipboard_persist_check.set_sensitive(!is_lite);
            state.index_cancel.store(true, Ordering::Relaxed);
            cancel_monitors(&mut state.file_monitors);
            cancel_monitors(&mut state.plugin_monitors);
            cancel_monitors(&mut state.script_monitors);
            state.fts.clear();
            state.plugin_async.clear();
            state
                .clipboard
                .borrow_mut()
                .set_persistent(state.prefs.persist_clipboard && !is_lite);
            if is_lite {
                state.vscode_recents.clear();
                if let Ok(mut guard) = state.providers.write() {
                    guard.clear();
                }
                state.plugin_registry.clear();
            } else {
                if let Ok(mut guard) = state.providers.write() {
                    *guard = plugins::discover_search_providers();
                }
                state.plugin_registry.reload();
                let disabled = state.prefs.disabled_plugins.clone();
                state.plugin_registry.set_disabled_plugins(&disabled);
                state.plugin_registry.warm_autostart_plugins();
            }
            state.script_commands = scripts::load_scripts();
            state.combined_catalog = build_combined_catalog(
                &state.prepared_apps,
                &state.vscode_recents,
                state.prefs.lite_mode,
            );
            let result = state.prefs.save();
            pref_result(&state, result);
        }
        monitors::start_file_index(&panel);
        monitors::start_file_monitors(&panel);
        monitors::start_plugin_monitors(&panel);
        monitors::start_script_monitors(&panel);
        if !is_lite {
            monitors::start_vscode_recents_loader(&panel);
        }
        monitors::rebuild_plugin_toggles(&panel);
        refresh(&panel);
    });

    let panel_changed = panel.clone();
    panel.borrow().entry.connect_changed(move |_| {
        {
            let Ok(mut st) = panel_changed.try_borrow_mut() else {
                return;
            };
            if st.hiding {
                return;
            }
            let q = st.entry.text().to_string();
            let (mode, _) = parse_mode(&q);
            if mode != QueryMode::Ai {
                st.ai_state.cancel();
            }
            st.script_preview = None;
            st.window_notice = None;
        }
        sync_history(&panel_changed);
        sync_async_queries(&panel_changed);
        refresh(&panel_changed);
    });

    let weak_scroll = Rc::downgrade(panel);
    let scroller_vadj = panel.borrow().scroller.vadjustment();
    scroller_vadj.connect_value_changed(move |vadj| {
        let Some(panel) = weak_scroll.upgrade() else {
            return;
        };
        let Ok(mut state) = panel.try_borrow_mut() else {
            return;
        };
        if state.rendered_count < state.results.len()
            && vadj.value() + vadj.page_size() >= vadj.upper() - f64::from(ROW_HEIGHT * 3)
        {
            let next_target = state.rendered_count + RENDER_BATCH_STEP;
            ensure_rows_rendered(&mut state, next_target);
        }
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
            let mods = event.state();
            if key == keys::Escape {
                if exit_action_mode(&panel_keys) || exit_buffer_mode(&panel_keys) {
                    return glib::Propagation::Stop;
                }
                hide_panel(&panel_keys);
                return glib::Propagation::Stop;
            }
            if (key == keys::Tab
                || (key == keys::Return && mods.contains(gdk::ModifierType::CONTROL_MASK)))
                && toggle_action_mode(&panel_keys)
            {
                return glib::Propagation::Stop;
            }
            if key == keys::Left && mods.contains(gdk::ModifierType::MOD1_MASK) {
                if exit_action_mode(&panel_keys) || exit_buffer_mode(&panel_keys) {
                    return glib::Propagation::Stop;
                }
                if step_history(&panel_keys, false) {
                    return glib::Propagation::Stop;
                }
            }
            if key == keys::Up
                && mods.contains(gdk::ModifierType::MOD1_MASK)
                && toggle_buffer_selected(&panel_keys)
            {
                return glib::Propagation::Stop;
            }
            if key == keys::Down
                && mods.contains(gdk::ModifierType::MOD1_MASK)
                && toggle_buffer_mode(&panel_keys)
            {
                return glib::Propagation::Stop;
            }
            if key == keys::BackSpace
                && mods.contains(gdk::ModifierType::MOD1_MASK)
                && clear_file_buffer(&panel_keys)
            {
                return glib::Propagation::Stop;
            }
            if key == keys::F5 && retry_history(&panel_keys) {
                return glib::Propagation::Stop;
            }
            if key == keys::Return || key == keys::KP_Enter {
                if mods.contains(gdk::ModifierType::SHIFT_MASK) {
                    paste_selected_direct(&panel_keys);
                } else {
                    open_selected(&panel_keys);
                }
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
            if key == keys::Page_Up || key == keys::KP_Page_Up {
                nudge_panel(&panel_keys, -(VISIBLE_RESULTS as i32));
                return glib::Propagation::Stop;
            }
            if key == keys::Page_Down || key == keys::KP_Page_Down {
                nudge_panel(&panel_keys, VISIBLE_RESULTS as i32);
                return glib::Propagation::Stop;
            }
            if (key == keys::Home || key == keys::KP_Home)
                && mods.contains(gdk::ModifierType::CONTROL_MASK)
            {
                nudge_panel(&panel_keys, -(i32::MAX / 2));
                return glib::Propagation::Stop;
            }
            if (key == keys::End || key == keys::KP_End)
                && mods.contains(gdk::ModifierType::CONTROL_MASK)
            {
                nudge_panel(&panel_keys, i32::MAX / 2);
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
        if let Ok(st) = panel_focus.try_borrow() {
            st.seen_focus.set(true);
        }
        glib::Propagation::Proceed
    });
    let panel_blur = panel.clone();
    panel.borrow().window.connect_focus_out_event(move |_, _| {
        match panel_blur.try_borrow() {
            Ok(st) => {
                let should_hide = st.seen_focus.get() && !st.hiding && !st.in_drag.get();
                drop(st);
                if should_hide {
                    hide_panel(&panel_blur);
                }
            }
            Err(_) => {
                let weak_blur = Rc::downgrade(&panel_blur);
                glib::idle_add_local_once(move || {
                    if let Some(p) = weak_blur.upgrade() {
                        let should_hide = p
                            .try_borrow()
                            .map(|st| {
                                st.seen_focus.get()
                                    && !st.hiding
                                    && !st.in_drag.get()
                                    && !st.window.has_toplevel_focus()
                            })
                            .unwrap_or(false);
                        if should_hide {
                            hide_panel(&p);
                        }
                    }
                });
            }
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

pub(crate) fn pref_result(panel: &Panel, result: std::io::Result<()>) {
    panel
        .preference_error
        .set_text(&i18n::tr("settings.save_error"));
    panel.preference_error.set_visible(result.is_err());
}

pub(crate) fn build_combined_catalog(
    prepared_apps: &[PreparedEntry],
    vscode_recents: &[PreparedEntry],
    lite_mode: bool,
) -> Vec<PreparedEntry> {
    let mut combined =
        Vec::with_capacity(prepared_apps.len() + if lite_mode { 0 } else { vscode_recents.len() });
    combined.extend(prepared_apps.iter().cloned());
    if !lite_mode {
        combined.extend(vscode_recents.iter().cloned());
    }
    combined
}

pub(crate) fn update_footer(state: &Panel, selected: Option<usize>) {
    let total = state.results.len();
    if total > VISIBLE_RESULTS {
        let current = selected.unwrap_or(0).min(total.saturating_sub(1)) + 1;
        state.footer_count.set_text(&i18n::tr_fmt(
            "footer.count",
            &[
                ("current", &current.to_string()),
                ("total", &total.to_string()),
            ],
        ));
        state.footer.show();
    } else {
        state.footer.hide();
    }
}

fn attach_drag_guard(
    row: &gtk::ListBoxRow,
    in_drag: &Rc<Cell<bool>>,
    window: &ApplicationWindow,
    weak_panel: Option<std::rc::Weak<RefCell<Panel>>>,
) {
    let flag_begin = in_drag.clone();
    row.connect_drag_begin(move |_, _| {
        flag_begin.set(true);
    });
    let flag_end = in_drag.clone();
    let weak_win = window.downgrade();
    row.connect_drag_end(move |_, _| {
        flag_end.set(false);
        let weak_w = weak_win.clone();
        let weak_p = weak_panel.clone();
        glib::idle_add_local_once(move || {
            if let Some(panel_rc) = weak_p.as_ref().and_then(|w| w.upgrade()) {
                let should_hide = {
                    let st = panel_rc.borrow();
                    st.window.is_visible() && !st.window.has_toplevel_focus()
                };
                if should_hide {
                    hide_panel(&panel_rc);
                }
            } else if let Some(w) = weak_w.upgrade() {
                if w.is_visible() && !w.has_toplevel_focus() {
                    w.hide();
                }
            }
        });
    });
}

pub(crate) fn ensure_rows_rendered(state: &mut Panel, min_count: usize) {
    let target = min_count.min(state.results.len());
    if target <= state.rendered_count {
        return;
    }
    let dark = state.theme_palette.get().dark;
    let buf_paths = state.file_buffer.paths().to_vec();
    for idx in state.rendered_count..target {
        let row = result_row(&state.results[idx], dark, &buf_paths);
        attach_drag_guard(&row, &state.in_drag, &state.window, state.weak_self.clone());
        row.show_all();
        state.list.add(&row);
    }
    state.rendered_count = target;
}

pub(crate) fn apply_scroll_for_row(scroller: &gtk::ScrolledWindow, list: &ListBox, index: usize) {
    let vadj = scroller.vadjustment();
    if index == 0 {
        vadj.set_value(0.0);
        return;
    }
    let (row_top, row_bottom) = list
        .row_at_index(index as i32)
        .map(|row| row.allocation())
        .filter(|alloc| alloc.height() > 1 && alloc.y() >= 0)
        .map(|alloc| (f64::from(alloc.y()), f64::from(alloc.y() + alloc.height())))
        .unwrap_or_else(|| {
            let top = f64::from(index as i32 * ROW_HEIGHT);
            (top, top + f64::from(ROW_HEIGHT))
        });
    let page = if vadj.page_size() > 1.0 {
        vadj.page_size()
    } else {
        f64::from(list_viewport_height(VISIBLE_RESULTS + 1))
    };
    let view_top = vadj.value();
    let view_bottom = view_top + page;
    if row_top < view_top {
        vadj.set_value(row_top);
    } else if row_bottom > view_bottom {
        if vadj.upper() < row_bottom {
            vadj.set_upper(row_bottom);
        }
        vadj.set_value((row_bottom - page).max(0.0));
    }
}

pub(crate) fn scroll_row_into_view(scroller: &gtk::ScrolledWindow, list: &ListBox, index: usize) {
    apply_scroll_for_row(scroller, list, index);
    if index > 0 {
        let weak_scroller = scroller.downgrade();
        let weak_list = list.downgrade();
        glib::idle_add_local_once(move || {
            if let (Some(scroller), Some(list)) = (weak_scroller.upgrade(), weak_list.upgrade()) {
                if list.selected_row().is_some_and(|r| r.index() == index as i32) {
                    apply_scroll_for_row(&scroller, &list, index);
                }
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rebuild_initial(
    list: &ListBox,
    scroller: &gtk::ScrolledWindow,
    results: &[Scored],
    selected: usize,
    dark: bool,
    buffer_paths: &[String],
    in_drag: &Rc<Cell<bool>>,
    window: &ApplicationWindow,
    weak_panel: Option<std::rc::Weak<RefCell<Panel>>>,
) -> usize {
    for child in list.children() {
        list.remove(&child);
    }
    let initial = results.len().min(INITIAL_RENDER_BATCH.max(selected + 4));
    for result in &results[..initial] {
        let row = result_row(result, dark, buffer_paths);
        attach_drag_guard(&row, in_drag, window, weak_panel.clone());
        list.add(&row);
    }
    list.show_all();
    if results.is_empty() {
        list.unselect_all();
        scroller.vadjustment().set_value(0.0);
    } else if let Some(row) = list.row_at_index(selected as i32) {
        list.select_row(Some(&row));
        scroll_row_into_view(scroller, list, selected);
    }
    initial
}

pub(crate) fn list_viewport_height(rows: usize) -> i32 {
    if rows == 0 {
        0
    } else if rows <= VISIBLE_RESULTS {
        rows as i32 * ROW_HEIGHT
    } else {
        VISIBLE_RESULTS as i32 * ROW_HEIGHT + PEEK_HEIGHT
    }
}

pub(crate) fn panel_height(rows: usize, typed: bool) -> i32 {
    let body = if rows == 0 && typed {
        118
    } else {
        let footer_h = if rows > VISIBLE_RESULTS {
            FOOTER_HEIGHT
        } else {
            0
        };
        86 + list_viewport_height(rows) + footer_h
    };
    body + PAD * 2
}

pub(crate) fn monitor_max_window_height(
    window: &ApplicationWindow,
    layer_shell: bool,
) -> Option<i32> {
    let display = window.display();
    let monitor = window
        .window()
        .and_then(|w| display.monitor_at_window(&w))
        .or_else(|| display.primary_monitor())
        .or_else(|| display.monitor(0))?;
    let work_h = monitor.workarea().height();
    if layer_shell {
        let top_margin = (work_h / 5).max(32);
        Some((work_h - top_margin - 16).max(200))
    } else {
        Some((work_h - 32).max(240))
    }
}

pub(crate) fn clamp_window_height(
    window: &ApplicationWindow,
    layer_shell: bool,
    target_h: i32,
) -> i32 {
    match monitor_max_window_height(window, layer_shell) {
        Some(max_h) => target_h.min(max_h),
        None => target_h,
    }
}

pub(crate) fn show_panel(panel: &RefCell<Panel>) {
    let (window, entry, layer_shell) = {
        let state = panel.borrow();
        state.seen_focus.set(false);
        let typed = !state.entry.text().is_empty();
        let has_rows = !state.results.is_empty();
        state.hint.set_visible(!typed);
        state.empty.set_visible(!state.empty.text().is_empty());
        state.scroller.set_visible(has_rows);
        state.list.set_visible(has_rows);
        state
            .footer
            .set_visible(state.results.len() > VISIBLE_RESULTS);
        (state.window.clone(), state.entry.clone(), state.layer_shell)
    };
    window.show_all();
    {
        // Re-apply selective child visibility after show_all() without holding borrow during present().
        let state = panel.borrow();
        let typed = !state.entry.text().is_empty();
        let has_rows = !state.results.is_empty();
        state.hint.set_visible(!typed);
        state.empty.set_visible(!state.empty.text().is_empty());
        state.scroller.set_visible(has_rows);
        state.list.set_visible(has_rows);
        state
            .footer
            .set_visible(state.results.len() > VISIBLE_RESULTS);
    }
    window.present();
    entry.grab_focus();
    entry.select_region(0, -1);
    center(&window, layer_shell, None);
}

pub(crate) fn hide_panel(panel: &RefCell<Panel>) {
    let (window, entry) = {
        let mut state = panel.borrow_mut();
        state.hiding = true;
        state.seen_focus.set(false);
        state.in_drag.set(false);
        state.script_generation = state.script_generation.wrapping_add(1);
        state.action_context = None;
        state.buffer_mode = false;
        state.saved_query = None;
        state.calc_notice = None;
        state.window_notice = None;
        state.script_preview = None;
        state.ai_state.cancel();
        state.preview_ctrl.stop();
        state.preview_sep.hide();
        state.preview_box.hide();
        state.footer.hide();
        state.empty.set_text("");
        state.empty.hide();
        state.history.clear();
        state.fts.clear();
        state.plugin_async.clear();
        state.windows_async.clear();
        state.results.clear();
        state.rendered_count = 0;
        for child in state.list.children() {
            state.list.remove(&child);
        }
        state.scroller.vadjustment().set_value(0.0);
        (state.window.clone(), state.entry.clone())
    };
    window.hide();
    entry.set_text("");
    if let Ok(mut state) = panel.try_borrow_mut() {
        state.hiding = false;
    }
    spotlight::history::purge_ephemeral_snapshots();
}

pub(crate) fn center(
    window: &ApplicationWindow,
    layer_shell: bool,
    target_size: Option<(i32, i32)>,
) {
    let display = window.display();
    let monitor = display
        .default_seat()
        .and_then(|seat| seat.pointer())
        .map(|ptr| ptr.position())
        .and_then(|(_, px, py)| display.monitor_at_point(px, py))
        .or_else(|| window.window().and_then(|w| display.monitor_at_window(&w)))
        .or_else(|| display.primary_monitor())
        .or_else(|| display.monitor(0));
    let Some(monitor) = monitor else {
        return;
    };
    let geometry = monitor.workarea();
    if layer_shell {
        crate::wayland::update_layer_shell_top_margin(window, (geometry.height() / 5).max(32));
        return;
    }
    let (width, height) = target_size.unwrap_or_else(|| {
        (window.allocated_width(), window.allocated_height())
    });
    if width <= 1 || height <= 1 {
        return;
    }
    let min_x = geometry.x();
    let max_x = (geometry.x() + geometry.width() - width).max(min_x);
    let x = (geometry.x() + (geometry.width() - width) / 2).clamp(min_x, max_x);
    // Anchor top near upper fifth so growing/shrinking results never jitter the search bar.
    let min_y = geometry.y() + 16;
    let max_y = (geometry.y() + geometry.height() - height - 16).max(min_y);
    let y = (geometry.y() + (geometry.height() / 5).max(32)).clamp(min_y, max_y);
    if window.position() != (x, y) {
        window.move_(x, y);
    }
}

fn enable_transparency(window: &ApplicationWindow) {
    if let Some(visual) =
        gtk::prelude::WidgetExt::screen(window).and_then(|screen| screen.rgba_visual())
    {
        window.set_visual(Some(&visual));
    }
    window.set_app_paintable(true);
}

pub(crate) fn load_applications() -> Vec<SpotEntry> {
    let mut apps = Vec::new();
    for info in gio::AppInfo::all() {
        if !info.should_show() {
            continue;
        }
        let Some(id) = info.id() else {
            continue;
        };
        if matches!(id.as_str(), "spotlight.desktop" | "dev.mmlo.Spotlight.desktop") {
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
            preview_text: None,
            color_rgba: None,
            pinned: false,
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
