//! Background workers, debounced single-worker FileMonitor, plugin/script watchers, and async channels.

use super::dispatch::{refresh, sync_async_queries, sync_history};
use super::{
    build_combined_catalog, cancel_monitors, pref_result, BufferOpReply, Panel, FTS_QUERY_LIMIT,
};
use crate::workers::{collect_history, HistoryJob, HistoryReply};
use gio::prelude::*;
use gtk::prelude::*;
use gtk::{Align, Label};
use spotlight::{
    actions, i18n, indexer, parse_mode, plugins, scripts, windows, IndexedFile, PreparedEntry,
    QueryMode,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

#[allow(deprecated)]
pub(crate) fn connect_ai_script_rates_buffer_channels(panel: &Rc<RefCell<Panel>>) {
    let (ai_tx, ai_rx) =
        glib::MainContext::channel::<(u64, String, String, bool)>(glib::Priority::DEFAULT);
    panel.borrow_mut().ai_tx = Some(ai_tx);
    let weak = Rc::downgrade(panel);
    ai_rx.attach(None, move |(gen, label, text, done)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        {
            let Ok(mut st) = panel.try_borrow_mut() else {
                return glib::ControlFlow::Continue;
            };
            if st.ai_state.generation.load(Ordering::Acquire) != gen {
                return glib::ControlFlow::Continue;
            }
            st.ai_state.backend_label = label.clone();
            st.ai_state.response = text.clone();
            st.ai_state.streaming = !done;
            let meta = if done {
                i18n::tr_fmt("ai.done_meta", &[("label", &label)])
            } else {
                i18n::tr_fmt("ai.streaming_meta", &[("label", &label)])
            };
            st.preview_sep.show();
            st.preview_box.show();
            let title = format!("{} · {}", i18n::tr("kind.ai"), st.ai_state.prompt);
            let title_lbl = st.preview_title.clone();
            let meta_lbl = st.preview_meta.clone();
            st.preview_ctrl
                .update_streaming_text(&title, &meta, &text, &title_lbl, &meta_lbl);
        }
        refresh(&panel);
        glib::ControlFlow::Continue
    });

    let (script_tx, script_rx) = glib::MainContext::channel::<(
        u64,
        String,
        scripts::ScriptExecResult,
    )>(glib::Priority::DEFAULT);
    panel.borrow_mut().script_out_tx = Some(script_tx);
    let weak = Rc::downgrade(panel);
    script_rx.attach(None, move |(gen, title, res)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if res.mode == scripts::ScriptMode::Silent {
            return glib::ControlFlow::Continue;
        }
        let body = if res.output.is_empty() {
            if res.ok {
                i18n::tr("scripts.done_empty")
            } else {
                i18n::tr("scripts.failed_empty")
            }
        } else {
            res.output
        };
        let meta = if res.ok {
            i18n::tr("scripts.output_meta")
        } else {
            i18n::tr("scripts.error_meta")
        };
        {
            let mut st = panel.borrow_mut();
            if st.script_generation != gen || st.hiding {
                return glib::ControlFlow::Continue;
            }
            st.script_preview = Some((title.clone(), body.clone(), res.ok, false));
            let title_lbl = st.preview_title.clone();
            let meta_lbl = st.preview_meta.clone();
            st.preview_sep.show();
            st.preview_box.show();
            st.preview_ctrl.show_text(
                &format!("script:{title}:{body}"),
                &title,
                &meta,
                &body,
                &title_lbl,
                &meta_lbl,
            );
        }
        refresh(&panel);
        glib::ControlFlow::Continue
    });

    // Live reload of currency exchange rates after background `> Refresh Currency Rates`.
    let (rates_tx, rates_rx) = glib::MainContext::channel::<bool>(glib::Priority::DEFAULT_IDLE);
    panel.borrow_mut().rates_tx = Some(rates_tx);
    let weak = Rc::downgrade(panel);
    rates_rx.attach(None, move |ok| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if ok {
            panel.borrow_mut().calc.load_rates();
            if panel.borrow().window.is_visible() {
                refresh(&panel);
            }
        }
        glib::ControlFlow::Continue
    });

    // Async File Buffer ZIP / Copy completion handler (removes ONLY processed paths).
    let (buf_tx, buf_rx) = glib::MainContext::channel::<BufferOpReply>(glib::Priority::DEFAULT);
    panel.borrow_mut().buffer_tx = Some(buf_tx);
    let weak = Rc::downgrade(panel);
    buf_rx.attach(None, move |(op, zip_path, processed_paths)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        match op.as_str() {
            "zip" => {
                if let Some(zip) = zip_path {
                    let zip_str = zip.to_string_lossy().into_owned();
                    std::thread::spawn(move || {
                        let _ = actions::reveal_in_file_manager(&zip_str);
                    });
                    let mut st = panel.borrow_mut();
                    for p in &processed_paths {
                        st.file_buffer.remove(p);
                    }
                    if st.file_buffer.is_empty() {
                        st.buffer_mode = false;
                    }
                    st.rendered_count = 0;
                }
            }
            "copy_downloads" => {
                if !processed_paths.is_empty() {
                    let mut st = panel.borrow_mut();
                    for p in &processed_paths {
                        st.file_buffer.remove(p);
                    }
                    if st.file_buffer.is_empty() {
                        st.buffer_mode = false;
                    }
                    st.rendered_count = 0;
                }
            }
            "trash_all" => {
                if !processed_paths.is_empty() {
                    let mut st = panel.borrow_mut();
                    let trashed_set: std::collections::HashSet<&String> =
                        processed_paths.iter().collect();
                    for p in &processed_paths {
                        st.file_buffer.remove(p);
                    }
                    st.files.retain(|f| !trashed_set.contains(&f.path));
                    if st.file_buffer.is_empty() {
                        st.buffer_mode = false;
                    }
                    st.rendered_count = 0;
                }
            }
            _ => {}
        }
        if panel.borrow().window.is_visible() {
            refresh(&panel);
        }
        glib::ControlFlow::Continue
    });
}

