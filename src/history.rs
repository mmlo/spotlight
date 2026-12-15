//! Read-only browser history search. This module must not be called for ordinary
//! launcher queries or when the user has disabled browser history.
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use url::{Host, Url};

const MAX_PAGE: usize = 121;
const MAX_OFFSET: usize = 512;
const MAX_CANDIDATES: i64 = 4096;
const MAX_PREFS: u64 = 4 * 1024 * 1024;
const MAX_URL: usize = 8192;
const MAX_TITLE: usize = 256;
const CHROMIUM_UNIX_EPOCH_MICROS: i64 = 11_644_473_600_000_000;
const MAX_GLIB_UNIX_SECONDS: i64 = 253_402_300_799;
const SEARCH_BUDGET: Duration = Duration::from_secs(5);
const BUSY_WAIT: Duration = Duration::from_millis(120);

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
    use rusqlite::ErrorCode;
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Engine {
    Chromium,
    Firefox,
}

#[derive(Clone, Copy, Debug)]
struct Browser {
    engine: Engine,
    config: &'static str,
    flatpak: Option<&'static str>,
}

fn browser_for_id(id: &str) -> Option<Browser> {
    use Engine::{Chromium, Firefox};
    let (engine, config, flatpak) = match id {
        "firefox.desktop" | "firefox-esr.desktop" => (Firefox, "mozilla/firefox", None),
        "firefox_firefox.desktop" => (Firefox, "snap/firefox/common/.mozilla/firefox", None),
        "chromium_chromium.desktop" => (Chromium, "snap/chromium/common/chromium", None),
        "org.mozilla.firefox.desktop" => (Firefox, "mozilla/firefox", Some("org.mozilla.firefox")),
        "google-chrome.desktop" => (Chromium, "google-chrome", None),
        "google-chrome-for-testing.desktop" => (Chromium, "google-chrome-for-testing", None),
        "google-chrome-beta.desktop" => (Chromium, "google-chrome-beta", None),
        "google-chrome-unstable.desktop" => (Chromium, "google-chrome-unstable", None),
        "com.google.Chrome.desktop" => (Chromium, "google-chrome", Some("com.google.Chrome")),
        "chromium.desktop" | "chromium-browser.desktop" => (Chromium, "chromium", None),
        "org.chromium.Chromium.desktop" => (Chromium, "chromium", Some("org.chromium.Chromium")),
        "brave-browser.desktop" => (Chromium, "BraveSoftware/Brave-Browser", None),
        "com.brave.Browser.desktop" => (
            Chromium,
            "BraveSoftware/Brave-Browser",
            Some("com.brave.Browser"),
        ),
        "microsoft-edge.desktop" | "microsoft-edge-stable.desktop" => {
            (Chromium, "microsoft-edge", None)
        }
        "com.microsoft.Edge.desktop" => (Chromium, "microsoft-edge", Some("com.microsoft.Edge")),
        "vivaldi.desktop" | "vivaldi-stable.desktop" => (Chromium, "vivaldi", None),
        "com.vivaldi.Vivaldi.desktop" => (Chromium, "vivaldi", Some("com.vivaldi.Vivaldi")),
        "opera.desktop" => (Chromium, "opera", None),
        "com.opera.Opera.desktop" => (Chromium, "opera", Some("com.opera.Opera")),
        _ => return None,
    };
    Some(Browser {
        engine,
        config,
        flatpak,
    })
}

/// Stable identity for known browser desktop aliases. Native and sandboxed
/// installations can have different databases, so do not merge those IDs.
pub fn browser_identity(id: &str) -> Option<(&'static str, Option<&'static str>)> {
    let browser = browser_for_id(id)?;
    Some((browser.config, browser.flatpak))
}

/// Whether the selected desktop browser belongs to a known Chromium family.
pub fn is_chromium(id: &str) -> bool {
    browser_for_id(id).is_some_and(|browser| browser.engine == Engine::Chromium)
}

/// Match native messaging registrations only for native packages. Flatpak and
/// Snap need separate integration with their sandbox and are not registered.
pub(crate) fn bridge_browser(id: &str) -> Option<&'static str> {
    let browser = browser_for_id(id)?;
    (browser.engine == Engine::Chromium
        && browser.flatpak.is_none()
        && crate::history_bridge::browser_path(browser.config).is_some())
    .then_some(browser.config)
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
    let url = if query.contains("://") {
        web_url(query)?
    } else {
        if query.starts_with(['/', '\\', '?', '#']) || query.contains(['\\', '@']) {
            return None;
        }
        web_url(&format!("https://{query}"))?
    };
    fqdn(&url)
}

