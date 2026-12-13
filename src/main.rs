mod portal;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gdk::keys::constants as keys;
use gio::prelude::*;
use gtk::prelude::*;
use gtk::{
    Align, Application, ApplicationWindow, Box, Entry, IconSize, Image, Label, ListBox, ListBoxRow,
    Orientation, SelectionMode,
};
use pango::EllipsizeMode;
use spotlight::{search, walk_home, Action, IndexedFile, Kind, Scored};

const WIDTH: i32 = 680;

const STYLE: &str = r#"
#spotlight {
    background-color: rgba(22, 22, 24, 0.96);
    border-radius: 16px;
    border: 1px solid rgba(255, 255, 255, 0.10);
}
#query {
    background: transparent;
    border: none;
    box-shadow: none;
    color: #f5f5f7;
    font-size: 22px;
    margin: 10px 12px 6px 12px;
    caret-color: #f5f5f7;
}
#query:focus {
    border: none;
    box-shadow: none;
}
#results {
    background: transparent;
    margin: 0 8px 8px 8px;
}
#results row {
    border-radius: 10px;
}
#results row:selected {
    background-color: rgba(255, 255, 255, 0.14);
}
#results label.title {
    color: #f5f5f7;
    font-size: 15px;
}
#results label.detail {
    color: rgba(245, 245, 247, 0.58);
    font-size: 12px;
}
#results label.kind {
    color: rgba(245, 245, 247, 0.46);
    font-size: 12px;
}
"#;

struct Panel {
    window: ApplicationWindow,
    entry: Entry,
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
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Spotlight")
        .decorated(false)
        .resizable(false)
        .default_width(WIDTH)
        .build();
    window.set_widget_name("spotlight");
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_keep_above(true);
    window.set_type_hint(gdk::WindowTypeHint::Utility);
    enable_transparency(&window);
    window.connect_screen_changed(|window, _| enable_transparency(window));
    window.connect_draw(|_, context| {
        context.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        context.set_operator(cairo::Operator::Source);
        let _ = context.paint();
        context.set_operator(cairo::Operator::Over);
        glib::Propagation::Proceed
    });

    let provider = gtk::CssProvider::new();
    let _ = provider.load_from_data(STYLE.as_bytes());
    if let Some(screen) = gtk::prelude::WidgetExt::screen(&window) {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let root = Box::new(Orientation::Vertical, 0);
    let entry = Entry::new();
    entry.set_widget_name("query");
    entry.set_placeholder_text(Some("Search applications, files, and the web"));
    entry.set_icon_from_icon_name(gtk::EntryIconPosition::Primary, Some("edit-find"));
    entry.set_has_frame(false);
    let list = ListBox::new();
    list.set_widget_name("results");
    list.set_selection_mode(SelectionMode::Single);
    list.set_activate_on_single_click(true);
    root.add(&entry);
    root.add(&list);
    window.add(&root);

    let apps = load_applications();
    Panel {
        window,
        entry,
        list,
        apps,
        files: Vec::new(),
        results: Vec::new(),
        seen_focus: Cell::new(false),
    }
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
    {
        let mut panel = panel.borrow_mut();
        panel.results = results;
        rebuild(&panel.list, &panel.results);
        panel.window.resize(WIDTH, panel_height(count));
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

fn result_row(result: &Scored) -> ListBoxRow {
    let row = ListBoxRow::new();
    let outer = Box::new(Orientation::Horizontal, 12);
    outer.set_margin_top(6);
    outer.set_margin_bottom(6);
    outer.set_margin_start(10);
    outer.set_margin_end(10);
    let image = if result.entry.icon.contains('/') {
        Image::from_file(&result.entry.icon)
    } else {
        Image::from_icon_name(Some(&result.entry.icon), IconSize::Dnd)
    };
    image.set_pixel_size(28);
    let text = Box::new(Orientation::Vertical, 1);
    text.set_hexpand(true);
    let title = Label::new(Some(&result.entry.title));
    title.set_halign(Align::Start);
    title.set_ellipsize(EllipsizeMode::End);
    title.style_context().add_class("title");
    text.add(&title);
    if !result.entry.detail.is_empty() {
        let detail = Label::new(Some(&result.entry.detail));
        detail.set_halign(Align::Start);
        detail.set_ellipsize(EllipsizeMode::Middle);
        detail.style_context().add_class("detail");
        text.add(&detail);
    }
    let kind = Label::new(Some(kind_name(result.entry.kind, result.entry.directory)));
    kind.set_halign(Align::End);
    kind.set_valign(Align::Center);
    kind.style_context().add_class("kind");
    outer.add(&image);
    outer.add(&text);
    outer.add(&kind);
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

fn panel_height(rows: usize) -> i32 {
    let list = if rows == 0 { 0 } else { rows as i32 * 52 + 8 };
    76 + list
}

fn show_panel(panel: &Panel) {
    panel.seen_focus.set(false);
    panel.window.show_all();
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
    let (width, height) = window.size();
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
