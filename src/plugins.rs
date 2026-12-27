//! Native Spotlight plugins (`org.freedesktop.Spotlight.Plugin1` over D-Bus),
//! GNOME SearchProvider2 integration, VS Code recents, and legacy user JSON plugins.

use crate::files::MediaKind;
use crate::query::{Action, Entry, Kind, QueryMode, Scored};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};
use url::Url;
use zbus::zvariant::OwnedValue;

const MAX_PLUGIN_JSON_BYTES: u64 = 64 * 1024;
const MAX_VSCODE_JSON_BYTES: u64 = 2 * 1024 * 1024;
const SEARCH_PROVIDER_TIMEOUT_MS: u64 = 300;
const DEFAULT_PLUGIN_TIMEOUT_MS: u64 = 250;
const MIN_PLUGIN_TIMEOUT_MS: u64 = 50;
const MAX_PLUGIN_TIMEOUT_MS: u64 = 1500;
const DEFAULT_PLUGIN_MAX_RESULTS: u32 = 6;
const MAX_PLUGIN_RESULTS_CAP: u32 = 20;
const DEFAULT_PLUGIN_CACHE_TTL_MS: u64 = 3000;
const MAX_PLUGIN_CACHE_TTL_MS: u64 = 30_000;
const MAX_PLUGIN_CACHE_ENTRIES: usize = 64;
const ACTIVATE_TIMEOUT_MS: u64 = 600;
const SPAWN_COOLDOWN: Duration = Duration::from_secs(5);
pub const SPOTLIGHT_PLUGIN_INTERFACE: &str = "org.freedesktop.Spotlight.Plugin1";

#[derive(Clone, Debug)]
pub struct SearchProviderSpec {
    pub desktop_id: String,
    pub bus_name: String,
    pub object_path: String,
    pub icon: String,
}

#[derive(Clone, Debug)]
pub struct UserPluginSpec {
    pub name: String,
    pub prefix: String,
    pub command: String,
    pub icon: String,
}

#[derive(Clone, Debug)]
pub struct PluginHit {
    pub plugin_id: String,
    pub title: String,
    pub detail: String,
    pub icon: String,
    pub provider_bus: String,
    pub object_path: String,
    pub result_id: String,
    pub kind_tag: String,
    pub score: i32,
    pub actions: Vec<(String, String)>,
    pub action: Action,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub exec: Option<String>,
    pub dbus_name: String,
    pub object_path: String,
    pub categories: Vec<String>,
    pub prefixes: Vec<String>,
    pub min_query_length: usize,
    pub priority: i32,
    pub timeout_ms: u64,
    pub max_results: u32,
    pub enabled: bool,
    pub autostart: bool,
    pub token_env: Option<String>,
    pub cache_ttl_ms: u64,
}

#[derive(Clone, Debug, Default)]
struct PluginHealth {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    in_flight: bool,
    last_spawn_attempt: Option<Instant>,
}

#[derive(Clone, Debug)]
struct CachedPluginEntry {
    stored_at: Instant,
    hits: Vec<PluginHit>,
}

type PluginCacheKey = (String, QueryMode, String);
type PluginCacheMap = HashMap<PluginCacheKey, CachedPluginEntry>;

#[derive(Clone, Debug, Default)]
pub struct PluginRegistry {
    manifests: Arc<RwLock<Vec<PluginManifest>>>,
    disabled_ids: Arc<RwLock<HashSet<String>>>,
    health: Arc<Mutex<HashMap<String, PluginHealth>>>,
    cache: Arc<Mutex<PluginCacheMap>>,
}

impl PluginRegistry {
    pub fn load() -> Self {
        Self::from_manifests(load_native_plugins())
    }