pub(crate) fn matches_domain(url: &Url, domain: &str) -> bool {
    fqdn(url).is_some_and(|host| {
        host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

fn read_small(path: &Path) -> Option<String> {
    // Refuse preferences redirected via symlinks or special files.
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut result = String::new();
    File::open(path)
        .ok()?
        .take(MAX_PREFS + 1)
        .read_to_string(&mut result)
        .ok()?;
    (result.len() as u64 <= MAX_PREFS).then_some(result)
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
        return db_path(root, &profile_path(root, value)?, "places.sqlite");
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
        if is_default {
            defaults.insert(path);
        }
        candidates.insert(path);
    }
    let value = only_one(if explicit_default {
        defaults
    } else {
        candidates
    })?;
    db_path(root, &profile_path(root, value)?, "places.sqlite")
}

fn firefox_roots(config: &Path, legacy: PathBuf) -> Option<PathBuf> {
    let modern = config.join("mozilla/firefox");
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
        let root = home.join(browser.config);
        return match browser.engine {
            Engine::Chromium => chrome_profile(&root),
            Engine::Firefox => firefox_profile(&root),
        };
    }
    let app = browser.flatpak.map(|id| home.join(".var/app").join(id));
    match browser.engine {
        Engine::Chromium => {
            let root = app
                .as_ref()
                .map_or_else(|| config.to_path_buf(), |app| app.join("config"));
            chrome_profile(&root.join(browser.config))
        }
        Engine::Firefox => {
            let native_legacy = home.join(".mozilla/firefox");
            let native_modern = config.join("mozilla/firefox");
            let native_present = native_legacy.join("profiles.ini").exists()
                || native_modern.join("profiles.ini").exists();
            let root = if let Some(app) = app {
                let flat_config = app.join("config");
                let flat_legacy = app.join(".mozilla/firefox");
                let flat_present = flat_legacy.join("profiles.ini").exists()
                    || flat_config.join("mozilla/firefox/profiles.ini").exists();
                // org.mozilla.firefox.desktop is also used by some native
                // packages. If both are configured, do not choose between them.
                match (native_present, flat_present) {
                    (true, false) => firefox_roots(config, native_legacy)?,
                    (false, true) => firefox_roots(&flat_config, flat_legacy)?,
                    _ => return None,
                }
            } else {
                firefox_roots(config, native_legacy)?
            };
            firefox_profile(&root)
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

fn query_db_cancellable(
    db: &Path,
    engine: Engine,
    domain: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> rusqlite::Result<Vec<HistoryEntry>> {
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
) -> rusqlite::Result<Vec<HistoryEntry>> {
    if cancelled() {
        return Ok(Vec::new());
    }
    let started = Instant::now();
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    // Busy/locked is not a slow query. Don't wait for an exclusive writer for
    // the full search budget, and never try to force a lock or recover its journal.
    conn.busy_timeout(BUSY_WAIT.min(budget))?;
    // Never spill sorted history candidates to a temporary disk file.
    conn.execute_batch(
        "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;",
    )?;
    conn.progress_handler(
        1000,
        Some(move || cancelled() || started.elapsed() >= budget),
    );
    let sql = match engine {
        Engine::Chromium => "SELECT url, title, last_visit_time FROM urls WHERE hidden=0 AND visit_count>0 AND last_visit_time>0 AND instr(lower(url), ?1)>0 ORDER BY last_visit_time DESC, id DESC LIMIT ?2",
        Engine::Firefox => "SELECT url, title, last_visit_date FROM moz_places WHERE hidden=0 AND visit_count>0 AND last_visit_date>0 AND instr(lower(url), ?1)>0 ORDER BY last_visit_date DESC, id DESC LIMIT ?2",
    };
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query(rusqlite::params![domain, MAX_CANDIDATES])?;
    let mut results = Vec::new();
    let mut visited = BTreeSet::new();
    while results.len() < limit {
        let Some(row) = rows.next()? else {
            break;
        };
        let Some(raw_url) = row.get_ref(0).ok().and_then(|value| value.as_str().ok()) else {
            continue;
        };
        let Some(url) = web_url(raw_url) else {
            continue;
        };
        if !matches_domain(&url, domain)
            || !visited.insert(url.as_str().to_owned())
            || visited.len() <= offset
        {
            continue;
        }
        let title = row
            .get_ref(1)
            .ok()
            .and_then(|value| value.as_str().ok())
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_TITLE)
            .collect();
        let last_visit_unix_seconds = row
            .get::<_, i64>(2)
            .ok()
            .and_then(|raw| visit_unix_seconds(engine, raw));
        results.push(HistoryEntry {
            url: url.into(),
            title,
            last_visit_unix_seconds,
        });
    }
    Ok(results)
}

/// Search only the default browser ID supplied by the desktop, with a bounded
/// page of visited links. No browser profile contents are retained after each
/// query. Call this off the GTK main thread.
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
    if cancelled() {
        return Ok(Vec::new());
    }
    let db = find_db(browser, &home, &config).ok_or(HistoryError::ProfileUnavailable)?;
    query_db_cancellable(
        &db,
        browser.engine,
        &domain,
        offset,
        limit.min(MAX_PAGE),
        cancelled,
    )
    .map_err(classify_db_error)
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
        writer.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls VALUES
            (1,'https://example.org/v1','First',0,1,1),
            (2,'https://www.example.org/v2','Newest',0,1,2),
            (3,'https://notexample.org', 'Other',0,1,3),
            (4,'https://wrong.test/example.org','Path only',0,1,4),
            (5,'https://example.org/no-visit','Unvisited',0,0,5),
            (6,'https://example.org/hidden','Hidden',1,1,6),
            (7,'https://www.example.org/v2','Newest duplicate',0,2,7),
            (8,'https://example.org.bad.test/','Prefix only',0,1,8);").unwrap();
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
            INSERT INTO moz_places VALUES (1,'https://example.org/','Chosen',0,1,3),(2,'https://example.org/no','Bookmark only',0,0,NULL);").unwrap();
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
    fn exclusive_lock_is_reported_then_search_recovers_after_release() {
        let fixture = Fixture::new();
        let path = fixture.0.join("History");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=DELETE;
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls VALUES (1,'https://example.org/','Fixture',0,1,1);
            BEGIN EXCLUSIVE;").unwrap();
        let blocked = query_db_cancellable(&path, Engine::Chromium, "example.org", 0, 8, || false)
            .map_err(classify_db_error);
        assert_eq!(blocked, Err(HistoryError::BrowserBusy));
        writer.execute_batch("COMMIT;").unwrap();
        let results =
            query_db_cancellable(&path, Engine::Chromium, "example.org", 0, 8, || false).unwrap();
        assert_eq!(results.len(), 1);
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
        )
        .map_err(classify_db_error);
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
        assert!(browser_for_id("unknown.desktop").is_none());
    }
}
