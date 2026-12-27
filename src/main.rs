mod app;
mod portal;
mod preferences;
mod recents;
mod ui;
mod wayland;
mod workers;

use app::{
    build, connect, hide_panel, refresh_on_show, show_panel, start_file_index, start_file_monitors,
    sync_history, Panel,
};
use gio::prelude::*;
use gtk::prelude::*;
use gtk::Application;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn main() {
    wayland::configure_backend_before_gtk_init();
    gtk::init().expect("GTK failed to start");
    gdk::set_program_class("Spotlight");

    let bind_shortcut = std::env::args().any(|arg| arg == "--bind");
    let args: Vec<String> = std::env::args().filter(|arg| arg != "--bind").collect();
    let app = Application::builder()
        .application_id("dev.mmlo.Spotlight")
        .build();
    let slot: Rc<RefCell<Option<Rc<RefCell<Panel>>>>> = Rc::new(RefCell::new(None));
    let bind_started = Arc::new(AtomicBool::new(false));

    let slot_for_startup = slot.clone();
    let bind_started_startup = bind_started.clone();
    app.connect_startup(move |app| {
        spotlight::history::purge_stale_pid_snapshots();
        let bind_action = gio::SimpleAction::new("bind", None);
        let app_for_bind = app.clone();
        let slot_for_bind = slot_for_startup.clone();
        let started_flag = bind_started_startup.clone();
        bind_action.connect_activate(move |_, _| {
            if started_flag.swap(true, Ordering::AcqRel) {
                return;
            }
            #[allow(deprecated)]
            let (sender, receiver) = glib::MainContext::channel(glib::Priority::DEFAULT);
            let app_for_keys = app_for_bind.clone();
            let slot_for_keys = slot_for_bind.clone();
            receiver.attach(None, move |_| {
                toggle(&app_for_keys, &slot_for_keys);
                glib::ControlFlow::Continue
            });
            portal::bind_in_background(sender, started_flag.clone());
        });
        app.add_action(&bind_action);
        if bind_shortcut {
            app.activate_action("bind", None);
        }
    });

    if bind_shortcut && app.register(None::<&gio::Cancellable>).is_ok() && app.is_remote() {
        app.activate_action("bind", None);
        if let Some(conn) = app.dbus_connection() {
            let _ = conn.flush_sync(gio::Cancellable::NONE);
        }
        return;
    }

    let slot_for_activate = slot.clone();
    app.connect_activate(move |app| toggle(app, &slot_for_activate));
    app.run_with_args(&args);
}