    pub fn from_manifests(manifests: Vec<PluginManifest>) -> Self {
        Self {
            manifests: Arc::new(RwLock::new(manifests)),
            disabled_ids: Arc::new(RwLock::new(HashSet::new())),
            health: Arc::new(Mutex::new(HashMap::new())),
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn set_disabled_plugins(&self, disabled: &BTreeSet<String>) {
        {
            let mut guard = self.disabled_ids.write().unwrap_or_else(|e| e.into_inner());
            *guard = disabled.iter().cloned().collect();
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|(id, _, _), _| !disabled.contains(id));
        }
    }

    fn is_ui_enabled(&self, id: &str) -> bool {
        !self
            .disabled_ids
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    pub fn snapshot_manifests(&self) -> Vec<PluginManifest> {
        self.manifests
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn reload(&self) {
        let fresh = load_native_plugins();
        let active_ids: HashSet<String> = fresh.iter().map(|m| m.id.clone()).collect();
        {
            let mut guard = self.manifests.write().unwrap_or_else(|e| e.into_inner());
            *guard = fresh;
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
        if let Ok(mut health) = self.health.lock() {
            health.retain(|id, _| active_ids.contains(id));
        }
    }

    pub fn clear(&self) {
        {
            let mut guard = self.manifests.write().unwrap_or_else(|e| e.into_inner());
            guard.clear();
        }
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }

    pub fn is_empty(&self) -> bool {
        self.manifests
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    pub fn has_matching_query(&self, raw_query: &str, mode: QueryMode) -> bool {
        let guard = self.manifests.read().unwrap_or_else(|e| e.into_inner());
        let disabled = self.disabled_ids.read().unwrap_or_else(|e| e.into_inner());
        guard.iter().any(|m| {
            m.enabled
                && !disabled.contains(&m.id)
                && effective_query_for_manifest(m, raw_query, mode).is_some()
        })
    }

    pub fn warm_autostart_plugins(&self) {
        let disabled = self
            .disabled_ids
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let autostart: Vec<PluginManifest> = self
            .snapshot_manifests()
            .into_iter()
            .filter(|m| {
                m.enabled
                    && !disabled.contains(&m.id)
                    && m.autostart
                    && m.exec.is_some()
                    && token_ready(m)
            })
            .collect();
        if autostart.is_empty() {
            return;
        }
        let health = self.health.clone();
        std::thread::spawn(move || {
            let active = session_connection_with_timeout(Duration::from_millis(500))
                .map(|c| list_active_bus_names(&c))
                .unwrap_or_default();
            for manifest in autostart {
                if !active.contains(manifest.dbus_name.as_str()) {
                    maybe_spawn_plugin(&manifest, &health);
                }
            }
        });
    }
}

pub fn plugin_manifest_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .map(|v| std::env::split_paths(&v).collect::<Vec<_>>())
        .unwrap_or_else(|| vec![PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")]);
    // System dirs first (lowest precedence), user dir last (highest precedence).
    for dir in data_dirs.into_iter().rev() {
        if dir.is_absolute() {
            dirs.push(dir.join("spotlight/plugins"));
        }
    }
    let user_data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".local/share"))
        });
    if let Some(dir) = user_data {
        dirs.push(dir.join("spotlight/plugins"));
    }
    dirs
}

pub fn derive_object_path(dbus_name: &str) -> String {
    let sanitized: String = dbus_name
        .split('.')
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            seg.chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/");
    if sanitized.is_empty() {
        "/org/freedesktop/Spotlight/Plugin1".to_string()
    } else {
        format!("/{sanitized}")
    }
}

fn is_valid_bus_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.contains('.')
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_valid_object_path(path: &str) -> bool {
    path.starts_with('/')
        && (path == "/"
            || (!path.ends_with('/')
                && !path.contains("//")
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_'))))
}

fn validate_exec(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\n') {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn parse_plugin_manifest(raw: &str) -> Option<PluginManifest> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    let id = obj.get("id")?.as_str()?.trim();
    let name = obj.get("name")?.as_str()?.trim();
    let dbus_name = obj.get("dbus_name")?.as_str()?.trim();
    if id.is_empty() || name.is_empty() || !is_valid_bus_name(dbus_name) {
        return None;
    }
    let object_path = obj
        .get("object_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| derive_object_path(dbus_name));
    if !is_valid_object_path(&object_path) {
        return None;
    }
    let exec = match obj.get("exec") {
        Some(Value::String(s)) => Some(validate_exec(s)?),
        Some(Value::Null) | None => None,
        _ => return None,
    };
    let categories = obj
        .get("categories")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_ascii_lowercase()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let prefixes = obj
        .get("prefixes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim_start().to_string()))
                .filter(|s| !s.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    let min_query_length = obj
        .get("min_query_length")
        .and_then(|v| v.as_u64())
        .unwrap_or(2)
        .min(32) as usize;
    let priority = obj
        .get("priority")
        .and_then(|v| v.as_i64())
        .unwrap_or(50)
        .clamp(0, 100) as i32;
    let timeout_ms = obj
        .get("timeout_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_PLUGIN_TIMEOUT_MS)
        .clamp(MIN_PLUGIN_TIMEOUT_MS, MAX_PLUGIN_TIMEOUT_MS);
    let max_results = obj
        .get("max_results")
        .and_then(|v| v.as_u64())
        .unwrap_or(u64::from(DEFAULT_PLUGIN_MAX_RESULTS))
        .clamp(1, u64::from(MAX_PLUGIN_RESULTS_CAP)) as u32;
    let enabled = obj
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let autostart = obj
        .get("autostart")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let token_env = obj
        .get("token_env")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let cache_ttl_ms = obj
        .get("cache_ttl_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_PLUGIN_CACHE_TTL_MS)
        .min(MAX_PLUGIN_CACHE_TTL_MS);

    Some(PluginManifest {
        id: id.to_string(),
        name: name.to_string(),
        exec,
        dbus_name: dbus_name.to_string(),
        object_path,
        categories,
        prefixes,
        min_query_length,
        priority,
        timeout_ms,
        max_results,
        enabled,
        autostart,
        token_env,
        cache_ttl_ms,
    })
}

pub fn load_native_plugins() -> Vec<PluginManifest> {
    load_native_plugins_from_dirs(&plugin_manifest_dirs())
}

pub fn load_native_plugins_from_dirs(dirs: &[PathBuf]) -> Vec<PluginManifest> {
    let mut by_id: HashMap<String, PluginManifest> = HashMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(bytes) = crate::indexer::read_regular_file_bounded(&path, MAX_PLUGIN_JSON_BYTES)
            else {
                continue;
            };
            let Ok(raw) = String::from_utf8(bytes) else {
                continue;
            };
            if let Some(manifest) = parse_plugin_manifest(&raw) {
                by_id.insert(manifest.id.clone(), manifest);
            }
        }
    }
    let mut out: Vec<PluginManifest> = by_id.into_values().filter(|m| m.enabled).collect();
    out.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
    out
}

fn token_ready(manifest: &PluginManifest) -> bool {
    match &manifest.token_env {
        Some(var) => std::env::var_os(var).is_some_and(|v| !v.is_empty()),
        None => true,
    }
}

fn has_command_category(manifest: &PluginManifest) -> bool {
    manifest
        .categories
        .iter()
        .any(|c| matches!(c.as_str(), "commands" | "command" | "terminal" | "shell"))
}

fn strip_plugin_prefix<'a>(trimmed: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = trimmed.strip_prefix(prefix)?;
    // If prefix ends with an alphanumeric character (e.g. "obs" or "gh" without trailing space),
    // require a word/whitespace boundary so "obs" never hijacks "obsidian" and "gh" never hijacks "ghostty".
    let ends_alnum = prefix
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if ends_alnum && !rest.is_empty() && !rest.starts_with(|c: char| c.is_whitespace() || c == ':')
    {
        return None;
    }
    Some(rest)
}

fn parse_exec_argv(raw: &str) -> Option<(String, Vec<String>)> {
    let argv = glib::shell_parse_argv(raw).ok()?;
    let mut iter = argv.into_iter().map(|s| s.to_string_lossy().into_owned());
    let mut bin = iter.next()?;
    if let Some(rest) = bin.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            bin = home.join(rest).to_string_lossy().into_owned();
        }
    }
    Some((bin, iter.collect()))
}

pub fn effective_query_for_manifest<'a>(
    manifest: &PluginManifest,
    raw_query: &'a str,
    mode: QueryMode,
) -> Option<(&'a str, bool)> {
    let trimmed = raw_query.trim();
    for prefix in &manifest.prefixes {
        if let Some(rest) = strip_plugin_prefix(trimmed, prefix.as_str()) {
            let rest_trimmed = rest.trim();
            if rest_trimmed.chars().count() >= manifest.min_query_length
                || (manifest.min_query_length <= 1 && !rest.is_empty())
            {
                return Some((rest_trimmed, true));
            }
            return None;
        }
    }

    match mode {
        QueryMode::Shell => {
            if !has_command_category(manifest) {
                return None;
            }
            let body = trimmed.strip_prefix('!').unwrap_or(trimmed).trim();
            if body.is_empty() && manifest.min_query_length <= 1 {
                Some(("", true))
            } else if body.chars().count() >= manifest.min_query_length {
                Some((body, true))
            } else {
                None
            }
        }
        QueryMode::Command => {
            if !has_command_category(manifest) {
                return None;
            }
            let body = trimmed.strip_prefix('>').unwrap_or(trimmed).trim();
            (body.chars().count() >= manifest.min_query_length).then_some((body, false))
        }
        QueryMode::All => {
            (trimmed.chars().count() >= manifest.min_query_length).then_some((trimmed, false))
        }
        QueryMode::Files
        | QueryMode::Apps
        | QueryMode::Calc
        | QueryMode::Tags
        | QueryMode::Clipboard
        | QueryMode::Emoji
        | QueryMode::Snippets
        | QueryMode::Ai
        | QueryMode::Windows
        | QueryMode::Browser
        | QueryMode::Buffer => None,
    }
}

fn list_active_bus_names(conn: &zbus::blocking::Connection) -> HashSet<String> {
    let inner = conn.inner().clone();
    block_on_timeout(
        async move {
            let dbus = zbus::fdo::DBusProxy::new(&inner).await.ok()?;
            let names = dbus.list_names().await.ok()?;
            Some(names.into_iter().map(|n| n.to_string()).collect())
        },
        Duration::from_millis(250),
    )
    .flatten()
    .unwrap_or_default()
}

fn maybe_spawn_plugin(manifest: &PluginManifest, health: &Arc<Mutex<HashMap<String, PluginHealth>>>) {
    let Some(exec) = &manifest.exec else {
        return;
    };
    let now = Instant::now();
    {
        let mut guard = health.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(manifest.id.clone()).or_default();
        if entry
            .last_spawn_attempt
            .is_some_and(|prev| now.duration_since(prev) < SPAWN_COOLDOWN)
        {
            return;
        }
        entry.last_spawn_attempt = Some(now);
    }

    let Some((bin, args)) = parse_exec_argv(exec) else {
        return;
    };
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = crate::actions::spawn_reaped(cmd);
}

fn backoff_duration(consecutive_failures: u32) -> Option<Duration> {
    if consecutive_failures < 3 {
        return None;
    }
    let exp = (consecutive_failures - 3).min(4);
    Some(Duration::from_secs((2u64 << exp).min(30)))
}

struct InFlightGuard {
    id: String,
    health: Arc<Mutex<HashMap<String, PluginHealth>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.health.lock() {
            if let Some(entry) = guard.get_mut(&self.id) {
                entry.in_flight = false;
            }
        }
    }
}

pub fn compute_plugin_score(
    plugin_score: Option<i32>,
    priority: i32,
    query: &str,
    title: &str,
    mode: QueryMode,
    prefix_triggered: bool,
) -> i32 {
    let q = query.trim().to_lowercase();
    let t = title.trim().to_lowercase();

    let base = match plugin_score {
        Some(raw) => (raw.clamp(0, 1000) * 3) / 4,
        None => {
            if !q.is_empty() && t == q {
                750
            } else if !q.is_empty() && t.starts_with(&q) {
                620
            } else if !q.is_empty() && t.contains(&q) {
                440
            } else {
                350
            }
        }
    };

    let exact_bonus = if !q.is_empty() && t == q {
        150
    } else if !q.is_empty() && t.starts_with(&q) {
        70
    } else {
        0
    };

    let mode_bonus = match mode {
        QueryMode::Shell => 400,
        QueryMode::Command => 350,
        _ if prefix_triggered => 280,
        _ => 0,
    };

    base + priority.clamp(0, 100) + exact_bonus + mode_bonus
}

fn value_as_string(val: &OwnedValue) -> Option<String> {
    val.downcast_ref::<&str>()
        .ok()
        .map(ToString::to_string)
}

fn value_as_i32(val: &OwnedValue) -> Option<i32> {
    if let Ok(v) = val.downcast_ref::<i32>() {
        return Some(v);
    }
    if let Ok(v) = val.downcast_ref::<u32>() {
        return i32::try_from(v).ok();
    }
    if let Ok(v) = val.downcast_ref::<i64>() {
        return i32::try_from(v).ok();
    }
    None
}

fn value_as_actions(val: &OwnedValue) -> Vec<(String, String)> {
    let Ok(cloned) = val.try_clone() else {
        return Vec::new();
    };
    let Ok(map) = HashMap::<String, String>::try_from(cloned) else {
        return Vec::new();
    };
    let mut pairs: Vec<(String, String)> = map
        .into_iter()
        .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty() && !k.contains('\0'))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

fn parse_plugin_dbus_items(
    manifest: &PluginManifest,
    effective_query: &str,
    mode: QueryMode,
    prefix_triggered: bool,
    items: Vec<HashMap<String, OwnedValue>>,
) -> Vec<PluginHit> {
    let mut hits = Vec::new();
    for item in items.into_iter().take(manifest.max_results as usize) {
        let Some(id) = item.get("id").and_then(value_as_string) else {
            continue;
        };
        let Some(title) = item.get("title").and_then(value_as_string) else {
            continue;
        };
        if id.trim().is_empty() || title.trim().is_empty() || id.contains('\0') {
            continue;
        }
        let subtitle = item
            .get("subtitle")
            .and_then(value_as_string)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| manifest.name.clone());
        let icon = item
            .get("icon")
            .and_then(value_as_string)
            .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
            .unwrap_or_else(|| "application-x-executable".to_string());
        let kind_tag = item
            .get("kind")
            .and_then(value_as_string)
            .unwrap_or_default();
        let raw_score = item.get("score").and_then(value_as_i32);
        let actions = item
            .get("actions")
            .map(value_as_actions)
            .unwrap_or_default();
        let target = format!(
            "{}\0{}\0{}\0",
            manifest.dbus_name, manifest.object_path, id
        );
        let score = compute_plugin_score(
            raw_score,
            manifest.priority,
            effective_query,
            &title,
            mode,
            prefix_triggered,
        );

        hits.push(PluginHit {
            plugin_id: manifest.id.clone(),
            title,
            detail: subtitle,
            icon,
            provider_bus: manifest.dbus_name.clone(),
            object_path: manifest.object_path.clone(),
            result_id: id,
            kind_tag,
            score,
            actions,
            action: Action::PluginActivate,
            target,
        });
    }
    hits
}

pub fn block_on_timeout<F: std::future::Future>(
    fut: F,
    timeout: Duration,
) -> Option<F::Output> {
    struct ParkSignal {
        notified: Mutex<bool>,
        cond: Condvar,
    }
    impl std::task::Wake for ParkSignal {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            let mut guard = self.notified.lock().unwrap_or_else(|e| e.into_inner());
            *guard = true;
            self.cond.notify_one();
        }
    }