#[allow(deprecated)]
pub(crate) fn start_vscode_recents_loader(panel: &Rc<RefCell<Panel>>) {
    if panel.borrow().prefs.lite_mode {
        return;
    }
    let (tx, rx) = glib::MainContext::channel::<Vec<PreparedEntry>>(glib::Priority::DEFAULT_IDLE);
    std::thread::spawn(move || {
        indexer::lower_background_priority();
        let entries: Vec<PreparedEntry> = plugins::load_vscode_recents()
            .into_iter()
            .map(PreparedEntry::from_entry)
            .collect();
        let _ = tx.send(entries);
    });
    let weak = Rc::downgrade(panel);
    rx.attach(None, move |recents| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        {
            let mut st = panel.borrow_mut();
            if st.prefs.lite_mode {
                return glib::ControlFlow::Break;
            }
            st.vscode_recents = recents;
            st.combined_catalog = build_combined_catalog(
                &st.prepared_apps,
                &st.vscode_recents,
                st.prefs.lite_mode,
            );
        }
        if panel.borrow().window.is_visible() {
            refresh(&panel);
        }
        glib::ControlFlow::Break
    });
}

#[allow(deprecated)]
pub(crate) fn start_file_index(panel: &Rc<RefCell<Panel>>) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let (lite, cancel, gen_arc, expected_gen) = {
        let mut st = panel.borrow_mut();
        st.index_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        st.index_cancel = cancel.clone();
        let gen = st.index_generation.fetch_add(1, Ordering::AcqRel) + 1;
        (st.prefs.lite_mode, cancel, st.index_generation.clone(), gen)
    };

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
        if gen_arc.load(Ordering::Acquire) != expected_gen {
            return glib::ControlFlow::Break;
        }
        panel.borrow_mut().files = files;
        if panel.borrow().window.is_visible() {
            refresh(&panel);
        }
        glib::ControlFlow::Continue
    });
}

