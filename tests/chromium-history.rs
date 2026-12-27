use rusqlite::Connection;
use spotlight::history::{self, HistoryError};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const CHROMIUM_UNIX_EPOCH_MICROS: i64 = 11_644_473_600_000_000;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvSandbox {
    root: PathBuf,
    prev: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvSandbox {
    fn new(tag: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "spotlight-chromium-native-{tag}-{}-{unique}",
            std::process::id()
        ));
        let runtime = root.join("runtime");
        let config = root.join("config");
        DirBuilder::new().recursive(true).mode(0o700).create(&runtime).unwrap();
        fs::create_dir_all(&config).unwrap();

        let vars = [
            ("HOME", root.as_os_str()),
            ("XDG_CONFIG_HOME", config.as_os_str()),
            ("CHROME_CONFIG_HOME", config.as_os_str()),
            ("XDG_RUNTIME_DIR", runtime.as_os_str()),
        ];
        let mut prev = Vec::new();
        for (k, v) in vars {
            prev.push((k, std::env::var_os(k)));
            std::env::set_var(k, v);
        }
        Self { root, prev }
    }

    fn config(&self) -> PathBuf {
        self.root.join("config")
    }

    fn runtime(&self) -> PathBuf {
        self.root.join("runtime")
    }
}

impl Drop for EnvSandbox {
    fn drop(&mut self) {
        history::purge_ephemeral_snapshots();
        for (k, v) in self.prev.drain(..) {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn open_exclusively_locked_chromium_profile_reads_live_history_and_bookmarks_without_extension() {
    let _guard = ENV_LOCK.lock().unwrap();
    let sandbox = EnvSandbox::new("live-lock");
    let chrome_root = sandbox.config().join("google-chrome");
    let profile = chrome_root.join("Default");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        chrome_root.join("Local State"),
        r#"{"profile":{"last_used":"Default"}}"#,
    )
    .unwrap();

    let t_old = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_000 * 1_000_000;
    let t_new = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_120 * 1_000_000;
    let t_bm = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_240 * 1_000_000;

    let db_path = profile.join("History");
    let writer = Connection::open(&db_path).unwrap();
    writer
        .execute_batch(&format!(
            "PRAGMA locking_mode = EXCLUSIVE;
            PRAGMA journal_mode = DELETE;
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls VALUES
              (1, 'https://demo.test/old', 'Old Visit', 0, 1, {t_old}),
              (2, 'https://other.test/ignored', 'demo.test in title only', 0, 1, {t_new}),
              (3, 'https://demo.test/new', 'New Visit', 0, 2, {t_new});
            BEGIN EXCLUSIVE;
            INSERT INTO urls VALUES (4, 'https://demo.test/uncommitted', 'Dirty', 0, 1, {});",
            t_bm + 60_000_000
        ))
        .unwrap();

    fs::write(
        profile.join("Bookmarks"),
        format!(
            r#"{{
              "roots": {{
                "bookmark_bar": {{
                  "type": "folder",
                  "children": [
                    {{"type":"url","name":"Demo Bookmark","url":"https://demo.test/bookmark","date_added":"{t_bm}"}}
                  ]
                }}
              }}
            }}"#
        ),
    )
    .unwrap();

    // Domain query succeeds while Chrome holds EXCLUSIVE lock + hot journal.
    let domain_hits =
        history::search_cancellable("google-chrome.desktop", "demo.test", 0, 8, || false).unwrap();
    let paths: Vec<_> = domain_hits
        .iter()
        .map(|entry| url::Url::parse(&entry.url).unwrap().path().to_string())
        .collect();
    assert_eq!(paths, vec!["/bookmark", "/new", "/old"]);
    assert!(domain_hits
        .iter()
        .all(|e| e.last_visit_unix_seconds.is_some()));

    // Free-text Browser mode finds title & bookmark entries while still locked.
    let text_hits = history::search_browser_cancellable(
        "google-chrome.desktop",
        "demo bookmark",
        0,
        8,
        || false,
    )
    .unwrap();
    assert_eq!(text_hits.len(), 1);
    assert_eq!(text_hits[0].url, "https://demo.test/bookmark");

    // Purge ephemeral RAM snapshots (invoked when Spotlight hides) and verify zero leaks.
    history::purge_ephemeral_snapshots();
    let snap_root = sandbox.runtime().join("spotlight-browser");
    assert!(
        !snap_root.exists(),
        "snapshot directory must be removed after purge"
    );
}

#[test]
fn ambiguous_and_guest_chromium_profiles_fail_closed_without_extension() {
    let _guard = ENV_LOCK.lock().unwrap();
    let sandbox = EnvSandbox::new("profiles");
    let chrome_root = sandbox.config().join("google-chrome");
    for name in ["Default", "Profile 1"] {
        let dir = chrome_root.join(name);
        fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join("History")).unwrap();
        let ts = CHROMIUM_UNIX_EPOCH_MICROS + 1_760_000_000 * 1_000_000;
        conn.execute_batch(&format!(
            "CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, hidden INTEGER, visit_count INTEGER, last_visit_time INTEGER);
             INSERT INTO urls VALUES (1, 'https://demo.test/{}', '{}', 0, 1, {ts});",
            name.replace(' ', "-"),
            name
        ))
        .unwrap();
    }

    // Without Local State, two profiles are ambiguous -> ProfileUnavailable.
    assert_eq!(
        history::search_cancellable("google-chrome.desktop", "demo.test", 0, 8, || false),
        Err(HistoryError::ProfileUnavailable)
    );

    // With Local State selecting Profile 1, only Profile 1 is read.
    fs::write(
        chrome_root.join("Local State"),
        r#"{"profile":{"last_used":"Profile 1"}}"#,
    )
    .unwrap();
    let hits =
        history::search_cancellable("google-chrome.desktop", "demo.test", 0, 8, || false).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Profile 1");

    // Guest Profile is strictly refused.
    fs::write(
        chrome_root.join("Local State"),
        r#"{"profile":{"last_used":"Guest Profile"}}"#,
    )
    .unwrap();
    assert_eq!(
        history::search_cancellable("google-chrome.desktop", "demo.test", 0, 8, || false),
        Err(HistoryError::ProfileUnavailable)
    );
}
