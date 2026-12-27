# Spotlight Native Plugins

Spotlight supports out-of-process native plugins over the D-Bus session bus using the `org.freedesktop.Spotlight.Plugin1` interface.

> Want to build a plugin quickly (manually or with an AI coding agent)? See the step-by-step guide with Python/Rust templates and ready-to-use AI prompt in [docs/creating-plugins-with-ai.md](creating-plugins-with-ai.md).

## Manifests

Manifest `.json` files are loaded from (in increasing precedence; user manifests override system manifests with the same `id`):

- `$XDG_DATA_DIRS/spotlight/plugins/*.json` (defaults to `/usr/local/share/spotlight/plugins` and `/usr/share/spotlight/plugins`)
- `$XDG_DATA_HOME/spotlight/plugins/*.json` (defaults to `~/.local/share/spotlight/plugins`)

Example (`~/.local/share/spotlight/plugins/shell.json`):

```json
{
  "id": "org.spotlight.shell",
  "name": "Shell",
  "exec": "spotlight-shell-plugin",
  "dbus_name": "org.spotlight.Shell",
  "object_path": "/org/spotlight/Shell",
  "categories": ["commands", "terminal"],
  "min_query_length": 1,
  "priority": 60,
  "timeout_ms": 200,
  "max_results": 8,
  "enabled": true,
  "autostart": true
}
```

### Fields

- `id` *(required)*: unique identifier.
- `name` *(required)*: display fallback for subtitle.
- `dbus_name` *(required)*: D-Bus well-known bus name.
- `object_path` *(optional)*: D-Bus object path (`/` + `[A-Za-z0-9_/]`, no hyphens); if omitted, derived from `dbus_name` (e.g. `org.spotlight.Shell` → `/org/spotlight/Shell`).
- `exec` *(optional)*: executable (plus static args parsed via shell-style quoting, no shell execution) spawned lazily in the background if the bus name is not active yet.
- `categories` *(optional)*: e.g. `["commands", "terminal"]` (routes `!` and `>` queries) or `["notes"]`.
- `prefixes` *(optional)*: explicit trigger prefixes (e.g. `["obs "]`). Trailing spaces are preserved, and alphanumeric prefixes without a trailing space require a whitespace/`:` boundary.
- `min_query_length` *(optional, default `2`)*: minimum characters before querying.
- `priority` *(optional, `0..=100`, default `50`)*: deterministic score weight.
- `timeout_ms` *(optional, `50..=1500`, default `250`)*: per-plugin query deadline.
- `max_results` *(optional, `1..=20`, default `6`)*: result cap requested from the plugin.
- `enabled` *(optional, default `true`)*: set `false` in user dir to disable a system plugin.
- `autostart` *(optional, default `false`)*: pre-warm `exec` on Spotlight startup.
- `token_env` *(optional)*: environment variable required before querying (e.g. `NOTION_TOKEN`).
- `cache_ttl_ms` *(optional, `0..=30000`, default `3000`)*: in-memory result cache TTL in milliseconds (`0` disables caching).

## D-Bus Interface (`org.freedesktop.Spotlight.Plugin1`)

- `Search(query: s, limit: u) -> aa{sv}`
  - Each dict supports: `id` (`s`, required), `title` (`s`, required), `subtitle` (`s`), `icon` (`s`), `score` (`i`/`u`/`x`), `kind` (`s`), `actions` (`a{ss}`, surfaced via `Tab` action mode).
- `Activate(id: s, action: s) -> b`
  - Invoked on `Enter` (with default action) or via `Tab` contextual action selection.

## Included Example: `spotlight-shell-plugin`

Reads `~/.local/share/spotlight/commands/*.toml` and shell aliases from `~/.bashrc` / `~/.zshrc` safely (queries are never interpreted as shell; `.toml` commands override aliases with the same name):

```toml
name = "Deploy App"
description = "Faz deploy da aplicação"
command = "cd ~/projetos/app && ./deploy.sh"
icon = "utilities-terminal"
confirm = true
terminal = true
```

Use `!` in Spotlight (e.g. `!deploy`) to query Shell commands directly, or `>` for combined Spotlight + Shell commands.
