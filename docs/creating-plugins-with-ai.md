# Creating Spotlight Plugins (AI-Agent Ready Guide)

This guide is structured so **anyone** can build a native Spotlight plugin quickly with an **AI coding agent** (Antigravity, Claude, Cursor, Codex, etc.) without reading Spotlight's source code first.

> **How to use with an AI agent:** attach or reference this file (`docs/creating-plugins-with-ai.md`) in your prompt and use the [ready-to-use prompt template](#ready-to-use-prompt-for-ai-agents) below.

---

## 1. Architecture Overview

Every native Spotlight plugin is a **separate process** that:

1. Exposes the D-Bus interface `org.freedesktop.Spotlight.Plugin1` on the **session bus**.
2. Is discovered via a **`.json` manifest** under `$XDG_DATA_HOME/spotlight/plugins/*.json` (defaults to `~/.local/share/spotlight/plugins/*.json`) or `$XDG_DATA_DIRS/spotlight/plugins/*.json`.
3. Answers `Search` queries within a **short timeout** and executes `Activate` calls on demand.

```text
[Spotlight (GTK)] --(parallel D-Bus + timeout)--> [Your Plugin] --> Local data / API
        |                                                ^
        +-- reads ~/.local/share/spotlight/plugins/*.json+ (optional background exec)
```

Spotlight supports **hot-reload** for manifests (via `gio::FileMonitor` and when reopening the panel) and a **short-lived in-memory result cache** (default TTL `3000 ms`, configurable per plugin).

---

## 2. Official Contract (Exact Reference)

### 2.1 D-Bus Interface

- **Bus:** D-Bus **Session Bus**
- **Interface:** `org.freedesktop.Spotlight.Plugin1`
- **Object Path:** configured via `object_path` in the manifest. If omitted, Spotlight derives it automatically from `dbus_name` (for example, `org.example.Notes` -> `/org/example/Notes`).

#### Method 1: `Search`

```text
Search(query: s, limit: u) -> aa{sv}
```

- **Inputs:**
  - `query` (`s`): text typed by the user (with the mode/plugin prefix already stripped when applicable).
  - `limit` (`u`): maximum number of results requested by Spotlight.
- **Output:** array of dictionaries (`Vec<HashMap<String, Variant>>`). Supported keys per item:

| Key | D-Bus Type | Required | Description |
| :--- | :--- | :--- | :--- |
| `id` | `s` | **Yes** | Unique, stable identifier for the item (non-empty, no `\0`). |
| `title` | `s` | **Yes** | Primary title displayed in the Spotlight row. |
| `subtitle` | `s` | No | Subtitle/context (falls back to the manifest `name` if omitted). |
| `icon` | `s` | No | GTK icon theme name (e.g. `utilities-terminal`, `text-x-generic`) or image path (no `\0`). |
| `score` | `i` / `u` / `x` | No | Suggested relevance score (`0..=1000`). If omitted, Spotlight ranks by match against `title`. |
| `kind` | `s` | No | Semantic category (`"note"`, `"page"`, `"command"`, `"task"`, etc.). |
| `actions` | `a{ss}` | No | Extra contextual actions surfaced when pressing **`Tab`** (`{"key": "Friendly Label"}`). |

#### Method 2: `Activate`

```text
Activate(id: s, action: s) -> b
```

- **Inputs:**
  - `id` (`s`): the exact `id` returned by `Search`.
  - `action` (`s`):
    - `""` (empty string) when the user presses **`Enter`** directly on the row (primary/default action).
    - `"<key>"` when the user presses **`Tab`** and selects an entry from `actions (a{ss})`.
- **Output:** `true` if the action succeeded (closes the Spotlight panel), `false` otherwise.

---

### 2.2 Manifest Format (`.json`)

Save manifests to `~/.local/share/spotlight/plugins/<name>.json` (max 64 KiB). A user manifest with the same `id` **overrides** a system manifest from `/usr/share/spotlight/plugins/`.

```json
{
  "id": "org.example.myplugin",
  "name": "My Plugin",
  "exec": "/path/to/binary-or-command-in-path",
  "dbus_name": "org.example.MyPlugin",
  "object_path": "/org/example/MyPlugin",
  "categories": ["notes"],
  "prefixes": ["mp "],
  "min_query_length": 2,
  "priority": 55,
  "timeout_ms": 250,
  "max_results": 6,
  "enabled": true,
  "autostart": false,
  "token_env": "",
  "cache_ttl_ms": 3000
}
```

| Field | Required | Default | Rules & Behavior |
| :--- | :--- | :--- | :--- |
| `id` | **Yes** | -- | Unique identifier (e.g. `"org.obsidian.spotlight"`). |
| `name` | **Yes** | -- | Friendly name used as subtitle fallback. |
| `dbus_name` | **Yes** | -- | Valid D-Bus well-known name (must contain `.`, only `[A-Za-z0-9_.-]`). |
| `object_path` | No | `/<dbus_name>` | D-Bus object path starting with `/` containing only `[A-Za-z0-9_/]` (**no hyphen `-`**). |
| `exec` | No | `null` | Executable (plus static args with quoting and `~/` expansion, **no shell**). If the plugin is not on the bus when queried, Spotlight spawns `exec` in the background (5s cooldown between attempts). |
| `categories` | No | `[]` | Plugins with `"commands"`, `"command"`, `"terminal"`, or `"shell"` receive `!` and `>` queries. |
| `prefixes` | No | `[]` | Dedicated trigger prefixes (e.g. `["obs "]`). Trailing spaces are preserved; alphanumeric prefixes without a trailing space require a whitespace/`:` boundary. |
| `min_query_length` | No | `2` | Minimum characters before querying (`0..=32`). |
| `priority` | No | `50` | Deterministic ranking weight (`0..=100`). |
| `timeout_ms` | No | `250` | Per-query deadline (`50..=1500` ms). Use ~`200-300` for local data and ~`700-1000` for HTTP APIs. |
| `max_results` | No | `6` | `limit` cap sent to `Search` (`1..=20`). |
| `enabled` | No | `true` | Set `false` to disable a plugin without deleting its manifest. |
| `autostart` | No | `false` | If `true` and `exec` is set, pre-warms the plugin when Spotlight starts. |
| `token_env` | No | `null` | Required environment variable (e.g. `"NOTION_TOKEN"`). If missing/empty, the plugin is skipped cleanly without errors. |
| `cache_ttl_ms` | No | `3000` | In-memory result cache TTL in Spotlight (`0..=30000` ms). Use `0` to always query live. |

---

## 3. Mandatory Rules for AI Agents

When generating a Spotlight plugin, **always follow these rules**:

1. **Never block `Search` or `Activate`:**
   - Stay within `timeout_ms` (`< 250 ms` for local data, `< 800 ms` for network requests with an explicit HTTP timeout).
   - For large directories, bound reads (e.g. max 64 KiB per file) or keep a lightweight in-memory index refreshed by `mtime`.
   - In `Activate`, launch external processes (`xdg-open`, browser, terminal) with `spawn()` without waiting (`wait()`) for exit.
2. **Resilience and Backoff:**
   - After **3 consecutive failures/timeouts**, Spotlight places the plugin into progressive cooldown (`2s` -> `4s` -> `8s` -> `16s` -> `30s`).
   - If the backing file, vault, or token does not exist yet, return an empty list `[]` immediately instead of raising a D-Bus error or hanging.
3. **Security:**
   - **Never** pass the user's `query` into `sh -c`, `os.system`, or `eval`.
   - Validate every `id` received in `Activate(id, action)` (reject `..`, `/`, `\0`, or look up strictly in an in-memory allowlist/index).
   - Never log tokens/secrets (`token_env`) or expose them in result subtitles.
   - Never embed null bytes `\0` in `id`, `icon`, or `actions` keys.
4. **Primary Action vs. `Tab`:**
   - Treat `action == ""` in `Activate` as the primary action (open note/URL/run command).
   - Return secondary actions in `actions: a{ss}` (e.g. `{"open": "Open", "copy": "Copy URL"}`) so they appear in the `Tab` contextual menu.
5. **XDG Conventions and Portability:**
   - Respect `XDG_CONFIG_HOME` / `XDG_DATA_HOME` before falling back to `~/.config` / `~/.local/share`.
   - In manifest `exec`, prefer an absolute path or a binary installed in `~/.local/bin/`, avoiding dependence on `cd` or an interactive shell environment.

---

## 4. Ready-to-Use Prompt for AI Agents

Copy and paste the block below into your AI coding agent and fill in the `[...]` placeholders:

```markdown
I want to build a native Spotlight plugin following the exact contract in `docs/creating-plugins-with-ai.md`.

**Plugin goal:**
[Describe what the plugin searches and what happens when an item is activated]

**Details:**
- Preferred language: [Python (PyGObject) / Rust (zbus)]
- Data source: [e.g. Markdown files in ~/Obsidian, Todoist API via $TODOIST_TOKEN, bookmarks, etc.]
- Optional prefix (if any): [e.g. "todo " or none]
- Action on Enter (`action == ""`): [e.g. open URL / open file / copy text]
- Extra actions on Tab (`actions`): [e.g. copy link, reveal folder]

**Expected deliverables:**
1. Executable plugin code implementing `org.freedesktop.Spotlight.Plugin1` (`Search` and `Activate`) with `id` validation, read/timeout limits, and zero shell injection.
2. Ready-to-use `.json` manifest for `~/.local/share/spotlight/plugins/`.
3. Automated test or verification script using `dbus-run-session` + `gdbus`/`busctl` proving `Search` and `Activate`.
```

---

## 5. Ready-Made Templates (Minimal & Tested)

### 5.1 Python 3 Template (Zero `pip` deps, uses `PyGObject`)

Most desktop Linux distributions (Fedora, Ubuntu, Debian, Arch, openSUSE) already ship `python3-gi` (`gi.repository.Gio`/`GLib`).

```python
#!/usr/bin/env python3
import sys
import gi

gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib

BUS_NAME = "org.example.MyPlugin"
OBJECT_PATH = "/org/example/MyPlugin"

XML = """
<node>
  <interface name="org.freedesktop.Spotlight.Plugin1">
    <method name="Search">
      <arg type="s" name="query" direction="in"/>
      <arg type="u" name="limit" direction="in"/>
      <arg type="aa{sv}" name="results" direction="out"/>
    </method>
    <method name="Activate">
      <arg type="s" name="id" direction="in"/>
      <arg type="s" name="action" direction="in"/>
      <arg type="b" name="ok" direction="out"/>
    </method>
  </interface>
</node>
"""

ITEMS = [
    {"id": "doc-1", "title": "Architecture Guide", "subtitle": "Notes · architecture.md", "target": "https://example.com/arch"},
    {"id": "doc-2", "title": "Deploy Checklist", "subtitle": "Notes · deploy.md", "target": "https://example.com/deploy"},
]


def handle_search(query: str, limit: int):
    q = query.strip().lower()
    out = []
    for item in ITEMS:
        if len(out) >= max(1, min(limit, 20)):
            break
        title_low = item["title"].lower()
        if q and q not in title_low and q not in item["subtitle"].lower():
            continue
        score = 950 if title_low == q else (820 if title_low.startswith(q) else 650)
        out.append({
            "id": GLib.Variant("s", item["id"]),
            "title": GLib.Variant("s", item["title"]),
            "subtitle": GLib.Variant("s", item["subtitle"]),
            "icon": GLib.Variant("s", "text-x-generic"),
            "score": GLib.Variant("i", score),
            "kind": GLib.Variant("s", "note"),
            "actions": GLib.Variant("a{ss}", {
                "open": "Open in browser",
                "copy": "Copy link",
            }),
        })
    return GLib.Variant("(aa{sv})", (out,))


def handle_activate(item_id: str, action: str) -> bool:
    item = next((i for i in ITEMS if i["id"] == item_id), None)
    if not item:
        return False
    if action == "copy":
        # Simple non-shell example; in production use wl-copy / xclip / Gio
        return True
    Gio.AppInfo.launch_default_for_uri(item["target"], None)
    return True


def on_method_call(conn, sender, path, iface, method, params, invocation):
    if method == "Search":
        query, limit = params.unpack()
        invocation.return_value(handle_search(query, limit))
    elif method == "Activate":
        item_id, action = params.unpack()
        ok = handle_activate(item_id, action)
        invocation.return_value(GLib.Variant("(b)", (ok,)))
    else:
        invocation.return_dbus_error(
            "org.freedesktop.DBus.Error.UnknownMethod",
            f"Unknown method: {method}",
        )


def main():
    node_info = Gio.DBusNodeInfo.new_for_xml(XML)
    iface_info = node_info.interfaces[0]
    loop = GLib.MainLoop()

    def on_bus_acquired(conn, _name):
        conn.register_object(OBJECT_PATH, iface_info, on_method_call, None, None)

    def on_name_lost(_conn, _name):
        loop.quit()

    owner_id = Gio.bus_own_name(
        Gio.BusType.SESSION,
        BUS_NAME,
        Gio.BusNameOwnerFlags.NONE,
        on_bus_acquired,
        None,
        on_name_lost,
    )
    try:
        loop.run()
    finally:
        Gio.bus_unown_name(owner_id)


if __name__ == "__main__":
    sys.exit(main())
```

### 5.2 Rust Template (`zbus` 4)

Use [src/bin/spotlight-shell-plugin.rs](../src/bin/spotlight-shell-plugin.rs) as a complete production reference, or start from this skeleton:

```rust
use std::collections::HashMap;
use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{OwnedValue, Value};

struct MyPlugin;

fn ov_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(s)).expect("valid string")
}

#[interface(name = "org.freedesktop.Spotlight.Plugin1")]
impl MyPlugin {
    fn search(&self, query: &str, limit: u32) -> Vec<HashMap<String, OwnedValue>> {
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        if q.is_empty() || limit == 0 {
            return out;
        }
        let mut actions = HashMap::new();
        actions.insert("open".to_string(), "Open item".to_string());

        let mut item = HashMap::new();
        item.insert("id".to_string(), ov_str("item-1"));
        item.insert("title".to_string(), ov_str(&format!("Result: {query}")));
        item.insert("subtitle".to_string(), ov_str("My Plugin"));
        item.insert("icon".to_string(), ov_str("application-x-executable"));
        item.insert("score".to_string(), OwnedValue::from(800i32));
        item.insert("kind".to_string(), ov_str("note"));
        item.insert("actions".to_string(), OwnedValue::from(actions));
        out.push(item);
        out
    }

    fn activate(&self, id: &str, action: &str) -> bool {
        if id != "item-1" {
            return false;
        }
        let _ = action; // "" = Enter (default action), or a key from `actions` (Tab)
        true
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::session()?;
    conn.object_server()
        .at("/org/example/MyPlugin", MyPlugin)?;
    conn.request_name("org.example.MyPlugin")?;
    loop {
        std::thread::park();
    }
}
```

---

## 6. Testing and Debugging Before Opening Spotlight

1. **Start your plugin manually in a terminal** and confirm it registered on D-Bus:
   ```sh
   busctl --user list | grep org.example.MyPlugin
   ```
2. **Test `Search` directly via `gdbus`:**
   ```sh
   gdbus call --session \
     --dest org.example.MyPlugin \
     --object-path /org/example/MyPlugin \
     --method org.freedesktop.Spotlight.Plugin1.Search \
     "architecture" 5
   ```
3. **Test `Activate` directly via `gdbus`:**
   ```sh
   gdbus call --session \
     --dest org.example.MyPlugin \
     --object-path /org/example/MyPlugin \
     --method org.freedesktop.Spotlight.Plugin1.Activate \
     "doc-1" ""
   ```
4. **Install the manifest in `~/.local/share/spotlight/plugins/`:**
   - Ensure `chmod +x` on the executable configured in `"exec"`.
   - Spotlight automatically reloads manifests when opened.
   - If a result exposes `actions`, select the row in Spotlight and press **`Tab`** to list secondary actions.

---

## 7. Common Plugin Ideas

- **Obsidian (local vault + content):**
  - `categories: ["notes"]`, `prefixes: ["obs "]`, `timeout_ms: 250`.
  - Walk `.md` files with bounded depth and per-file read limits (e.g. 64 KiB), score title matches higher (`~900`) than body matches (`~650` with a snippet in `subtitle`), and open via `obsidian://open?...` in `Activate`.
- **Notion (HTTP API):**
  - `categories: ["notes", "docs"]`, `token_env: "NOTION_TOKEN"`, `timeout_ms: 800`, `cache_ttl_ms: 5000`.
  - Use an HTTP timeout shorter than `timeout_ms` (e.g. `650 ms`), rank by `last_edited_time`, and open the page URL in `Activate`.
- **Shell (safe commands and aliases):**
  - See the official example in [src/bin/spotlight-shell-plugin.rs](../src/bin/spotlight-shell-plugin.rs), which reads `~/.local/share/spotlight/commands/*.toml` and aliases from `~/.bashrc` / `~/.zshrc`.
  - Every discovered plugin also receives an individual toggle in Spotlight's settings popover (gear icon), persisted in `preferences.ini` (`disabled_plugins`).
