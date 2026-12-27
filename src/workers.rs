//! Background worker state for async FTS5, Plugins, and extension-free Browser History/Bookmarks queries.

use gio::prelude::*;
use spotlight::{
    history, i18n, Action, Entry as SpotEntry, Kind, MediaKind, Scored, VISIBLE_RESULTS,
};
use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    mpsc, Arc,
};

pub struct AsyncQueryState<T> {
    pub generation: Arc<AtomicU64>,
    pub sender: Option<mpsc::Sender<(u64, String)>>,
    pub last_query: Option<String>,
    pub hits: Vec<T>,
    pub loaded: bool,
}

impl<T> Default for AsyncQueryState<T> {
    fn default() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            sender: None,
            last_query: None,
            hits: Vec::new(),
            loaded: false,
        }
    }
}

impl<T> AsyncQueryState<T> {
    pub fn clear(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.last_query = None;
        self.hits.clear();
        self.loaded = false;
    }

    pub fn request(&mut self, query: String) {
        self.hits.clear();
        self.loaded = false;
        self.last_query = Some(query.clone());
        let gen = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        if self
            .sender
            .as_ref()
            .is_none_or(|sender| sender.send((gen, query)).is_err())
        {
            self.loaded = true;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistorySource {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub is_flatpak: bool,
}

#[derive(Clone, Debug)]
pub struct HistoryHit {
    pub source: HistorySource,
    pub entry: history::HistoryEntry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserQuery {
    Domain(String),
    FreeText(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct HistoryKey {
    pub sources: Vec<HistorySource>,
    pub query: BrowserQuery,
}

pub struct HistoryJob {
    pub generation: u64,
    pub key: HistoryKey,
}

type HistoryPage = Result<Vec<history::HistoryEntry>, history::HistoryError>;
pub type HistoryReply = (u64, HistorySnapshot);

pub struct HistorySnapshot {
    pub hits: Vec<HistoryHit>,
    pub statuses: Vec<BrowserStatus>,
}

pub struct BrowserStatus {
    pub source: HistorySource,
    pub error: Option<history::HistoryError>,
    pub limited: bool,
}

#[derive(Default)]
pub struct HistoryState {
    pub generation: Arc<AtomicU64>,
    pub sender: Option<mpsc::Sender<HistoryJob>>,
    pub sources: Vec<HistorySource>,
    pub key: Option<HistoryKey>,
    pub offset: usize,
    pub page: Option<HistorySnapshot>,
    pub launch_error: bool,
}

impl HistoryState {
    pub fn clear(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.key = None;
        self.offset = 0;
        self.page = None;
        self.launch_error = false;
    }

    pub fn request(&mut self) {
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

    pub fn hits(&self) -> &[HistoryHit] {
        self.page
            .as_ref()
            .and_then(|page| page.hits.get(self.offset..))
            .unwrap_or_default()
    }
}

pub const MAX_HISTORY: usize = VISIBLE_RESULTS - 1;
pub const HISTORY_STEP: usize = MAX_HISTORY - 1;
const QUERY_CAP: usize = 120;
const CONCURRENT_BROWSERS: usize = 4;

fn retrieve_history(
    browser: &HistorySource,
    query: &BrowserQuery,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> HistoryPage {
    let current = generation.clone();
    let cancelled = move || current.load(Ordering::Relaxed) != wanted;
    match query {
        BrowserQuery::Domain(host) => history::search_for_source_cancellable(
            &browser.id,
            Some(browser.is_flatpak),
            host,
            0,
            QUERY_CAP + 1,
            cancelled,
        ),
        BrowserQuery::FreeText(text) => history::search_browser_for_source_cancellable(
            &browser.id,
            Some(browser.is_flatpak),
            text,
            0,
            QUERY_CAP + 1,
            cancelled,
        ),
    }
}

pub fn collect_history(job: &HistoryJob, generation: &Arc<AtomicU64>) -> HistorySnapshot {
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
                    let page =
                        retrieve_history(browser, &job.key.query, generation, job.generation);
                    let _ = tx.send((i, page));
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
    received.sort_by_key(|(index, _)| *index);
    for (index, page) in received {
        let source = &job.key.sources[index];
        let limited = page.as_ref().is_ok_and(|entries| entries.len() > QUERY_CAP);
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
            error,
            limited,
        });
    }
    if let BrowserQuery::FreeText(ref q) = job.key.query {
        let folded = spotlight::fold_text(q);
        let tokens: Vec<&str> = folded.split_whitespace().take(8).collect();
        if !tokens.is_empty() {
            result.hits.sort_by_key(|hit| {
                let title_folded = spotlight::fold_text(&hit.entry.title);
                let title_match = tokens.iter().all(|tok| title_folded.contains(tok));
                (
                    std::cmp::Reverse(title_match),
                    std::cmp::Reverse(hit.entry.last_visit_unix_seconds),
                )
            });
        } else {
            result
                .hits
                .sort_by_key(|hit| std::cmp::Reverse(hit.entry.last_visit_unix_seconds));
        }
    } else {
        result
            .hits
            .sort_by_key(|hit| std::cmp::Reverse(hit.entry.last_visit_unix_seconds));
    }
    result
}

pub fn default_browser_id() -> Option<String> {
    gio::AppInfo::default_for_uri_scheme("https")
        .and_then(|info| info.id())
        .map(String::from)
}

pub fn history_sources() -> Vec<HistorySource> {
    let default = default_browser_id();
    let mut infos = gio::AppInfo::all();
    if let Some(info) = gio::AppInfo::default_for_uri_scheme("https") {
        infos.push(info);
    }
    let mut sources: Vec<_> = infos
        .into_iter()
        .filter_map(|info| {
            let id = info.id()?.to_string();
            let desktop = info.downcast::<gio::DesktopAppInfo>().ok()?;
            let is_default = Some(&id) == default.as_ref();
            if desktop.is_hidden()
                || (desktop.is_nodisplay() && !is_default)
                || desktop.string("Exec").is_none_or(|cmd| cmd.is_empty())
            {
                return None;
            }
            let exec_str = desktop.string("Exec").map(String::from).unwrap_or_default();
            let is_flatpak = desktop.string("X-Flatpak").is_some()
                || exec_str.contains("flatpak run")
                || exec_str.starts_with("flatpak ");
            let identity = history::browser_identity_for_desktop(&id, is_flatpak)?;
            let name = desktop.display_name().to_string();
            let icon = desktop
                .string("Icon")
                .map(String::from)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "web-browser".into());
            Some((
                identity,
                desktop.is_nodisplay(),
                HistorySource {
                    id,
                    name,
                    icon,
                    is_flatpak,
                },
            ))
        })
        .collect();
    sources.sort_by(|(_, nodisp_a, a), (_, nodisp_b, b)| {
        (Some(&a.id) != default.as_ref())
            .cmp(&(Some(&b.id) != default.as_ref()))
            .then_with(|| nodisp_a.cmp(nodisp_b))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen = HashSet::new();
    sources
        .into_iter()
        .filter_map(|(identity, _, source)| seen.insert(identity).then_some(source))
        .collect()
}

pub fn history_scored_row(hit: &HistoryHit, score: i32) -> Scored {
    let mut row = history_row(hit);
    row.score = score;
    row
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
            preview_text: None,
            color_rgba: None,
            pinned: false,
        },
        score: 0,
    }
}

pub fn history_rows(page: &[HistoryHit]) -> impl Iterator<Item = Scored> + '_ {
    let more = page.len() > MAX_HISTORY;
    page.iter()
        .take(if more { HISTORY_STEP } else { MAX_HISTORY })
        .map(history_row)
        .chain(more.then(|| Scored {
            entry: SpotEntry {
                title: i18n::tr("history.more_title"),
                detail: i18n::tr("history.more_detail"),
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
                preview_text: None,
                color_rgba: None,
                pinned: false,
            },
            score: 0,
        }))
}

pub fn history_status(h: &HistoryState) -> Option<String> {
    use history::HistoryError::*;
    h.key.as_ref()?;
    if h.launch_error {
        return Some(i18n::tr("history.launch_error"));
    }
    let Some(page) = &h.page else {
        return Some(i18n::tr("history.searching"));
    };
    let any_ok = !h.hits().is_empty() || page.statuses.iter().any(|s| s.error.is_none());
    let mut messages = Vec::new();
    for status in &page.statuses {
        let key = match status.error {
            Some(BrowserBusy) => Some("history.busy_close"),
            Some(NeedsBrowserRecovery) => Some("history.needs_recovery"),
            Some(TimedOut) => Some("history.timed_out"),
            Some(HistoryUnavailable) => Some("history.unavailable"),
            Some(ProfileUnavailable) if !any_ok => Some("history.profile_unavailable"),
            None if status.limited && h.hits().len() <= MAX_HISTORY => Some("history.result_limit"),
            _ => None,
        };
        if let Some(key) = key {
            messages.push(format!("{}: {}", status.source.name, i18n::tr(key)));
        }
    }
    if h.offset > 0 {
        messages.push(i18n::tr("history.prev_page_hint"));
    }
    if messages.is_empty() && h.hits().is_empty() {
        messages.push(i18n::tr("history.no_visits"));
    }
    (!messages.is_empty()).then(|| messages.join(" · "))
}
