//! Read-only, extension-free browser history & bookmarks search.
//!
//! Uses a fast zero-copy read-only SQLite open when the database is unlocked,
//! and transparently falls back to an ephemeral private RAM snapshot
//! (`$XDG_RUNTIME_DIR/spotlight-browser`, `0700` dir / `0600` files, deleted on
//! drop) whenever a running browser holds an exclusive SQLite lock or hot
//! rollback/WAL journal. No browser profile data is retained after a query.

use crate::fold::fold_text;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::{Host, Url};

const MAX_PAGE: usize = 121;
const MAX_OFFSET: usize = 512;
const MAX_CANDIDATES: i64 = 4096;
const MAX_PREFS: u64 = 4 * 1024 * 1024;
const MAX_BOOKMARKS_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PROFILES_PER_BROWSER: usize = 4;
const MAX_DB_SNAPSHOT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_SIDECAR_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BOOKMARK_NODES: usize = 16_384;
const MAX_URL: usize = 8192;
const MAX_TITLE: usize = 256;
const CHROMIUM_UNIX_EPOCH_MICROS: i64 = 11_644_473_600_000_000;
const MAX_GLIB_UNIX_SECONDS: i64 = 253_402_300_799;
const SEARCH_BUDGET: Duration = Duration::from_secs(5);
const DIRECT_BUSY_WAIT: Duration = Duration::from_millis(15);

static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(1);
static SNAPSHOT_PURGE_EPOCH: AtomicU64 = AtomicU64::new(1);

type CancelFlag = Arc<Mutex<Box<dyn Fn() -> bool + Send>>>;

fn make_cancel(f: impl Fn() -> bool + Send + 'static) -> CancelFlag {
    Arc::new(Mutex::new(Box::new(f)))
}

fn is_cancelled(flag: &CancelFlag) -> bool {
    flag.lock().map(|f| f()).unwrap_or(false)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub last_visit_unix_seconds: Option<i64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryError {
    UnsupportedBrowser,
    ProfileUnavailable,
    BrowserBusy,
    NeedsBrowserRecovery,
    TimedOut,
    HistoryUnavailable,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedBrowser => "Default browser history is not supported",
            Self::ProfileUnavailable => "No unambiguous default browser profile was found",
            Self::BrowserBusy => "The browser is using the history database",
            Self::NeedsBrowserRecovery => "The browser must recover its history database",
            Self::TimedOut => "The history query took too long",
            Self::HistoryUnavailable => "Browser history could not be read",
        })
    }
}

impl std::error::Error for HistoryError {}

fn classify_db_error(error: rusqlite::Error) -> HistoryError {
    match error {
        rusqlite::Error::SqliteFailure(error, _)
            if error.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK =>
        {
            HistoryError::NeedsBrowserRecovery
        }
        rusqlite::Error::SqliteFailure(error, _) => match error.code {
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => HistoryError::BrowserBusy,
            ErrorCode::OperationInterrupted => HistoryError::TimedOut,
            _ => HistoryError::HistoryUnavailable,
        },
        _ => HistoryError::HistoryUnavailable,
    }
}

fn should_fallback_to_snapshot(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(err, _) => matches!(
            err.code,
            ErrorCode::DatabaseBusy
                | ErrorCode::DatabaseLocked
                | ErrorCode::ReadOnly
                | ErrorCode::CannotOpen
        ),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Engine {
    Chromium,
    Firefox,
}

#[derive(Clone, Copy, Debug)]
struct Browser {
    engine: Engine,
    config: &'static str,
    legacy_home: Option<&'static str>,
    flatpak: Option<&'static str>,
}

fn browser_for_id(id: &str) -> Option<Browser> {
    use Engine::{Chromium, Firefox};
    let (engine, config, legacy_home, flatpak) = match id {
        "firefox.desktop" | "firefox-esr.desktop" => {
            (Firefox, "mozilla/firefox", Some(".mozilla/firefox"), None)
        }
        "firefox_firefox.desktop" => (Firefox, "snap/firefox/common/.mozilla/firefox", None, None),
        "org.mozilla.firefox.desktop" => (
            Firefox,
            "mozilla/firefox",
            Some(".mozilla/firefox"),
            Some("org.mozilla.firefox"),
        ),
        "librewolf.desktop" => (Firefox, "librewolf", Some(".librewolf"), None),
        "io.gitlab.librewolf-community.desktop" => (
            Firefox,
            "librewolf",
            Some(".librewolf"),
            Some("io.gitlab.librewolf-community"),
        ),
        "waterfox.desktop" => (Firefox, "waterfox", Some(".waterfox"), None),
        "net.waterfox.waterfox.desktop" => (
            Firefox,
            "waterfox",
            Some(".waterfox"),
            Some("net.waterfox.waterfox"),
        ),
        "zen.desktop" | "zen-browser.desktop" => (Firefox, "zen", Some(".zen"), None),
        "app.zen_browser.zen.desktop" | "io.github.zen_browser.zen.desktop" => (
            Firefox,
            "zen",
            Some(".zen"),
            Some("app.zen_browser.zen"),
        ),
        "chromium_chromium.desktop" => (Chromium, "snap/chromium/common/chromium", None, None),
        "brave_brave.desktop" => (
            Chromium,
            "snap/brave/current/.config/BraveSoftware/Brave-Browser",
            Some("snap/brave/common/.config/BraveSoftware/Brave-Browser"),
            None,
        ),
        "google-chrome.desktop" => (Chromium, "google-chrome", None, None),
        "google-chrome-for-testing.desktop" => (Chromium, "google-chrome-for-testing", None, None),
        "google-chrome-beta.desktop" => (Chromium, "google-chrome-beta", None, None),
        "google-chrome-unstable.desktop" => (Chromium, "google-chrome-unstable", None, None),
        "com.google.Chrome.desktop" => (Chromium, "google-chrome", None, Some("com.google.Chrome")),
        "chromium.desktop" | "chromium-browser.desktop" => (Chromium, "chromium", None, None),
        "org.chromium.Chromium.desktop" => {
            (Chromium, "chromium", None, Some("org.chromium.Chromium"))
        }
        "io.github.ungoogled_software.ungoogled_chromium.desktop" => (
            Chromium,
            "chromium",
            None,
            Some("io.github.ungoogled_software.ungoogled_chromium"),
        ),
        "thorium-browser.desktop" => (Chromium, "thorium", None, None),
        "brave-browser.desktop" => (Chromium, "BraveSoftware/Brave-Browser", None, None),
        "com.brave.Browser.desktop" => (
            Chromium,
            "BraveSoftware/Brave-Browser",
            None,
            Some("com.brave.Browser"),
        ),
        "microsoft-edge.desktop" | "microsoft-edge-stable.desktop" => {
            (Chromium, "microsoft-edge", None, None)
        }
        "microsoft-edge-beta.desktop" => (Chromium, "microsoft-edge-beta", None, None),
        "microsoft-edge-dev.desktop" => (Chromium, "microsoft-edge-dev", None, None),
        "com.microsoft.Edge.desktop" => {
            (Chromium, "microsoft-edge", None, Some("com.microsoft.Edge"))
        }
        "vivaldi.desktop" | "vivaldi-stable.desktop" => (Chromium, "vivaldi", None, None),
        "com.vivaldi.Vivaldi.desktop" => (Chromium, "vivaldi", None, Some("com.vivaldi.Vivaldi")),
        "opera.desktop" => (Chromium, "opera", None, None),
        "com.opera.Opera.desktop" => (Chromium, "opera", None, Some("com.opera.Opera")),
        _ => return None,
    };
    Some(Browser {
        engine,
        config,
        legacy_home,
        flatpak,
    })
}

/// Stable identity for known browser desktop aliases. Native and sandboxed
/// installations can have different databases, so do not merge those IDs.
pub fn browser_identity(id: &str) -> Option<(&'static str, Option<&'static str>)> {
    let browser = browser_for_id(id)?;
    Some((browser.config, browser.flatpak))
}

/// Packaging-aware browser identity: reverse-DNS `.desktop` files shipped by
/// native RPM/DEB packages lack `X-Flatpak` and map to the native profile.
pub fn browser_identity_for_desktop(
    id: &str,
    is_flatpak_desktop: bool,
) -> Option<(&'static str, Option<&'static str>)> {
    let browser = browser_for_id(id)?;
    Some((
        browser.config,
        if is_flatpak_desktop {
            browser.flatpak
        } else {
            None
        },
    ))
}

pub(crate) fn web_url(text: &str) -> Option<Url> {
    if text.len() > MAX_URL || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn fqdn(url: &Url) -> Option<String> {
    let Host::Domain(domain) = url.host()? else {
        return None;
    };
    let domain = domain.trim_end_matches('.');
    let (_, tld) = domain.rsplit_once('.')?;
    if tld.len() < 2
        || !(tld.bytes().all(|b| b.is_ascii_alphabetic()) || tld.starts_with("xn--"))
        || !domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    Some(domain.to_ascii_lowercase())
}

/// Never treats bare words, private schemes, IP literals, or plain paths as
/// history queries. For an explicit URL or domain, use its normalized host.
pub fn domain_query(query: &str) -> Option<String> {
    let query = query.trim();
    if query.contains("://") {
        let url = web_url(query)?;
        return fqdn(&url);
    }
    if query.starts_with(['/', '\\', '?', '#']) || query.contains(['\\', '@']) {
        return None;
    }
    let url = web_url(&format!("https://{query}"))?;
    let host = fqdn(&url)?;
    let (_, tld) = host.rsplit_once('.')?;
    let recognized_special = matches!(tld, "test" | "localhost" | "local" | "invalid" | "example");
    if recognized_special || crate::query::browser_url(query).is_some() {
        Some(host)
    } else {
        None
    }
}

pub(crate) fn matches_domain(url: &Url, domain: &str) -> bool {
    fqdn(url).is_some_and(|host| {
        host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn sanitize_title(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE)
        .collect()
}

fn read_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    // Refuse preferences/bookmarks redirected via symlinks or special files (O_NOFOLLOW | O_NONBLOCK).
    let bytes = crate::indexer::read_regular_file_bounded(path, max_bytes).ok()?;
    String::from_utf8(bytes).ok()
}

fn read_small(path: &Path) -> Option<String> {
    read_bounded(path, MAX_PREFS)
}

fn safe_under(root: &Path, path: &Path) -> Option<PathBuf> {
    let expected = root.canonicalize().ok()?;
    let resolved = path.canonicalize().ok()?;
    resolved.starts_with(&expected).then_some(resolved)
}

fn profile_path(root: &Path, value: &str) -> Option<PathBuf> {
    if value.is_empty() {
        return None;
    }
    let path = Path::new(value);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    safe_under(root, &root.join(path)).filter(|p| p.is_dir())
}

fn db_path(root: &Path, profile: &Path, file: &str) -> Option<PathBuf> {
    let path = profile.join(file);
    if !fs::symlink_metadata(&path).ok()?.file_type().is_file() {
        return None;
    }
    safe_under(root, &path)
}

fn chrome_profile(root: &Path) -> Option<PathBuf> {
    let state_path = root.join("Local State");
    if state_path.exists() {
        let state: Value = serde_json::from_str(&read_small(&state_path)?).ok()?;
        if let Some(last_used) = state.pointer("/profile/last_used").and_then(Value::as_str) {
            if matches!(last_used, "Guest Profile" | "System Profile")
                || Path::new(last_used).components().count() != 1
                || !matches!(
                    Path::new(last_used).components().next(),
                    Some(Component::Normal(_))
                )
            {
                return None;
            }
            let profile = profile_path(root, last_used)?;
            return db_path(root, &profile, "History");
        }
    }

    // Opera has used a root-level database; support it only when unambiguous.
    let mut found = BTreeSet::new();
    if db_path(root, root, "History").is_some() {
        found.insert(root.to_path_buf());
    }
    for entry in fs::read_dir(root).ok()?.flatten() {
        let entry_name = entry.file_name();
        let name = entry_name.to_str().unwrap_or_default();
        let usual_name = name == "Default"
            || name.strip_prefix("Profile ").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
            });
        if usual_name && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Some(profile) = safe_under(root, &entry.path()) {
                found.insert(profile);
            }
        }
    }
    db_path(root, &only_one(found)?, "History")
}

