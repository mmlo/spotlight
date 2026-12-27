use spotlight::plugins::{
    activate_native_plugin_on_connection, merge_plugin_hits, parse_plugin_manifest,
    query_native_plugins_on_connection, PluginRegistry,
};
use spotlight::{Action, Kind, QueryMode};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::blocking::connection::Builder;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

struct PrivateBus {
    child: Child,
    address: String,
}

impl PrivateBus {
    fn start() -> Option<Self> {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--print-address=1", "--nopidfile"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let address = line.trim().to_string();
        if address.is_empty() {
            let _ = child.kill();
            return None;
        }
        Some(Self { child, address })
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct FastPlugin {
    activated: Arc<Mutex<Vec<(String, String)>>>,
    search_calls: Arc<AtomicUsize>,
}

#[interface(name = "org.freedesktop.Spotlight.Plugin1")]
impl FastPlugin {
    fn search(&self, query: &str, limit: u32) -> Vec<HashMap<String, OwnedValue>> {
        self.search_calls.fetch_add(1, Ordering::SeqCst);
        let mut item = HashMap::new();
        item.insert(
            "id".to_string(),
            OwnedValue::try_from(Value::from("note-1")).unwrap(),
        );
        item.insert(
            "title".to_string(),
            OwnedValue::try_from(Value::from(format!("Note matching {query}"))).unwrap(),
        );
        item.insert(
            "subtitle".to_string(),
            OwnedValue::try_from(Value::from(format!("limit={limit}"))).unwrap(),
        );
        item.insert(
            "icon".to_string(),
            OwnedValue::try_from(Value::from("text-x-generic")).unwrap(),
        );
        item.insert("score".to_string(), OwnedValue::from(900i32));
        item.insert(
            "kind".to_string(),
            OwnedValue::try_from(Value::from("note")).unwrap(),
        );
        let mut actions = HashMap::new();
        actions.insert("open".to_string(), "Abrir nota".to_string());
        actions.insert("copy".to_string(), "Copiar link".to_string());
        item.insert("actions".to_string(), OwnedValue::from(actions));
        vec![item]
    }

    fn activate(&self, id: &str, action: &str) -> bool {
        self.activated
            .lock()
            .unwrap()
            .push((id.to_string(), action.to_string()));
        true
    }
}

struct SlowPlugin {
    calls: Arc<AtomicUsize>,
}

#[interface(name = "org.freedesktop.Spotlight.Plugin1")]
impl SlowPlugin {
    fn search(&self, _query: &str, _limit: u32) -> Vec<HashMap<String, OwnedValue>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(350));
        Vec::new()
    }

    fn activate(&self, _id: &str, _action: &str) -> bool {
        false
    }
}