/// Single persistent worker thread that coalesces filesystem monitor bursts over 150ms
/// and commits all upserts/deletes in one SQLite transaction (eliminating thread storms).
pub(crate) fn connect_file_event_worker(panel: &Rc<RefCell<Panel>>) {
    let (tx, rx) = mpsc::channel::<(PathBuf, bool)>();
    panel.borrow_mut().file_event_tx = Some(tx);
    let db_path = indexer::default_db_path();

    std::thread::spawn(move || {
        indexer::lower_background_priority();
        let mut conn: Option<rusqlite::Connection> = None;
        while let Ok((first_path, first_removed)) = rx.recv() {
            let mut batch: HashMap<PathBuf, bool> = HashMap::new();
            batch.insert(first_path, first_removed);
            let deadline = Instant::now() + Duration::from_millis(150);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() || batch.len() >= 512 {
                    break;
                }
                match rx.recv_timeout(left.min(Duration::from_millis(50))) {
                    Ok((path, removed)) => {
                        batch.insert(path, removed);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }

            if conn.is_none() {
                conn = indexer::open_db(&db_path).ok();
            }
            let Some(ref mut c) = conn else { continue };
            let xbel = HashMap::new();
            if let Ok(tx_sql) = c.transaction() {
                for (path, removed) in batch {
                    if removed {
                        let _ = indexer::remove_path(&tx_sql, &path);
                    } else {
                        let _ = indexer::upsert_path(&tx_sql, &path, &xbel, true);
                    }
                }
                let _ = tx_sql.commit();
            }
        }
    });
}

pub(crate) fn start_file_monitors(panel: &Rc<RefCell<Panel>>) {
    let mut state = panel.borrow_mut();
    cancel_monitors(&mut state.file_monitors);
    if state.prefs.lite_mode {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let Some(event_tx) = state.file_event_tx.clone() else {
        return;
    };
    let mut dirs = indexer::priority_roots(&home);
    dirs.push(home.clone());

    let weak = Rc::downgrade(panel);
    for dir in dirs {
        let gfile = gio::File::for_path(&dir);
        let Ok(monitor) = gfile.monitor_directory(
            gio::FileMonitorFlags::WATCH_MOVES,
            None::<&gio::Cancellable>,
        ) else {
            continue;
        };
        let tx = event_tx.clone();
        let weak_p = weak.clone();
        let home_dir = home.clone();
        monitor.connect_changed(move |_, file, other_file, event| {
            // Ignore intermediate `Changed` chunks emitted continuously during active downloads;
            // act only on completion (`ChangesDoneHint`), create, rename, move, or delete events.
            if event == gio::FileMonitorEvent::Changed {
                return;
            }
            let Some(panel) = weak_p.upgrade() else {
                return;
            };
            if panel.borrow().prefs.lite_mode {
                return;
            }
            let apply_path = |p: PathBuf, removed: bool| {
                let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                    return;
                };
                if indexer::has_skipped_ancestor(&p, Some(&home_dir)) {
                    return;
                }
                let _ = tx.send((p.clone(), removed));
                let mut st = panel.borrow_mut();
                let p_str = p.to_string_lossy().into_owned();
                if removed {
                    st.files.retain(|f| f.path != p_str);
                } else if !st.files.iter().any(|f| f.path == p_str) {
                    let is_dir = p.is_dir();
                    st.files
                        .insert(0, IndexedFile::basic(name.to_string(), p_str, is_dir));
                }
            };
            if event == gio::FileMonitorEvent::Renamed {
                if let Some(old_path) = file.path() {
                    apply_path(old_path, true);
                }
                if let Some(new_path) = other_file.and_then(|f| f.path()) {
                    apply_path(new_path, false);
                }
                return;
            }
            let Some(path) = file.path() else { return };
            let removed = matches!(
                event,
                gio::FileMonitorEvent::Deleted | gio::FileMonitorEvent::MovedOut
            );
            apply_path(path, removed);
        });
        state.file_monitors.push(monitor);
    }
}

pub(crate) fn start_plugin_monitors(panel: &Rc<RefCell<Panel>>) {
    let mut state = panel.borrow_mut();
    cancel_monitors(&mut state.plugin_monitors);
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
                    if let Ok(mut up) = st.user_plugins.write() {
                        *up = plugins::load_user_plugins();
                    }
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

pub(crate) fn start_script_monitors(panel: &Rc<RefCell<Panel>>) {
    let mut state = panel.borrow_mut();
    cancel_monitors(&mut state.script_monitors);
    if state.prefs.lite_mode {
        return;
    }
    if let Some(dir) = scripts::primary_user_scripts_dir() {
        let _ = indexer::ensure_private_dir(&dir);
    }
    let weak = Rc::downgrade(panel);
    for dir in scripts::script_dirs() {
        let gfile = gio::File::for_path(&dir);
        let Ok(monitor) =
            gfile.monitor_directory(gio::FileMonitorFlags::NONE, None::<&gio::Cancellable>)
        else {
            continue;
        };
        let weak_p = weak.clone();
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(panel) = weak_p.upgrade() {
                if panel.borrow().prefs.lite_mode {
                    return;
                }
                panel.borrow_mut().script_commands = scripts::load_scripts();
                if panel.borrow().window.is_visible() {
                    refresh(&panel);
                }
            }
        });
        state.script_monitors.push(monitor);
    }
}

