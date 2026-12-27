use crate::devtools;
use crate::files::{format_bytes, MediaKind};
use crate::fold::{fold_text, strip_folded_prefix};
use crate::frecency::FrecencyStore;
use crate::i18n;
use crate::IndexedFile;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

pub const VISIBLE_RESULTS: usize = 8;
pub const RESULT_LIMIT: usize = 60;
pub const APPS_RESULT_LIMIT: usize = 150;
const EMPTY_APPLICATIONS: usize = 5;

const EXACT: i32 = 1000;
const PREFIX: i32 = 820;
const WORD_PREFIX: i32 = 700;
const ACRONYM: i32 = 640;
const CONTAINS: i32 = 520;
const KEYWORD: i32 = 400;
const SUBSEQUENCE: i32 = 250;
const WEB_SCORE: i32 = 2100;
const CALCULATOR_SCORE: i32 = 2000;
const CONVERTER_SCORE: i32 = 1950;
const EMPTY_SCORE: i32 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Application,
    Settings,
    File,
    Calculator,
    Converter,
    Web,
    History,
    Command,
    Clipboard,
    Plugin,
    Emoji,
    DevTool,
    Window,
    Quicklink,
    Snippet,
    Ai,
    Script,
    Buffer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Launch,
    OpenPath,
    OpenUrl,
    Copy,
    HistoryNext,
    Command,
    OpenInTerminal,
    RevealInFolder,
    OpenWith,
    TrashFile,
    DuplicateFile,
    TagFile,
    AssignVar,
    PluginActivate,
    SearchProviderActivate,
    RunShellInTerminal,
    RunShellBackground,
    FocusWindow,
    CloseWindow,
    WindowTile,
    KillProcess,
    PasteText,
    CopyImage,
    ClipboardPin,
    ClipboardDelete,
    BufferToggle,
    BufferAction,
    ScriptRun,
    AiAsk,
    QuicklinkManage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QueryMode {
    All,
    Command,
    Shell,
    Files,
    Apps,
    Calc,
    Tags,
    Clipboard,
    Emoji,
    Snippets,
    Ai,
    Windows,
    Browser,
    Buffer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub keywords: String,
    pub detail: String,
    pub icon: String,
    pub kind: Kind,
    pub action: Action,
    pub target: String,
    pub directory: bool,
    pub last_visit_unix_seconds: Option<i64>,
    pub history_browser_id: Option<String>,
    pub media: MediaKind,
    pub dimensions: Option<(u32, u32)>,
    pub file_size: Option<u64>,
    pub plugin_actions: Vec<(String, String)>,
    pub preview_text: Option<String>,
    pub color_rgba: Option<(u8, u8, u8, u8)>,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scored {
    pub entry: Entry,
    pub score: i32,
}

#[derive(Clone, Debug, Default)]
pub struct CalcContext {
    pub vars: HashMap<String, f64>,
    pub currency_rates_per_usd: HashMap<String, f64>,
}

impl CalcContext {
    pub fn with_cached_rates() -> Self {
        let mut ctx = Self::default();
        ctx.load_rates();
        ctx
    }

    pub fn rates_path() -> PathBuf {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .map(|h| h.join(".local/share"))
                    .unwrap_or_else(|| {
                        let uid = unsafe { libc::geteuid() };
                        std::env::temp_dir().join(format!("spotlight-{uid}"))
                    })
            });
        data.join("spotlight/rates.json")
    }

    pub fn load_rates(&mut self) {
        // Offline-safe built-in fallback rates per 1 USD.
        let defaults = [
            ("usd", 1.0),
            ("brl", 5.75),
            ("eur", 0.92),
            ("gbp", 0.79),
            ("jpy", 152.0),
            ("cad", 1.40),
            ("aud", 1.54),
            ("chf", 0.88),
            ("ars", 1015.0),
            ("mxn", 20.1),
            ("btc", 0.0000105),
        ];
        for (k, v) in defaults {
            self.currency_rates_per_usd.insert(k.to_string(), v);
        }
        if let Ok(bytes) = crate::indexer::read_regular_file_bounded(&Self::rates_path(), 1024 * 1024) {
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice(&bytes) {
                for (k, v) in map {
                    let key = k.trim().to_ascii_lowercase();
                    if key.is_empty()
                        || key.len() > 12
                        || !key.bytes().all(|b| b.is_ascii_alphanumeric())
                    {
                        continue;
                    }
                    if let Some(rate) = v.as_f64().filter(|r| r.is_finite() && *r > 0.0) {
                        self.currency_rates_per_usd.insert(key, rate);
                    }
                }
            }
        }
    }

    pub fn set_var(&mut self, name: &str, value: f64) {
        if value.is_finite() {
            self.vars.insert(name.to_lowercase(), value);
        }
    }
}

