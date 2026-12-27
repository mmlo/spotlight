//! Query refresh, side preview orchestration, navigation, and action dispatch.

use super::monitors::start_file_index;
use super::{
    apply_theme, center, clamp_window_height, ensure_rows_rendered, hide_panel,
    list_viewport_height, monitor_max_window_height, panel_height, rebuild_initial,
    scroll_row_into_view, update_footer, Panel, FOOTER_HEIGHT, RECENT_APPS_LIMIT,
    RENDER_BATCH_STEP, ROW_HEIGHT,
};
use crate::ui::row::kind_name;
use crate::ui::style::{self, CARD_WIDTH, PAD};
use crate::workers::{
    history_rows, history_scored_row, history_sources, history_status, BrowserQuery, HistoryHit,
    HistoryKey, HISTORY_STEP, MAX_HISTORY,
};
use gdk_pixbuf::Pixbuf;
use gio::prelude::*;
use gtk::prelude::*;
use spotlight::{
    actions, ai, emoji, fold_text, history, i18n, indexer, parse_mode, plugins, preview,
    refresh_currency_rates_sync, scripts, search_prepared_with_frecency, sort_and_limit, windows,
    Action, Entry as SpotEntry, IndexedFile, Kind, MediaKind, QueryMode, Scored, RESULT_LIMIT,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub(crate) fn toggle_buffer_selected(panel: &RefCell<Panel>) -> bool {
    let toggled = {
        let mut st = panel.borrow_mut();
        let idx = st.list.selected_row().map(|r| r.index()).unwrap_or(0);
        let path = usize::try_from(idx)
            .ok()
            .and_then(|i| st.results.get(i))
            .filter(|s| s.entry.kind == Kind::File)
            .map(|s| s.entry.target.clone());
        let Some(path) = path else {
            return false;
        };
        st.file_buffer.toggle(&path);
        st.rendered_count = 0; // force badge/drag update
        true
    };
    if toggled {
        refresh(panel);
    }
    toggled
}

pub(crate) fn toggle_buffer_mode(panel: &RefCell<Panel>) -> bool {
    if exit_buffer_mode(panel) {
        return true;
    }
    let enter = {
        let mut st = panel.borrow_mut();
        if st.file_buffer.is_empty() {
            return false;
        }
        st.action_context = None;
        st.saved_query = Some(st.entry.text().to_string());
        st.buffer_mode = true;
        st.entry.clone()
    };
    enter.set_text("");
    refresh(panel);
    true
}

pub(crate) fn exit_buffer_mode(panel: &RefCell<Panel>) -> bool {
    let restore = {
        let mut st = panel.borrow_mut();
        if !st.buffer_mode {
            return false;
        }
        st.buffer_mode = false;
        let query = st.saved_query.take().unwrap_or_default();
        Some((st.entry.clone(), query))
    };
    if let Some((entry, query)) = restore {
        entry.set_text(&query);
        entry.set_position(-1);
        sync_history(panel);
        sync_async_queries(panel);
        refresh(panel);
    }
    true
}

pub(crate) fn clear_file_buffer(panel: &RefCell<Panel>) -> bool {
    let had_items = {
        let mut st = panel.borrow_mut();
        if st.file_buffer.is_empty() {
            return false;
        }
        st.file_buffer.clear();
        st.buffer_mode = false;
        st.rendered_count = 0;
        true
    };
    if had_items {
        refresh(panel);
    }
    had_items
}

pub(crate) fn exit_action_mode(panel: &RefCell<Panel>) -> bool {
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
        sync_history(panel);
        sync_async_queries(panel);
        refresh(panel);
    }
    true
}