pub(crate) fn rebuild_plugin_toggles(panel: &Rc<RefCell<Panel>>) {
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

    let heading = Label::new(Some(&i18n::tr("settings.plugins_heading")));
    heading.set_halign(Align::Start);
    heading.set_margin_top(4);
    plugins_box.add(&heading);

    for manifest in manifests {
        let check = gtk::CheckButton::with_label(&i18n::tr_fmt(
            "settings.plugin_item",
            &[("name", &manifest.name)],
        ));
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
pub(crate) fn connect_fts_worker(panel: &Rc<RefCell<Panel>>) {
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
            if let Ok(hits) = indexer::query_fts(c, &job.1, FTS_QUERY_LIMIT) {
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
pub(crate) fn connect_plugin_worker(panel: &Rc<RefCell<Panel>>) {
    let (jobs, worker) = mpsc::channel::<(u64, String)>();
    let (completed, receiver) =
        glib::MainContext::channel::<(u64, Vec<plugins::PluginHit>)>(glib::Priority::DEFAULT_IDLE);
    let generation = panel.borrow().plugin_async.generation.clone();
    panel.borrow_mut().plugin_async.sender = Some(jobs);
    let providers = panel.borrow().providers.clone();
    let plugin_registry = panel.borrow().plugin_registry.clone();
    let user_plugins = panel.borrow().user_plugins.clone();

    std::thread::spawn(move || {
        let mut dbus_conn =
            plugins::session_connection_with_timeout(Duration::from_millis(1650));
        let mut pending_job: Option<(u64, String)> = None;
        loop {
            let mut job = match pending_job.take() {
                Some(j) => j,
                None => match worker.recv() {
                    Ok(j) => j,
                    Err(_) => return,
                },
            };
            loop {
                match worker.recv_timeout(Duration::from_millis(120)) {
                    Ok(newer) => job = newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            let providers_snapshot = providers
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            let user_plugins_snapshot = user_plugins
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            if generation.load(Ordering::Relaxed) != job.0
                || (providers_snapshot.is_empty()
                    && plugin_registry.is_empty()
                    && user_plugins_snapshot.is_empty())
            {
                continue;
            }
            if dbus_conn.is_none() {
                dbus_conn =
                    plugins::session_connection_with_timeout(Duration::from_millis(1650));
            }
            let (mode, body) = parse_mode(&job.1);
            let (mut hits, needs_retry) = if let Some(ref conn) = dbus_conn {
                plugins::query_native_plugins_with_retry_on_connection(
                    &plugin_registry,
                    conn,
                    &job.1,
                    mode,
                    &generation,
                    job.0,
                )
            } else {
                plugins::query_native_plugins_with_retry(
                    &plugin_registry,
                    &job.1,
                    mode,
                    &generation,
                    job.0,
                )
            };
            let mut non_native_hits = Vec::new();
            if !user_plugins_snapshot.is_empty() {
                non_native_hits.extend(plugins::query_user_plugins(
                    &user_plugins_snapshot,
                    &job.1,
                    &generation,
                    job.0,
                ));
            }
            if mode == QueryMode::All && !providers_snapshot.is_empty() {
                if let Some(ref conn) = dbus_conn {
                    non_native_hits.extend(plugins::query_search_providers_on_connection(
                        conn,
                        &providers_snapshot,
                        body.trim(),
                        &generation,
                        job.0,
                    ));
                } else {
                    non_native_hits.extend(plugins::query_search_providers(
                        &providers_snapshot,
                        body.trim(),
                        &generation,
                        job.0,
                    ));
                }
            }
            hits.extend(non_native_hits.iter().cloned());
            if generation.load(Ordering::Relaxed) == job.0
                && completed.send((job.0, hits)).is_err()
            {
                return;
            }
            // If fast typing skipped a plugin due to an active `in_flight` call or cold-start,
            // wait briefly and perform one retry for the final keystroke unless a newer query arrives.
            if needs_retry && generation.load(Ordering::Relaxed) == job.0 {
                match worker.recv_timeout(Duration::from_millis(80)) {
                    Ok(newer) => {
                        pending_job = Some(newer);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if generation.load(Ordering::Relaxed) == job.0 {
                            let mut retry_hits = if let Some(ref conn) = dbus_conn {
                                plugins::query_native_plugins_on_connection(
                                    &plugin_registry,
                                    conn,
                                    &job.1,
                                    mode,
                                    &generation,
                                    job.0,
                                )
                            } else {
                                plugins::query_native_plugins(
                                    &plugin_registry,
                                    &job.1,
                                    mode,
                                    &generation,
                                    job.0,
                                )
                            };
                            if !retry_hits.is_empty()
                                && generation.load(Ordering::Relaxed) == job.0
                            {
                                retry_hits.extend(non_native_hits);
                                if completed.send((job.0, retry_hits)).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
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

#[allow(deprecated)]
pub(crate) fn connect_history_worker(panel: &Rc<RefCell<Panel>>) {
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

#[allow(deprecated)]
pub(crate) fn connect_windows_worker(panel: &Rc<RefCell<Panel>>) {
    let (jobs, worker) = mpsc::channel::<(u64, String)>();
    let (completed, receiver) = glib::MainContext::channel::<(
        u64,
        Vec<windows::OpenWindow>,
        bool,
    )>(glib::Priority::DEFAULT);
    let generation = panel.borrow().windows_async.generation.clone();
    panel.borrow_mut().windows_async.sender = Some(jobs);

    std::thread::spawn(move || {
        while let Ok(mut job) = worker.recv() {
            loop {
                match worker.recv_timeout(Duration::from_millis(40)) {
                    Ok(newer) => job = newer,
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if generation.load(Ordering::Relaxed) != job.0 {
                continue;
            }
            let wins = windows::list_open_windows();
            let needs_ext = windows::gnome_wayland_needs_extension_reload();
            if generation.load(Ordering::Relaxed) == job.0
                && completed.send((job.0, wins, needs_ext)).is_err()
            {
                return;
            }
        }
    });

    let weak = Rc::downgrade(panel);
    receiver.attach(None, move |(gen, wins, needs_ext)| {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        {
            let mut st = panel.borrow_mut();
            if !st.window.is_visible() || st.windows_async.generation.load(Ordering::Relaxed) != gen
            {
                return glib::ControlFlow::Continue;
            }
            st.windows_async.hits = wins;
            st.windows_async.loaded = true;
            st.needs_gnome_ext_notice = needs_ext;
        }
        refresh(&panel);
        glib::ControlFlow::Continue
    });
}