type Ini = BTreeMap<String, BTreeMap<String, String>>;

fn ini(text: &str) -> Ini {
    let mut result = Ini::new();
    let mut section = "";
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name;
        } else if let Some((key, value)) = line.split_once('=') {
            result
                .entry(section.to_string())
                .or_default()
                .insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    result
}

fn only_one<T>(set: BTreeSet<T>) -> Option<T> {
    (set.len() == 1).then(|| set.into_iter().next()).flatten()
}

fn firefox_profile(root: &Path) -> Option<PathBuf> {
    firefox_profile_with_home(root, None)
}

fn firefox_profile_with_home(root: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let profiles = ini(&read_small(&root.join("profiles.ini"))?);
    let installs_ini = root.join("installs.ini");
    let installs = if installs_ini.exists() {
        ini(&read_small(&installs_ini)?)
    } else {
        Ini::new()
    };
    let declared = profiles
        .iter()
        .filter(|(name, _)| name.starts_with("Install"))
        .chain(installs.iter())
        .filter_map(|(_, values)| values.get("Default"))
        .filter(|value| !value.is_empty())
        .collect::<BTreeSet<_>>();
    if !declared.is_empty() {
        let value = only_one(declared)?;
        let is_rel = !Path::new(value).is_absolute();
        let base = if is_rel { root } else { home? };
        let dir = firefox_profile_entry_dir(root, base, value, is_rel)?;
        return db_path(base, &dir, "places.sqlite");
    }

    let mut defaults = BTreeSet::new();
    let mut candidates = BTreeSet::new();
    let mut explicit_default = false;
    for (name, values) in &profiles {
        if !name.starts_with("Profile") {
            continue;
        }
        let is_default = values.get("Default").is_some_and(|value| value == "1");
        explicit_default |= is_default;
        let Some(path) = values.get("Path").filter(|value| !value.is_empty()) else {
            continue;
        };
        let is_rel = values.get("IsRelative").map(String::as_str) != Some("0");
        if is_default {
            defaults.insert((path, is_rel));
        }
        candidates.insert((path, is_rel));
    }
    let (value, is_rel) = only_one(if explicit_default {
        defaults
    } else {
        candidates
    })?;
    let base = if is_rel { root } else { home? };
    let dir = firefox_profile_entry_dir(root, base, value, is_rel)?;
    db_path(base, &dir, "places.sqlite")
}

fn firefox_family_roots(config: &Path, config_rel: &str, legacy: PathBuf) -> Option<PathBuf> {
    let modern = config.join(config_rel);
    match (
        modern.join("profiles.ini").exists(),
        legacy.join("profiles.ini").exists(),
    ) {
        (true, true) if modern.canonicalize().ok()? != legacy.canonicalize().ok()? => None,
        (true, _) => Some(modern),
        (false, true) => Some(legacy),
        _ => None,
    }
}

fn find_db(browser: Browser, home: &Path, config: &Path) -> Option<PathBuf> {
    if browser.config.starts_with("snap/") {
        let primary = home.join(browser.config);
        let root = if primary.exists() {
            primary
        } else if let Some(alt) = browser.legacy_home {
            home.join(alt)
        } else {
            primary
        };
        return match browser.engine {
            Engine::Chromium => chrome_profile(&root),
            Engine::Firefox => firefox_profile(&root),
        };
    }
    let app = browser.flatpak.map(|id| home.join(".var/app").join(id));
    match browser.engine {
        Engine::Chromium => {
            let native_root = config.join(browser.config);
            let root = if let Some(app) = app {
                let flat_root = app.join("config").join(browser.config);
                // Reverse-DNS .desktop IDs (e.g. com.google.Chrome.desktop,
                // com.brave.Browser.desktop) are also installed by native RPMs.
                match (native_root.is_dir(), flat_root.is_dir()) {
                    (true, false) => native_root,
                    (false, true) => flat_root,
                    _ => return None,
                }
            } else {
                native_root
            };
            chrome_profile(&root)
        }
        Engine::Firefox => {
            let legacy_rel = browser.legacy_home.unwrap_or(".mozilla/firefox");
            let native_legacy = home.join(legacy_rel);
            let native_modern = config.join(browser.config);
            let native_present = native_legacy.join("profiles.ini").exists()
                || native_modern.join("profiles.ini").exists();
            let (root, abs_boundary) = if let Some(app) = app {
                let flat_config = app.join("config");
                let flat_legacy = app.join(legacy_rel);
                let flat_present = flat_legacy.join("profiles.ini").exists()
                    || flat_config.join(browser.config).join("profiles.ini").exists();
                // Some desktop IDs (e.g. org.mozilla.firefox.desktop) are used by both
                // native and Flatpak packages. If both exist, refuse to guess.
                match (native_present, flat_present) {
                    (true, false) => (
                        firefox_family_roots(config, browser.config, native_legacy)?,
                        home.to_path_buf(),
                    ),
                    (false, true) => (
                        firefox_family_roots(&flat_config, browser.config, flat_legacy)?,
                        app,
                    ),
                    _ => return None,
                }
            } else {
                (
                    firefox_family_roots(config, browser.config, native_legacy)?,
                    home.to_path_buf(),
                )
            };
            firefox_profile_with_home(&root, Some(&abs_boundary))
        }
    }
}

fn chrome_profiles_multi(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_profile = |profile: PathBuf| {
        if out.len() >= MAX_PROFILES_PER_BROWSER {
            return;
        }
        if let Some(db) = db_path(root, &profile, "History") {
            if seen.insert(db.clone()) {
                out.push(db);
            }
        }
    };

    let state_path = root.join("Local State");
    if state_path.exists() {
        if let Some(raw) = read_small(&state_path) {
            if let Ok(state) = serde_json::from_str::<Value>(&raw) {
                if let Some(last_used) =
                    state.pointer("/profile/last_used").and_then(Value::as_str)
                {
                    if !matches!(last_used, "Guest Profile" | "System Profile")
                        && Path::new(last_used).components().count() == 1
                        && matches!(
                            Path::new(last_used).components().next(),
                            Some(Component::Normal(_))
                        )
                    {
                        if let Some(profile) = profile_path(root, last_used) {
                            push_profile(profile);
                        }
                    }
                }
            }
        }
    }

    if db_path(root, root, "History").is_some() {
        push_profile(root.to_path_buf());
    }
    if let Ok(entries) = fs::read_dir(root) {
        let mut dirs: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_string();
                let usual_name = name == "Default"
                    || name.strip_prefix("Profile ").is_some_and(|number| {
                        !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
                    });
                if !usual_name || !entry.file_type().is_ok_and(|k| k.is_dir()) {
                    return None;
                }
                let resolved = safe_under(root, &entry.path())?;
                Some((name, resolved))
            })
            .collect();
        dirs.sort_by(|(a, _), (b, _)| (a != "Default").cmp(&(b != "Default")).then_with(|| a.cmp(b)));
        for (_, profile) in dirs {
            push_profile(profile);
        }
    }
    out
}

fn firefox_profile_entry_dir(
    root: &Path,
    home: &Path,
    value: &str,
    is_relative: bool,
) -> Option<PathBuf> {
    if value.is_empty() {
        return None;
    }
    if is_relative {
        profile_path(root, value)
    } else {
        let path = Path::new(value);
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
            return None;
        }
        safe_under(home, path).filter(|p| p.is_dir())
    }
}