pub(crate) fn toggle_action_mode(panel: &RefCell<Panel>) -> bool {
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
        let has_actions = matches!(
            entry.kind,
            Kind::File
                | Kind::Application
                | Kind::Settings
                | Kind::Web
                | Kind::History
                | Kind::Window
                | Kind::Clipboard
                | Kind::DevTool
                | Kind::Quicklink
                | Kind::Snippet
                | Kind::Emoji
                | Kind::Ai
        ) || (entry.kind == Kind::Plugin && !entry.plugin_actions.is_empty());
        if !has_actions {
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

pub(crate) fn sync_async_queries(panel: &RefCell<Panel>) {
    let mut st = panel.borrow_mut();
    if st.hiding || !st.window.is_visible() || st.action_context.is_some() || st.buffer_mode {
        st.fts.clear();
        st.plugin_async.clear();
        st.windows_async.clear();
        return;
    }
    let query = st.entry.text().to_string();
    let (mode, body) = parse_mode(&query);
    let trimmed = body.trim();
    let explicit_url = trimmed.contains("://");

    if mode == QueryMode::Windows {
        if st.windows_async.last_query.is_none() {
            st.windows_async.request("windows".to_string());
        }
    } else if st.windows_async.last_query.is_some() {
        st.windows_async.clear();
    }

    if st.prefs.lite_mode {
        st.fts.clear();
        st.plugin_async.clear();
        return;
    }

    let want_fts = match mode {
        QueryMode::Tags => true,
        QueryMode::Files | QueryMode::All => trimmed.chars().count() >= 2 && !explicit_url,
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
    let has_user_plugin_match = st
        .user_plugins
        .read()
        .map(|list| {
            let t = query.trim();
            list.iter().any(|p| t.starts_with(&p.prefix))
        })
        .unwrap_or(false);
    let has_providers = st
        .providers
        .read()
        .map(|g| !g.is_empty())
        .unwrap_or(false);
    let has_gnome_match = mode == QueryMode::All && trimmed.chars().count() >= 2 && has_providers;
    let want_plugins =
        (has_native_match || has_user_plugin_match || has_gnome_match) && !explicit_url;
    let plugin_key = want_plugins.then(|| query.clone());
    if plugin_key != st.plugin_async.last_query {
        if let Some(k) = plugin_key {
            st.plugin_async.request(k);
        } else {
            st.plugin_async.clear();
        }
    }
}

pub(crate) fn sync_history(panel: &RefCell<Panel>) {
    let mut state = panel.borrow_mut();
    if state.hiding {
        return;
    }
    let key =
        if state.window.is_visible() && state.prefs.history && !state.history.sources.is_empty() {
            let query = state.entry.text();
            let (mode, body) = parse_mode(query.as_str());
            if mode == QueryMode::Browser {
                Some(HistoryKey {
                    sources: state.history.sources.clone(),
                    query: BrowserQuery::FreeText(body.trim().to_string()),
                })
            } else if mode == QueryMode::All {
                if let Some(host) = history::domain_query(query.as_str())
                    .filter(|_| spotlight::browser_url(query.trim()).is_some())
                {
                    Some(HistoryKey {
                        sources: state.history.sources.clone(),
                        query: BrowserQuery::Domain(host),
                    })
                } else if body.trim().chars().count() >= 2 {
                    Some(HistoryKey {
                        sources: state.history.sources.clone(),
                        query: BrowserQuery::FreeText(body.trim().to_string()),
                    })
                } else {
                    None
                }
            } else {
                None
            }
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

pub(crate) fn retry_history(panel: &RefCell<Panel>) -> bool {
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

pub(crate) fn step_history(panel: &RefCell<Panel>, forward: bool) -> bool {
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

pub(crate) fn refresh_on_show(panel: &Rc<RefCell<Panel>>) {
    apply_theme(panel, style::prefers_dark());
    {
        let mut state = panel.borrow_mut();
        state.recents.refresh();
        if state.history.sources.is_empty() {
            state.history.sources = history_sources();
        }
        state.windows_async.clear();
    }
    sync_history(panel);
    sync_async_queries(panel);
    refresh(panel);
}

fn score_browser_free_hit(query: &str, hit: &HistoryHit, idx: usize) -> i32 {
    let folded_q = fold_text(query);
    let tokens: Vec<&str> = folded_q.split_whitespace().collect();
    let title_folded = fold_text(&hit.entry.title);
    let base = if !tokens.is_empty() && tokens.iter().all(|tok| title_folded.contains(tok)) {
        510
    } else {
        410
    };
    base - (idx as i32 * 4)
}

fn mode_label(mode: QueryMode, has_action_context: bool, buffer_mode: bool) -> Option<String> {
    if has_action_context {
        return Some(i18n::tr("mode.actions"));
    }
    if buffer_mode {
        return Some(i18n::tr("mode.buffer"));
    }
    let key = match mode {
        QueryMode::All => return None,
        QueryMode::Command => "mode.command",
        QueryMode::Shell => "mode.shell",
        QueryMode::Files => "mode.files",
        QueryMode::Apps => "mode.apps",
        QueryMode::Calc => "mode.calc",
        QueryMode::Tags => "mode.tags",
        QueryMode::Clipboard => "mode.clipboard",
        QueryMode::Emoji => "mode.emoji",
        QueryMode::Snippets => "mode.snippets",
        QueryMode::Ai => "mode.ai",
        QueryMode::Windows => "mode.windows",
        QueryMode::Browser => "mode.browser",
        QueryMode::Buffer => "mode.buffer",
    };
    Some(i18n::tr(key))
}

pub(crate) fn refresh(panel: &RefCell<Panel>) {
    let mut panel = panel.borrow_mut();
    if panel.hiding {
        return;
    }
    let query = panel.entry.text();
    let typed = !query.trim().is_empty();
    let (mode, body) = parse_mode(query.as_str());

    if panel.file_buffer.is_empty() {
        panel.buffer_pill.hide();
    } else {
        panel
            .buffer_pill
            .set_text(&format!("📎 {}", panel.file_buffer.len()));
        panel.buffer_pill.show();
    }

    if let Some(pill_text) = mode_label(mode, panel.action_context.is_some(), panel.buffer_mode) {
        panel.mode_pill.set_text(&pill_text);
        panel.mode_pill.show();
    } else {
        panel.mode_pill.hide();
    }

    let latest_clip = panel
        .clipboard
        .borrow()
        .latest_text()
        .unwrap_or("")
        .to_string();

    let mut note = None;
    let mut results = if let Some(ctx) = panel.action_context.clone() {
        let filter = if mode == QueryMode::Command {
            body
        } else {
            query.as_str()
        };
        note = panel
            .window_notice
            .clone()
            .or_else(|| Some(i18n::tr_fmt("actions.context_note", &[("title", &ctx.title)])));
        let mut r = actions::contextual_actions(&ctx, filter);
        r.truncate(RESULT_LIMIT);
        r
    } else if panel.buffer_mode || mode == QueryMode::Buffer {
        let filter = if mode == QueryMode::Buffer {
            body
        } else {
            query.as_str()
        };
        if panel.file_buffer.is_empty() {
            note = Some(i18n::tr("buffer.empty_hint"));
            Vec::new()
        } else {
            note = Some(i18n::tr_fmt(
                "buffer.active_note",
                &[("count", &panel.file_buffer.len().to_string())],
            ));
            panel.file_buffer.batch_entries(filter)
        }
    } else {
        match mode {
            QueryMode::Command => {
                let mut r = actions::command_entries(body, None);
                if panel.sleep_timer.is_none() {
                    r.retain(|s| s.entry.target != "sleep:cancel");
                }
                if !panel.script_commands.is_empty() {
                    r.extend(scripts::search_scripts(&panel.script_commands, body, 12));
                }
                if !panel.plugin_async.hits.is_empty() {
                    plugins::merge_plugin_hits(&mut r, &panel.plugin_async.hits, RESULT_LIMIT);
                } else {
                    sort_and_limit(&mut r);
                }
                prepend_script_copy_row(&mut r, panel.script_preview.as_ref());
                r
            }
            QueryMode::Shell => {
                let mut r = scripts::search_scripts(&panel.script_commands, body, RESULT_LIMIT);
                plugins::merge_plugin_hits(&mut r, &panel.plugin_async.hits, RESULT_LIMIT);
                prepend_script_copy_row(&mut r, panel.script_preview.as_ref());
                r
            }
            QueryMode::Clipboard => panel.clipboard.borrow().search(body, RESULT_LIMIT),
            QueryMode::Emoji => emoji::search_emojis(body, RESULT_LIMIT),
            QueryMode::Snippets => panel.snippets.search(body, &latest_clip, RESULT_LIMIT),
            QueryMode::Windows => {
                if !panel.windows_async.loaded {
                    note = Some(i18n::tr("windows.searching"));
                    Vec::new()
                } else {
                    let r = windows::search_windows(&panel.windows_async.hits, body, RESULT_LIMIT);
                    if panel.window_notice.is_some() {
                        note = panel.window_notice.clone();
                    } else if r.is_empty() && panel.windows_async.hits.is_empty() {
                        note = Some(if panel.needs_gnome_ext_notice {
                            i18n::tr("windows.empty_hint")
                        } else {
                            i18n::tr("windows.empty_generic")
                        });
                    } else if panel.needs_gnome_ext_notice {
                        note = Some(i18n::tr("windows.wayland_install_needed"));
                    }
                    r
                }
            }
            QueryMode::Browser => {
                if !panel.prefs.history {
                    note = Some(i18n::tr("browser.disabled_hint"));
                    Vec::new()
                } else if panel.history.sources.is_empty() {
                    note = Some(i18n::tr("history.no_visits"));
                    Vec::new()
                } else {
                    note = history_status(&panel.history);
                    history_rows(panel.history.hits()).collect()
                }
            }
            QueryMode::Ai => {
                let prompt_trimmed = body.trim();
                let mut r = Vec::new();
                if !prompt_trimmed.is_empty() {
                    let expanded = prompt_trimmed.replace("{clipboard}", &latest_clip);
                    if !panel.ai_state.response.is_empty()
                        && panel.ai_state.prompt == prompt_trimmed
                    {
                        r.push(Scored {
                            entry: SpotEntry {
                                title: if panel.ai_state.streaming {
                                    i18n::tr("ai.streaming_title")
                                } else {
                                    i18n::tr("ai.copy_title")
                                },
                                keywords: String::new(),
                                detail: i18n::tr_fmt(
                                    "ai.copy_detail",
                                    &[("label", &panel.ai_state.backend_label)],
                                ),
                                icon: "edit-copy-symbolic".to_string(),
                                kind: Kind::Ai,
                                action: Action::Copy,
                                target: panel.ai_state.response.clone(),
                                directory: false,
                                last_visit_unix_seconds: None,
                                history_browser_id: None,
                                media: MediaKind::Other,
                                dimensions: None,
                                file_size: None,
                                plugin_actions: Vec::new(),
                                preview_text: Some(panel.ai_state.response.clone()),
                                color_rgba: None,
                                pinned: false,
                            },
                            score: 2100,
                        });
                    }
                    r.push(Scored {
                        entry: SpotEntry {
                            title: i18n::tr_fmt("ai.ask_title", &[("prompt", prompt_trimmed)]),
                            keywords: String::new(),
                            detail: i18n::tr("ai.ask_detail"),
                            icon: "dialog-question-symbolic".to_string(),
                            kind: Kind::Ai,
                            action: Action::AiAsk,
                            target: expanded,
                            directory: false,
                            last_visit_unix_seconds: None,
                            history_browser_id: None,
                            media: MediaKind::Other,
                            dimensions: None,
                            file_size: None,
                            plugin_actions: Vec::new(),
                            preview_text: (!panel.ai_state.response.is_empty())
                                .then(|| panel.ai_state.response.clone()),
                            color_rgba: None,
                            pinned: false,
                        },
                        score: 2000,
                    });
                } else {
                    note = Some(i18n::tr("ai.empty_hint"));
                }
                r
            }
            _ => {
                let catalog_slice = if mode == QueryMode::All && !panel.prefs.lite_mode {
                    &panel.combined_catalog
                } else {
                    &panel.prepared_apps
                };
                let mut r = search_prepared_with_frecency(
                    catalog_slice,
                    &panel.files,
                    query.as_str(),
                    &panel.calc,
                    Some(&panel.frecency),
                );
                let explicit_url = body.trim().contains("://");

                if mode == QueryMode::All && typed {
                    let ql_hits = panel.quicklinks.match_query(body, &latest_clip);
                    if !ql_hits.is_empty() {
                        r.extend(ql_hits);
                    }
                    if !panel.script_commands.is_empty() && body.trim().chars().count() >= 2 {
                        r.extend(scripts::search_scripts(&panel.script_commands, body, 6));
                    }
                    sort_and_limit(&mut r);
                }

                if matches!(mode, QueryMode::All | QueryMode::Files | QueryMode::Tags)
                    && !panel.fts.hits.is_empty()
                    && !explicit_url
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

                if mode == QueryMode::All && !panel.plugin_async.hits.is_empty() && !explicit_url {
                    plugins::merge_plugin_hits(&mut r, &panel.plugin_async.hits, RESULT_LIMIT);
                }

                let domain_host = history::domain_query(query.as_str())
                    .filter(|_| spotlight::browser_url(query.trim()).is_some());
                if mode == QueryMode::All
                    && typed
                    && domain_host.is_none()
                    && !panel.history.hits().is_empty()
                {
                    let mut existing_urls: HashSet<String> = r
                        .iter()
                        .filter(|s| s.entry.action == Action::OpenUrl)
                        .map(|s| s.entry.target.clone())
                        .collect();
                    for (idx, hit) in panel.history.hits().iter().take(10).enumerate() {
                        if existing_urls.insert(hit.entry.url.clone()) {
                            let score = score_browser_free_hit(body, hit, idx);
                            r.push(history_scored_row(hit, score));
                        }
                    }
                    sort_and_limit(&mut r);
                }
                r
            }
        }
    };

    if panel.action_context.is_none() && !panel.buffer_mode && !typed {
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
            .take(RECENT_APPS_LIMIT)
            .collect();
        if !recent.is_empty() {
            results = recent;
            note = panel.recents.label();
        }
    } else if panel.action_context.is_none() && !panel.buffer_mode && mode == QueryMode::All {
        if let Some(host) = history::domain_query(query.as_str())
            .filter(|_| spotlight::browser_url(query.trim()).is_some())
        {
            if let Some(web) = results
                .first_mut()
                .filter(|row| row.entry.kind == Kind::Web)
            {
                web.entry.detail = web.entry.target.clone();
                let open_target = if query
                    .trim()
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(&host)
                {
                    host.as_str()
                } else {
                    query.trim()
                };
                web.entry.title = i18n::tr_fmt("history.open_title", &[("target", open_target)]);
                note = history_status(&panel.history);
                if !panel.history.hits().is_empty() {
                    let tail = results.split_off(1);
                    results.extend(history_rows(panel.history.hits()));
                    results.extend(tail);
                    results.truncate(RESULT_LIMIT);
                }
            }
        }
    }

    let count = results.len();
    let mut selected_idx = 0usize;
    let dark = panel.theme_palette.get().dark;
    if panel.results != results || (count > 0 && panel.rendered_count == 0) {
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
        let buf_paths = panel.file_buffer.paths().to_vec();
        panel.rendered_count = rebuild_initial(
            &panel.list,
            &panel.scroller,
            &results,
            selected_idx,
            dark,
            &buf_paths,
            &panel.in_drag,
            &panel.window,
            panel.weak_self.clone(),
        );
        panel.results = results;
    } else if let Some(row) = panel.list.selected_row() {
        selected_idx = row.index().max(0) as usize;
    }

    let show_preview = apply_preview(&mut panel, (count > 0).then_some(selected_idx));

    let note = if mode == QueryMode::Calc && body.trim().is_empty() {
        note.or_else(|| panel.calc_notice.clone())
            .or_else(|| Some(i18n::tr("calc.empty_hint")))
    } else if mode == QueryMode::Shell && body.trim().is_empty() && count == 0 {
        panel.calc_notice = None;
        note.or_else(|| {
            Some(if panel.plugin_registry.is_empty() {
                i18n::tr("scripts.shell_empty_hint")
            } else {
                i18n::tr("scripts.shell_type_hint")
            })
        })
    } else {
        panel.calc_notice = None;
        note.or_else(|| panel.window_notice.clone())
            .or((typed && count == 0).then(|| i18n::tr("search.no_results")))
    };
    panel.empty.set_text(note.as_deref().unwrap_or(""));
    panel.empty.set_visible(note.is_some());

    let options_h = if panel.options.is_visible() {
        panel.options.preferred_height().1.max(94)
    } else {
        0
    };
    let footer_h = if count > spotlight::VISIBLE_RESULTS {
        FOOTER_HEIGHT
    } else {
        0
    };
    let note_extra = if note.is_some() && count > 0 { 34 } else { 0 };
    let mut vp_h = list_viewport_height(count);
    if count > 0 {
        if let Some(max_h) = monitor_max_window_height(&panel.window, panel.layer_shell) {
            let overhead = 86 + footer_h + note_extra + options_h + PAD * 2;
            let max_vp = (max_h - overhead).max(ROW_HEIGHT);
            vp_h = vp_h.min(max_vp);
        }
    }
    panel.scroller.set_max_content_height(-1);
    panel.scroller.set_min_content_height(vp_h);
    panel.scroller.set_max_content_height(vp_h);
    panel
        .scroller
        .set_size_request(CARD_WIDTH - 12, if count > 0 { vp_h } else { -1 });
    panel.scroller.set_visible(count > 0);
    panel.list.set_visible(count > 0);
    update_footer(&panel, (count > 0).then_some(selected_idx));

    let base_h = if count == 0 && typed {
        118 + PAD * 2 + options_h
    } else {
        86 + vp_h + footer_h + PAD * 2 + note_extra + options_h
    };
    let target_h = if show_preview {
        base_h.max(330 + PAD * 2)
    } else {
        base_h
    };
    let target_w = style::window_width(show_preview);
    let target_h = clamp_window_height(&panel.window, panel.layer_shell, target_h);
    panel.window.resize(target_w, target_h);
    panel.hint.set_visible(!typed);
    center(&panel.window, panel.layer_shell, Some((target_w, target_h)));
}

pub(crate) fn update_preview_for_row(panel: &RefCell<Panel>, row_index: Option<i32>) {
    let Ok(mut state) = panel.try_borrow_mut() else {
        return;
    };
    let idx = row_index.and_then(|i| usize::try_from(i).ok());
    update_footer(&state, idx);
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
    let target_w = style::window_width(show_preview);
    let target_h = clamp_window_height(&state.window, state.layer_shell, target_h);
    state.window.resize(target_w, target_h);
    center(&state.window, state.layer_shell, Some((target_w, target_h)));
}

fn prepend_script_copy_row(
    results: &mut Vec<Scored>,
    preview: Option<&(String, String, bool, bool)>,
) {
    let Some((_title, output, _ok, running)) = preview else {
        return;
    };
    if *running || output.trim().is_empty() {
        return;
    }
    let first_line = output
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let summary: String = first_line.chars().take(48).collect();
    results.insert(
        0,
        Scored {
            entry: SpotEntry {
                title: i18n::tr_fmt("scripts.copy_output_title", &[("summary", &summary)]),
                keywords: String::new(),
                detail: i18n::tr("scripts.copy_output_detail"),
                icon: "edit-copy-symbolic".to_string(),
                kind: Kind::Script,
                action: Action::Copy,
                target: output.clone(),
                directory: false,
                last_visit_unix_seconds: None,
                history_browser_id: None,
                media: MediaKind::Other,
                dimensions: None,
                file_size: None,
                plugin_actions: Vec::new(),
                preview_text: Some(output.clone()),
                color_rgba: None,
                pinned: false,
            },
            score: 2500,
        },
    );
}

fn apply_preview(panel: &mut Panel, idx: Option<usize>) -> bool {
    if let Some((title, body, ok, running)) = panel.script_preview.clone() {
        let meta = if running {
            i18n::tr("scripts.running")
        } else if ok {
            i18n::tr("scripts.output_meta")
        } else {
            i18n::tr("scripts.error_meta")
        };
        panel.preview_sep.show();
        panel.preview_box.show();
        panel.preview_ctrl.show_text(
            &format!("script:{title}:{running}:{body}"),
            &title,
            &meta,
            &body,
            &panel.preview_title,
            &panel.preview_meta,
        );
        return true;
    }

    let Some(entry) = idx.and_then(|i| panel.results.get(i)).map(|s| s.entry.clone()) else {
        panel.preview_ctrl.stop();
        panel.preview_sep.hide();
        panel.preview_box.hide();
        return false;
    };

    if let Some(rgba) = entry.color_rgba {
        panel.preview_sep.show();
        panel.preview_box.show();
        let meta = entry
            .preview_text
            .as_deref()
            .unwrap_or(&entry.detail)
            .replace('\n', " · ");
        panel.preview_ctrl.show_color(
            rgba,
            &entry.title,
            &meta,
            &panel.preview_image,
            &panel.preview_title,
            &panel.preview_meta,
        );
        return true;
    }

    if (entry.kind == Kind::File || entry.kind == Kind::Clipboard)
        && !entry.directory
        && matches!(entry.media, MediaKind::Image | MediaKind::Video)
    {
        panel.preview_sep.show();
        panel.preview_box.show();
        panel.preview_ctrl.show_media(
            preview::MediaPreviewReq {
                path: &entry.target,
                media: entry.media,
                dimensions: entry.dimensions,
                file_size: entry.file_size,
            },
            &panel.preview_image,
            &panel.preview_title,
            &panel.preview_meta,
        );
        return true;
    }

    if entry.kind == Kind::File {
        let path = Path::new(&entry.target);
        if entry.directory && path.is_dir() {
            panel.preview_sep.show();
            panel.preview_box.show();
            panel.preview_ctrl.show_directory(
                &entry.target,
                &panel.preview_title,
                &panel.preview_meta,
            );
            return true;
        }
        if !entry.directory && path.is_file() {
            let is_pdf = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if is_pdf {
                panel.preview_sep.show();
                panel.preview_box.show();
                panel.preview_ctrl.show_pdf(
                    &entry.target,
                    entry.file_size,
                    &panel.preview_image,
                    &panel.preview_title,
                    &panel.preview_meta,
                );
                return true;
            }
            if spotlight::is_text_indexable(path)
                && std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
            {
                panel.preview_sep.show();
                panel.preview_box.show();
                panel.preview_ctrl.show_text_file(
                    &entry.target,
                    entry.file_size,
                    &panel.preview_title,
                    &panel.preview_meta,
                );
                return true;
            }
        }
    }

    if let Some(body) = &entry.preview_text {
        if matches!(
            entry.kind,
            Kind::Clipboard
                | Kind::Snippet
                | Kind::DevTool
                | Kind::Ai
                | Kind::Buffer
                | Kind::Window
                | Kind::Script
        ) && !body.trim().is_empty()
        {
            panel.preview_sep.show();
            panel.preview_box.show();
            let (key, title, meta) = if entry.kind == Kind::Ai {
                let title = if panel.ai_state.prompt.is_empty() {
                    entry.title.clone()
                } else {
                    format!("{} · {}", i18n::tr("kind.ai"), panel.ai_state.prompt)
                };
                let meta = if panel.ai_state.streaming {
                    i18n::tr_fmt(
                        "ai.streaming_meta",
                        &[("label", &panel.ai_state.backend_label)],
                    )
                } else if !panel.ai_state.backend_label.is_empty() {
                    i18n::tr_fmt("ai.done_meta", &[("label", &panel.ai_state.backend_label)])
                } else {
                    kind_name(entry.kind, entry.directory)
                };
                let key = format!(
                    "ai:{}:{}:{}",
                    panel.ai_state.streaming,
                    panel.ai_state.backend_label,
                    body.len()
                );
                (key, title, meta)
            } else {
                (
                    format!("{:?}:{}:{}", entry.kind, entry.title, body.len()),
                    entry.title.clone(),
                    kind_name(entry.kind, entry.directory),
                )
            };
            panel.preview_ctrl.show_text(
                &key,
                &title,
                &meta,
                body,
                &panel.preview_title,
                &panel.preview_meta,
            );
            return true;
        }
    }

    panel.preview_ctrl.stop();
    panel.preview_sep.hide();
    panel.preview_box.hide();
    false
}

pub(crate) fn open_selected(panel: &Rc<RefCell<Panel>>) {
    let index = panel
        .borrow()
        .list
        .selected_row()
        .map(|row| row.index())
        .unwrap_or(-1);
    activate_row(panel, index);
}

pub(crate) fn paste_selected_direct(panel: &Rc<RefCell<Panel>>) {
    let target_text = {
        let st = panel.borrow();
        let idx = st.list.selected_row().map(|r| r.index()).unwrap_or(-1);
        usize::try_from(idx)
            .ok()
            .and_then(|i| st.results.get(i))
            .filter(|r| matches!(r.entry.action, Action::Copy | Action::PasteText))
            .map(|r| r.entry.target.clone())
    };
    let Some(text) = target_text else {
        open_selected(panel);
        return;
    };
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&text);
    hide_panel(panel);
    schedule_paste_keystroke();
}

fn run_cmd_success_bounded(mut cmd: Command, timeout: Duration) -> bool {
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn schedule_paste_keystroke() {
    glib::timeout_add_local_once(Duration::from_millis(85), || {
        // Run paste helpers off the GTK thread and verify actual exit status so failed `wtype`
        // (e.g. GNOME/KDE Wayland without virtual-keyboard protocol) falls back cleanly to
        // `ydotool` and `xdotool`.
        std::thread::spawn(|| {
            const HELPER_TIMEOUT: Duration = Duration::from_millis(300);
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                let mut wtype = Command::new("wtype");
                wtype.args(["-M", "ctrl", "-k", "v", "-m", "ctrl"]);
                if run_cmd_success_bounded(wtype, HELPER_TIMEOUT) {
                    return;
                }
                let mut ydotool = Command::new("ydotool");
                ydotool.args(["key", "29:1", "47:1", "47:0", "29:0"]);
                if run_cmd_success_bounded(ydotool, HELPER_TIMEOUT) {
                    return;
                }
            }
            let mut xdotool = Command::new("xdotool");
            xdotool.args(["key", "--clearmodifiers", "ctrl+v"]);
            let _ = run_cmd_success_bounded(xdotool, HELPER_TIMEOUT);
        });
    });
}

pub(crate) fn activate_row(panel: &Rc<RefCell<Panel>>, index: i32) {
    let (entry, current_query) = {
        let st = panel.borrow();
        let Some(entry) = usize::try_from(index)
            .ok()
            .and_then(|i| st.results.get(i))
            .map(|row| row.entry.clone())
        else {
            return;
        };
        (entry, st.entry.text().to_string())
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

    if entry.action == Action::Command {
        let switch_text = match entry.target.as_str() {
            "clipboard:list" => Some("clipboard "),
            "windows:list" => Some("w "),
            "browser:list" => Some("b "),
            "emoji:list" => Some(":"),
            "snippets:list" => Some(";"),
            "ai:open" => Some("? "),
            "buffer:open" => Some("buffer"),
            _ => None,
        };
        if let Some(next_text) = switch_text {
            let entry_w = {
                let mut st = panel.borrow_mut();
                st.action_context = None;
                st.entry.clone()
            };
            entry_w.set_text(next_text);
            entry_w.set_position(-1);
            return;
        }
        if entry.target == "scripts:create-sample" {
            if scripts::create_sample_script().is_some() {
                let entry_w = {
                    let mut st = panel.borrow_mut();
                    st.action_context = None;
                    st.script_commands = scripts::load_scripts();
                    st.entry.clone()
                };
                entry_w.set_text("!status");
                entry_w.set_position(-1);
            }
            return;
        }
        if entry.target == "windows:install-gnome-ext" {
            if windows::install_gnome_extension() {
                panel.borrow_mut().window_notice = Some(i18n::tr("windows.wayland_reload_notice"));
            } else {
                panel.borrow_mut().window_notice = Some(i18n::tr("windows.action_unavailable"));
            }
            refresh(panel);
            return;
        }
        if entry.target == "reindex" {
            panel.borrow_mut().index_cancel.store(true, Ordering::Relaxed);
            panel.borrow_mut().action_context = None;
            start_file_index(panel);
            hide_panel(panel);
            return;
        }
    }

    if entry.action == Action::BufferToggle {
        {
            let mut st = panel.borrow_mut();
            st.file_buffer.toggle(&entry.target);
            st.rendered_count = 0;
        }
        let _ = exit_action_mode(panel);
        refresh(panel);
        return;
    }

    if entry.action == Action::BufferAction {
        let keep_open = handle_buffer_action(panel, &entry.target);
        if !keep_open {
            hide_panel(panel);
        } else {
            refresh(panel);
        }
        return;
    }

    if entry.action == Action::ClipboardPin {
        panel.borrow().clipboard.borrow_mut().toggle_pin(&entry.target);
        let _ = exit_action_mode(panel);
        refresh(panel);
        return;
    }

    if entry.action == Action::ClipboardDelete {
        panel
            .borrow()
            .clipboard
            .borrow_mut()
            .delete_by_id(&entry.target);
        let _ = exit_action_mode(panel);
        refresh(panel);
        return;
    }

    if entry.action == Action::PasteText {
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&entry.target);
        hide_panel(panel);
        schedule_paste_keystroke();
        return;
    }

    if entry.action == Action::QuicklinkManage {
        let mut st = panel.borrow_mut();
        let mut parts = entry.target.splitn(4, '\0');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("ql:add"), Some(k), Some(name), Some(url)) => {
                st.quicklinks.add(k, name, url);
            }
            (Some("ql:rm"), Some(k), _, _) => {
                st.quicklinks.remove(k);
            }
            (Some("sn:add"), Some(k), Some(name), Some(body)) => {
                st.snippets.add(k, name, body);
            }
            (Some("sn:rm"), Some(k), _, _) => {
                st.snippets.remove(k);
            }
            _ => {}
        }
        drop(st);
        let _ = exit_action_mode(panel);
        hide_panel(panel);
        return;
    }

    if entry.action == Action::AiAsk {
        let (gen, tx, prompt_text, active_child) = {
            let mut st = panel.borrow_mut();
            let gen = st.ai_state.generation.fetch_add(1, Ordering::AcqRel) + 1;
            let raw_text = st.entry.text();
            let (_, body) = parse_mode(raw_text.as_str());
            st.ai_state.prompt = body.trim().to_string();
            st.ai_state.backend_label = i18n::tr("ai.connecting");
            st.ai_state.response = i18n::tr("ai.querying");
            st.ai_state.streaming = true;
            (
                gen,
                st.ai_tx.clone(),
                entry.target.clone(),
                st.ai_state.active_child.clone(),
            )
        };
        if let Some(tx) = tx {
            let gen_arc = panel.borrow().ai_state.generation.clone();
            ai::ask_streaming(
                prompt_text,
                gen_arc,
                gen,
                active_child,
                move |label, text, done| {
                    let _ = tx.send((gen, label, text, done));
                },
            );
        }
        refresh(panel);
        return;
    }

    if entry.action == Action::ScriptRun {
        let payload = entry.target.clone();
        let title = entry.title.clone();
        let silent = payload.starts_with("silent\0");
        let (tx, gen) = {
            let mut st = panel.borrow_mut();
            st.script_generation = st.script_generation.wrapping_add(1);
            let gen = st.script_generation;
            if !silent {
                st.script_preview =
                    Some((title.clone(), i18n::tr("scripts.running"), true, true));
            }
            (st.script_out_tx.clone(), gen)
        };
        if !silent {
            refresh(panel);
        }
        std::thread::spawn(move || {
            let res = scripts::execute_script_payload(&payload);
            if let Some(tx) = tx {
                let _ = tx.send((gen, title, res));
            }
        });
        if silent {
            hide_panel(panel);
        }
        return;
    }

    if entry.action == Action::WindowTile {
        let target = entry.target.clone();
        if let Some((dir, win_target)) = target.split_once('\0') {
            if windows::tile_window(dir, Some(win_target)) {
                let _ = exit_action_mode(panel);
                hide_panel(panel);
            } else {
                let needs_ext = panel.borrow().needs_gnome_ext_notice;
                panel.borrow_mut().window_notice = Some(window_failure_notice(needs_ext));
                refresh(panel);
            }
            return;
        }
        if panel.borrow().needs_gnome_ext_notice {
            panel.borrow_mut().window_notice = Some(i18n::tr("windows.wayland_install_needed"));
            refresh(panel);
            return;
        }
        hide_panel(panel);
        glib::timeout_add_local_once(Duration::from_millis(65), move || {
            std::thread::spawn(move || {
                let _ = windows::tile_window(&target, None);
            });
        });
        return;
    }

    if entry.action == Action::AssignVar {
        if open_entry(panel, &entry) {
            let notice = entry
                .target
                .split_once('=')
                .map(|(n, _)| {
                    i18n::tr_fmt("calc.var_saved", &[("name", n), ("value", &entry.title)])
                })
                .unwrap_or_else(|| i18n::tr("calc.var_saved_generic"));
            let entry_widget = panel.borrow().entry.clone();
            // Set entry text FIRST because GTK3 `set_text("= ")` emits an intermediate `""`
            // `changed` signal that clears `calc_notice`; then restore `calc_notice` and refresh.
            entry_widget.set_text("= ");
            entry_widget.set_position(-1);
            panel.borrow_mut().calc_notice = Some(notice);
            refresh(panel);
        }
        return;
    }

    if open_entry(panel, &entry) {
        if !current_query.trim().is_empty()
            && matches!(
                entry.action,
                Action::Launch
                    | Action::OpenPath
                    | Action::OpenUrl
                    | Action::Command
                    | Action::PluginActivate
            )
        {
            panel.borrow_mut().frecency.record(&current_query, &entry.target);
        }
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
    } else if matches!(entry.action, Action::FocusWindow | Action::CloseWindow) {
        let needs_ext = panel.borrow().needs_gnome_ext_notice;
        panel.borrow_mut().window_notice = Some(window_failure_notice(needs_ext));
        refresh(panel);
    }
}

fn window_failure_notice(needs_gnome_ext: bool) -> String {
    if needs_gnome_ext {
        i18n::tr("windows.wayland_install_needed")
    } else {
        i18n::tr("windows.action_unavailable")
    }
}

fn handle_buffer_action(panel: &Rc<RefCell<Panel>>, cmd: &str) -> bool {
    match cmd {
        "open_all" => {
            let _ = panel.borrow().file_buffer.open_all();
            false
        }
        "zip" => {
            let buf = panel.borrow().file_buffer.clone();
            let paths = buf.paths().to_vec();
            let tx = panel.borrow().buffer_tx.clone();
            std::thread::spawn(move || {
                let zip_path = buf.compress_to_zip(None);
                if let Some(tx) = tx {
                    let _ = tx.send(("zip".to_string(), zip_path, paths));
                }
            });
            false
        }
        "copy_paths" => {
            let joined = panel.borrow().file_buffer.paths().join("\n");
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&joined);
            false
        }
        "copy_downloads" => {
            let buf = panel.borrow().file_buffer.clone();
            let paths = buf.paths().to_vec();
            let tx = panel.borrow().buffer_tx.clone();
            std::thread::spawn(move || {
                let copied = buf.copy_all_to_dir(None);
                let done_paths = if copied > 0 { paths } else { Vec::new() };
                if let Some(tx) = tx {
                    let _ = tx.send(("copy_downloads".to_string(), None, done_paths));
                }
            });
            false
        }
        "trash_all" => {
            let mut buf = panel.borrow().file_buffer.clone();
            let before: Vec<String> = buf.paths().to_vec();
            let tx = panel.borrow().buffer_tx.clone();
            std::thread::spawn(move || {
                let _ = buf.trash_all();
                let remaining: HashSet<String> = buf.paths().iter().cloned().collect();
                let trashed: Vec<String> = before
                    .into_iter()
                    .filter(|p| !remaining.contains(p))
                    .collect();
                if let Some(tx) = tx {
                    let _ = tx.send(("trash_all".to_string(), None, trashed));
                }
            });
            false
        }
        "clear" => {
            let mut st = panel.borrow_mut();
            st.file_buffer.clear();
            st.buffer_mode = false;
            st.rendered_count = 0;
            true
        }
        _ => false,
    }
}

fn open_entry(panel: &Rc<RefCell<Panel>>, entry: &SpotEntry) -> bool {
    match entry.action {
        Action::HistoryNext
        | Action::BufferToggle
        | Action::BufferAction
        | Action::ClipboardPin
        | Action::ClipboardDelete
        | Action::PasteText
        | Action::QuicklinkManage
        | Action::AiAsk
        | Action::ScriptRun
        | Action::WindowTile => false,
        Action::Copy => {
            gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&entry.target);
            if entry.kind == Kind::Calculator || entry.kind == Kind::Converter {
                if let Ok(val) = entry
                    .title
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .parse::<f64>()
                {
                    panel.borrow_mut().calc.set_var("ans", val);
                }
            }
            true
        }
        Action::CopyImage => {
            if let Ok(pb) = Pixbuf::from_file(&entry.target) {
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_image(&pb);
                true
            } else {
                false
            }
        }
        Action::AssignVar => {
            if let Some((name, val_str)) = entry.target.split_once('=') {
                if let Ok(val) = val_str.parse::<f64>() {
                    let mut st = panel.borrow_mut();
                    st.calc.set_var(name, val);
                    st.calc.set_var("ans", val);
                }
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&entry.title);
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
        Action::FocusWindow => windows::focus_window(&entry.target),
        Action::CloseWindow => {
            let ok = windows::close_window(&entry.target);
            if ok {
                panel.borrow_mut().windows_async.clear();
            }
            ok
        }
        Action::KillProcess => spotlight::devtools::kill_process(&entry.target),
        Action::OpenInTerminal => actions::open_terminal(Path::new(&entry.target)),
        Action::RevealInFolder => {
            let target = entry.target.clone();
            std::thread::spawn(move || {
                let _ = actions::reveal_in_file_manager(&target);
            });
            true
        }
        Action::OpenWith => actions::open_with_app(&entry.target),
        Action::TrashFile => {
            let ok = actions::trash_file(&entry.target);
            if ok {
                panel.borrow_mut().files.retain(|f| f.path != entry.target);
            }
            ok
        }
        Action::DuplicateFile => {
            let target = entry.target.clone();
            let weak = Rc::downgrade(panel);
            #[allow(deprecated)]
            let (tx, rx) = glib::MainContext::channel::<IndexedFile>(glib::Priority::DEFAULT_IDLE);
            rx.attach(None, move |file| {
                if let Some(p) = weak.upgrade() {
                    if let Ok(mut st) = p.try_borrow_mut() {
                        st.files.insert(0, file);
                    }
                }
                glib::ControlFlow::Break
            });
            std::thread::spawn(move || {
                if let Some(copy_path) = actions::duplicate_file(&target) {
                    let title = copy_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let path_str = copy_path.to_string_lossy().into_owned();
                    let is_dir = copy_path.is_dir();
                    let _ = tx.send(IndexedFile::basic(title, path_str, is_dir));
                }
            });
            true
        }
        Action::TagFile => {
            let target = entry.target.clone();
            if let Some((tag, path)) = target.split_once('\0') {
                let clean = tag.trim().trim_start_matches('#').to_lowercase();
                if !clean.is_empty() {
                    let mut st = panel.borrow_mut();
                    if let Some(file) = st.files.iter_mut().find(|f| f.path == path) {
                        if !file.tags.iter().any(|t| t == &clean) {
                            file.tags.push(clean);
                        }
                    }
                }
            }
            std::thread::spawn(move || {
                let _ = actions::tag_file_action(&target);
            });
            true
        }
        Action::PluginActivate => {
            let target = entry.target.clone();
            std::thread::spawn(move || {
                let _ = plugins::activate_native_plugin(&target);
            });
            true
        }
        Action::SearchProviderActivate => {
            let target = entry.target.clone();
            std::thread::spawn(move || {
                let _ = plugins::activate_search_provider(&target);
            });
            true
        }
        Action::RunShellInTerminal => actions::run_shell_in_terminal(&entry.target),
        Action::RunShellBackground => actions::run_shell_background(&entry.target),
        Action::Command => execute_command(panel, &entry.target),
    }
}

fn execute_command(panel: &Rc<RefCell<Panel>>, cmd: &str) -> bool {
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
        "dark:on" => {
            let ok = actions::set_dark_mode(true);
            apply_theme(panel, true);
            ok
        }
        "dark:off" => {
            let ok = actions::set_dark_mode(false);
            apply_theme(panel, false);
            ok
        }
        "wifi:on" => {
            std::thread::spawn(|| {
                let _ = actions::set_wifi(true);
            });
            true
        }
        "wifi:off" => {
            std::thread::spawn(|| {
                let _ = actions::set_wifi(false);
            });
            true
        }
        "mute:toggle" => {
            std::thread::spawn(|| {
                let _ = actions::toggle_mute();
            });
            true
        }
        "lock" => {
            std::thread::spawn(|| {
                let _ = actions::lock_screen();
            });
            true
        }
        "clipboard:clear" => {
            panel.borrow().clipboard.borrow_mut().clear();
            true
        }
        "rates" => {
            let tx = panel.borrow().rates_tx.clone();
            std::thread::spawn(move || {
                let ok = refresh_currency_rates_sync();
                if let Some(tx) = tx {
                    let _ = tx.send(ok);
                }
            });
            true
        }
        "sleep:cancel" => {
            if let Some(id) = panel.borrow_mut().sleep_timer.take() {
                id.remove();
                true
            } else {
                false
            }
        }
        _ if cmd.starts_with("volume:") => {
            let val = cmd.trim_start_matches("volume:").parse::<u32>().unwrap_or(30);
            std::thread::spawn(move || {
                let _ = actions::set_volume(val);
            });
            true
        }
        _ if cmd.starts_with("sleep:") => {
            let mins = cmd.trim_start_matches("sleep:").parse::<u64>().unwrap_or(0);
            if let Some(prev) = panel.borrow_mut().sleep_timer.take() {
                prev.remove();
            }
            if mins == 0 {
                std::thread::spawn(|| {
                    let _ = actions::suspend_system();
                });
                true
            } else {
                let weak = Rc::downgrade(panel);
                let id = glib::timeout_add_seconds_local_once((mins * 60) as u32, move || {
                    if let Some(p) = weak.upgrade() {
                        p.borrow_mut().sleep_timer = None;
                    }
                    std::thread::spawn(|| {
                        let _ = actions::suspend_system();
                    });
                });
                panel.borrow_mut().sleep_timer = Some(id);
                true
            }
        }
        _ => false,
    }
}

pub(crate) fn nudge_panel(panel: &RefCell<Panel>, delta: i32) {
    let (list, scroller, next) = {
        let mut state = panel.borrow_mut();
        let total = state.results.len();
        if total == 0 {
            return;
        }
        let current = state
            .list
            .selected_row()
            .map(|row| row.index())
            .unwrap_or(0);
        let next = (current.saturating_add(delta)).clamp(0, total as i32 - 1) as usize;
        if next + 4 > state.rendered_count {
            ensure_rows_rendered(&mut state, next + RENDER_BATCH_STEP);
        }
        update_footer(&state, Some(next));
        (state.list.clone(), state.scroller.clone(), next)
    };
    if let Some(row) = list.row_at_index(next as i32) {
        list.select_row(Some(&row));
        scroll_row_into_view(&scroller, &list, next);
    }
}