fn toggle(app: &Application, slot: &Rc<RefCell<Option<Rc<RefCell<Panel>>>>>) {
    if slot.borrow().is_none() {
        let panel = Rc::new(RefCell::new(build(app)));
        connect(&panel);
        start_file_index(&panel);
        start_file_monitors(&panel);
        *slot.borrow_mut() = Some(panel.clone());
        refresh_on_show(&panel);
        show_panel(&panel);
        sync_history(&panel);
        return;
    }
    let panel = slot.borrow().as_ref().unwrap().clone();
    if panel.borrow().window.is_visible() {
        hide_panel(&panel);
    } else {
        refresh_on_show(&panel);
        show_panel(&panel);
        sync_history(&panel);
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    use app::{
        activate_row, apply_theme, build_combined_catalog, clear_file_buffer, exit_buffer_mode,
        nudge_panel, open_selected, retry_history, step_history, toggle_action_mode,
        toggle_buffer_mode, toggle_buffer_selected, INITIAL_RENDER_BATCH,
    };
    use gdk_pixbuf::Pixbuf;
    use gtk::Label;
    use preferences::Preferences;
    use spotlight::{
        history, i18n, scripts, Action, Entry as SpotEntry, IndexedFile, Kind, MediaKind,
        PreparedEntry, VISIBLE_RESULTS,
    };
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use ui::row::{local_visit_time, relative_visit_time};
    use workers::{default_browser_id, history_rows, HistoryHit, HistorySource};

    fn fixture_page(len: usize) -> Vec<HistoryHit> {
        (0..len)
            .map(|n| HistoryHit {
                source: HistorySource {
                    id: "firefox.desktop".into(),
                    name: "Firefox".into(),
                    icon: "firefox".into(),
                    is_flatpak: false,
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
        i18n::set_locale_override(Some("pt-BR"));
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
        i18n::set_locale_override(Some("en"));
        for (age, expected) in [
            (0, Some("now")),
            (1, Some("1 second ago")),
            (59, Some("59 seconds ago")),
            (60, Some("1 minute ago")),
            (3600, Some("1 hour ago")),
            (7200, Some("2 hours ago")),
            (86400, None),
        ] {
            assert_eq!(
                relative_visit_time(1_000_000, 1_000_000 + age).as_deref(),
                expected
            );
        }
        i18n::reload_from_env();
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
        i18n::set_locale_override(Some("pt-BR"));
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
        show_panel(&panel);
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
        // Even while Chrome holds BEGIN EXCLUSIVE on History, the lock-free
        // snapshot reader returns all matching visits without any extension.
        wait_for(|| panel.borrow().results.len() == 8);
        assert_eq!(panel.borrow().results[1].entry.target, "https://x.com/page/9");

        // Plain search in All mode (`Post 9`, no `.com` and no `b ` prefix)
        // also finds live browser history while Chrome holds the exclusive lock.
        entry.set_text("Post 9");
        wait_for(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.target == "https://x.com/page/9")
        });

        // Dedicated Browser mode (`b Post 9`) also works while Chrome holds the lock.
        entry.set_text("b Post 9");
        wait_for(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.target == "https://x.com/page/9")
        });

        entry.set_text("https://fixture.test");
        wait_for(|| panel.borrow().history.page.is_some());
        assert!(panel
            .borrow()
            .results
            .iter()
            .any(|r| r.entry.history_browser_id.as_deref() == Some("org.mozilla.firefox.desktop")));

        entry.set_text("x.com");
        wait_for(|| panel.borrow().results.len() == 8);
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
        show_panel(&panel);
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
        show_panel(&panel);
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

        let png_path = tmp.join("sample_photo.png");
        let pb = Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 64, 64).unwrap();
        pb.fill(0x33_88_ff_ff);
        pb.savev(&png_path, "png", &[]).unwrap();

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

        show_panel(&panel);
        let entry = panel.borrow().entry.clone();

        entry.set_text("sample_photo");
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().preview_image.pixbuf().is_some()
                && panel.borrow().window.allocated_width() >= 950
                && panel.borrow().preview_box.allocated_width() >= 250
        });
        assert_eq!(
            panel.borrow().preview_title.text().as_str(),
            "sample_photo.png"
        );
        assert!(panel.borrow().preview_meta.text().contains("64×64"));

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

        if has_ffmpeg {
            let expected_loop = i18n::tr("preview.video_loop");
            entry.set_text("sample_clip");
            pump(|| {
                panel.borrow().preview_box.is_visible()
                    && panel.borrow().preview_meta.text().contains(&expected_loop)
                    && panel.borrow().preview_image.pixbuf().is_some()
            });
        }

        entry.set_text("sample_doc");
        pump(|| panel.borrow().results.len() == 1 && !panel.borrow().preview_box.is_visible());
        entry.set_text("sample_");
        pump(|| panel.borrow().results.len() >= 2 && !panel.borrow().preview_box.is_visible());
        nudge_panel(&panel, 1);
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().window.allocated_width() >= 950
        });
        nudge_panel(&panel, -1);
        pump(|| !panel.borrow().preview_box.is_visible());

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
        assert!(
            panel.borrow().empty.is_visible() && panel.borrow().empty.text().contains("15"),
            "calc_notice must remain visible after GTK3 Entry::set_text(\"= \")"
        );
        entry.set_text("= a * 3.5");
        pump(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.title == "52.5")
        });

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

    #[test]
    #[ignore = "run under xvfb-run to exercise scrollable results and lazy row hydration"]
    fn scrollable_results_lazy_hydration_and_navigation() {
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
                    "scrollable smoke check timed out"
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        let app = Application::builder()
            .application_id("dev.mmlo.Spotlight.ScrollTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        gtk::init().unwrap();
        app.register(None::<&gio::Cancellable>).unwrap();
        let panel = Rc::new(RefCell::new(build(&app)));
        connect(&panel);

        let synthetic_apps: Vec<SpotEntry> = (0..30)
            .map(|i| SpotEntry {
                title: format!("App Alpha {i:02}"),
                keywords: String::new(),
                detail: format!("Aplicativo sintético {i:02}"),
                icon: "application-x-executable".into(),
                kind: Kind::Application,
                action: Action::Launch,
                target: format!("app-alpha-{i:02}.desktop"),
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
            })
            .collect();
        {
            let mut state = panel.borrow_mut();
            state.apps = synthetic_apps;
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

        show_panel(&panel);
        let entry = panel.borrow().entry.clone();
        entry.set_text("App Alpha");

        pump(|| {
            let st = panel.borrow();
            st.results.len() == 30
                && st.rendered_count == INITIAL_RENDER_BATCH
                && st.list.children().len() == INITIAL_RENDER_BATCH
                && st.footer.is_visible()
        });
        {
            let st = panel.borrow();
            assert_eq!(
                st.footer_count.text().as_str(),
                i18n::tr_fmt("footer.count", &[("current", "1"), ("total", "30")])
            );
            assert!(
                st.window.allocated_height() < 700,
                "window grew too tall: {}",
                st.window.allocated_height()
            );
        }

        nudge_panel(&panel, VISIBLE_RESULTS as i32);
        nudge_panel(&panel, VISIBLE_RESULTS as i32);
        nudge_panel(&panel, 10);

        pump(|| {
            let st = panel.borrow();
            st.rendered_count == 30
                && st.list.children().len() == 30
                && st.list.selected_row().is_some_and(|r| r.index() == 26)
                && st.footer_count.text().as_str()
                    == i18n::tr_fmt("footer.count", &[("current", "27"), ("total", "30")])
                && st.scroller.vadjustment().value() > 0.0
        });

        hide_panel(&panel);
        assert!(!panel.borrow().window.is_visible());
        assert!(!panel.borrow().footer.is_visible());
        assert!(panel.borrow().rendered_count <= VISIBLE_RESULTS);
        assert_eq!(panel.borrow().scroller.vadjustment().value(), 0.0);
    }

    #[test]
    #[ignore = "run under xvfb-run to exercise universal preview, file buffer, emoji, devtools and live theme"]
    fn universal_preview_buffer_emoji_devtools_and_live_theme() {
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
                    "universal feature check timed out"
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("spotlight-univ-{nanos}"));
        std::fs::create_dir_all(tmp.join("pasta_demo")).unwrap();
        let rs_file = tmp.join("pasta_demo/main.rs");
        std::fs::write(&rs_file, "fn main() {\n    println!(\"Spotlight\");\n}\n").unwrap();

        let app = Application::builder()
            .application_id("dev.mmlo.Spotlight.UniversalTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        gtk::init().unwrap();
        app.register(None::<&gio::Cancellable>).unwrap();
        let panel = Rc::new(RefCell::new(build(&app)));
        connect(&panel);

        panel.borrow_mut().files = vec![
            IndexedFile::basic(
                "main.rs".into(),
                rs_file.to_string_lossy().into_owned(),
                false,
            ),
            IndexedFile::basic(
                "pasta_demo".into(),
                tmp.join("pasta_demo").to_string_lossy().into_owned(),
                true,
            ),
        ];

        show_panel(&panel);
        let entry = panel.borrow().entry.clone();

        // 1. Live code preview on existing file
        entry.set_text("/ main.rs");
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().preview_text.text().contains("println!")
        });

        // 2. File Buffer toggle (Alt+Up) + Batch mode (Alt+Down)
        assert!(toggle_buffer_selected(&panel));
        assert_eq!(panel.borrow().file_buffer.len(), 1);
        assert!(panel.borrow().buffer_pill.is_visible());
        assert!(toggle_buffer_mode(&panel));
        pump(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.action == Action::BufferAction && r.entry.target == "zip")
        });
        assert!(exit_buffer_mode(&panel));
        assert!(clear_file_buffer(&panel));

        // 3. Directory listing preview
        entry.set_text("/ pasta_demo");
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().preview_text.text().contains("main.rs")
        });

        // 4. Color swatch preview via #hex
        entry.set_text("#ff5733");
        pump(|| {
            panel.borrow().preview_box.is_visible()
                && panel.borrow().preview_image.pixbuf().is_some()
                && panel.borrow().results[0].entry.title.contains("#FF5733")
        });

        // 5. Emoji picker (`:`) in both English and Portuguese + Dynamic Snippets (`;`)
        i18n::set_locale_override(Some("pt-BR"));
        entry.set_text(":fogo");
        pump(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.target == "🔥")
        });
        i18n::set_locale_override(Some("en"));
        entry.set_text(":fire");
        pump(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.target == "🔥")
        });
        entry.set_text(";iso");
        pump(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.kind == Kind::Snippet && r.entry.target.len() == 10)
        });

        // 6. Async Window Walker (`w `, `windows`, `janelas`) must never freeze the GTK thread, even in lite_mode
        panel.borrow_mut().prefs.lite_mode = true;
        i18n::set_locale_override(Some("pt-BR"));
        let start_win = std::time::Instant::now();
        entry.set_text("w ");
        assert!(
            start_win.elapsed() < Duration::from_millis(250),
            "typing 'w ' blocked the GTK main thread!"
        );
        pump(|| panel.borrow().windows_async.loaded);
        entry.set_text("janelas");
        pump(|| panel.borrow().windows_async.loaded);
        i18n::set_locale_override(Some("en"));
        entry.set_text("windows");
        pump(|| panel.borrow().windows_async.loaded);

        // 7. Script Commands work even in lite_mode=true, via `!status` and `> status`
        let script_path = tmp.join("status.sh");
        std::fs::write(
            &script_path,
            "#!/usr/bin/env bash\n# @raycast.title System Status\n# @raycast.mode fullOutput\n# @raycast.description Show system status\necho \"SPOTLIGHT_SCRIPT_OK\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        panel.borrow_mut().script_commands = vec![scripts::ScriptCommand {
            path: script_path,
            title: "System Status".into(),
            title_folded: "system status".into(),
            description: "Show system status".into(),
            package_name: String::new(),
            icon: "utilities-terminal-symbolic".into(),
            mode: scripts::ScriptMode::FullOutput,
            arg_placeholder: None,
        }];
        entry.set_text("!status");
        pump(|| {
            panel
                .borrow()
                .results
                .first()
                .is_some_and(|r| r.entry.action == Action::ScriptRun)
        });
        open_selected(&panel);
        pump(|| {
            let st = panel.borrow();
            st.preview_box.is_visible()
                && st.preview_text.text().contains("SPOTLIGHT_SCRIPT_OK")
                && st
                    .results
                    .first()
                    .is_some_and(|r| r.entry.action == Action::Copy && r.entry.target.contains("SPOTLIGHT_SCRIPT_OK"))
        });
        entry.set_text("> system status");
        pump(|| {
            panel
                .borrow()
                .results
                .iter()
                .any(|r| r.entry.action == Action::ScriptRun && r.entry.title == "System Status")
        });
        i18n::reload_from_env();

        // 8. Live dark/light theme reload
        apply_theme(&panel, false);
        assert!(!panel.borrow().theme_palette.get().dark);
        apply_theme(&panel, true);
        assert!(panel.borrow().theme_palette.get().dark);

        hide_panel(&panel);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