    let deadline = Instant::now() + timeout;
    let signal = Arc::new(ParkSignal {
        notified: Mutex::new(false),
        cond: Condvar::new(),
    });
    let waker = std::task::Waker::from(signal.clone());
    let mut cx = std::task::Context::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);

    loop {
        if let std::task::Poll::Ready(val) = fut.as_mut().poll(&mut cx) {
            return Some(val);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let rem = deadline.saturating_duration_since(now);
        let mut guard = signal.notified.lock().unwrap_or_else(|e| e.into_inner());
        if !*guard {
            let (g, _) = signal
                .cond
                .wait_timeout(guard, rem)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        *guard = false;
    }
}

pub async fn bare_proxy<'a>(
    conn: &'a zbus::Connection,
    dest: &'a str,
    path: &'a str,
    iface: &'a str,
) -> Option<zbus::Proxy<'a>> {
    zbus::proxy::Builder::<zbus::Proxy<'a>>::new(conn)
        .destination(dest)
        .ok()?
        .path(path)
        .ok()?
        .interface(iface)
        .ok()?
        .cache_properties(zbus::CacheProperties::No)
        .build()
        .await
        .ok()
}

pub fn session_connection_with_timeout(timeout: Duration) -> Option<zbus::blocking::Connection> {
    block_on_timeout(zbus::Connection::session(), timeout)?
        .ok()
        .map(zbus::blocking::Connection::from)
}