#[test]
fn native_plugin_dbus_search_timeout_backoff_and_activate() {
    let Some(bus) = PrivateBus::start() else {
        // Environment without dbus-daemon; skip gracefully.
        return;
    };

    let activated = Arc::new(Mutex::new(Vec::new()));
    let fast_calls = Arc::new(AtomicUsize::new(0));
    let slow_calls = Arc::new(AtomicUsize::new(0));

    let fast_conn = Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();
    fast_conn
        .object_server()
        .at(
            "/org/test/FastPlugin",
            FastPlugin {
                activated: activated.clone(),
                search_calls: fast_calls.clone(),
            },
        )
        .unwrap();
    fast_conn.request_name("org.test.FastPlugin").unwrap();

    let slow_conn = Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();
    slow_conn
        .object_server()
        .at(
            "/org/test/SlowPlugin",
            SlowPlugin {
                calls: slow_calls.clone(),
            },
        )
        .unwrap();
    slow_conn.request_name("org.test.SlowPlugin").unwrap();

    let fast_manifest = parse_plugin_manifest(
        r#"{
            "id": "org.test.fast",
            "name": "Fast",
            "dbus_name": "org.test.FastPlugin",
            "categories": ["notes"],
            "min_query_length": 2,
            "priority": 60,
            "timeout_ms": 150
        }"#,
    )
    .unwrap();
    let slow_manifest = parse_plugin_manifest(
        r#"{
            "id": "org.test.slow",
            "name": "Slow",
            "dbus_name": "org.test.SlowPlugin",
            "categories": ["notes"],
            "min_query_length": 2,
            "priority": 40,
            "timeout_ms": 60
        }"#,
    )
    .unwrap();

    let registry = PluginRegistry::from_manifests(vec![fast_manifest, slow_manifest]);
    let client_conn = Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();
    let gen = Arc::new(AtomicU64::new(1));

    // Query 1: FastPlugin responds, SlowPlugin times out around 60ms without blocking FastPlugin.
    let started = Instant::now();
    let hits = query_native_plugins_on_connection(
        &registry,
        &client_conn,
        "roadmap",
        QueryMode::All,
        &gen,
        1,
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(250),
        "slow plugin delayed query too long: {elapsed:?}"
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Note matching roadmap");
    assert_eq!(hits[0].actions.len(), 2);

    // Merge into Scored list and verify deterministic fields.
    let mut merged = Vec::new();
    merge_plugin_hits(&mut merged, &hits, 8);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].entry.kind, Kind::Plugin);
    assert_eq!(merged[0].entry.action, Action::PluginActivate);
    assert_eq!(merged[0].entry.plugin_actions.len(), 2);

    // Activate default action ("") via D-Bus.
    assert!(activate_native_plugin_on_connection(
        &client_conn,
        &merged[0].entry.target
    ));
    // Activate explicit contextual action ("copy") via D-Bus.
    let copy_actions = spotlight::actions::contextual_actions(&merged[0].entry, "copiar");
    assert_eq!(copy_actions.len(), 1);
    assert!(activate_native_plugin_on_connection(
        &client_conn,
        &copy_actions[0].entry.target
    ));
    assert_eq!(
        activated.lock().unwrap().as_slice(),
        &[
            ("note-1".to_string(), "".to_string()),
            ("note-1".to_string(), "copy".to_string()),
        ]
    );

    // Wait for SlowPlugin's first in-flight call to unwind, then trigger 2 more timeouts -> backoff.
    std::thread::sleep(Duration::from_millis(380));
    for _ in 0..2 {
        let _ = query_native_plugins_on_connection(
            &registry,
            &client_conn,
            "roadmap",
            QueryMode::All,
            &gen,
            1,
        );
        std::thread::sleep(Duration::from_millis(380));
    }
    let calls_before_backoff = slow_calls.load(Ordering::SeqCst);
    assert_eq!(calls_before_backoff, 3);

    // 4th query should skip SlowPlugin due to backoff cooldown!
    let hits = query_native_plugins_on_connection(
        &registry,
        &client_conn,
        "roadmap",
        QueryMode::All,
        &gen,
        1,
    );
    assert_eq!(hits.len(), 1);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(slow_calls.load(Ordering::SeqCst), calls_before_backoff);
    // Repeated identical query ("roadmap") served FastPlugin from TTL cache (1 D-Bus call total).
    assert_eq!(fast_calls.load(Ordering::SeqCst), 1);

    // Distinct query misses cache and invokes FastPlugin again.
    let hits = query_native_plugins_on_connection(
        &registry,
        &client_conn,
        "sprint",
        QueryMode::All,
        &gen,
        1,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Note matching sprint");
    assert_eq!(fast_calls.load(Ordering::SeqCst), 2);

    registry.clear();
    assert!(registry.is_empty());
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn shell_plugin_binary_serves_toml_commands_over_dbus() {
    let Some(bus) = PrivateBus::start() else {
        return;
    };

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_guard = TempDirGuard(std::env::temp_dir().join(format!("spotlight-shell-e2e-{nanos}")));
    let tmp = &tmp_guard.0;
    let commands_dir = tmp.join("spotlight/commands");
    std::fs::create_dir_all(&commands_dir).unwrap();
    std::fs::write(
        commands_dir.join("hello.toml"),
        "name = \"Hello Test\"\ndescription = \"Prints greeting\"\ncommand = \"echo hi > /dev/null\"\nterminal = false\n",
    )
    .unwrap();
    std::fs::write(
        tmp.join(".bashrc"),
        "alias demoalias='echo alias-ok > /dev/null'\n",
    )
    .unwrap();

    let _plugin_proc = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_spotlight-shell-plugin"))
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .env("HOME", tmp)
            .env("XDG_DATA_HOME", tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn spotlight-shell-plugin"),
    );

    let client_conn = Builder::address(bus.address.as_str())
        .unwrap()
        .build()
        .unwrap();

    // Wait up to 2s for plugin to register org.spotlight.Shell on the private bus.
    let mut ready = false;
    for _ in 0..40 {
        if let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&client_conn) {
            if dbus
                .list_names()
                .map(|names| names.iter().any(|n| n.as_str() == "org.spotlight.Shell"))
                .unwrap_or(false)
            {
                ready = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "spotlight-shell-plugin did not acquire bus name");

    let shell_manifest = parse_plugin_manifest(
        r#"{
            "id": "org.spotlight.shell",
            "name": "Shell",
            "dbus_name": "org.spotlight.Shell",
            "categories": ["commands", "terminal"],
            "min_query_length": 1,
            "priority": 60
        }"#,
    )
    .unwrap();
    let registry = PluginRegistry::from_manifests(vec![shell_manifest]);
    let gen = Arc::new(AtomicU64::new(1));

    let hits = query_native_plugins_on_connection(
        &registry,
        &client_conn,
        "!hello",
        QueryMode::Shell,
        &gen,
        1,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Hello Test");
    assert_eq!(hits[0].detail, "Prints greeting");
    assert!(activate_native_plugin_on_connection(
        &client_conn,
        &hits[0].target
    ));

    // Also verify alias from .bashrc is returned over D-Bus.
    let alias_hits = query_native_plugins_on_connection(
        &registry,
        &client_conn,
        "!demoalias",
        QueryMode::Shell,
        &gen,
        1,
    );
    assert_eq!(alias_hits.len(), 1);
    assert_eq!(alias_hits[0].title, "demoalias");
    assert!(alias_hits[0].detail.contains("Alias (.bashrc)"));

    // Verify UI-level disabling suppresses the plugin cleanly.
    let mut disabled = std::collections::BTreeSet::new();
    disabled.insert("org.spotlight.shell".to_string());
    registry.set_disabled_plugins(&disabled);
    assert!(!registry.has_matching_query("!hello", QueryMode::Shell));
    let suppressed = query_native_plugins_on_connection(
        &registry,
        &client_conn,
        "!hello",
        QueryMode::Shell,
        &gen,
        1,
    );
    assert!(suppressed.is_empty());
}