fn firefox_profiles_multi(root: &Path, home: &Path) -> Vec<PathBuf> {
    let Some(raw) = read_small(&root.join("profiles.ini")) else {
        return Vec::new();
    };
    let profiles = ini(&raw);
    let installs_ini = root.join("installs.ini");
    let installs = if installs_ini.exists() {
        read_small(&installs_ini).map(|s| ini(&s)).unwrap_or_default()
    } else {
        Ini::new()
    };

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_dir = |dir: PathBuf, base: &Path| {
        if out.len() >= MAX_PROFILES_PER_BROWSER {
            return;
        }
        if let Some(db) = db_path(base, &dir, "places.sqlite") {
            if seen.insert(db.clone()) {
                out.push(db);
            }
        }
    };

    for (_, values) in profiles
        .iter()
        .filter(|(name, _)| name.starts_with("Install"))
        .chain(installs.iter())
    {
        if let Some(val) = values.get("Default").filter(|v| !v.is_empty()) {
            let is_rel = !Path::new(val).is_absolute();
            if let Some(dir) = firefox_profile_entry_dir(root, home, val, is_rel) {
                push_dir(dir, if is_rel { root } else { home });
            }
        }
    }

    let mut default_dirs = Vec::new();
    let mut other_dirs = Vec::new();
    for (name, values) in &profiles {
        if !name.starts_with("Profile") {
            continue;
        }
        let Some(path_val) = values.get("Path").filter(|v| !v.is_empty()) else {
            continue;
        };
        let is_rel = values.get("IsRelative").map(String::as_str) != Some("0");
        let Some(dir) = firefox_profile_entry_dir(root, home, path_val, is_rel) else {
            continue;
        };
        let base = if is_rel { root } else { home };
        if values.get("Default").map(String::as_str) == Some("1") {
            default_dirs.push((dir, base));
        } else {
            other_dirs.push((dir, base));
        }
    }
    for (dir, base) in default_dirs.into_iter().chain(other_dirs) {
        push_dir(dir, base);
    }
    out
}

fn find_dbs_for_source(
    browser: Browser,
    home: &Path,
    config: &Path,
    is_flatpak: bool,
) -> Vec<PathBuf> {
    if browser.config.starts_with("snap/") {
        let primary = home.join(browser.config);
        let root = if primary.exists() {
            primary
        } else if let Some(alt) = browser.legacy_home {
            home.join(alt)
        } else {
            primary
        };
        return match browser.engine {
            Engine::Chromium => chrome_profiles_multi(&root),
            Engine::Firefox => firefox_profiles_multi(&root, home),
        };
    }

    match browser.engine {
        Engine::Chromium => {
            let root = if is_flatpak {
                let Some(id) = browser.flatpak else {
                    return Vec::new();
                };
                home.join(".var/app").join(id).join("config").join(browser.config)
            } else {
                config.join(browser.config)
            };
            if !root.is_dir() {
                return Vec::new();
            }
            chrome_profiles_multi(&root)
        }
        Engine::Firefox => {
            let legacy_rel = browser.legacy_home.unwrap_or(".mozilla/firefox");
            let (root, abs_boundary) = if is_flatpak {
                let Some(id) = browser.flatpak else {
                    return Vec::new();
                };
                let app = home.join(".var/app").join(id);
                let flat_config = app.join("config");
                let flat_legacy = app.join(legacy_rel);
                let Some(r) = firefox_family_roots(&flat_config, browser.config, flat_legacy)
                else {
                    return Vec::new();
                };
                (r, app)
            } else {
                let native_legacy = home.join(legacy_rel);
                let Some(r) = firefox_family_roots(config, browser.config, native_legacy) else {
                    return Vec::new();
                };
                (r, home.to_path_buf())
            };
            firefox_profiles_multi(&root, &abs_boundary)
        }
    }
}

fn visit_unix_seconds(engine: Engine, raw_micros: i64) -> Option<i64> {
    // Chromium's base::Time uses microseconds from 1601; Firefox Places uses
    // PRTime (microseconds from the Unix epoch). Invalid times must not hide links.
    if raw_micros <= 0 {
        return None;
    }
    let offset = match engine {
        Engine::Chromium => CHROMIUM_UNIX_EPOCH_MICROS,
        Engine::Firefox => 0,
    };
    let seconds = raw_micros.checked_sub(offset)?.div_euclid(1_000_000);
    (0..=MAX_GLIB_UNIX_SECONDS)
        .contains(&seconds)
        .then_some(seconds)
}

// ---------------------------------------------------------------------------
// Lock-Free Ephemeral RAM Snapshot Infrastructure + Session Cache
// ---------------------------------------------------------------------------

const SNAPSHOT_MIN_REUSE: Duration = Duration::from_millis(1800);
const SNAPSHOT_CACHE_TTL: Duration = Duration::from_secs(12);

type DbFingerprint = (u64, i64, i64, u64, i64, i64, u64);

struct CachedSnapshot {
    dir: PathBuf,
    db_file: PathBuf,
    fingerprint: DbFingerprint,
    created_at: Instant,
}

impl Drop for CachedSnapshot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

type SnapshotSlot = Arc<Mutex<Option<Arc<CachedSnapshot>>>>;
static SESSION_SNAPSHOTS: OnceLock<Mutex<HashMap<PathBuf, SnapshotSlot>>> = OnceLock::new();

fn snapshot_registry() -> &'static Mutex<HashMap<PathBuf, SnapshotSlot>> {
    SESSION_SNAPSHOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn snapshot_slot_for(db: &Path) -> SnapshotSlot {
    let key = db.canonicalize().unwrap_or_else(|_| db.to_path_buf());
    let mut map = snapshot_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(None)))
        .clone()
}

fn file_fingerprint(db: &Path) -> DbFingerprint {
    let (db_len, db_mtime, db_nsec) = fs::symlink_metadata(db)
        .map(|m| (m.len(), m.mtime(), m.mtime_nsec()))
        .unwrap_or((0, 0, 0));
    let (wal_len, wal_mtime, wal_nsec) = fs::symlink_metadata(sidecar_path(db, "-wal"))
        .map(|m| (m.len(), m.mtime(), m.mtime_nsec()))
        .unwrap_or((0, 0, 0));
    let journal_len = fs::symlink_metadata(sidecar_path(db, "-journal"))
        .map(|m| m.len())
        .unwrap_or(0);
    (
        db_len,
        db_mtime,
        db_nsec,
        wal_len,
        wal_mtime,
        wal_nsec,
        journal_len,
    )
}

/// Immediately delete all ephemeral RAM browser snapshots (called when the
/// Spotlight panel closes so zero browsing history remains in tmpfs).
pub fn purge_ephemeral_snapshots() {
    SNAPSHOT_PURGE_EPOCH.fetch_add(1, Ordering::AcqRel);
    if let Some(reg) = SESSION_SNAPSHOTS.get() {
        let slots: Vec<SnapshotSlot> = {
            let mut map = reg.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, slot)| slot).collect()
        };
        for slot in slots {
            if let Ok(mut guard) = slot.lock() {
                *guard = None;
            }
        }
    }
    purge_stale_pid_snapshots();
    if let Some(root) = private_snapshot_root() {
        let _ = fs::remove_dir(root);
    }
}

#[cfg(test)]
fn evict_snapshot_for(db: &Path) {
    let slot = snapshot_slot_for(db);
    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    };
}

/// Remove orphaned snapshot directories left behind by crashed/killed prior Spotlight PIDs.
pub fn purge_stale_pid_snapshots() {
    let Some(root) = private_snapshot_root() else {
        return;
    };
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    let my_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(rest) = name_str.strip_prefix("q-") else {
            continue;
        };
        let Some((pid_str, _)) = rest.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<i32>() else {
            continue;
        };
        if pid <= 1 || pid as u32 == my_pid {
            continue;
        }
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
        if !alive {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

struct SnapshotDir(PathBuf);

impl SnapshotDir {
    fn into_path(self) -> PathBuf {
        let path = self.0.clone();
        std::mem::forget(self);
        path
    }
}

impl Drop for SnapshotDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn current_euid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    unsafe { libc::geteuid() }
}

fn verify_private_dir(path: &Path, euid: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| {
        !meta.file_type().is_symlink()
            && meta.is_dir()
            && meta.uid() == euid
            && (meta.mode() & 0o077 == 0)
    })
}

fn ensure_private_subdir(dir: &Path, euid: u32) -> Option<PathBuf> {
    if crate::indexer::ensure_private_dir(dir).is_err() {
        return None;
    }
    verify_private_dir(dir, euid).then(|| dir.to_path_buf())
}

fn is_tmpfs(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(cpath.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    #[allow(clippy::unnecessary_cast)]
    {
        (stat.f_type as i64) == (libc::TMPFS_MAGIC as i64)
    }
}

fn private_snapshot_root() -> Option<PathBuf> {
    let euid = current_euid();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        if verify_private_dir(&runtime, euid) {
            if let Some(dir) = ensure_private_subdir(&runtime.join("spotlight-browser"), euid) {
                return Some(dir);
            }
        }
    }
    let shm = Path::new("/dev/shm");
    if shm.is_dir() && is_tmpfs(shm) {
        if let Some(dir) =
            ensure_private_subdir(&shm.join(format!("spotlight-browser-{euid}")), euid)
        {
            return Some(dir);
        }
    }
    let tmp = std::env::temp_dir();
    if is_tmpfs(&tmp) {
        let fallback = tmp.join(format!("spotlight-browser-{euid}"));
        return ensure_private_subdir(&fallback, euid);
    }
    None
}

fn create_ephemeral_snapshot_dir() -> Option<SnapshotDir> {
    let root = private_snapshot_root()?;
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("q-{pid}-{seq}"));
        if DirBuilder::new().mode(0o700).create(&dir).is_ok() {
            return Some(SnapshotDir(dir));
        }
    }
    None
}

enum CopyOutcome {
    Copied,
    Missing,
    Cancelled,
}