pub fn refresh_currency_rates_sync() -> bool {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let Ok(output) = std::process::Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--max-filesize",
            "1048576",
            "--max-time",
            "6",
            "https://open.er-api.com/v6/latest/USD",
        ])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return false;
    };
    let Some(rates) = val.get("rates").and_then(|r| r.as_object()) else {
        return false;
    };
    let mut normalized = serde_json::Map::new();
    for (k, v) in rates {
        if let Some(num) = v.as_f64().filter(|n| n.is_finite() && *n > 0.0) {
            normalized.insert(k.to_lowercase(), serde_json::Value::from(num));
        }
    }
    if normalized.is_empty() {
        return false;
    }
    let Ok(bytes) = serde_json::to_vec(&serde_json::Value::Object(normalized)) else {
        return false;
    };
    let path = CalcContext::rates_path();
    let Some(parent) = path.parent() else {
        return false;
    };
    if crate::indexer::ensure_private_dir(parent).is_err() {
        return false;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".rates-{}-{stamp}.tmp", std::process::id()));
    let write_res = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(&bytes)?;
            f.sync_all()
        });
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn parse_mode(raw: &str) -> (QueryMode, &str) {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix('>') {
        return (QueryMode::Command, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix('!') {
        return (QueryMode::Shell, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix('@') {
        return (QueryMode::Apps, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix('=') {
        return (QueryMode::Calc, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix('#') {
        return (QueryMode::Tags, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix(':') {
        return (QueryMode::Emoji, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix(';') {
        return (QueryMode::Snippets, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix('?') {
        return (QueryMode::Ai, rest.trim_start());
    }
    if let Some(rest) = trimmed.strip_prefix("/ ") {
        return (QueryMode::Files, rest.trim_start());
    }
    if trimmed == "/" {
        return (QueryMode::Files, "");
    }
    if trimmed.starts_with('/') {
        return (QueryMode::Files, trimmed);
    }
    let folded = fold_text(trimmed);
    let clip_aliases = i18n::triggers("mode_clipboard");
    if clip_aliases.iter().any(|a| a == &folded) {
        return (QueryMode::Clipboard, "");
    }
    for alias in &clip_aliases {
        if let Some(rest) = strip_folded_prefix(trimmed, &format!("{alias} ")) {
            return (QueryMode::Clipboard, rest.trim_start());
        }
    }
    let win_aliases = i18n::triggers("mode_windows");
    // Single-letter "w" requires trailing space so typing "w" still searches apps like WhatsApp.
    if win_aliases.iter().any(|a| a.len() > 1 && a == &folded) {
        return (QueryMode::Windows, "");
    }
    for alias in &win_aliases {
        if let Some(rest) = strip_folded_prefix(trimmed, &format!("{alias} ")) {
            return (QueryMode::Windows, rest.trim_start());
        }
    }
    let browser_aliases = i18n::triggers("mode_browser");
    // Single-letter "b" requires trailing space so typing "b" still searches apps like Brave/Blender.
    if browser_aliases.iter().any(|a| a.len() > 1 && a == &folded) {
        return (QueryMode::Browser, "");
    }
    for alias in &browser_aliases {
        if let Some(rest) = strip_folded_prefix(trimmed, &format!("{alias} ")) {
            return (QueryMode::Browser, rest.trim_start());
        }
    }
    let buf_aliases = i18n::triggers("mode_buffer");
    if buf_aliases.iter().any(|a| a == &folded) {
        return (QueryMode::Buffer, "");
    }
    for alias in &buf_aliases {
        if let Some(rest) = strip_folded_prefix(trimmed, &format!("{alias} ")) {
            return (QueryMode::Buffer, rest.trim_start());
        }
    }
    (QueryMode::All, trimmed)
}

struct WebShortcut {
    key: &'static str,
    title: &'static str,
    site: &'static str,
    query_base: &'static str,
    // PNG from https://dashboardicons.com, without the extension.
    icon: &'static str,
}

const SHORTCUTS: &[WebShortcut] = &[
    WebShortcut {
        key: "GOOGLE",
        title: "Google",
        site: "https://www.google.com/",
        query_base: "https://www.google.com/search?q=",
        icon: "google",
    },
    WebShortcut {
        key: "GROK",
        title: "Grok",
        site: "https://grok.com/",
        query_base: "https://grok.com/?q=",
        icon: "grok",
    },
    WebShortcut {
        key: "CHATGPT",
        title: "ChatGPT",
        site: "https://chatgpt.com/",
        query_base: "https://chatgpt.com/?q=",
        icon: "chatgpt",
    },
    WebShortcut {
        key: "CLAUDE",
        title: "Claude",
        site: "https://claude.ai/new",
        query_base: "https://claude.ai/new?q=",
        icon: "claude-ai",
    },
    WebShortcut {
        key: "DEEPSEEK",
        title: "DeepSeek",
        site: "https://chat.deepseek.com/",
        query_base: "https://chat.deepseek.com/?q=",
        icon: "deepseek",
    },
    WebShortcut {
        key: "QWEN",
        title: "Qwen",
        site: "https://chat.qwen.ai/",
        query_base: "https://chat.qwen.ai/?q=",
        icon: "qwen",
    },
    WebShortcut {
        key: "GEMINI",
        title: "Gemini",
        site: "https://gemini.google.com/app",
        query_base: "https://gemini.google.com/app?q=",
        icon: "google-gemini",
    },
];

const TLDS: &[&str] = &[
    "ai", "app", "ar", "at", "au", "be", "biz", "blog", "br", "ca", "cc", "ch", "cl", "cloud",
    "cn", "co", "com", "cz", "de", "design", "dev", "dk", "ec", "edu", "email", "es", "eu", "fi",
    "fr", "gov", "hk", "hu", "id", "ie", "il", "in", "info", "int", "io", "it", "jp", "kr", "live",
    "me", "media", "mil", "mx", "net", "news", "nl", "no", "nz", "online", "org", "page", "pe",
    "ph", "pl", "pro", "pt", "ru", "se", "sg", "site", "software", "store", "tech", "tv", "uk",
    "us", "wiki", "xyz",
];

/// Pre-folded catalog item so keystrokes never allocate `to_lowercase()` for every app.
#[derive(Clone, Debug)]
pub struct PreparedEntry {
    pub entry: Entry,
    pub title_folded: String,
    pub keywords_folded: String,
}

impl PreparedEntry {
    pub fn from_entry(entry: Entry) -> Self {
        Self {
            title_folded: fold_text(&entry.title),
            keywords_folded: fold_text(&entry.keywords),
            entry,
        }
    }
}

pub fn search(catalog: &[Entry], files: &[IndexedFile], query: &str) -> Vec<Scored> {
    let prepared: Vec<PreparedEntry> = catalog.iter().cloned().map(PreparedEntry::from_entry).collect();
    search_prepared(&prepared, files, query, &CalcContext::default())
}

pub fn search_prepared(
    catalog: &[PreparedEntry],
    files: &[IndexedFile],
    query: &str,
    calc: &CalcContext,
) -> Vec<Scored> {
    search_prepared_with_frecency(catalog, files, query, calc, None)
}

pub fn search_prepared_with_frecency(
    catalog: &[PreparedEntry],
    files: &[IndexedFile],
    query: &str,
    calc: &CalcContext,
    frecency: Option<&FrecencyStore>,
) -> Vec<Scored> {
    let (mode, body) = parse_mode(query);
    let trimmed = body.trim();

    if mode == QueryMode::All && trimmed.is_empty() {
        return catalog
            .iter()
            .filter(|item| item.entry.kind == Kind::Application)
            .take(EMPTY_APPLICATIONS)
            .map(|item| Scored {
                entry: item.entry.clone(),
                score: EMPTY_SCORE,
            })
            .collect();
    }

    let mut results = Vec::new();

    match mode {
        QueryMode::Calc => {
            if let Some(hit) = evaluate_calc_or_assign(trimmed, calc, true) {
                results.push(hit);
            } else if let Some((title, detail)) = evaluate_unit_conversion(trimmed, calc) {
                results.push(synthetic(title, detail, Kind::Converter, CONVERTER_SCORE));
            }
            return results;
        }
        QueryMode::Apps => {
            let folded = fold(trimmed);
            for item in catalog {
                if item.entry.kind != Kind::Application && item.entry.kind != Kind::Settings {
                    continue;
                }
                if folded.is_empty() {
                    results.push(Scored {
                        entry: item.entry.clone(),
                        score: EMPTY_SCORE,
                    });
                } else if let Some(score) = score_folded(
                    &folded,
                    &item.title_folded,
                    &item.keywords_folded,
                    item.entry.kind,
                ) {
                    let boost = frecency
                        .map(|f| f.boost_for(&folded, &item.entry.target))
                        .unwrap_or(0);
                    results.push(Scored {
                        entry: item.entry.clone(),
                        score: score + boost,
                    });
                }
            }
            sort_and_limit_to(&mut results, APPS_RESULT_LIMIT);
            return results;
        }
        QueryMode::Files => {
            let folded = fold(trimmed);
            for file in files {
                if folded.is_empty() {
                    if file.usage_score > 0 || results.len() < RESULT_LIMIT {
                        results.push(file_to_scored(
                            file,
                            500 + (file.usage_score.max(0) / 4).min(200),
                        ));
                    }
                    continue;
                }
                let path_match = folded.starts_with('/') && fold(&file.path).contains(&folded);
                let score = if path_match {
                    Some(PREFIX)
                } else {
                    score_folded(&folded, &file.title_folded, "", Kind::File)
                };
                if let Some(base) = score {
                    let boost = (file.usage_score.max(0) / 4).min(150)
                        + frecency
                            .map(|f| f.boost_for(&folded, &file.path))
                            .unwrap_or(0);
                    results.push(file_to_scored(file, base + boost));
                }
            }
            sort_and_limit(&mut results);
            return results;
        }
        QueryMode::Tags => {
            let raw_hex = format!("#{trimmed}");
            if let Some(color) = devtools::parse_color(&raw_hex) {
                results.push(devtools::color_to_scored(color, &raw_hex));
            }
            let tag = fold(trimmed);
            for file in files {
                if file.tags.is_empty() {
                    continue;
                }
                let matched = if tag.is_empty() {
                    true
                } else {
                    file.tags.iter().any(|t| fold(t).contains(&tag))
                };
                if matched {
                    results.push(file_to_scored(
                        file,
                        900 + (file.usage_score.max(0) / 4).min(150),
                    ));
                }
            }
            sort_and_limit(&mut results);
            return results;
        }
        QueryMode::Command
        | QueryMode::Shell
        | QueryMode::Clipboard
        | QueryMode::Emoji
        | QueryMode::Snippets
        | QueryMode::Ai
        | QueryMode::Windows
        | QueryMode::Browser
        | QueryMode::Buffer => {
            // Handled by dedicated modules in main.rs.
            return results;
        }
        QueryMode::All => {}
    }

    if let Some(web) = evaluate_web(trimmed) {
        results.push(Scored {
            entry: Entry {
                title: web.title,
                detail: web.detail,
                icon: if web.icon.is_empty() {
                    "web-browser".to_string()
                } else {
                    web.icon
                },
                kind: Kind::Web,
                action: Action::OpenUrl,
                target: web.url,
                keywords: String::new(),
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
            score: WEB_SCORE,
        });
    } else if let Some(hit) = evaluate_calc_or_assign(trimmed, calc, false) {
        results.push(hit);
    } else if let Some((title, detail)) = evaluate_unit_conversion(trimmed, calc) {
        results.push(synthetic(title, detail, Kind::Converter, CONVERTER_SCORE));
    } else {
        results.extend(devtools::evaluate_inline_devtools(trimmed));
    }

    let folded_query = fold(trimmed);
    for item in catalog {
        if let Some(score) = score_folded(
            &folded_query,
            &item.title_folded,
            &item.keywords_folded,
            item.entry.kind,
        ) {
            let boost = frecency
                .map(|f| f.boost_for(&folded_query, &item.entry.target))
                .unwrap_or(0);
            results.push(Scored {
                entry: item.entry.clone(),
                score: score + boost,
            });
        }
    }
    for file in files {
        let Some(score) = score_folded(&folded_query, &file.title_folded, "", Kind::File) else {
            continue;
        };
        let boost = (file.usage_score / 4).min(150)
            + frecency
                .map(|f| f.boost_for(&folded_query, &file.path))
                .unwrap_or(0);
        results.push(file_to_scored(file, score + boost));
    }

    sort_and_limit(&mut results);
    results
}

fn compare_scored(a: &Scored, b: &Scored) -> std::cmp::Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| a.entry.title.len().cmp(&b.entry.title.len()))
        .then_with(|| a.entry.title.cmp(&b.entry.title))
}

pub fn sort_and_limit_to(results: &mut Vec<Scored>, limit: usize) {
    if limit == 0 {
        results.clear();
        return;
    }
    if results.len() > limit {
        results.select_nth_unstable_by(limit - 1, compare_scored);
        results.truncate(limit);
    }
    results.sort_by(compare_scored);
}

pub fn sort_and_limit(results: &mut Vec<Scored>) {
    sort_and_limit_to(results, RESULT_LIMIT);
}

pub fn file_to_scored(file: &IndexedFile, score: i32) -> Scored {
    let icon = if file.directory {
        "folder"
    } else {
        match file.media {
            MediaKind::Image => "image-x-generic",
            MediaKind::Video => "video-x-generic",
            MediaKind::Audio => "audio-x-generic",
            MediaKind::Document => "text-x-generic",
            MediaKind::Other => "text-x-generic",
        }
    };
    let mut detail_parts = vec![file.path.clone()];
    if let Some((w, h)) = file.dimensions {
        detail_parts.push(format!("{w}×{h}"));
    }
    if !file.directory && file.size > 0 {
        detail_parts.push(format_bytes(file.size));
    }
    if let Some(app) = &file.recent_app {
        detail_parts.push(i18n::tr_fmt("file.recent_app", &[("app", app)]));
    }
    if !file.tags.is_empty() {
        let tags: Vec<String> = file.tags.iter().map(|t| format!("#{t}")).collect();
        detail_parts.push(tags.join(" "));
    }
    Scored {
        entry: Entry {
            title: file.title.clone(),
            detail: detail_parts.join(" · "),
            icon: icon.to_string(),
            kind: Kind::File,
            action: Action::OpenPath,
            target: file.path.clone(),
            keywords: String::new(),
            directory: file.directory,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: file.media,
            dimensions: file.dimensions,
            file_size: (!file.directory && file.size > 0).then_some(file.size),
            plugin_actions: Vec::new(),
            preview_text: None,
            color_rgba: None,
            pinned: false,
        },
        score,
    }
}

fn synthetic(title: String, detail: String, kind: Kind, score: i32) -> Scored {
    Scored {
        entry: Entry {
            target: title.clone(),
            title,
            detail,
            icon: "accessories-calculator".to_string(),
            kind,
            action: Action::Copy,
            keywords: String::new(),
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
        score,
    }
}

fn fold(text: &str) -> String {
    fold_text(text)
}

fn kind_boost(kind: Kind) -> i32 {
    match kind {
        Kind::Application => 180,
        Kind::Settings => 100,
        Kind::Plugin | Kind::Script => 120,
        Kind::File
        | Kind::Web
        | Kind::History
        | Kind::Command
        | Kind::Clipboard
        | Kind::Emoji
        | Kind::DevTool
        | Kind::Window
        | Kind::Quicklink
        | Kind::Snippet
        | Kind::Ai
        | Kind::Buffer => 0,
        Kind::Calculator | Kind::Converter => 300,
    }
}

fn is_word_acronym(needle: &str, haystack: &str) -> bool {
    let mut initials = haystack
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '/'))
        .filter_map(|word| word.chars().next());
    let Some(first) = initials.next() else {
        return false;
    };
    let Some(second) = initials.next() else {
        return false;
    };
    let mut word_starts = [first, second].into_iter().chain(initials);
    let mut count = 0usize;
    for wanted in needle.chars() {
        count += 1;
        if !word_starts.any(|found| found == wanted) {
            return false;
        }
    }
    count >= 2
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut hay = haystack.chars();
    needle
        .chars()
        .all(|wanted| hay.any(|found| found == wanted))
}

fn score_folded(query: &str, title: &str, keywords: &str, kind: Kind) -> Option<i32> {
    if query.is_empty() {
        return None;
    }
    let boost = kind_boost(kind);
    if title == query {
        return Some(EXACT + boost);
    }
    if title.starts_with(query) {
        return Some(PREFIX + boost);
    }
    for piece in title.split([' ', '-', '_', '.', '/']) {
        if piece.starts_with(query) {
            return Some(WORD_PREFIX + boost);
        }
    }
    if query.chars().count() >= 2 && is_word_acronym(query, title) {
        return Some(ACRONYM + boost);
    }
    if title.contains(query) {
        return Some(CONTAINS + boost);
    }
    if !keywords.is_empty() && keywords.contains(query) {
        return Some(KEYWORD + boost);
    }
    if query.chars().count() >= 2 && is_subsequence(query, title) {
        return Some(SUBSEQUENCE + boost);
    }
    None
}

pub fn format_number(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let abs = value.abs();
    if value == 0.0 {
        return Some("0".to_string());
    }
    if (1.0..1e15).contains(&abs) && (value - value.round()).abs() < 1e-7 {
        return Some(format!("{}", value.round() as i64));
    }
    if !(1e-8..1e15).contains(&abs) {
        return Some(format!("{value:.6e}"));
    }
    let mut text = if abs >= 0.01 {
        format!("{value:.4}")
    } else {
        format!("{value:.8}")
    };
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text.is_empty() || text == "-0" {
        Some("0".to_string())
    } else {
        Some(text)
    }
}

fn normalize_number_token(raw: &str) -> String {
    let (sign, rest) = if let Some(r) = raw.strip_prefix('-') {
        ("-", r)
    } else if let Some(r) = raw.strip_prefix('+') {
        ("+", r)
    } else {
        ("", raw)
    };
    let commas = rest.bytes().filter(|&b| b == b',').count();
    let dots = rest.bytes().filter(|&b| b == b'.').count();
    let body = if commas > 0 && dots > 0 {
        let last_comma = rest.rfind(',').unwrap_or(0);
        let last_dot = rest.rfind('.').unwrap_or(0);
        if last_comma > last_dot {
            // European/pt-BR style: 1.250,50
            rest.replace('.', "").replace(',', ".")
        } else {
            // US/en style: 1,250.50
            rest.replace(',', "")
        }
    } else if commas >= 2 {
        let parts: Vec<&str> = rest.split(',').collect();
        let valid_groups = parts[0].len() <= 3
            && !parts[0].is_empty()
            && parts[0].bytes().all(|b| b.is_ascii_digit())
            && parts[1..]
                .iter()
                .all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()));
        if valid_groups {
            rest.replace(',', "")
        } else {
            rest.to_string()
        }
    } else if dots >= 2 {
        let parts: Vec<&str> = rest.split('.').collect();
        let valid_groups = parts[0].len() <= 3
            && !parts[0].is_empty()
            && parts[0].bytes().all(|b| b.is_ascii_digit())
            && parts[1..]
                .iter()
                .all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()));
        if valid_groups {
            rest.replace('.', "")
        } else {
            rest.to_string()
        }
    } else if commas == 1 {
        let (before, after) = rest.split_once(',').unwrap_or((rest, ""));
        let english_thousands = after.len() == 3
            && (1..=3).contains(&before.len())
            && before != "0"
            && before.bytes().all(|b| b.is_ascii_digit())
            && after.bytes().all(|b| b.is_ascii_digit())
            && !i18n::active_locale_code().starts_with("pt");
        if english_thousands {
            format!("{before}{after}")
        } else {
            rest.replace(',', ".")
        }
    } else {
        rest.to_string()
    };
    format!("{sign}{body}")
}

struct ExprParser<'a> {
    source: &'a [u8],
    pos: usize,
    depth: i32,
    vars: &'a HashMap<String, f64>,
    used_var_or_fn: bool,
}

impl<'a> ExprParser<'a> {
    fn parse(source: &'a str, vars: &'a HashMap<String, f64>) -> Option<(f64, bool)> {
        let mut parser = ExprParser {
            source: source.as_bytes(),
            pos: 0,
            depth: 0,
            vars,
            used_var_or_fn: false,
        };
        let value = parser.parse_expr()?;
        if parser.pos != parser.source.len() || !value.is_finite() {
            return None;
        }
        Some((value, parser.used_var_or_fn))
    }

    fn peek(&self) -> Option<u8> {
        self.source.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        while let Some(op) = self.peek() {
            if op != b'+' && op != b'-' {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_term()?;
            lhs = if op == b'+' { lhs + rhs } else { lhs - rhs };
            if !lhs.is_finite() {
                return None;
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_unary()?;
        while let Some(op) = self.peek() {
            if op != b'*' && op != b'/' && op != b'%' {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = if op == b'*' {
                lhs * rhs
            } else if rhs == 0.0 {
                return None;
            } else if op == b'/' {
                lhs / rhs
            } else {
                lhs % rhs
            };
            if !lhs.is_finite() {
                return None;
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        if self.depth >= 32 {
            return None;
        }
        match self.peek()? {
            b'+' => {
                self.pos += 1;
                self.depth += 1;
                let res = self.parse_unary();
                self.depth -= 1;
                res
            }
            b'-' => {
                self.pos += 1;
                self.depth += 1;
                let res = self.parse_unary().map(|v| -v);
                self.depth -= 1;
                res
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_primary()?;
        if self.peek() != Some(b'^') {
            return Some(base);
        }
        if self.depth >= 32 {
            return None;
        }
        self.pos += 1;
        self.depth += 1;
        let exponent = self.parse_unary();
        self.depth -= 1;
        let res = base.powf(exponent?);
        res.is_finite().then_some(res)
    }

    fn parse_primary(&mut self) -> Option<f64> {
        if self.depth >= 32 {
            return None;
        }
        match self.peek()? {
            b'(' => {
                self.pos += 1;
                self.depth += 1;
                let inner = self.parse_expr();
                self.depth -= 1;
                if inner.is_none() || self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                inner
            }
            c if c.is_ascii_alphabetic() || c == b'_' => self.parse_ident_or_call(),
            _ => self.parse_number(),
        }
    }

    fn parse_ident_or_call(&mut self) -> Option<f64> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let ident = std::str::from_utf8(&self.source[start..self.pos])
            .ok()?
            .to_ascii_lowercase();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            self.depth += 1;
            let arg = self.parse_expr();
            self.depth -= 1;
            if arg.is_none() || self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            self.used_var_or_fn = true;
            let x = arg?;
            return match ident.as_str() {
                "sqrt" => (x >= 0.0).then(|| x.sqrt()),
                "abs" => Some(x.abs()),
                "sin" => {
                    let v = x.sin();
                    Some(if v.abs() < 1e-15 { 0.0 } else { v })
                }
                "cos" => {
                    let v = x.cos();
                    Some(if v.abs() < 1e-15 { 0.0 } else { v })
                }
                "tan" => {
                    let v = x.tan();
                    Some(if v.abs() < 1e-15 { 0.0 } else { v })
                }
                "ln" => (x > 0.0).then(|| x.ln()),
                "log" => (x > 0.0).then(|| x.log10()),
                "round" => Some(x.round()),
                "floor" => Some(x.floor()),
                "ceil" => Some(x.ceil()),
                _ => None,
            };
        }
        if let Some(val) = self.vars.get(&ident) {
            self.used_var_or_fn = true;
            return Some(*val);
        }
        match ident.as_str() {
            "pi" => {
                self.used_var_or_fn = true;
                Some(std::f64::consts::PI)
            }
            "e" => {
                self.used_var_or_fn = true;
                Some(std::f64::consts::E)
            }
            _ => None,
        }
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        let mut saw_digit = false;
        while let Some(character) = self.peek() {
            if character.is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            } else if character == b'.' || character == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if !saw_digit {
            return None;
        }
        let mantissa_end = self.pos;
        let mut exp_part = "";
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let saved = self.pos;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_digits_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos > exp_digits_start {
                exp_part = std::str::from_utf8(&self.source[saved..self.pos]).ok()?;
            } else {
                self.pos = saved;
            }
        }
        let raw_mantissa = std::str::from_utf8(&self.source[start..mantissa_end]).ok()?;
        let mut normalized = normalize_number_token(raw_mantissa);
        normalized.push_str(exp_part);
        let value: f64 = normalized.parse().ok()?;
        value.is_finite().then_some(value)
    }
}

fn evaluate_calc_or_assign(
    raw: &str,
    calc: &CalcContext,
    allow_plain_number: bool,
) -> Option<Scored> {
    let trimmed = raw.trim();
    if let Some((lhs, rhs)) = trimmed.split_once('=') {
        let var_name = lhs.trim();
        let valid_name = !var_name.is_empty()
            && var_name.len() <= 24
            && var_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && var_name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic());
        if valid_name && !rhs.trim().is_empty() {
            let (value, formatted) = eval_expr_raw(rhs, calc, true)?;
            return Some(Scored {
                entry: Entry {
                    title: formatted.clone(),
                    keywords: String::new(),
                    detail: i18n::tr_fmt(
                        "calc.assign_detail",
                        &[("var", var_name), ("value", &formatted)],
                    ),
                    icon: "accessories-calculator".to_string(),
                    kind: Kind::Calculator,
                    action: Action::AssignVar,
                    target: format!("{var_name}={value}"),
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
                score: CALCULATOR_SCORE,
            });
        }
    }

    if let Some((title, detail)) = evaluate_percentage(trimmed) {
        return Some(synthetic(title, detail, Kind::Calculator, CALCULATOR_SCORE));
    }

    let (_, formatted) = eval_expr_raw(trimmed, calc, allow_plain_number)?;
    Some(synthetic(
        formatted.clone(),
        format!("{trimmed} = {formatted}"),
        Kind::Calculator,
        CALCULATOR_SCORE,
    ))
}

fn evaluate_percentage(raw: &str) -> Option<(String, String)> {
    let lower = raw.to_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    // "15% of 200" or localized connector ("15% de 200")
    let pct_connectors = i18n::triggers("pct_connectors");
    if tokens.len() == 3 && pct_connectors.iter().any(|c| c == tokens[1]) {
        let pct_str = normalize_number_token(tokens[0].strip_suffix('%')?);
        let pct: f64 = pct_str.parse().ok()?;
        let base: f64 = normalize_number_token(tokens[2]).parse().ok()?;
        let val = base * (pct / 100.0);
        let formatted = format_number(val)?;
        return Some((formatted.clone(), format!("{raw} = {formatted}")));
    }
    None
}

fn eval_expr_raw(raw: &str, calc: &CalcContext, allow_plain_number: bool) -> Option<(f64, String)> {
    let source = raw.trim();
    if source.len() > 512 {
        return None;
    }
    let mut expanded = String::new();
    let mut saw_operator = false;
    for character in source.chars() {
        if character.is_whitespace() {
            continue;
        }
        let mapped = match character {
            '×' => '*',
            '÷' => '/',
            other if other.is_ascii() => other,
            _ => return None,
        };
        if matches!(mapped, '+' | '-' | '*' | '/' | '%' | '^') {
            saw_operator = true;
        }
        let allowed = mapped.is_ascii_alphanumeric()
            || matches!(
                mapped,
                '.' | ',' | '_' | '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')'
            );
        if !allowed {
            return None;
        }
        expanded.push(mapped);
    }
    if expanded.is_empty() {
        return None;
    }
    let (value, used_var_or_fn) = ExprParser::parse(&expanded, &calc.vars)?;
    if !allow_plain_number && !saw_operator && !used_var_or_fn {
        return None;
    }
    let formatted = format_number(value)?;
    Some((value, formatted))
}

fn norm_unit(unit: &str) -> &str {
    match unit {
        "c" | "celsius" | "°c" => "c",
        "f" | "fahrenheit" | "°f" => "f",
        "k" | "kelvin" => "k",
        "mm" | "millimeter" | "millimeters" | "milimetro" | "milimetros" | "milímetro"
        | "milímetros" => "mm",
        "cm" | "centimeter" | "centimeters" | "centimetro" | "centimetros" | "centímetro"
        | "centímetros" => "cm",
        "m" | "meter" | "meters" | "metre" | "metres" | "metros" | "metro" => "m",
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" | "quilometros"
        | "quilometro" | "quilômetro" | "quilômetros" => "km",
        "in" | "inch" | "inches" | "polegadas" | "polegada" => "in",
        "ft" | "foot" | "feet" | "pes" | "pés" | "pe" | "pé" => "ft",
        "yd" | "yard" | "yards" | "jarda" | "jardas" => "yd",
        "mi" | "mile" | "miles" | "milhas" | "milha" => "mi",
        "g" | "gram" | "grams" | "gramas" | "grama" => "g",
        "kg" | "kilogram" | "kilograms" | "kilo" | "kilos" | "quilo" | "quilos"
        | "quilogramas" | "quilograma" => "kg",
        "oz" | "ounce" | "ounces" | "onca" | "onça" | "oncas" | "onças" => "oz",
        "lb" | "lbs" | "pound" | "pounds" | "libras" | "libra" => "lb",
        "b" | "byte" | "bytes" => "b",
        "kb" => "kb",
        "mb" => "mb",
        "gb" => "gb",
        "tb" => "tb",
        "ms" => "ms",
        "s" | "sec" | "secs" | "second" | "seconds" | "seg" | "segundos" | "segundo" => "s",
        "min" | "mins" | "minute" | "minutes" | "minutos" | "minuto" => "min",
        "h" | "hr" | "hrs" | "hour" | "hours" | "hora" | "horas" => "h",
        "d" | "day" | "days" | "dia" | "dias" => "d",
        "sem" | "semana" | "semanas" | "wk" | "wks" | "week" | "weeks" => "sem",
        "m/s" | "ms-1" => "m/s",
        "km/h" | "kmh" | "kph" => "km/h",
        "mph" => "mph",
        "ml" | "milliliter" | "milliliters" | "millilitre" | "millilitres" => "ml",
        "l" | "liter" | "liters" | "litre" | "litres" | "litro" | "litros" => "l",
        "gal" | "gallon" | "gallons" | "galao" | "galão" | "galoes" | "galões" => "gal",
        "m2" | "m²" => "m2",
        "km2" | "km²" => "km2",
        "ha" => "ha",
        "ft2" | "ft²" => "ft2",
        "dollar" | "dollars" | "dolar" | "dólar" | "dolares" | "dólares" | "us$" | "$" => "usd",
        "real" | "reais" | "r$" => "brl",
        "euro" | "euros" | "€" => "eur",
        "libra-esterlina" | "pound-sterling" | "£" => "gbp",
        other => other,
    }
}

fn length_meters(unit: &str) -> Option<f64> {
    Some(match unit {
        "mm" => 0.001,
        "cm" => 0.01,
        "m" => 1.0,
        "km" => 1000.0,
        "in" => 0.0254,
        "ft" => 0.3048,
        "yd" => 0.9144,
        "mi" => 1609.344,
        _ => return None,
    })
}

fn mass_grams(unit: &str) -> Option<f64> {
    Some(match unit {
        "g" => 1.0,
        "kg" => 1000.0,
        "oz" => 28.349523,
        "lb" => 453.59237,
        _ => return None,
    })
}

fn data_megabytes(unit: &str) -> Option<f64> {
    Some(match unit {
        "b" => 1.0 / (1024.0 * 1024.0),
        "kb" => 1.0 / 1024.0,
        "mb" => 1.0,
        "gb" => 1024.0,
        "tb" => 1024.0 * 1024.0,
        _ => return None,
    })
}

fn time_seconds(unit: &str) -> Option<f64> {
    Some(match unit {
        "ms" => 0.001,
        "s" => 1.0,
        "min" => 60.0,
        "h" => 3600.0,
        "d" => 86_400.0,
        "sem" => 7.0 * 86_400.0,
        _ => return None,
    })
}

fn speed_mps(unit: &str) -> Option<f64> {
    Some(match unit {
        "m/s" => 1.0,
        "km/h" => 1.0 / 3.6,
        "mph" => 0.44704,
        _ => return None,
    })
}

fn volume_liters(unit: &str) -> Option<f64> {
    Some(match unit {
        "ml" => 0.001,
        "l" => 1.0,
        "gal" => 3.785411784,
        _ => return None,
    })
}

fn area_sqm(unit: &str) -> Option<f64> {
    Some(match unit {
        "m2" => 1.0,
        "km2" => 1_000_000.0,
        "ha" => 10_000.0,
        "ft2" => 0.09290304,
        _ => return None,
    })
}

fn convert_units(value: f64, from: &str, to: &str, calc: &CalcContext) -> Option<f64> {
    let source = norm_unit(from);
    let target = norm_unit(to);
    let source_temp = matches!(source, "c" | "f" | "k");
    let target_temp = matches!(target, "c" | "f" | "k");
    if source_temp && target_temp {
        let celsius = match source {
            "c" => value,
            "f" => (value - 32.0) * 5.0 / 9.0,
            _ => value - 273.15,
        };
        return Some(match target {
            "c" => celsius,
            "f" => celsius * 9.0 / 5.0 + 32.0,
            _ => celsius + 273.15,
        });
    }
    if let (Some(a), Some(b)) = (length_meters(source), length_meters(target)) {
        return Some(value * a / b);
    }
    if let (Some(a), Some(b)) = (mass_grams(source), mass_grams(target)) {
        return Some(value * a / b);
    }
    if let (Some(a), Some(b)) = (data_megabytes(source), data_megabytes(target)) {
        return Some(value * a / b);
    }
    if let (Some(a), Some(b)) = (time_seconds(source), time_seconds(target)) {
        return Some(value * a / b);
    }
    if let (Some(a), Some(b)) = (speed_mps(source), speed_mps(target)) {
        return Some(value * a / b);
    }
    if let (Some(a), Some(b)) = (volume_liters(source), volume_liters(target)) {
        return Some(value * a / b);
    }
    if let (Some(a), Some(b)) = (area_sqm(source), area_sqm(target)) {
        return Some(value * a / b);
    }
    if let (Some(from_rate), Some(to_rate)) = (
        calc.currency_rates_per_usd.get(source),
        calc.currency_rates_per_usd.get(target),
    ) {
        return Some(value / from_rate * to_rate);
    }
    None
}

fn is_connector(token: &str) -> bool {
    i18n::triggers("unit_connectors")
        .iter()
        .any(|c| c == token)
}

fn split_prefix_currency(token: &str) -> Option<(&str, &str)> {
    for sym in ["us$", "r$", "$", "€", "£"] {
        if let Some(rest) = token.strip_prefix(sym) {
            return Some((sym, rest));
        }
    }
    None
}

fn evaluate_unit_conversion(raw: &str, calc: &CalcContext) -> Option<(String, String)> {
    let folded = fold(raw.trim());
    let tokens: Vec<&str> = folded.split_whitespace().collect();
    if !(3..=4).contains(&tokens.len()) {
        return None;
    }
    let (value_text, source_unit, target_unit) = if tokens.len() == 4 && is_connector(tokens[2]) {
        if matches!(tokens[0], "us$" | "r$" | "$" | "€" | "£") {
            (tokens[1].to_string(), tokens[0], tokens[3])
        } else {
            (tokens[0].to_string(), tokens[1], tokens[3])
        }
    } else if tokens.len() == 3 && is_connector(tokens[1]) {
        let fused = tokens[0];
        if let Some((sym, num)) = split_prefix_currency(fused) {
            if num.is_empty() {
                return None;
            }
            (num.to_string(), sym, tokens[2])
        } else {
            let split = fused
                .char_indices()
                .find(|(_, character)| {
                    !character.is_ascii_digit() && !matches!(character, '.' | ',' | '-' | '+')
                })
                .map(|(index, _)| index)
                .unwrap_or(fused.len());
            if split == 0 || split == fused.len() {
                return None;
            }
            (fused[..split].to_string(), &fused[split..], tokens[2])
        }
    } else {
        return None;
    };
    let value_text = normalize_number_token(&value_text);
    if value_text.is_empty() {
        return None;
    }
    let value: f64 = value_text.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    let converted = convert_units(value, source_unit, target_unit, calc)?;
    if !converted.is_finite() {
        return None;
    }
    let number = format_number(converted)?;
    let label = format!("{number} {}", norm_unit(target_unit));
    Some((label.clone(), format!("{} = {label}", raw.trim())))
}

fn percent_encode(text: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut encoded = String::new();
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if plain {
            encoded.push(byte as char);
            continue;
        }
        encoded.push('%');
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

struct WebHit {
    title: String,
    detail: String,
    url: String,
    icon: String,
}

fn shortcut_hit(text: &str) -> Option<WebHit> {
    let colon = text.find(':')?;
    if colon == 0 || text.as_bytes().get(colon + 1) == Some(&b'/') {
        return None;
    }
    let key = fold(text[..colon].trim());
    let shortcut = SHORTCUTS
        .iter()
        .find(|candidate| candidate.key.eq_ignore_ascii_case(&key))?;
    let query = text[colon + 1..].trim();
    let url = if query.is_empty() {
        shortcut.site.to_string()
    } else {
        format!("{}{}", shortcut.query_base, percent_encode(query))
    };
    Some(WebHit {
        title: shortcut.title.to_string(),
        detail: query.to_string(),
        url,
        icon: format!("site:{}", shortcut.icon),
    })
}

fn is_listed_tld(tld: &str) -> bool {
    TLDS.contains(&tld)
}

fn is_dns_label(label: &str) -> bool {
    if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
        return false;
    }
    label
        .chars()
        .all(|character| character.is_alphanumeric() || character == '-')
}

fn is_port(text: &str) -> bool {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    matches!(text.parse::<u32>(), Ok(value) if (1..=65535).contains(&value))
}

fn is_ipv4(host: &str) -> bool {
    let mut parts = 0;
    let bytes = host.as_bytes();
    let mut index = 0;
    while parts < 4 {
        if index >= bytes.len() || !bytes[index].is_ascii_digit() {
            return false;
        }
        let octet_start = index;
        let mut value = 0u32;
        let mut digits = 0;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            value = value * 10 + u32::from(bytes[index] - b'0');
            digits += 1;
            if value > 255 || digits > 3 {
                return false;
            }
            index += 1;
        }
        if digits > 1 && bytes[octet_start] == b'0' {
            return false;
        }
        parts += 1;
        if parts == 4 {
            break;
        }
        if index >= bytes.len() || bytes[index] != b'.' {
            return false;
        }
        index += 1;
    }
    index == bytes.len()
}

fn is_named_host(mut host: &str, has_scheme: bool) -> Option<bool> {
    if host.ends_with('.') {
        host = &host[..host.len() - 1];
    }
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    let mut last = "";
    let mut labels = 0;
    for label in host.split('.') {
        if !is_dns_label(label) {
            return None;
        }
        last = label;
        labels += 1;
    }
    if labels < 2 {
        return None;
    }
    let tld = last.to_ascii_lowercase();
    let ascii_tld = tld.len() >= 2 && tld.bytes().all(|byte| byte.is_ascii_alphabetic());
    let punycode_tld = has_scheme
        && tld.starts_with("xn--")
        && tld.len() >= 6
        && !tld.ends_with('-')
        && tld[4..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let idn_tld = has_scheme
        && tld.chars().count() >= 2
        && tld.chars().all(char::is_alphabetic);
    if !ascii_tld && !punycode_tld && !idn_tld {
        return None;
    }
    Some(is_listed_tld(&tld) || punycode_tld || idn_tld)
}

pub fn browser_url(text: &str) -> Option<String> {
    if text.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                '\u{061C}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
            )
    }) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let (body, scheme) = if let Some(rest) = lower.strip_prefix("https://").map(|_| &text[8..])
    {
        (rest, true)
    } else if lower.starts_with("http://") {
        (&text[7..], true)
    } else {
        (text, false)
    };
    if body.is_empty() || body.starts_with('/') || body.starts_with('?') || body.starts_with('#') {
        return None;
    }
    let route = body.find(['/', '?', '#']);
    let hostport = match route {
        Some(index) => &body[..index],
        None => body,
    };
    if hostport.is_empty() || hostport.contains('@') {
        return None;
    }
    // Support bracketed IPv6 literals under explicit http(s):// (e.g. http://[::1]:8080/api).
    if let Some(after_open) = hostport.strip_prefix('[') {
        if !scheme {
            return None;
        }
        let (addr, rest) = after_open.split_once(']')?;
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        if !rest.is_empty() {
            let port = rest.strip_prefix(':')?;
            if !is_port(port) {
                return None;
            }
        }
        return Some(text.to_string());
    }
    let (host, _has_port) = match hostport.rfind(':') {
        Some(colon) if is_port(&hostport[colon + 1..]) => (&hostport[..colon], true),
        Some(_) => return None,
        None => (hostport, false),
    };
    if host.is_empty() {
        return None;
    }
    let local = host.eq_ignore_ascii_case("localhost") || is_ipv4(host);
    let known_tld = if local {
        None
    } else {
        is_named_host(host, scheme)
    };
    let named = known_tld.is_some();
    let single_label = !local && !named && scheme && is_dns_label(host);
    if !local && !named && !single_label {
        return None;
    }
    let www = host.len() >= 4 && host[..4].eq_ignore_ascii_case("www.");
    let known = known_tld.unwrap_or(false);
    if !scheme && !local && !known && !www {
        return None;
    }
    if scheme {
        return Some(text.to_string());
    }
    let prefix = if local { "http://" } else { "https://" };
    Some(format!("{prefix}{text}"))
}

fn evaluate_web(raw: &str) -> Option<WebHit> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(shortcut) = shortcut_hit(text) {
        return Some(shortcut);
    }
    let url = browser_url(text)?;
    Some(WebHit {
        title: url.clone(),
        detail: String::new(),
        url,
        icon: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(title: &str) -> Entry {
        Entry {
            title: title.to_string(),
            keywords: String::new(),
            detail: String::new(),
            icon: String::new(),
            kind: Kind::Application,
            action: Action::Launch,
            target: format!("{title}.desktop"),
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
        }
    }

    #[test]
    fn empty_query_lists_the_first_applications() {
        let catalog: Vec<Entry> = (0..8).map(|index| app(&format!("App {index}"))).collect();
        let results = search(&catalog, &[], "  ");
        assert_eq!(results.len(), 5);
        assert!(results.iter().all(|result| result.score == EMPTY_SCORE));
        assert_eq!(results[0].entry.title, "App 0");
    }

    #[test]
    fn arithmetic_and_units_rank_above_names() {
        let catalog = vec![app("Calculator")];
        let sum = search(&catalog, &[], "2+2");
        assert_eq!(sum[0].entry.kind, Kind::Calculator);
        assert_eq!(sum[0].entry.title, "4");
        assert_eq!(sum[0].entry.detail, "2+2 = 4");
        assert_eq!(sum[0].entry.action, Action::Copy);

        let product = search(&[], &[], "(3+4)*5");
        assert_eq!(product[0].entry.title, "35");

        i18n::set_locale_override(Some("en"));
        let miles = search(&[], &[], "10 km to mi");
        assert_eq!(miles[0].entry.kind, Kind::Converter);
        assert_eq!(miles[0].entry.title, "6.2137 mi");

        let celsius = search(&[], &[], "32 f to c");
        assert_eq!(celsius[0].entry.title, "0 c");

        i18n::set_locale_override(Some("pt-BR"));
        let grams = search(&[], &[], "1kg para g");
        assert_eq!(grams[0].entry.title, "1000 g");
        i18n::reload_from_env();
    }

    #[test]
    fn supports_variables_functions_currencies_and_modes() {
        let mut calc = CalcContext::with_cached_rates();
        let assign = search_prepared(&[], &[], "a = 15", &calc);
        assert_eq!(assign[0].entry.action, Action::AssignVar);
        assert_eq!(assign[0].entry.title, "15");
        calc.set_var("a", 15.0);

        let expr = search_prepared(&[], &[], "a * 3.5", &calc);
        assert_eq!(expr[0].entry.title, "52.5");

        let root = search_prepared(&[], &[], "sqrt(144)", &calc);
        assert_eq!(root[0].entry.title, "12");

        let usd = search_prepared(&[], &[], "10 usd to brl", &calc);
        assert_eq!(usd[0].entry.kind, Kind::Converter);
        assert!(usd[0].entry.title.ends_with("brl"));

        assert_eq!(parse_mode("> terminal"), (QueryMode::Command, "terminal"));
        assert_eq!(parse_mode("!deploy"), (QueryMode::Shell, "deploy"));
        assert_eq!(parse_mode("@fire"), (QueryMode::Apps, "fire"));
        assert_eq!(parse_mode("/ notes"), (QueryMode::Files, "notes"));
        assert_eq!(parse_mode("=2+2"), (QueryMode::Calc, "2+2"));
        assert_eq!(parse_mode("#projeto"), (QueryMode::Tags, "projeto"));
        assert_eq!(parse_mode("clip foo"), (QueryMode::Clipboard, "foo"));
    }

    #[test]
    fn sites_and_shortcuts_open_a_url() {
        let site = search(&[], &[], "google.com");
        assert_eq!(site[0].entry.action, Action::OpenUrl);
        assert_eq!(site[0].entry.target, "https://google.com");

        let secure = search(&[], &[], "https://Example.com/a");
        assert_eq!(secure[0].entry.target, "https://Example.com/a");

        let local = search(&[], &[], "localhost:3000");
        assert_eq!(local[0].entry.target, "http://localhost:3000");

        let google = search(&[], &[], "google: hello world");
        assert_eq!(google[0].entry.title, "Google");
        assert_eq!(google[0].entry.icon, "site:google");
        assert_eq!(
            google[0].entry.target,
            "https://www.google.com/search?q=hello%20world"
        );

        let grok = search(&[], &[], "grok: oi");
        assert_eq!(grok[0].entry.icon, "site:grok");
        assert_eq!(grok[0].entry.target, "https://grok.com/?q=oi");
        assert_eq!(
            search(&[], &[], "chatgpt: hi")[0].entry.icon,
            "site:chatgpt"
        );
        assert_eq!(
            search(&[], &[], "Claude: hi")[0].entry.icon,
            "site:claude-ai"
        );
        assert_eq!(
            search(&[], &[], "deepseek: hi")[0].entry.icon,
            "site:deepseek"
        );
        assert_eq!(search(&[], &[], "qwen: hi")[0].entry.icon, "site:qwen");

        let gemini = search(&[], &[], "gemini:");
        assert_eq!(gemini[0].entry.icon, "site:google-gemini");
        assert_eq!(gemini[0].entry.target, "https://gemini.google.com/app");
        assert_eq!(site[0].entry.icon, "web-browser");

        assert!(search(&[], &[], "notes.txt").is_empty());
        assert!(search(&[], &[], "hello world").is_empty());
    }

    #[test]
    fn names_match_by_prefix_keyword_and_subsequence() {
        let mut firefox = app("Firefox");
        firefox.keywords = "browser web".to_string();
        let files = vec![IndexedFile::basic(
            "notes.txt".to_string(),
            "/home/me/notes.txt".to_string(),
            false,
        )];
        let results = search(&[firefox], &files, "note");
        assert_eq!(results[0].entry.kind, Kind::File);
        assert_eq!(results[0].entry.target, "/home/me/notes.txt");

        let browser = search(&[app("Firefox")], &[], "ff");
        assert_eq!(browser[0].entry.title, "Firefox");
        assert_eq!(browser[0].score, SUBSEQUENCE + 180);
    }

    #[test]
    fn returns_more_than_eight_apps_and_supports_apps_mode_limit() {
        let catalog: Vec<Entry> = (0..25).map(|i| app(&format!("App {i:02}"))).collect();
        let results = search(&catalog, &[], "App");
        assert_eq!(results.len(), 25);
        assert_eq!(results[0].entry.title, "App 00");
        assert_eq!(results[24].entry.title, "App 24");

        let large_catalog: Vec<Entry> = (0..90).map(|i| app(&format!("Tool {i:03}"))).collect();
        let all_mode = search(&large_catalog, &[], "Tool");
        assert_eq!(all_mode.len(), RESULT_LIMIT);
        let apps_mode = search(&large_catalog, &[], "@Tool");
        assert_eq!(apps_mode.len(), 90);
        let browse_all_apps = search(&large_catalog, &[], "@");
        assert_eq!(browse_all_apps.len(), 90);
    }

    #[test]
    fn sort_and_limit_to_partitions_exact_top_k() {
        let mut items: Vec<Scored> = (0..120)
            .map(|i| Scored {
                entry: app(&format!("Item {i:03}")),
                score: (i * 37) % 1000,
            })
            .collect();
        let mut expected = items.clone();
        expected.sort_by(compare_scored);
        expected.truncate(20);

        sort_and_limit_to(&mut items, 20);
        assert_eq!(items, expected);
    }

    #[test]
    fn multi_word_acronym_outranks_plain_subsequence() {
        let catalog = vec![app("Visual Studio Code"), app("Vascular Scan")];
        let results = search(&catalog, &[], "vsc");
        assert_eq!(results[0].entry.title, "Visual Studio Code");
        assert_eq!(results[0].score, ACRONYM + 180);
        assert!(results[0].score > SUBSEQUENCE + 180);
    }

    #[test]
    fn matches_diacritics_and_new_modes_and_hex_colors() {
        let catalog = vec![app("Configurações de Áudio")];
        let res = search(&catalog, &[], "configuracoes");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry.title, "Configurações de Áudio");

        assert_eq!(parse_mode(":fogo"), (QueryMode::Emoji, "fogo"));
        assert_eq!(parse_mode(";sig"), (QueryMode::Snippets, "sig"));
        assert_eq!(parse_mode("? como usar tar"), (QueryMode::Ai, "como usar tar"));
        assert_eq!(parse_mode("w chrome"), (QueryMode::Windows, "chrome"));
        assert_eq!(parse_mode("whatsapp"), (QueryMode::All, "whatsapp"));
        assert_eq!(parse_mode("b rust"), (QueryMode::Browser, "rust"));
        assert_eq!(parse_mode("b "), (QueryMode::Browser, ""));
        assert_eq!(parse_mode("bookmarks"), (QueryMode::Browser, ""));
        assert_eq!(parse_mode("brave"), (QueryMode::All, "brave"));

        let color = search(&[], &[], "#ff5733");
        assert_eq!(color.len(), 1);
        assert_eq!(color[0].entry.kind, Kind::DevTool);
        assert_eq!(color[0].entry.color_rgba, Some((255, 87, 51, 255)));
    }

    #[test]
    fn handles_unary_exponent_precedence_and_small_btc_conversions() {
        let calc = CalcContext::with_cached_rates();
        assert_eq!(search_prepared(&[], &[], "-2^2", &calc)[0].entry.title, "-4");
        assert_eq!(search_prepared(&[], &[], "(-2)^2", &calc)[0].entry.title, "4");
        assert_eq!(search_prepared(&[], &[], "2^-3", &calc)[0].entry.title, "0.125");

        let btc = search_prepared(&[], &[], "1 usd to btc", &calc);
        assert_eq!(btc.len(), 1);
        assert_eq!(btc[0].entry.title, "0.0000105 btc");

        let km = search_prepared(&[], &[], "0.5 mm to km", &calc);
        assert_eq!(km.len(), 1);
        assert_eq!(km[0].entry.title, "0.0000005 km");
    }

    #[test]
    fn guards_deep_power_chains_and_spoofed_urls_and_supports_currency_prefixes() {
        let calc = CalcContext::with_cached_rates();
        let deep = vec!["1"; 5000].join("^");
        assert!(search_prepared(&[], &[], &deep, &calc).is_empty());

        let medium_deep = vec!["2"; 40].join("^");
        assert!(search_prepared(&[], &[], &medium_deep, &calc).is_empty());

        assert_eq!(browser_url("main.rs:42"), None);
        assert_eq!(browser_url("config.json/backup"), None);
        assert_eq!(browser_url("https://google.com@evil.com"), None);
        assert_eq!(
            browser_url("https://medium.com/@author"),
            Some("https://medium.com/@author".to_string())
        );

        i18n::set_locale_override(Some("en"));
        let prefixed_usd = search_prepared(&[], &[], "$100 to brl", &calc);
        assert_eq!(prefixed_usd.len(), 1);
        assert_eq!(prefixed_usd[0].entry.kind, Kind::Converter);
        assert!(prefixed_usd[0].entry.title.ends_with(" brl"));

        let thousands_usd = search_prepared(&[], &[], "1,000 usd to brl", &calc);
        assert_eq!(thousands_usd.len(), 1);
        let rate = calc.currency_rates_per_usd["brl"];
        let expected_1000 = format!("{} brl", format_number(1000.0 * rate).unwrap());
        assert_eq!(thousands_usd[0].entry.title, expected_1000);

        i18n::set_locale_override(Some("pt-BR"));
        let prefixed_brl = search_prepared(&[], &[], "R$50 em usd", &calc);
        assert_eq!(prefixed_brl.len(), 1);
        assert!(prefixed_brl[0].entry.title.ends_with(" usd"));
        i18n::reload_from_env();

        let third = search_prepared(&[], &[], "a = 1/3", &calc);
        assert_eq!(third[0].entry.title, "0.3333");
        let (_, stored) = third[0].entry.target.split_once('=').unwrap();
        let parsed: f64 = stored.parse().unwrap();
        assert!((parsed - (1.0 / 3.0)).abs() < 1e-12);

        let tiny = search_prepared(&[], &[], "1 / 10^13", &calc);
        assert_eq!(tiny[0].entry.title, "1.000000e-13");

        // Sub-1e-15 non-zero values must format in scientific notation, not flush to "0".
        let tinier = search_prepared(&[], &[], "1 / 10^16", &calc);
        assert_eq!(tinier[0].entry.title, "1.000000e-16");

        // Scientific notation input + explicit Calc mode plain numbers.
        assert_eq!(search_prepared(&[], &[], "1e6 + 5", &calc)[0].entry.title, "1000005");
        assert_eq!(search_prepared(&[], &[], "= 42", &calc)[0].entry.title, "42");

        // Arbitrary identical words must never trigger unit conversion; English units must work.
        i18n::set_locale_override(Some("en"));
        assert!(search_prepared(&[], &[], "1 face to face", &calc).is_empty());
        assert!(search_prepared(&[], &[], "2 peer to peer", &calc).is_empty());
        assert_eq!(search_prepared(&[], &[], "10 meters to feet", &calc)[0].entry.kind, Kind::Converter);
        assert_eq!(search_prepared(&[], &[], "2 hours to minutes", &calc)[0].entry.title, "120 min");
        i18n::reload_from_env();

        // Unicode Bidi/NBSP/smart-quote/octal-IPv4 rejections + IPv6 & Punycode explicit URLs.
        assert_eq!(browser_url("a\u{202e}moc.elgoog.ai"), None);
        assert_eq!(browser_url("https://example.com/\u{061c}test"), None);
        assert_eq!(browser_url("foo\u{00a0}bar.com"), None);
        assert_eq!(browser_url("“google.com"), None);
        assert_eq!(browser_url("010.0.0.1"), None);
        assert_eq!(
            browser_url("http://[::1]:8080/api"),
            Some("http://[::1]:8080/api".to_string())
        );
        assert_eq!(
            browser_url("https://example.xn--p1ai/test"),
            Some("https://example.xn--p1ai/test".to_string())
        );
        assert_eq!(
            browser_url("https://example.xn--vermgensberatung-pwb/path"),
            Some("https://example.xn--vermgensberatung-pwb/path".to_string())
        );

        // Paths with spaces stay in QueryMode::Files.
        assert_eq!(
            parse_mode("/home/user/Área de trabalho/doc.pdf"),
            (QueryMode::Files, "/home/user/Área de trabalho/doc.pdf")
        );
    }
}