pub fn query_native_plugins(
    registry: &PluginRegistry,
    raw_query: &str,
    mode: QueryMode,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> Vec<PluginHit> {
    query_native_plugins_with_retry(registry, raw_query, mode, generation, wanted).0
}

pub fn query_native_plugins_with_retry(
    registry: &PluginRegistry,
    raw_query: &str,
    mode: QueryMode,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> (Vec<PluginHit>, bool) {
    if registry.is_empty() || generation.load(Ordering::Relaxed) != wanted {
        return (Vec::new(), false);
    }
    let Some(conn) = session_connection_with_timeout(Duration::from_millis(MAX_PLUGIN_TIMEOUT_MS + 150))
    else {
        return (Vec::new(), false);
    };
    query_native_plugins_with_retry_on_connection(registry, &conn, raw_query, mode, generation, wanted)
}

pub fn query_native_plugins_on_connection(
    registry: &PluginRegistry,
    conn: &zbus::blocking::Connection,
    raw_query: &str,
    mode: QueryMode,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> Vec<PluginHit> {
    query_native_plugins_with_retry_on_connection(registry, conn, raw_query, mode, generation, wanted).0
}

pub fn query_native_plugins_with_retry_on_connection(
    registry: &PluginRegistry,
    conn: &zbus::blocking::Connection,
    raw_query: &str,
    mode: QueryMode,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> (Vec<PluginHit>, bool) {
    let manifests = registry.snapshot_manifests();
    if manifests.is_empty() || generation.load(Ordering::Relaxed) != wanted {
        return (Vec::new(), false);
    }

    let now = Instant::now();
    let mut cached_hits = Vec::new();
    let mut to_query = Vec::new();

    for manifest in manifests {
        if generation.load(Ordering::Relaxed) != wanted {
            return (Vec::new(), false);
        }
        if !manifest.enabled || !registry.is_ui_enabled(&manifest.id) || !token_ready(&manifest) {
            continue;
        }
        let Some((effective_query, prefix_triggered)) =
            effective_query_for_manifest(&manifest, raw_query, mode)
        else {
            continue;
        };
        if manifest.cache_ttl_ms > 0 {
            let ttl = Duration::from_millis(manifest.cache_ttl_ms);
            let key = (manifest.id.clone(), mode, effective_query.to_string());
            let mut cache = registry.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get(&key) {
                if now.duration_since(entry.stored_at) <= ttl {
                    cached_hits.extend(entry.hits.clone());
                    continue;
                }
                cache.remove(&key);
            }
        }
        to_query.push((manifest, effective_query.to_string(), prefix_triggered));
    }

    if to_query.is_empty() {
        return (cached_hits, false);
    }

    let active_names = list_active_bus_names(conn);

    struct Dispatched {
        deadline: Instant,
        cache_key: Option<(String, QueryMode, String)>,
    }

    let (tx, rx) = mpsc::channel::<(String, Result<Vec<PluginHit>, ()>)>();
    let mut dispatched: HashMap<String, Dispatched> = HashMap::new();
    let mut needs_retry = false;

    for (manifest, query_owned, prefix_triggered) in to_query {
        if generation.load(Ordering::Relaxed) != wanted {
            return (Vec::new(), false);
        }

        // When `manifest.exec.is_none()`, proceed directly so D-Bus service activation works.
        if !active_names.contains(manifest.dbus_name.as_str()) && manifest.exec.is_some() {
            maybe_spawn_plugin(&manifest, &registry.health);
            // Wait briefly (up to 120ms) for a cold-spawned plugin to claim its bus name so
            // the very first query succeeds instead of dropping silently.
            let mut became_ready = false;
            if let Ok(bn) = zbus::names::BusName::try_from(manifest.dbus_name.as_str()) {
                let bn_owned = bn.to_owned();
                for _ in 0..6 {
                    if generation.load(Ordering::Relaxed) != wanted {
                        return (Vec::new(), false);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                    let inner = conn.inner().clone();
                    let name_arg = bn_owned.clone();
                    let owned = block_on_timeout(
                        async move {
                            let dbus = zbus::fdo::DBusProxy::new(&inner).await.ok()?;
                            dbus.name_has_owner(name_arg).await.ok()
                        },
                        Duration::from_millis(200),
                    )
                    .flatten()
                    .unwrap_or(false);
                    if owned {
                        became_ready = true;
                        break;
                    }
                }
            }
            if !became_ready {
                needs_retry = true;
                continue;
            }
        }

        let (allowed, was_in_flight) = {
            let mut guard = registry.health.lock().unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(manifest.id.clone()).or_default();
            let cooling = entry
                .cooldown_until
                .is_some_and(|until| now < until);
            if entry.in_flight {
                (false, !cooling)
            } else if cooling {
                (false, false)
            } else {
                entry.in_flight = true;
                (true, false)
            }
        };
        if !allowed {
            if was_in_flight {
                needs_retry = true;
            }
            continue;
        }

        let deadline = now + Duration::from_millis(manifest.timeout_ms);
        let cache_key = (manifest.cache_ttl_ms > 0)
            .then(|| (manifest.id.clone(), mode, query_owned.clone()));
        dispatched.insert(
            manifest.id.clone(),
            Dispatched {
                deadline,
                cache_key,
            },
        );

        let conn_clone = conn.clone();
        let manifest_clone = manifest;
        let health_clone = registry.health.clone();
        let tx_clone = tx.clone();

        std::thread::spawn(move || {
            let _guard = InFlightGuard {
                id: manifest_clone.id.clone(),
                health: health_clone,
            };
            let timeout = Duration::from_millis(manifest_clone.timeout_ms);
            let inner = conn_clone.inner().clone();
            let bus = manifest_clone.dbus_name.clone();
            let path = manifest_clone.object_path.clone();
            let query_arg = query_owned.clone();
            let max_results = manifest_clone.max_results;
            let call_res = match block_on_timeout(
                async move {
                    let proxy = bare_proxy(
                        &inner,
                        bus.as_str(),
                        path.as_str(),
                        SPOTLIGHT_PLUGIN_INTERFACE,
                    )
                    .await
                    .ok_or(())?;
                    proxy
                        .call::<_, _, Vec<HashMap<String, OwnedValue>>>(
                            "Search",
                            &(query_arg.as_str(), max_results),
                        )
                        .await
                        .map_err(|_| ())
                },
                timeout,
            ) {
                Some(Ok(items)) => Ok(parse_plugin_dbus_items(
                    &manifest_clone,
                    &query_owned,
                    mode,
                    prefix_triggered,
                    items,
                )),
                _ => Err(()),
            };
            let _ = tx_clone.send((manifest_clone.id, call_res));
        });
    }
    drop(tx);

    if dispatched.is_empty() {
        return (cached_hits, needs_retry);
    }

    let global_deadline = dispatched
        .values()
        .map(|d| d.deadline)
        .max()
        .unwrap_or(now);

    let mut all_hits = cached_hits;
    let mut pending: HashSet<String> = dispatched.keys().cloned().collect();

    while !pending.is_empty() {
        if generation.load(Ordering::Relaxed) != wanted {
            return (Vec::new(), false);
        }
        let now = Instant::now();
        if now >= global_deadline {
            break;
        }
        let wait = global_deadline.saturating_duration_since(now);
        match rx.recv_timeout(wait) {
            Ok((id, res)) => {
                pending.remove(&id);
                let finished_at = Instant::now();
                let meta = dispatched.get(&id);
                let on_time = meta.is_some_and(|d| finished_at <= d.deadline);
                let cache_key = meta.and_then(|d| d.cache_key.clone());
                let mut guard = registry.health.lock().unwrap_or_else(|e| e.into_inner());
                let entry = guard.entry(id).or_default();
                match res {
                    Ok(hits) if on_time => {
                        entry.consecutive_failures = 0;
                        entry.cooldown_until = None;
                        if let Some(key) = cache_key {
                            let mut cache = registry.cache.lock().unwrap_or_else(|e| e.into_inner());
                            if cache.len() >= MAX_PLUGIN_CACHE_ENTRIES {
                                if let Some(oldest) = cache
                                    .iter()
                                    .min_by_key(|(_, v)| v.stored_at)
                                    .map(|(k, _)| k.clone())
                                {
                                    cache.remove(&oldest);
                                }
                            }
                            cache.insert(
                                key,
                                CachedPluginEntry {
                                    stored_at: finished_at,
                                    hits: hits.clone(),
                                },
                            );
                        }
                        all_hits.extend(hits);
                    }
                    _ => {
                        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                        entry.cooldown_until =
                            backoff_duration(entry.consecutive_failures).map(|d| finished_at + d);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                break;
            }
        }
    }

    if !pending.is_empty() {
        let timed_out_at = Instant::now();
        let mut guard = registry.health.lock().unwrap_or_else(|e| e.into_inner());
        for id in pending {
            let entry = guard.entry(id).or_default();
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            entry.cooldown_until =
                backoff_duration(entry.consecutive_failures).map(|d| timed_out_at + d);
        }
    }

    (all_hits, needs_retry)
}

pub fn merge_plugin_hits(results: &mut Vec<Scored>, hits: &[PluginHit], limit: usize) {
    if hits.is_empty() {
        return;
    }
    let mut seen: HashSet<(Action, String)> = results
        .iter()
        .map(|s| (s.entry.action, s.entry.target.clone()))
        .collect();
    for (idx, hit) in hits.iter().enumerate() {
        if seen.insert((hit.action, hit.target.clone())) {
            results.push(hit_to_scored(hit, idx));
        }
    }
    crate::query::sort_and_limit_to(results, limit);
}

pub fn activate_native_plugin(payload: &str) -> bool {
    let Some(conn) = session_connection_with_timeout(Duration::from_millis(ACTIVATE_TIMEOUT_MS + 100))
    else {
        return false;
    };
    activate_native_plugin_on_connection(&conn, payload)
}

pub fn activate_native_plugin_on_connection(
    conn: &zbus::blocking::Connection,
    payload: &str,
) -> bool {
    let mut parts = payload.splitn(4, '\0');
    let (Some(bus), Some(path), Some(id), Some(action)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !is_valid_bus_name(bus) || !is_valid_object_path(path) || id.is_empty() {
        return false;
    }
    let inner = conn.inner().clone();
    let bus = bus.to_string();
    let path = path.to_string();
    let id = id.to_string();
    let action = action.to_string();
    block_on_timeout(
        async move {
            let proxy = bare_proxy(
                &inner,
                bus.as_str(),
                path.as_str(),
                SPOTLIGHT_PLUGIN_INTERFACE,
            )
            .await?;
            proxy
                .call::<_, _, bool>("Activate", &(id.as_str(), action.as_str()))
                .await
                .ok()
        },
        Duration::from_millis(ACTIVATE_TIMEOUT_MS),
    )
    .flatten()
    .unwrap_or(false)
}

pub fn discover_search_providers() -> Vec<SearchProviderSpec> {
    let mut dirs = Vec::new();
    let mut seen_dirs = HashSet::new();
    let mut push_dir = |p: PathBuf| {
        if seen_dirs.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        push_dir(data_home.join("gnome-shell/search-providers"));
    } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        push_dir(home.join(".local/share/gnome-shell/search-providers"));
        push_dir(home.join(".local/share/flatpak/exports/share/gnome-shell/search-providers"));
    }
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .unwrap_or_else(|| std::ffi::OsString::from("/usr/local/share:/usr/share"));
    for dir in std::env::split_paths(&data_dirs).filter(|p| p.is_absolute()) {
        push_dir(dir.join("gnome-shell/search-providers"));
    }
    push_dir(PathBuf::from("/var/lib/flatpak/exports/share/gnome-shell/search-providers"));

    let mut providers = Vec::new();
    let mut seen_bus = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("ini") {
                continue;
            }
            let Ok(bytes) = crate::indexer::read_regular_file_bounded(&path, MAX_PLUGIN_JSON_BYTES)
            else {
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            if let Some(spec) = parse_provider_ini(&text) {
                // Skip providers Spotlight already handles natively & faster.
                if matches!(
                    spec.desktop_id.as_str(),
                    "org.gnome.Nautilus.desktop"
                        | "org.gnome.Calculator.desktop"
                        | "org.gnome.Settings.desktop"
                        | "gnome-control-center.desktop"
                        | "org.gnome.Software.desktop"
                ) {
                    continue;
                }
                if seen_bus.insert(spec.bus_name.clone()) {
                    providers.push(spec);
                }
            }
        }
    }
    providers
}

pub fn parse_provider_ini(text: &str) -> Option<SearchProviderSpec> {
    let mut desktop_id = String::new();
    let mut bus_name = String::new();
    let mut object_path = String::new();
    let mut icon = String::new();
    let mut version = String::new();
    let mut in_section = false;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_section = line == "[Shell Search Provider]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "DesktopId" => desktop_id = v.trim().to_string(),
                "BusName" => bus_name = v.trim().to_string(),
                "ObjectPath" => object_path = v.trim().to_string(),
                "Icon" => icon = v.trim().to_string(),
                "Version" => version = v.trim().to_string(),
                _ => {}
            }
        }
    }

    if !is_valid_bus_name(&bus_name)
        || !is_valid_object_path(&object_path)
        || (!version.is_empty() && version != "2")
    {
        return None;
    }
    if icon.is_empty() {
        icon = desktop_id
            .strip_suffix(".desktop")
            .unwrap_or("application-x-executable")
            .to_lowercase();
    }
    Some(SearchProviderSpec {
        desktop_id,
        bus_name,
        object_path,
        icon,
    })
}

static SEARCH_PROVIDER_IN_FLIGHT: std::sync::OnceLock<Mutex<HashSet<String>>> =
    std::sync::OnceLock::new();

struct SearchProviderGuard(String);
impl Drop for SearchProviderGuard {
    fn drop(&mut self) {
        if let Some(lock) = SEARCH_PROVIDER_IN_FLIGHT.get() {
            if let Ok(mut set) = lock.lock() {
                set.remove(&self.0);
            }
        }
    }
}

pub fn query_search_providers(
    providers: &[SearchProviderSpec],
    query: &str,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> Vec<PluginHit> {
    let Some(conn) =
        session_connection_with_timeout(Duration::from_millis(SEARCH_PROVIDER_TIMEOUT_MS + 150))
    else {
        return Vec::new();
    };
    query_search_providers_on_connection(&conn, providers, query, generation, wanted)
}

pub fn query_search_providers_on_connection(
    conn: &zbus::blocking::Connection,
    providers: &[SearchProviderSpec],
    query: &str,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> Vec<PluginHit> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() || query.chars().count() < 2 {
        return Vec::new();
    }
    // Query only providers already active on the session bus so typing never cold-starts heavy apps.
    let active_names = list_active_bus_names(conn);

    let in_flight_lock = SEARCH_PROVIDER_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    let (tx, rx) = mpsc::channel::<Vec<PluginHit>>();
    let mut pending = 0usize;
    let deadline = Instant::now() + Duration::from_millis(SEARCH_PROVIDER_TIMEOUT_MS);

    // Fan out up to 6 active providers in parallel under ONE shared deadline.
    for provider in providers.iter().take(6) {
        if generation.load(Ordering::Relaxed) != wanted {
            return Vec::new();
        }
        if !active_names.contains(provider.bus_name.as_str()) {
            continue;
        }
        {
            let mut set = in_flight_lock.lock().unwrap_or_else(|e| e.into_inner());
            if !set.insert(provider.bus_name.clone()) {
                continue;
            }
        }
        let inner = conn.inner().clone();
        let prov = provider.clone();
        let terms_owned: Vec<String> = terms.iter().map(|s| (*s).to_string()).collect();
        let query_owned = query.to_string();
        let tx_clone = tx.clone();
        pending += 1;

        std::thread::spawn(move || {
            let _guard = SearchProviderGuard(prov.bus_name.clone());
            let mut local_hits = Vec::new();
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = tx_clone.send(local_hits);
                return;
            }
            let bus = prov.bus_name.clone();
            let path = prov.object_path.clone();
            let metas_opt = block_on_timeout(
                async move {
                    let proxy = bare_proxy(
                        &inner,
                        bus.as_str(),
                        path.as_str(),
                        "org.gnome.Shell.SearchProvider2",
                    )
                    .await?;
                    let term_refs: Vec<&str> = terms_owned.iter().map(String::as_str).collect();
                    let ids: Vec<String> = proxy
                        .call("GetInitialResultSet", &(term_refs,))
                        .await
                        .ok()?;
                    if ids.is_empty() {
                        return Some(Vec::new());
                    }
                    let top_ids: Vec<&str> = ids.iter().take(3).map(String::as_str).collect();
                    let metas: Vec<HashMap<String, OwnedValue>> = proxy
                        .call("GetResultMetas", &(top_ids,))
                        .await
                        .ok()?;
                    Some(metas)
                },
                remaining,
            )
            .flatten();
            let Some(metas) = metas_opt else {
                let _ = tx_clone.send(local_hits);
                return;
            };
            let mut hits_for_rank = 0usize;
            for meta in metas {
                let Some(id) = meta
                    .get("id")
                    .and_then(|v| v.downcast_ref::<String>().ok())
                else {
                    continue;
                };
                let Some(name) = meta
                    .get("name")
                    .and_then(|v| v.downcast_ref::<String>().ok())
                else {
                    continue;
                };
                let description = meta
                    .get("description")
                    .and_then(|v| v.downcast_ref::<String>().ok())
                    .unwrap_or_default();
                let gicon = meta
                    .get("gicon")
                    .and_then(|v| v.downcast_ref::<String>().ok())
                    .filter(|s| !s.is_empty() && !s.contains(' '))
                    .unwrap_or_else(|| prov.icon.clone());

                local_hits.push(PluginHit {
                    plugin_id: prov.desktop_id.clone(),
                    title: name,
                    detail: if description.is_empty() {
                        prov.desktop_id
                            .strip_suffix(".desktop")
                            .unwrap_or(&prov.bus_name)
                            .to_string()
                    } else {
                        description
                    },
                    icon: gicon,
                    provider_bus: prov.bus_name.clone(),
                    object_path: prov.object_path.clone(),
                    result_id: id.clone(),
                    kind_tag: "search-provider".to_string(),
                    score: 480 - hits_for_rank as i32,
                    actions: Vec::new(),
                    action: Action::SearchProviderActivate,
                    target: format!(
                        "{}\0{}\0{}\0{}",
                        prov.bus_name, prov.object_path, id, query_owned
                    ),
                });
                hits_for_rank += 1;
            }
            let _ = tx_clone.send(local_hits);
        });
    }
    drop(tx);

    let mut hits = Vec::new();
    while pending > 0 {
        if generation.load(Ordering::Relaxed) != wanted {
            return Vec::new();
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match rx.recv_timeout(left) {
            Ok(local) => {
                pending -= 1;
                hits.extend(local);
            }
            Err(_) => break,
        }
    }
    hits
}

pub fn activate_search_provider(payload: &str) -> bool {
    let mut parts = payload.splitn(4, '\0');
    let (Some(bus), Some(path), Some(id), Some(query)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !is_valid_bus_name(bus) || !is_valid_object_path(path) || id.is_empty() {
        return false;
    }
    let Some(conn) = session_connection_with_timeout(Duration::from_millis(ACTIVATE_TIMEOUT_MS + 100))
    else {
        return false;
    };
    let inner = conn.inner().clone();
    let bus = bus.to_string();
    let path = path.to_string();
    let id = id.to_string();
    let terms_owned: Vec<String> = query.split_whitespace().map(str::to_string).collect();
    block_on_timeout(
        async move {
            let proxy = bare_proxy(
                &inner,
                bus.as_str(),
                path.as_str(),
                "org.gnome.Shell.SearchProvider2",
            )
            .await?;
            let term_refs: Vec<&str> = terms_owned.iter().map(String::as_str).collect();
            proxy
                .call::<_, _, ()>("ActivateResult", &(id.as_str(), term_refs, 0u32))
                .await
                .ok()
                .map(|()| true)
        },
        Duration::from_millis(ACTIVATE_TIMEOUT_MS),
    )
    .flatten()
    .unwrap_or(false)
}

fn read_vscode_uris_from_sqlite(db_path: &Path) -> Option<Vec<String>> {
    let meta = fs::symlink_metadata(db_path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(80));
    let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;");
    let raw = conn
        .query_row(
            "SELECT substr(value, 1, 2097152) FROM ItemTable WHERE key = 'history.recentlyOpenedPathsList'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()?;
    let json: Value = serde_json::from_str(&raw).ok()?;
    let entries = json.get("entries")?.as_array()?;
    Some(
        entries
            .iter()
            .take(20)
            .filter_map(|item| {
                item.get("folderUri")
                    .or_else(|| item.get("fileUri"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .collect(),
    )
}

fn read_vscode_uris_from_storage_json(storage_path: &Path) -> Option<Vec<String>> {
    let bytes = crate::indexer::read_regular_file_bounded(storage_path, MAX_VSCODE_JSON_BYTES).ok()?;
    let raw = String::from_utf8(bytes).ok()?;
    let json: Value = serde_json::from_str(&raw).ok()?;
    let mut uris = Vec::new();
    if let Some(arr) = json
        .pointer("/openedPathsList/entries")
        .and_then(Value::as_array)
    {
        for item in arr.iter().take(20) {
            if let Some(u) = item
                .get("folderUri")
                .or_else(|| item.get("fileUri"))
                .and_then(Value::as_str)
            {
                uris.push(u.to_string());
            }
        }
    }
    if uris.is_empty() {
        if let Some(obj) = json
            .pointer("/profileAssociations/workspaces")
            .and_then(Value::as_object)
        {
            for k in obj.keys().take(20) {
                uris.push(k.clone());
            }
        }
    }
    (!uris.is_empty()).then_some(uris)
}

/// Read recent VS Code / Insiders / Code - OSS / VSCodium / Cursor workspaces directly
/// from SQLite `state.vscdb` (read-only) with `storage.json` fallback when locked.
pub fn load_vscode_recents() -> Vec<Entry> {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".config"))
        });
    let Some(config_dir) = config_dir else {
        return Vec::new();
    };

    let editors = [
        ("Code", "VS Code", "visual-studio-code", "code.desktop"),
        (
            "Code - Insiders",
            "VS Code Insiders",
            "visual-studio-code-insiders",
            "code-insiders.desktop",
        ),
        ("Code - OSS", "Code - OSS", "visual-studio-code", "code-oss.desktop"),
        ("VSCodium", "VSCodium", "vscodium", "codium.desktop"),
        ("Cursor", "Cursor", "cursor", "cursor.desktop"),
    ];
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for (dir_name, app_label, icon, desktop_id) in editors {
        let storage_dir = config_dir.join(dir_name).join("User/globalStorage");
        let uris = read_vscode_uris_from_sqlite(&storage_dir.join("state.vscdb"))
            .or_else(|| read_vscode_uris_from_storage_json(&storage_dir.join("storage.json")));
        let Some(uris) = uris else {
            continue;
        };
        let has_desktop = gio::DesktopAppInfo::new(desktop_id).is_some();
        for uri in uris.into_iter().take(20) {
            let Ok(parsed) = Url::parse(&uri) else {
                continue;
            };
            if parsed.scheme() != "file" {
                continue;
            }
            let Ok(fs_path) = parsed.to_file_path() else {
                continue;
            };
            if !fs_path.exists() {
                continue;
            }
            let path_str = fs_path.to_string_lossy().into_owned();
            if !seen.insert(path_str.clone()) {
                continue;
            }
            let title = fs_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path_str.clone());
            let (action, target) = if has_desktop {
                (Action::OpenWith, format!("{desktop_id}\0{path_str}"))
            } else {
                (Action::OpenPath, path_str.clone())
            };
            out.push(Entry {
                title,
                keywords: format!("vscode project workspace {app_label}"),
                detail: format!("{app_label} · {path_str}"),
                icon: icon.to_string(),
                kind: Kind::Plugin,
                action,
                target,
                directory: fs_path.is_dir(),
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
    }
    out
}

/// Discover user-defined JSON plugins in `~/.config/spotlight/plugins/*.json`.
pub fn load_user_plugins() -> Vec<UserPluginSpec> {
    let dir = glib::user_config_dir().join("spotlight/plugins");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut plugins = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = crate::indexer::read_regular_file_bounded(&path, MAX_PLUGIN_JSON_BYTES)
        else {
            continue;
        };
        let Ok(raw) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let (Some(name), Some(prefix), Some(command)) = (
            val.get("name").and_then(|v| v.as_str()),
            val.get("prefix").and_then(|v| v.as_str()),
            val.get("command").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        if prefix.trim().is_empty() || command.trim().is_empty() {
            continue;
        }
        let icon = val
            .get("icon")
            .and_then(|v| v.as_str())
            .unwrap_or("application-x-executable")
            .to_string();
        plugins.push(UserPluginSpec {
            name: name.to_string(),
            prefix: prefix.trim_start().to_string(),
            command: command.to_string(),
            icon,
        });
    }
    plugins
}

pub fn query_user_plugins(
    plugins: &[UserPluginSpec],
    raw_query: &str,
    generation: &Arc<AtomicU64>,
    wanted: u64,
) -> Vec<PluginHit> {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() || generation.load(Ordering::Relaxed) != wanted {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for plugin in plugins {
        if generation.load(Ordering::Relaxed) != wanted {
            return Vec::new();
        }
        let Some(rest) = strip_plugin_prefix(trimmed, &plugin.prefix) else {
            continue;
        };
        for scored in run_user_plugin(plugin, rest.trim()) {
            hits.push(PluginHit {
                plugin_id: format!("user:{}", plugin.name),
                title: scored.entry.title,
                detail: scored.entry.detail,
                icon: scored.entry.icon,
                provider_bus: String::new(),
                object_path: String::new(),
                result_id: String::new(),
                kind_tag: "user-plugin".to_string(),
                score: scored.score,
                actions: Vec::new(),
                action: scored.entry.action,
                target: scored.entry.target,
            });
        }
    }
    hits
}

pub fn run_user_plugin(plugin: &UserPluginSpec, arg: &str) -> Vec<Scored> {
    const USER_PLUGIN_TIMEOUT: Duration = Duration::from_millis(400);
    const MAX_USER_PLUGIN_STDOUT: u64 = 256 * 1024;

    let Some((bin, args)) = parse_exec_argv(&plugin.command) else {
        return Vec::new();
    };
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    let Ok(mut child) = cmd.spawn() else {
        return Vec::new();
    };
    let Some(mut stdout_pipe) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Vec::new();
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout_pipe)
            .take(MAX_USER_PLUGIN_STDOUT)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });

    let kill_pg = |c: &mut std::process::Child| {
        let pgid = c.id() as libc::pid_t;
        if pgid > 1 {
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = c.kill();
        let _ = c.wait();
    };

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if started.elapsed() >= USER_PLUGIN_TIMEOUT {
                    kill_pg(&mut child);
                    return Vec::new();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                kill_pg(&mut child);
                return Vec::new();
            }
        }
    };
    let stdout = rx
        .recv_timeout(Duration::from_millis(150))
        .unwrap_or_default();
    if !status.is_some_and(|s| s.success()) {
        return Vec::new();
    }
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&stdout) else {
        return Vec::new();
    };
    items
        .into_iter()
        .take(crate::query::RESULT_LIMIT)
        .enumerate()
        .filter_map(|(idx, item)| {
            let title = item.get("title")?.as_str()?.to_string();
            let detail = item
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or(&plugin.name)
                .to_string();
            let target = item.get("target")?.as_str()?.to_string();
            let action = match item.get("action").and_then(|v| v.as_str()) {
                Some("copy") => Action::Copy,
                Some("open_path") => Action::OpenPath,
                Some("open_url") | None => {
                    let lower = target.to_ascii_lowercase();
                    if (!lower.starts_with("https://") && !lower.starts_with("http://"))
                        || target.chars().any(|c| c.is_control() || c.is_whitespace())
                    {
                        return None;
                    }
                    Action::OpenUrl
                }
                Some(_) => return None,
            };
            Some(Scored {
                entry: Entry {
                    title,
                    keywords: String::new(),
                    detail,
                    icon: item
                        .get("icon")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&plugin.icon)
                        .to_string(),
                    kind: Kind::Plugin,
                    action,
                    target,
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
                score: 1850 - idx as i32,
            })
        })
        .collect()
}

pub fn hit_to_scored(hit: &PluginHit, rank: usize) -> Scored {
    let score = if hit.score > 0 {
        hit.score
    } else {
        480 - rank as i32
    };
    Scored {
        entry: Entry {
            title: hit.title.clone(),
            keywords: String::new(),
            detail: hit.detail.clone(),
            icon: hit.icon.clone(),
            kind: Kind::Plugin,
            action: hit.action,
            target: hit.target.clone(),
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: hit.actions.clone(),
            preview_text: None,
            color_rgba: None,
            pinned: false,
        },
        score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gnome_search_provider_ini() {
        let ini = "[Shell Search Provider]\nDesktopId=org.gnome.Calendar.desktop\nBusName=org.gnome.Calendar\nObjectPath=/org/gnome/Calendar/SearchProvider\nVersion=2\nIcon=gnome-calendar\n";
        let spec = parse_provider_ini(ini).unwrap();
        assert_eq!(spec.bus_name, "org.gnome.Calendar");
        assert_eq!(spec.object_path, "/org/gnome/Calendar/SearchProvider");
        assert_eq!(spec.icon, "gnome-calendar");
    }

    #[test]
    fn parses_manifest_and_derives_object_path() {
        let raw = r#"{
            "id": "org.spotlight.shell",
            "name": "Shell",
            "exec": "spotlight-shell-plugin",
            "dbus_name": "org.spotlight.Shell",
            "categories": ["commands", "terminal"],
            "min_query_length": 1,
            "priority": 60
        }"#;
        let m = parse_plugin_manifest(raw).unwrap();
        assert_eq!(m.id, "org.spotlight.shell");
        assert_eq!(m.object_path, "/org/spotlight/Shell");
        assert_eq!(m.min_query_length, 1);
        assert_eq!(m.priority, 60);
        assert_eq!(m.timeout_ms, DEFAULT_PLUGIN_TIMEOUT_MS);
        assert!(m.enabled);
    }

    #[test]
    fn rejects_invalid_manifest_and_respects_user_override() {
        let bad = r#"{"id": "x", "name": "Bad", "dbus_name": "invalid name"}"#;
        assert!(parse_plugin_manifest(bad).is_none());

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("spotlight-plugintest-{nanos}"));
        let sys_dir = tmp.join("sys");
        let usr_dir = tmp.join("usr");
        fs::create_dir_all(&sys_dir).unwrap();
        fs::create_dir_all(&usr_dir).unwrap();

        fs::write(
            sys_dir.join("obsidian.json"),
            r#"{"id":"org.obsidian.spotlight","name":"Obsidian","dbus_name":"org.obsidian.Spotlight","priority":45}"#,
        )
        .unwrap();
        fs::write(
            sys_dir.join("shell.json"),
            r#"{"id":"org.spotlight.shell","name":"Shell","dbus_name":"org.spotlight.Shell","priority":60}"#,
        )
        .unwrap();
        // User disables Obsidian and raises Shell priority.
        fs::write(
            usr_dir.join("obsidian.json"),
            r#"{"id":"org.obsidian.spotlight","name":"Obsidian","dbus_name":"org.obsidian.Spotlight","enabled":false}"#,
        )
        .unwrap();
        fs::write(
            usr_dir.join("shell.json"),
            r#"{"id":"org.spotlight.shell","name":"Shell","dbus_name":"org.spotlight.Shell","priority":80}"#,
        )
        .unwrap();

        let loaded = load_native_plugins_from_dirs(&[sys_dir, usr_dir]);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "org.spotlight.shell");
        assert_eq!(loaded[0].priority, 80);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn deterministic_score_and_merge_respects_limit() {
        let high_plugin = PluginHit {
            plugin_id: "org.obsidian.spotlight".into(),
            title: "Roadmap".into(),
            detail: "Obsidian · Notes".into(),
            icon: "obsidian".into(),
            provider_bus: "org.obsidian.Spotlight".into(),
            object_path: "/org/obsidian/Spotlight".into(),
            result_id: "notes/roadmap.md".into(),
            kind_tag: "note".into(),
            score: compute_plugin_score(Some(950), 50, "roadmap", "Roadmap", QueryMode::All, false),
            actions: vec![("open".into(), "Abrir nota".into())],
            action: Action::PluginActivate,
            target: "org.obsidian.Spotlight\0/org/obsidian/Spotlight\0notes/roadmap.md\0open".into(),
        };
        let mut results = vec![Scored {
            entry: Entry {
                title: "roadmap-old.txt".into(),
                keywords: String::new(),
                detail: "/tmp/roadmap-old.txt".into(),
                icon: "text-x-generic".into(),
                kind: Kind::File,
                action: Action::OpenPath,
                target: "/tmp/roadmap-old.txt".into(),
                directory: false,
                last_visit_unix_seconds: None,
                history_browser_id: None,
                media: MediaKind::Document,
                dimensions: None,
                file_size: None,
                plugin_actions: Vec::new(),
                preview_text: None,
                color_rgba: None,
                pinned: false,
            },
            score: 820,
        }];
        merge_plugin_hits(&mut results, &[high_plugin], 8);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].entry.kind, Kind::Plugin);
        assert_eq!(results[0].entry.title, "Roadmap");
        assert!(results[0].score > results[1].score);
    }

    #[test]
    fn routes_queries_by_mode_and_prefixes() {
        let shell = parse_plugin_manifest(
            r#"{"id":"shell","name":"Shell","dbus_name":"org.spotlight.Shell","categories":["commands"],"min_query_length":1}"#,
        )
        .unwrap();
        let obsidian = parse_plugin_manifest(
            r#"{"id":"obs","name":"Obsidian","dbus_name":"org.obsidian.Spotlight","categories":["notes"],"prefixes":["obs "],"min_query_length":2}"#,
        )
        .unwrap();

        assert_eq!(
            effective_query_for_manifest(&shell, "!deploy", QueryMode::Shell),
            Some(("deploy", true))
        );
        assert_eq!(
            effective_query_for_manifest(&obsidian, "!deploy", QueryMode::Shell),
            None
        );
        assert_eq!(
            effective_query_for_manifest(&obsidian, "obs roadmap", QueryMode::All),
            Some(("roadmap", true))
        );
        // Trailing-space prefix "obs " must NOT hijack "obsidian".
        assert_eq!(
            effective_query_for_manifest(&obsidian, "obsidian", QueryMode::All),
            Some(("obsidian", false))
        );
        // Even an unspaced alphanumeric prefix "gh" must NOT hijack "ghostty".
        let gh = parse_plugin_manifest(
            r#"{"id":"gh","name":"GitHub","dbus_name":"org.gh.Spotlight","prefixes":["gh"],"min_query_length":1}"#,
        )
        .unwrap();
        assert_eq!(
            effective_query_for_manifest(&gh, "ghostty", QueryMode::All),
            Some(("ghostty", false))
        );
        assert_eq!(
            effective_query_for_manifest(&gh, "gh rust", QueryMode::All),
            Some(("rust", true))
        );
        assert_eq!(
            effective_query_for_manifest(&obsidian, "a", QueryMode::All),
            None
        );
    }

    #[test]
    fn backoff_escalates_and_caps_after_three_failures() {
        assert_eq!(backoff_duration(0), None);
        assert_eq!(backoff_duration(1), None);
        assert_eq!(backoff_duration(2), None);
        assert_eq!(backoff_duration(3), Some(Duration::from_secs(2)));
        assert_eq!(backoff_duration(4), Some(Duration::from_secs(4)));
        assert_eq!(backoff_duration(5), Some(Duration::from_secs(8)));
        assert_eq!(backoff_duration(10), Some(Duration::from_secs(30)));
    }

    #[test]
    fn block_on_timeout_cancels_pending_and_resolves_ready() {
        assert_eq!(
            block_on_timeout(std::future::ready(42u32), Duration::from_millis(50)),
            Some(42u32)
        );
        let start = Instant::now();
        let res = block_on_timeout(std::future::pending::<u32>(), Duration::from_millis(30));
        assert_eq!(res, None);
        assert!(start.elapsed() < Duration::from_millis(250));
    }
}