fn copy_regular_bounded(
    src: &Path,
    dst: &Path,
    max_bytes: u64,
    cancel: &CancelFlag,
) -> Result<CopyOutcome, HistoryError> {
    let mut reader = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(src)
    {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(CopyOutcome::Missing),
        Err(_) => return Err(HistoryError::HistoryUnavailable),
    };
    let meta = reader
        .metadata()
        .map_err(|_| HistoryError::HistoryUnavailable)?;
    if !meta.file_type().is_file() || meta.len() > max_bytes {
        return Err(HistoryError::HistoryUnavailable);
    }
    let mut writer = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(dst)
        .map_err(|_| HistoryError::HistoryUnavailable)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut copied = 0u64;
    loop {
        if is_cancelled(cancel) {
            return Ok(CopyOutcome::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|_| HistoryError::HistoryUnavailable)?;
        if n == 0 {
            break;
        }
        copied = copied
            .checked_add(n as u64)
            .ok_or(HistoryError::HistoryUnavailable)?;
        if copied > max_bytes {
            return Err(HistoryError::HistoryUnavailable);
        }
        writer
            .write_all(&buf[..n])
            .map_err(|_| HistoryError::HistoryUnavailable)?;
    }
    let _ = writer.set_permissions(fs::Permissions::from_mode(0o600));
    Ok(CopyOutcome::Copied)
}

fn sidecar_path(db: &Path, suffix: &str) -> PathBuf {
    let mut os = db.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn open_immutable_ro(path: &Path) -> rusqlite::Result<Connection> {
    if let Ok(mut uri) = Url::from_file_path(path) {
        uri.set_query(Some("immutable=1"));
        return Connection::open_with_flags(
            uri.as_str(),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        );
    }
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

fn with_history_conn<T>(
    db: &Path,
    budget: Duration,
    cancel: &CancelFlag,
    mut query_fn: impl FnMut(&Connection) -> rusqlite::Result<T>,
) -> Result<T, HistoryError> {
    let started = Instant::now();
    let purge_epoch = SNAPSHOT_PURGE_EPOCH.load(Ordering::Acquire);

    // 0. Session Snapshot Cache Fast Path: briefly lock only to clone Arc<CachedSnapshot>
    // so `purge_ephemeral_snapshots()` on Escape never blocks the GTK main thread.
    let slot = snapshot_slot_for(db);
    let cached_hit = {
        let mut slot_guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let current_fp = file_fingerprint(db);
        if let Some(cached) = slot_guard.as_ref() {
            let age = cached.created_at.elapsed();
            let fresh = cached.db_file.is_file()
                && (age < SNAPSHOT_MIN_REUSE
                    || (age < SNAPSHOT_CACHE_TTL && cached.fingerprint == current_fp));
            if fresh {
                Some(Arc::clone(cached))
            } else {
                *slot_guard = None;
                None
            }
        } else {
            None
        }
    };
    if let Some(cached) = cached_hit {
        let reuse_res: rusqlite::Result<T> = (|| {
            let conn = open_immutable_ro(&cached.db_file)?;
            conn.execute_batch(
                "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;",
            )?;
            let cancel_cached = cancel.clone();
            conn.progress_handler(
                1000,
                Some(move || is_cancelled(&cancel_cached) || started.elapsed() >= budget),
            );
            query_fn(&conn)
        })();
        if let Ok(val) = reuse_res {
            return Ok(val);
        }
        if let Ok(mut slot_guard) = slot.lock() {
            if slot_guard
                .as_ref()
                .is_some_and(|cur| Arc::ptr_eq(cur, &cached))
            {
                *slot_guard = None;
            }
        }
    }

    // 1. Direct Fast Path: zero-copy read-only open when the DB is not exclusively locked.
    let direct_res: rusqlite::Result<T> = (|| {
        let conn = Connection::open_with_flags(
            db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(DIRECT_BUSY_WAIT.min(budget))?;
        conn.execute_batch(
            "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;",
        )?;
        let cancel_direct = cancel.clone();
        conn.progress_handler(
            1000,
            Some(move || is_cancelled(&cancel_direct) || started.elapsed() >= budget),
        );
        query_fn(&conn)
    })();

    match direct_res {
        Ok(val) => return Ok(val),
        Err(err) if !should_fallback_to_snapshot(&err) => return Err(classify_db_error(err)),
        Err(_) => {}
    }

    if is_cancelled(cancel) || started.elapsed() >= budget {
        return Err(HistoryError::TimedOut);
    }

    // 2. Fallback Path: copy into a unique private RAM directory WITHOUT holding `slot.lock()`
    // so UI hide/purge never stalls behind large SQLite copies or WAL checkpoints.
    {
        if let Ok(mut slot_guard) = slot.lock() {
            let current_fp = file_fingerprint(db);
            let still_fresh = slot_guard.as_ref().is_some_and(|cached| {
                let age = cached.created_at.elapsed();
                cached.db_file.is_file()
                    && (age < SNAPSHOT_MIN_REUSE
                        || (age < SNAPSHOT_CACHE_TTL && cached.fingerprint == current_fp))
            });
            if !still_fresh {
                // Free stale snapshot BEFORE copying a replacement to avoid 2x tmpfs spike.
                *slot_guard = None;
            }
        }
    }

    // Do not abort an in-flight snapshot copy on query-generation changes while typing;
    // only cancel copy on hard budget expiry or explicit panel-close purge.
    let copy_cancel = make_cancel(move || {
        started.elapsed() >= budget
            || SNAPSHOT_PURGE_EPOCH.load(Ordering::Acquire) != purge_epoch
    });

    let src_journal = sidecar_path(db, "-journal");
    let src_wal = sidecar_path(db, "-wal");
    let mut last_err = HistoryError::BrowserBusy;

    for attempt in 0..2 {
        if attempt > 0 {
            if is_cancelled(&copy_cancel) {
                return Err(HistoryError::TimedOut);
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let Some(snap_dir) = create_ephemeral_snapshot_dir() else {
            return Err(HistoryError::HistoryUnavailable);
        };
        let snap_db = snap_dir.0.join("db.sqlite");
        let snap_journal = sidecar_path(&snap_db, "-journal");
        let snap_wal = sidecar_path(&snap_db, "-wal");

        // Copy order preserves rollback-journal & WAL consistency without taking locks:
        // journal (pre) -> main db -> journal (refresh or drop if committed) -> wal.
        if matches!(
            copy_regular_bounded(
                &src_journal,
                &snap_journal,
                MAX_SIDECAR_SNAPSHOT_BYTES,
                &copy_cancel
            )?,
            CopyOutcome::Cancelled
        ) {
            return Err(HistoryError::TimedOut);
        }
        match copy_regular_bounded(db, &snap_db, MAX_DB_SNAPSHOT_BYTES, &copy_cancel)? {
            CopyOutcome::Copied => {}
            CopyOutcome::Missing => return Err(HistoryError::ProfileUnavailable),
            CopyOutcome::Cancelled => return Err(HistoryError::TimedOut),
        }
        match copy_regular_bounded(
            &src_journal,
            &snap_journal,
            MAX_SIDECAR_SNAPSHOT_BYTES,
            &copy_cancel,
        )? {
            CopyOutcome::Copied => {}
            CopyOutcome::Missing => {
                let _ = fs::remove_file(&snap_journal);
            }
            CopyOutcome::Cancelled => return Err(HistoryError::TimedOut),
        }
        if matches!(
            copy_regular_bounded(
                &src_wal,
                &snap_wal,
                MAX_SIDECAR_SNAPSHOT_BYTES,
                &copy_cancel
            )?,
            CopyOutcome::Cancelled
        ) {
            return Err(HistoryError::TimedOut);
        }

        // Open our private 0600 snapshot RW so SQLite replays/rolls back any hot journal or WAL,
        // checkpoint WAL into the main snapshot file (PRAGMA journal_mode = DELETE) so future
        // ?immutable=1 opens never drop WAL commits, then lock with query_only = ON.
        let snap_res: rusqlite::Result<T> = (|| {
            let conn = Connection::open_with_flags(
                &snap_db,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.busy_timeout(DIRECT_BUSY_WAIT.min(budget))?;
            conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;")?;
            let cancel_snap = cancel.clone();
            conn.progress_handler(
                1000,
                Some(move || is_cancelled(&cancel_snap) || started.elapsed() >= budget),
            );
            // Trigger hot-journal rollback / WAL replay and flatten WAL into db.sqlite.
            conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))?;
            conn.execute_batch("PRAGMA journal_mode = DELETE;")?;
            conn.execute_batch("PRAGMA query_only = ON;")?;
            query_fn(&conn)
        })();

        match snap_res {
            Ok(val) => {
                // Only cache for ?immutable=1 reuse when WAL/journal were fully flattened.
                if !snap_wal.exists()
                    && !snap_journal.exists()
                    && SNAPSHOT_PURGE_EPOCH.load(Ordering::Acquire) == purge_epoch
                {
                    let fp_now = file_fingerprint(db);
                    if let Ok(mut slot_guard) = slot.lock() {
                        if SNAPSHOT_PURGE_EPOCH.load(Ordering::Acquire) == purge_epoch {
                            *slot_guard = Some(Arc::new(CachedSnapshot {
                                dir: snap_dir.into_path(),
                                db_file: snap_db,
                                fingerprint: fp_now,
                                created_at: Instant::now(),
                            }));
                        }
                    }
                }
                return Ok(val);
            }
            Err(err) => {
                let recoverable = matches!(
                    &err,
                    rusqlite::Error::SqliteFailure(e, _)
                        if matches!(
                            e.code,
                            ErrorCode::DatabaseCorrupt
                                | ErrorCode::SystemIoFailure
                                | ErrorCode::ReadOnly
                                | ErrorCode::NotADatabase
                        )
                );
                if attempt == 1 && recoverable {
                    // Final fallback: open the private snapshot with immutable=1 (no journal/wal).
                    let _ = fs::remove_file(&snap_journal);
                    let _ = fs::remove_file(&snap_wal);
                    let imm_res: rusqlite::Result<T> = (|| {
                        let conn = open_immutable_ro(&snap_db)?;
                        conn.execute_batch(
                            "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;",
                        )?;
                        let cancel_imm = cancel.clone();
                        conn.progress_handler(
                            1000,
                            Some(move || is_cancelled(&cancel_imm) || started.elapsed() >= budget),
                        );
                        query_fn(&conn)
                    })();
                    // Never cache a degraded WAL-stripped fallback snapshot so stale history
                    // is not served for up to 12s; `snap_dir` cleans up on drop.
                    match imm_res {
                        Ok(val) => return Ok(val),
                        Err(imm_err) => {
                            last_err = classify_db_error(imm_err);
                            return Err(last_err);
                        }
                    }
                }
                last_err = classify_db_error(err);
                if !recoverable {
                    return Err(last_err);
                }
            }
        }
    }

    Err(last_err)
}

// ---------------------------------------------------------------------------
// Native Bookmarks Extraction (Chromium JSON + Firefox moz_bookmarks)
// ---------------------------------------------------------------------------

fn read_chromium_bookmarks(db: &Path) -> Vec<HistoryEntry> {
    let Some(dir) = db.parent() else {
        return Vec::new();
    };
    let parsed = [dir.join("Bookmarks"), dir.join("Bookmarks.bak")]
        .into_iter()
        .find_map(|p| {
            let raw = read_bounded(&p, MAX_BOOKMARKS_BYTES)?;
            serde_json::from_str::<Value>(&raw).ok()
        });
    let Some(parsed) = parsed else {
        return Vec::new();
    };
    let Some(roots) = parsed.get("roots").and_then(Value::as_object) else {
        return Vec::new();
    };

    let mut stack: Vec<&Value> = roots.values().collect();
    let mut visited_nodes = 0usize;
    let mut out = Vec::new();

    while let Some(node) = stack.pop() {
        visited_nodes += 1;
        if visited_nodes > MAX_BOOKMARK_NODES {
            break;
        }
        let Some(obj) = node.as_object() else {
            continue;
        };
        if let Some(children) = obj.get("children").and_then(Value::as_array) {
            for child in children {
                stack.push(child);
            }
        }
        if obj.get("type").and_then(Value::as_str) != Some("url") {
            continue;
        }
        let Some(raw_url) = obj.get("url").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = web_url(raw_url) else {
            continue;
        };
        let title = obj
            .get("name")
            .and_then(Value::as_str)
            .map(sanitize_title)
            .unwrap_or_default();
        let last_used = obj
            .get("date_last_used")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&v| v > 0);
        let added = obj
            .get("date_added")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&v| v > 0);
        let ts = last_used
            .and_then(|raw_us| visit_unix_seconds(Engine::Chromium, raw_us))
            .or_else(|| added.and_then(|raw_us| visit_unix_seconds(Engine::Chromium, raw_us)));
        out.push(HistoryEntry {
            url: url.into(),
            title,
            last_visit_unix_seconds: ts,
        });
    }
    out
}

fn query_firefox_bookmarks(
    conn: &Connection,
    domain_filter: Option<&str>,
    limit: i64,
) -> rusqlite::Result<Vec<HistoryEntry>> {
    // Do not filter `p.hidden = 0` on bookmarks: Firefox marks HTTP-redirecting URLs as
    // `moz_places.hidden = 1` even when explicitly bookmarked by the user.
    let sql = if domain_filter.is_some() {
        "SELECT p.url, COALESCE(NULLIF(b.title, ''), p.title, ''), COALESCE(p.last_visit_date, b.lastModified, b.dateAdded) \
         FROM moz_bookmarks b JOIN moz_places p ON b.fk = p.id \
         WHERE b.type = 1 AND instr(lower(p.url), ?1) > 0 \
         ORDER BY COALESCE(p.last_visit_date, b.lastModified, b.dateAdded) DESC, b.id DESC LIMIT ?2"
    } else {
        "SELECT p.url, COALESCE(NULLIF(b.title, ''), p.title, ''), COALESCE(p.last_visit_date, b.lastModified, b.dateAdded) \
         FROM moz_bookmarks b JOIN moz_places p ON b.fk = p.id \
         WHERE b.type = 1 \
         ORDER BY COALESCE(p.last_visit_date, b.lastModified, b.dateAdded) DESC, b.id DESC LIMIT ?1"
    };
    let Ok(mut stmt) = conn.prepare(sql) else {
        // Minimal synthetic fixtures may only define moz_places without moz_bookmarks.
        return Ok(Vec::new());
    };
    let mut rows = if let Some(domain) = domain_filter {
        stmt.query(rusqlite::params![domain, limit])?
    } else {
        stmt.query(rusqlite::params![limit])?
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let Some(raw_url) = row.get_ref(0).ok().and_then(|v| v.as_str().ok()) else {
            continue;
        };
        let Some(url) = web_url(raw_url) else {
            continue;
        };
        if let Some(domain) = domain_filter {
            if !matches_domain(&url, domain) {
                continue;
            }
        }
        let title = row
            .get_ref(1)
            .ok()
            .and_then(|v| v.as_str().ok())
            .map(sanitize_title)
            .unwrap_or_default();
        let ts = row
            .get::<_, i64>(2)
            .ok()
            .and_then(|raw| visit_unix_seconds(Engine::Firefox, raw));
        out.push(HistoryEntry {
            url: url.into(),
            title,
            last_visit_unix_seconds: ts,
        });
    }
    Ok(out)
}

fn merge_entries(
    primary: Vec<HistoryEntry>,
    extra: Vec<HistoryEntry>,
    concat_bookmark_titles: bool,
) -> Vec<HistoryEntry> {
    let mut by_url: HashMap<String, (usize, HistoryEntry)> = HashMap::new();
    let chained = primary
        .into_iter()
        .map(|e| (false, e))
        .chain(extra.into_iter().map(|e| (concat_bookmark_titles, e)));
    for (idx, (is_bookmark, item)) in chained.enumerate() {
        by_url
            .entry(item.url.clone())
            .and_modify(|(_, existing)| {
                if item.last_visit_unix_seconds > existing.last_visit_unix_seconds {
                    existing.last_visit_unix_seconds = item.last_visit_unix_seconds;
                }
                let existing_t = existing.title.trim();
                let item_t = item.title.trim();
                if existing_t.is_empty() && !item_t.is_empty() {
                    existing.title = item.title.clone();
                } else if is_bookmark && !item_t.is_empty() {
                    let ef = fold_text(existing_t);
                    let bf = fold_text(item_t);
                    if !bf.is_empty() && ef != bf && !ef.contains(&bf) && !bf.contains(&ef) {
                        existing.title = sanitize_title(&format!("{item_t} · {existing_t}"));
                    }
                }
            })
            .or_insert((idx, item));
    }
    let mut merged: Vec<(usize, HistoryEntry)> = by_url.into_values().collect();
    merged.sort_by(|(idx_a, a), (idx_b, b)| {
        b.last_visit_unix_seconds
            .cmp(&a.last_visit_unix_seconds)
            .then_with(|| idx_a.cmp(idx_b))
    });
    merged.into_iter().map(|(_, e)| e).collect()
}

// ---------------------------------------------------------------------------
// Query Runners (Domain & Free-Text Browser Mode)
// ---------------------------------------------------------------------------

fn query_db_cancellable(
    db: &Path,
    engine: Engine,
    domain: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    query_db_with_budget(db, engine, domain, offset, limit, SEARCH_BUDGET, cancelled)
}

fn query_db_with_budget(
    db: &Path,
    engine: Engine,
    domain: &str,
    offset: usize,
    limit: usize,
    budget: Duration,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    let cancel = make_cancel(cancelled);
    if is_cancelled(&cancel) {
        return Ok(Vec::new());
    }

    let db_entries = with_history_conn(db, budget, &cancel, |conn| {
        let sql = match engine {
            Engine::Chromium => "SELECT url, title, last_visit_time FROM urls WHERE hidden=0 AND visit_count>0 AND last_visit_time>0 AND instr(lower(url), ?1)>0 ORDER BY last_visit_time DESC, id DESC LIMIT ?2",
            Engine::Firefox => "SELECT url, title, last_visit_date FROM moz_places WHERE hidden=0 AND visit_count>0 AND last_visit_date>0 AND instr(lower(url), ?1)>0 ORDER BY last_visit_date DESC, id DESC LIMIT ?2",
        };
        let mut statement = conn.prepare(sql)?;
        let mut rows = statement.query(rusqlite::params![domain, MAX_CANDIDATES])?;
        let mut visits: Vec<HistoryEntry> = Vec::new();
        let mut visited: HashMap<String, usize> = HashMap::new();
        let target_count = offset.saturating_add(limit);
        while visits.len() < target_count {
            let Some(row) = rows.next()? else {
                break;
            };
            let Some(raw_url) = row.get_ref(0).ok().and_then(|value| value.as_str().ok()) else {
                continue;
            };
            let Some(url) = web_url(raw_url) else {
                continue;
            };
            if !matches_domain(&url, domain) {
                continue;
            }
            let title = row
                .get_ref(1)
                .ok()
                .and_then(|value| value.as_str().ok())
                .map(sanitize_title)
                .unwrap_or_default();
            if let Some(&prev_idx) = visited.get(url.as_str()) {
                if visits[prev_idx].title.trim().is_empty() && !title.trim().is_empty() {
                    visits[prev_idx].title = title;
                }
                continue;
            }
            let last_visit_unix_seconds = row
                .get::<_, i64>(2)
                .ok()
                .and_then(|raw| visit_unix_seconds(engine, raw));
            let url_str: String = url.into();
            visited.insert(url_str.clone(), visits.len());
            visits.push(HistoryEntry {
                url: url_str,
                title,
                last_visit_unix_seconds,
            });
        }
        let ff_bookmarks = if engine == Engine::Firefox {
            query_firefox_bookmarks(conn, Some(domain), MAX_CANDIDATES)?
        } else {
            Vec::new()
        };
        Ok(merge_entries(visits, ff_bookmarks, true))
    })?;

    if is_cancelled(&cancel) {
        return Ok(Vec::new());
    }

    let merged = if engine == Engine::Chromium {
        let bm: Vec<HistoryEntry> = read_chromium_bookmarks(db)
            .into_iter()
            .filter(|entry| {
                web_url(&entry.url).is_some_and(|u| matches_domain(&u, domain))
            })
            .collect();
        merge_entries(db_entries, bm, true)
    } else {
        db_entries
    };

    Ok(merged.into_iter().skip(offset).take(limit).collect())
}

fn query_browser_text_with_budget(
    db: &Path,
    engine: Engine,
    query: &str,
    offset: usize,
    limit: usize,
    budget: Duration,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    let cancel = make_cancel(cancelled);
    if is_cancelled(&cancel) {
        return Ok(Vec::new());
    }

    let folded = fold_text(query);
    let tokens: Vec<&str> = folded.split_whitespace().take(8).collect();
    // Pick the longest pure-ASCII raw (unfolded) token >= 2 chars for SQLite `instr(lower(..))`
    // so accented queries like "configuração" skip the useless ASCII pre-filter and scan
    // recent rows directly for diacritic-insensitive matching in Rust.
    let sql_token_owned: Option<String> = query
        .split_whitespace()
        .take(8)
        .filter(|t| t.len() >= 2 && t.is_ascii())
        .max_by_key(|t| t.len())
        .map(|t| t.to_ascii_lowercase());
    let sql_token = sql_token_owned.as_deref();

    let db_entries = with_history_conn(db, budget, &cancel, |conn| {
        let mut visits = Vec::new();
        let sql = match (engine, sql_token.is_some()) {
            (Engine::Chromium, true) => "SELECT url, title, last_visit_time FROM urls WHERE hidden=0 AND visit_count>0 AND last_visit_time>0 AND (instr(lower(url), ?1)>0 OR instr(lower(title), ?1)>0) ORDER BY last_visit_time DESC, id DESC LIMIT ?2",
            (Engine::Chromium, false) => "SELECT url, title, last_visit_time FROM urls WHERE hidden=0 AND visit_count>0 AND last_visit_time>0 ORDER BY last_visit_time DESC, id DESC LIMIT ?1",
            (Engine::Firefox, true) => "SELECT url, title, last_visit_date FROM moz_places WHERE hidden=0 AND visit_count>0 AND last_visit_date>0 AND (instr(lower(url), ?1)>0 OR instr(lower(COALESCE(title, '')), ?1)>0) ORDER BY last_visit_date DESC, id DESC LIMIT ?2",
            (Engine::Firefox, false) => "SELECT url, title, last_visit_date FROM moz_places WHERE hidden=0 AND visit_count>0 AND last_visit_date>0 ORDER BY last_visit_date DESC, id DESC LIMIT ?1",
        };
        let row_cap = if tokens.is_empty() {
            (offset.saturating_add(limit).saturating_mul(2) as i64).clamp(64, MAX_CANDIDATES)
        } else {
            MAX_CANDIDATES
        };
        let mut stmt = conn.prepare(sql)?;
        let mut rows = if let Some(tok) = sql_token {
            stmt.query(rusqlite::params![tok, row_cap])?
        } else {
            stmt.query(rusqlite::params![row_cap])?
        };
        while let Some(row) = rows.next()? {
            let Some(raw_url) = row.get_ref(0).ok().and_then(|v| v.as_str().ok()) else {
                continue;
            };
            let Some(url) = web_url(raw_url) else {
                continue;
            };
            let title = row
                .get_ref(1)
                .ok()
                .and_then(|v| v.as_str().ok())
                .map(sanitize_title)
                .unwrap_or_default();
            let last_visit_unix_seconds = row
                .get::<_, i64>(2)
                .ok()
                .and_then(|raw| visit_unix_seconds(engine, raw));
            visits.push(HistoryEntry {
                url: url.into(),
                title,
                last_visit_unix_seconds,
            });
        }
        // When an unaccented ASCII query like "relatorio mensal" runs through SQL `LIKE`
        // (which is diacritic-sensitive), older ASCII URL slugs can fill `visits` while recent
        // accented titles ("Relatório Mensal") are missed completely by SQL. Pull a budgeted
        // window of recent rows so diacritic-folded matching in Rust catches every recent page.
        let need_fallback = !tokens.is_empty() && sql_token.is_some() && query.is_ascii();
        if need_fallback {
            let fallback_sql = match engine {
                Engine::Chromium => "SELECT url, title, last_visit_time FROM urls WHERE hidden=0 AND visit_count>0 AND last_visit_time>0 ORDER BY last_visit_time DESC, id DESC LIMIT ?1",
                Engine::Firefox => "SELECT url, title, last_visit_date FROM moz_places WHERE hidden=0 AND visit_count>0 AND last_visit_date>0 ORDER BY last_visit_date DESC, id DESC LIMIT ?1",
            };
            let mut fb_stmt = conn.prepare(fallback_sql)?;
            let mut fb_rows = fb_stmt.query(rusqlite::params![MAX_CANDIDATES])?;
            while let Some(row) = fb_rows.next()? {
                let Some(raw_url) = row.get_ref(0).ok().and_then(|v| v.as_str().ok()) else {
                    continue;
                };
                let Some(url) = web_url(raw_url) else {
                    continue;
                };
                let title = row
                    .get_ref(1)
                    .ok()
                    .and_then(|v| v.as_str().ok())
                    .map(sanitize_title)
                    .unwrap_or_default();
                let last_visit_unix_seconds = row
                    .get::<_, i64>(2)
                    .ok()
                    .and_then(|raw| visit_unix_seconds(engine, raw));
                visits.push(HistoryEntry {
                    url: url.into(),
                    title,
                    last_visit_unix_seconds,
                });
            }
        }
        let ff_bookmarks = if engine == Engine::Firefox {
            query_firefox_bookmarks(conn, None, MAX_CANDIDATES)?
        } else {
            Vec::new()
        };
        Ok(merge_entries(visits, ff_bookmarks, true))
    })?;

    if is_cancelled(&cancel) {
        return Ok(Vec::new());
    }

    let combined = if engine == Engine::Chromium {
        merge_entries(db_entries, read_chromium_bookmarks(db), true)
    } else {
        db_entries
    };

    let mut ranked: Vec<(bool, HistoryEntry)> = combined
        .into_iter()
        .filter_map(|entry| {
            if tokens.is_empty() {
                return Some((false, entry));
            }
            let title_folded = fold_text(&entry.title);
            let url_folded = fold_text(&entry.url);
            if !tokens
                .iter()
                .all(|tok| title_folded.contains(tok) || url_folded.contains(tok))
            {
                return None;
            }
            let title_match = tokens.iter().all(|tok| title_folded.contains(tok));
            Some((title_match, entry))
        })
        .collect();

    ranked.sort_by(|(t_a, a), (t_b, b)| {
        t_b.cmp(t_a)
            .then_with(|| b.last_visit_unix_seconds.cmp(&a.last_visit_unix_seconds))
    });

    Ok(ranked
        .into_iter()
        .map(|(_, e)| e)
        .skip(offset)
        .take(limit)
        .collect())
}

fn resolve_browser_db(default_id: &str) -> Result<(Browser, PathBuf), HistoryError> {
    let browser = browser_for_id(default_id).ok_or(HistoryError::UnsupportedBrowser)?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(HistoryError::ProfileUnavailable)?;
    let mut config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    // Chromium honors this separate configuration root on Linux. Only use
    // an explicit override within this user's home; don't guess alternatives.
    if browser.flatpak.is_none()
        && (browser.config.starts_with("google-chrome") || browser.config == "chromium")
    {
        if let Some(root) = std::env::var_os("CHROME_CONFIG_HOME").filter(|s| !s.is_empty()) {
            let root = PathBuf::from(root);
            if !root.is_absolute() {
                return Err(HistoryError::ProfileUnavailable);
            }
            config = safe_under(&home, &root).ok_or(HistoryError::ProfileUnavailable)?;
        }
    }
    let db = find_db(browser, &home, &config).ok_or(HistoryError::ProfileUnavailable)?;
    Ok((browser, db))
}

fn resolve_browser_dbs_for_source(
    browser_id: &str,
    is_flatpak: bool,
) -> Result<(Browser, Vec<PathBuf>), HistoryError> {
    let browser = browser_for_id(browser_id).ok_or(HistoryError::UnsupportedBrowser)?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(HistoryError::ProfileUnavailable)?;
    let mut config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    if !is_flatpak
        && (browser.config.starts_with("google-chrome") || browser.config == "chromium")
    {
        if let Some(root) = std::env::var_os("CHROME_CONFIG_HOME").filter(|s| !s.is_empty()) {
            let root = PathBuf::from(root);
            if !root.is_absolute() {
                return Err(HistoryError::ProfileUnavailable);
            }
            config = safe_under(&home, &root).ok_or(HistoryError::ProfileUnavailable)?;
        }
    }
    let dbs = find_dbs_for_source(browser, &home, &config, is_flatpak);
    if dbs.is_empty() {
        return Err(HistoryError::ProfileUnavailable);
    }
    Ok((browser, dbs))
}

/// Search visited pages and bookmarks for a domain/URL query using explicit
/// packaging metadata (`is_flatpak`) and merging up to 4 non-Guest profiles.
pub fn search_for_source_cancellable(
    browser_id: &str,
    is_flatpak: Option<bool>,
    query: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    let Some(is_fp) = is_flatpak else {
        return search_cancellable(browser_id, query, offset, limit, cancelled);
    };
    let Some(domain) = domain_query(query) else {
        return Ok(Vec::new());
    };
    if limit == 0 || offset > MAX_OFFSET || cancelled() {
        return Ok(Vec::new());
    }
    let (browser, dbs) = resolve_browser_dbs_for_source(browser_id, is_fp)?;
    let cap = limit.min(MAX_PAGE);
    if dbs.len() == 1 {
        return query_db_cancellable(&dbs[0], browser.engine, &domain, offset, cap, cancelled);
    }
    let cancel = make_cancel(cancelled);
    let deadline = Instant::now() + SEARCH_BUDGET;
    let mut merged = Vec::new();
    let mut any_ok = false;
    let mut first_err = None;
    let fetch = offset.saturating_add(cap).min(MAX_PAGE + MAX_OFFSET);
    for db in &dbs {
        if is_cancelled(&cancel) {
            return Ok(Vec::new());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if first_err.is_none() {
                first_err = Some(HistoryError::TimedOut);
            }
            break;
        }
        let c = cancel.clone();
        match query_db_with_budget(db, browser.engine, &domain, 0, fetch, remaining, move || {
            is_cancelled(&c)
        }) {
            Ok(entries) => {
                any_ok = true;
                merged = merge_entries(merged, entries, false);
            }
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }
    if any_ok {
        Ok(merged.into_iter().skip(offset).take(cap).collect())
    } else {
        Err(first_err.unwrap_or(HistoryError::ProfileUnavailable))
    }
}

/// Free-text search across browser history and bookmarks using explicit
/// packaging metadata (`is_flatpak`) and merging up to 4 non-Guest profiles.
pub fn search_browser_for_source_cancellable(
    browser_id: &str,
    is_flatpak: Option<bool>,
    query: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    let Some(is_fp) = is_flatpak else {
        return search_browser_cancellable(browser_id, query, offset, limit, cancelled);
    };
    if limit == 0 || offset > MAX_OFFSET || cancelled() {
        return Ok(Vec::new());
    }
    let (browser, dbs) = resolve_browser_dbs_for_source(browser_id, is_fp)?;
    let cap = limit.min(MAX_PAGE);
    if dbs.len() == 1 {
        return query_browser_text_with_budget(
            &dbs[0],
            browser.engine,
            query,
            offset,
            cap,
            SEARCH_BUDGET,
            cancelled,
        );
    }
    let cancel = make_cancel(cancelled);
    let deadline = Instant::now() + SEARCH_BUDGET;
    let mut merged = Vec::new();
    let mut any_ok = false;
    let mut first_err = None;
    let fetch = offset.saturating_add(cap).min(MAX_PAGE + MAX_OFFSET);
    for db in &dbs {
        if is_cancelled(&cancel) {
            return Ok(Vec::new());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if first_err.is_none() {
                first_err = Some(HistoryError::TimedOut);
            }
            break;
        }
        let c = cancel.clone();
        match query_browser_text_with_budget(
            db,
            browser.engine,
            query,
            0,
            fetch,
            remaining,
            move || is_cancelled(&c),
        ) {
            Ok(entries) => {
                any_ok = true;
                merged = merge_entries(merged, entries, false);
            }
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }
    if any_ok {
        let folded = fold_text(query);
        let tokens: Vec<&str> = folded.split_whitespace().take(8).collect();
        if !tokens.is_empty() {
            merged.sort_by_key(|e| {
                let tf = fold_text(&e.title);
                let tm = tokens.iter().all(|tok| tf.contains(tok));
                (std::cmp::Reverse(tm), std::cmp::Reverse(e.last_visit_unix_seconds))
            });
        }
        Ok(merged.into_iter().skip(offset).take(cap).collect())
    } else {
        Err(first_err.unwrap_or(HistoryError::ProfileUnavailable))
    }
}

/// Search visited pages and bookmarks for a domain/URL query in the given
/// browser without any browser extension. Call this off the GTK main thread.
pub fn search_cancellable(
    default_id: &str,
    query: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    let Some(domain) = domain_query(query) else {
        return Ok(Vec::new());
    };
    if limit == 0 || offset > MAX_OFFSET || cancelled() {
        return Ok(Vec::new());
    }
    let (browser, db) = resolve_browser_db(default_id)?;
    query_db_cancellable(
        &db,
        browser.engine,
        &domain,
        offset,
        limit.min(MAX_PAGE),
        cancelled,
    )
}

/// Free-text search across browser history and bookmarks (used by `QueryMode::Browser`,
/// e.g. `b <query>`, `hist <query>`, `bookmarks`). Call this off the GTK main thread.
pub fn search_browser_cancellable(
    browser_id: &str,
    query: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Vec<HistoryEntry>, HistoryError> {
    if limit == 0 || offset > MAX_OFFSET || cancelled() {
        return Ok(Vec::new());
    }
    let (browser, db) = resolve_browser_db(browser_id)?;
    query_browser_text_with_budget(
        &db,
        browser.engine,
        query,
        offset,
        limit.min(MAX_PAGE),
        SEARCH_BUDGET,
        cancelled,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("spotlight-history-{}-{unique}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn chromium_and_firefox_timestamps_agree_after_normalization() {
        let expected = 1_787_645_123;
        let firefox = expected * 1_000_000 + 987_654;
        let chrome = firefox + CHROMIUM_UNIX_EPOCH_MICROS;
        assert_eq!(visit_unix_seconds(Engine::Chromium, chrome), Some(expected));
        assert_eq!(visit_unix_seconds(Engine::Firefox, firefox), Some(expected));
        assert_eq!(visit_unix_seconds(Engine::Chromium, 1), None);
        assert_eq!(visit_unix_seconds(Engine::Firefox, 0), None);
        assert_eq!(visit_unix_seconds(Engine::Firefox, i64::MAX), None);
    }

    #[test]
    fn only_domain_like_queries() {
        assert_eq!(
            domain_query(" HTTPs://WWW.Example.org/foo "),
            Some("www.example.org".into())
        );
        assert_eq!(domain_query("example.org:443"), Some("example.org".into()));
        assert_eq!(domain_query("youtube"), None);
        assert_eq!(domain_query("report.pdf"), None);
        assert_eq!(domain_query("Cargo.toml"), None);
        assert_eq!(domain_query("notes.txt"), None);
        assert_eq!(domain_query("report.pdf project"), None);
        assert_eq!(domain_query("file:///etc/hosts"), None);
        assert_eq!(domain_query("https://foo@example.org"), None);
        assert_eq!(domain_query("https://127.0.0.1"), None);
        assert_eq!(domain_query("/example.org"), None);
        assert_eq!(domain_query("https://[::1]"), None);
    }

    #[test]
    fn skips_false_hosts_hidden_unvisited_and_reads_live_wal() {
        let fixture = Fixture::new();
        let path = fixture.0.join("History");
        let writer = Connection::open(&path).unwrap();
        let t = |n: i64| CHROMIUM_UNIX_EPOCH_MICROS + (1_700_000_000 + n) * 1_000_000;
        writer
            .execute_batch(&format!(
                "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls VALUES
            (1,'https://example.org/v1','First',0,1,{}),
            (2,'https://www.example.org/v2','Newest',0,1,{}),
            (3,'https://notexample.org', 'Other',0,1,{}),
            (4,'https://wrong.test/example.org','Path only',0,1,{}),
            (5,'https://example.org/no-visit','Unvisited',0,0,{}),
            (6,'https://example.org/hidden','Hidden',1,1,{}),
            (7,'https://www.example.org/v2','Newest duplicate',0,2,{}),
            (8,'https://example.org.bad.test/','Prefix only',0,1,{});",
                t(1),
                t(2),
                t(3),
                t(4),
                t(5),
                t(6),
                t(7),
                t(8)
            ))
            .unwrap();
        let result =
            query_db_cancellable(&path, Engine::Chromium, "example.org", 0, 5, || false).unwrap();
        assert_eq!(
            result
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>(),
            ["Newest duplicate", "First"]
        );
        let page =
            query_db_cancellable(&path, Engine::Chromium, "example.org", 1, 1, || false).unwrap();
        assert_eq!(page[0].title, "First");
    }

    #[test]
    fn firefox_profile_and_query_use_only_selected_database() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        fs::create_dir(root.join("main")).unwrap();
        fs::create_dir(root.join("other")).unwrap();
        fs::write(
            root.join("profiles.ini"),
            "[Install1]\nDefault=main\n[Profile0]\nPath=other\nDefault=1\n",
        )
        .unwrap();
        let path = root.join("main/places.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_date INTEGER);
            INSERT INTO moz_places VALUES (1,'https://example.org/','Chosen',0,1,3000000),(2,'https://example.org/no','Bookmark only',0,0,NULL);").unwrap();
        let _other = Connection::open(root.join("other/places.sqlite")).unwrap();
        assert_eq!(firefox_profile(root), Some(path.canonicalize().unwrap()));
        let rows =
            query_db_cancellable(&path, Engine::Firefox, "example.org", 0, 4, || false).unwrap();
        assert_eq!(rows[0].title, "Chosen");
        assert_eq!(rows.len(), 1);
        fs::write(root.join("installs.ini"), "[2]\nDefault=other\n").unwrap();
        assert!(firefox_profile(root).is_none());
    }

    #[test]
    fn chromium_fails_closed_for_ambiguous_and_guest_profiles() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        for profile in ["Default", "Profile 1"] {
            fs::create_dir(root.join(profile)).unwrap();
            fs::write(root.join(profile).join("History"), "").unwrap();
        }
        assert!(chrome_profile(root).is_none());
        fs::write(
            root.join("Local State"),
            r#"{"profile":{"last_used":"Profile 1"}}"#,
        )
        .unwrap();
        assert_eq!(
            chrome_profile(root),
            Some(root.join("Profile 1/History").canonicalize().unwrap())
        );
        fs::write(
            root.join("Local State"),
            r#"{"profile":{"last_used":"Guest Profile"}}"#,
        )
        .unwrap();
        assert!(chrome_profile(root).is_none());
    }

    #[test]
    fn cancelled_search_does_not_open_the_database() {
        let rows = query_db_cancellable(
            Path::new("/nonexistent/History"),
            Engine::Chromium,
            "example.org",
            0,
            4,
            || true,
        )
        .unwrap();
        assert!(rows.is_empty());
        assert!(
            search_cancellable("unrecognized.desktop", "example.org", 0, 4, || true)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn exclusive_lock_and_hot_journal_read_live_via_ephemeral_snapshot() {
        let fixture = Fixture::new();
        let path = fixture.0.join("History");
        let writer = Connection::open(&path).unwrap();
        let ts = CHROMIUM_UNIX_EPOCH_MICROS + 1_750_000_000 * 1_000_000;
        writer
            .execute_batch(&format!(
                "PRAGMA locking_mode = EXCLUSIVE;
            PRAGMA journal_mode = DELETE;
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls VALUES (1,'https://example.org/committed','Committed Visit',0,1,{ts});
            BEGIN EXCLUSIVE;
            INSERT INTO urls VALUES (2,'https://example.org/uncommitted','Uncommitted Row',0,1,{});",
                ts + 10_000_000
            ))
            .unwrap();

        // Even while Chrome holds EXCLUSIVE lock + an active hot rollback journal,
        // the ephemeral RAM snapshot reads committed rows cleanly without blocking.
        let results =
            query_db_cancellable(&path, Engine::Chromium, "example.org", 0, 8, || false).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://example.org/committed");
        assert_eq!(results[0].title, "Committed Visit");

        // After commit, evict this DB's cached snapshot so the newly committed row is visible immediately.
        writer.execute_batch("COMMIT;").unwrap();
        evict_snapshot_for(&path);
        let after =
            query_db_cancellable(&path, Engine::Chromium, "example.org", 0, 8, || false).unwrap();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].url, "https://example.org/uncommitted");
    }

    #[test]
    fn reads_chromium_bookmarks_json_and_firefox_moz_bookmarks_and_free_text() {
        // 1. Chromium History + Bookmarks JSON
        let fixture = Fixture::new();
        let hist = fixture.0.join("History");
        let ts_old = CHROMIUM_UNIX_EPOCH_MICROS + 1_750_000_000 * 1_000_000;
        let ts_bm = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_000 * 1_000_000;
        {
            let writer = Connection::open(&hist).unwrap();
            writer
                .execute_batch(&format!(
                    "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
                INSERT INTO urls VALUES
                (1,'https://rust-lang.org/learn','Documentação Rust',0,3,{ts_old}),
                (2,'https://docs.rs/rusqlite','rusqlite crate',0,1,{ts_old});"
                ))
                .unwrap();
        }
        fs::write(
            fixture.0.join("Bookmarks"),
            format!(
                r#"{{
              "roots": {{
                "bookmark_bar": {{
                  "type": "folder",
                  "children": [
                    {{"type":"url","name":"Rust Book Oficial","url":"https://rust-lang.org/book","date_added":"{ts_bm}"}},
                    {{"type":"url","name":"Duplicate Ignored Title","url":"https://rust-lang.org/learn","date_added":"{ts_old}"}},
                    {{"type":"url","name":"Bad JS","url":"javascript:alert(1)","date_added":"{ts_bm}"}}
                  ]
                }}
              }}
            }}"#
            ),
        )
        .unwrap();

        let domain_hits =
            query_db_cancellable(&hist, Engine::Chromium, "rust-lang.org", 0, 8, || false).unwrap();
        assert_eq!(domain_hits.len(), 2);
        assert_eq!(domain_hits[0].url, "https://rust-lang.org/book");
        assert_eq!(domain_hits[1].url, "https://rust-lang.org/learn");

        let free_hits = query_browser_text_with_budget(
            &hist,
            Engine::Chromium,
            "documentacao rust",
            0,
            8,
            SEARCH_BUDGET,
            || false,
        )
        .unwrap();
        assert_eq!(free_hits.len(), 1);
        assert_eq!(free_hits[0].url, "https://rust-lang.org/learn");

        // 2. Firefox moz_places + moz_bookmarks
        let ff_fixture = Fixture::new();
        let places = ff_fixture.0.join("places.sqlite");
        {
            let writer = Connection::open(&places).unwrap();
            writer
                .execute_batch(
                    "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_date INTEGER);
                CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER, title TEXT, dateAdded INTEGER, lastModified INTEGER);
                INSERT INTO moz_places VALUES
                (1,'https://server.test/panel','Server Panel',0,0,NULL),
                (2,'https://server.test/docs','Docs',0,2,1750000000000000);
                INSERT INTO moz_bookmarks VALUES
                (10,1,1,'Painel Servidor',1760000000000000,1760000000000000);",
                )
                .unwrap();
        }
        let ff_hits = query_browser_text_with_budget(
            &places,
            Engine::Firefox,
            "painel servidor",
            0,
            8,
            SEARCH_BUDGET,
            || false,
        )
        .unwrap();
        assert_eq!(ff_hits.len(), 1);
        assert_eq!(ff_hits[0].url, "https://server.test/panel");
        assert_eq!(ff_hits[0].title, "Painel Servidor");
    }

    #[test]
    fn budget_interrupt_is_reported_separately_from_lock_and_no_matches() {
        assert!(SEARCH_BUDGET >= Duration::from_secs(3));
        let fixture = Fixture::new();
        let path = fixture.0.join("History");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            WITH RECURSIVE pages(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM pages WHERE n < 4000)
            INSERT INTO urls SELECT n, 'https://fixture.test/' || n, 'Fixture', 0, 1, n FROM pages;").unwrap();
        let interrupted = query_db_with_budget(
            &path,
            Engine::Chromium,
            "fixture.test",
            0,
            8,
            Duration::ZERO,
            || false,
        );
        assert_eq!(interrupted, Err(HistoryError::TimedOut));
        assert!(
            query_db_cancellable(&path, Engine::Chromium, "example.org", 0, 8, || false)
                .unwrap()
                .is_empty()
        );
        let recovery = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_READONLY_ROLLBACK),
            None,
        );
        assert_eq!(
            classify_db_error(recovery),
            HistoryError::NeedsBrowserRecovery
        );
    }

    #[test]
    #[ignore = "large synthetic database; run on the designated test VM"]
    fn large_synthetic_history_fits_the_search_budget() {
        let fixture = Fixture::new();
        let path = fixture.0.join("History");
        {
            let writer = Connection::open(&path).unwrap();
            writer.execute_batch("CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
                CREATE INDEX urls_url_index ON urls(url);
                WITH RECURSIVE rows(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM rows WHERE n<210000)
                INSERT INTO urls SELECT n,'https://unrelated.invalid/path/' || n || '/' || printf('%0100d',n),printf('%0350d',n),0,1,n FROM rows;
                WITH RECURSIVE relevant(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM relevant WHERE n<10)
                INSERT INTO urls SELECT 220000+n,'https://x.com/fixture/' || n,'Synthetic visit',0,1,n * 1000 FROM relevant;").unwrap();
        }
        let size = fs::metadata(&path).unwrap().len();
        assert!(size >= 120 * 1024 * 1024);
        let started = Instant::now();
        let result =
            query_db_cancellable(&path, Engine::Chromium, "x.com", 0, 8, || false).unwrap();
        println!(
            "{} MiB synthetic history: {} matches in {} ms",
            size / (1024 * 1024),
            result.len(),
            started.elapsed().as_millis()
        );
        assert_eq!(result.len(), 8);
        assert_eq!(result[0].url, "https://x.com/fixture/10");
    }

    #[test]
    fn browser_mapping_does_not_guess() {
        assert!(browser_for_id("firefox.desktop").unwrap().flatpak.is_none());
        assert_eq!(
            browser_for_id("org.mozilla.firefox.desktop")
                .unwrap()
                .flatpak,
            Some("org.mozilla.firefox")
        );
        assert_eq!(
            browser_for_id("google-chrome.desktop").unwrap().engine,
            Engine::Chromium
        );
        assert_eq!(
            browser_for_id("zen.desktop").unwrap().engine,
            Engine::Firefox
        );
        assert_eq!(
            browser_for_id("librewolf.desktop").unwrap().engine,
            Engine::Firefox
        );
        assert_eq!(
            browser_for_id("thorium-browser.desktop").unwrap().engine,
            Engine::Chromium
        );
        assert!(browser_for_id("unknown.desktop").is_none());
    }

    #[test]
    fn reuses_wal_snapshot_cache_preserves_bookmark_titles_and_matches_accented_free_text() {
        let fixture = Fixture::new();
        let path = fixture.0.join("History");
        let ts = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_000 * 1_000_000;
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(&format!(
                "PRAGMA locking_mode = EXCLUSIVE;
            PRAGMA journal_mode = WAL;
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls VALUES
              (1, 'https://github.com/org/repo', 'org/repo: Main', 0, 2, {ts}),
              (2, 'https://docs.example.org/cfg', 'Configuração do Sistema', 0, 1, {});",
                ts - 10_000_000
            ))
            .unwrap();
        fs::write(
            fixture.0.join("Bookmarks"),
            format!(
                r#"{{
                  "roots": {{
                    "bookmark_bar": {{
                      "type": "folder",
                      "children": [
                        {{"type":"url","name":"Deploy Prod","url":"https://github.com/org/repo","date_added":"{ts}"}}
                      ]
                    }}
                  }}
                }}"#
            ),
        )
        .unwrap();

        // First call populates WAL snapshot cache.
        let first = query_browser_text_with_budget(
            &path,
            Engine::Chromium,
            "deploy prod",
            0,
            8,
            SEARCH_BUDGET,
            || false,
        )
        .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].url, "https://github.com/org/repo");
        assert!(first[0].title.contains("Deploy Prod"));
        assert!(first[0].title.contains("org/repo: Main"));

        // Capture cached snapshot path to verify the 2nd query reuses the exact same cached WAL snapshot.
        let slot = snapshot_slot_for(&path);
        let cached_dir = slot
            .lock()
            .unwrap()
            .as_ref()
            .expect("WAL snapshot must be cached")
            .dir
            .clone();

        // Second call (accented query) must reuse the cached snapshot without evicting it.
        let accented = query_browser_text_with_budget(
            &path,
            Engine::Chromium,
            "configuração",
            0,
            8,
            SEARCH_BUDGET,
            || false,
        )
        .unwrap();
        assert_eq!(accented.len(), 1);
        assert_eq!(accented[0].url, "https://docs.example.org/cfg");

        let cached_dir_after = slot
            .lock()
            .unwrap()
            .as_ref()
            .expect("WAL snapshot must stay cached")
            .dir
            .clone();
        assert_eq!(cached_dir, cached_dir_after);
        evict_snapshot_for(&path);
    }

    #[test]
    fn unaccented_query_finds_accented_title_even_with_ascii_url_collision_and_firefox_redirect_bookmarks() {
        let fixture = Fixture::new();
        let chrome_db = fixture.0.join("History");
        let conn = Connection::open(&chrome_db).unwrap();
        let ts = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_000 * 1_000_000;
        // Even when >= 20 older ASCII URL rows match SQL LIKE, a newer accented title must still
        // be discovered and ranked #1.
        let mut sql = String::from(
            "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);",
        );
        for i in 1..=20i64 {
            let old_ts = ts - (i + 1) * 100_000_000;
            sql.push_str(&format!(
                "INSERT INTO urls VALUES ({i}, 'https://blog.example.com/relatorio-mensal-{i}', 'Archive {i}', 0, 1, {old_ts});"
            ));
        }
        sql.push_str(&format!(
            "INSERT INTO urls VALUES (99, 'https://erp.example.com/dashboard', 'Relatório Mensal', 0, 1, {ts});"
        ));
        conn.execute_batch(&sql).unwrap();

        let hits = query_browser_text_with_budget(
            &chrome_db,
            Engine::Chromium,
            "relatorio mensal",
            0,
            8,
            SEARCH_BUDGET,
            || false,
        )
        .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].title, "Relatório Mensal");

        // Firefox bookmark whose moz_places row has hidden = 1 (HTTP 301/302 redirect) must still appear.
        let ff_db = fixture.0.join("places.sqlite");
        let ff = Connection::open(&ff_db).unwrap();
        let ff_ts = 1_760_000_000 * 1_000_000i64;
        ff.execute_batch(&format!(
            "CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_date INTEGER);
             CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER, title TEXT, dateAdded INTEGER, lastModified INTEGER);
             INSERT INTO moz_places VALUES (1, 'https://mail.example.com/', 'Mail', 1, 1, {ff_ts});
             INSERT INTO moz_bookmarks VALUES (1, 1, 1, 'Company Mail', {ff_ts}, {ff_ts});"
        ))
        .unwrap();
        let bm_hits = query_browser_text_with_budget(
            &ff_db,
            Engine::Firefox,
            "company mail",
            0,
            8,
            SEARCH_BUDGET,
            || false,
        )
        .unwrap();
        assert_eq!(bm_hits.len(), 1);
        assert_eq!(bm_hits[0].url, "https://mail.example.com/");
    }
}
