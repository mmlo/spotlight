# Spotlight

Spotlight opens a search panel from any desktop that can run GTK 3. It finds applications, settings, files, recent editor workspaces, and clipboard items; previews images and videos; evaluates calculations and unit/currency conversions; runs system actions and plugins; and searches sites or browser history.

The panel has no dependency on a particular desktop environment. A custom shortcut, or `spotlight` from a launcher, shows and hides it. A second launch toggles the same process. On Wayland compositors that implement `zwlr_layer_shell_v1` (KDE Plasma, Hyprland, Sway, Niri, COSMIC, River, Wayfire, Labwc) with `gtk-layer-shell` installed, Spotlight uses native Wayland layer-shell; otherwise, when `DISPLAY` is set (such as GNOME Wayland or X11), Spotlight uses X11/XWayland so it can position itself reliably on screen.

The panel is a centred card. A dark desktop gets a charcoal card; a light desktop gets an off-white one. Spotlight tracks desktop dark/light theme changes live without restarting.

![Spotlight open — dark theme with live code preview](docs/spotlight.png)

![Spotlight light theme with AI web shortcut](docs/screenshots/light-theme.png)

## Search

Type to search across applications, settings, files, calculations, conversions, web shortcuts, browser history, VS Code/VSCodium/Cursor recent workspaces, GNOME `SearchProvider2` providers, and native D-Bus plugins.

An empty field shows recent applications. On GNOME, Spotlight uses the desktop's last-focus data if usage tracking is enabled. Otherwise it shows the apps launched through Spotlight, most recent first. If there are no recents, it falls back to the alphabetical list.

### Search Modes

Prefixes switch Spotlight into dedicated modes (indicated by a pill in the search bar):

| Prefix | Mode | What it searches |
| --- | --- | --- |
| *(none)* | All | Everything enabled (apps with diacritic-insensitive matching & query frecency, settings, files, math, inline devtools, quicklinks, web, history, workspaces, scripts, plugins). |
| `@` | Apps | Applications and system settings only (`@firefox`, up to 150 scrollable results). |
| `/` | Files | Indexed files and folders only, including path substring matching (`/notes`, `/etc/hosts`). |
| `#` | Tags / Color | Files tagged with `#tag` (`#work`), plus live HEX color swatches (`#ff5733`). |
| `=` | Calculator | Expressions, session variables, percentages, and unit/currency conversions (`= 2+2`, `= a * 3.5`). |
| `>` | Commands | Built-in quick system actions, tiling, port/process killer (`> port 3000`, `> kill node`), quicklink/snippet creation, script commands, and command plugins. |
| `!` | Shell | Shell/command native plugins and drop-in `@spotlight`/`@raycast` scripts (`!deploy`). |
| `w `, `win`, `windows`, `janelas` | Windows | Async Open Window Switcher & Tiling across KDE Plasma 5/6 Wayland (zero-install KWin D-Bus), GNOME Wayland (companion extension), Hyprland, Sway/i3, Niri, wlroots (`wlrctl`: Labwc/Wayfire/River), and X11 (`w chrome`). |
| `b `, `hist`, `history`, `bookmarks` | Browser | Extension-free free-text search across browser history and bookmarks (`b rust`, `hist docs`, `bookmarks`). Works live even while Chrome/Brave/Edge/Firefox are open. |
| `:` | Emoji | Localized & English emoji and Unicode symbol picker (`:fire`, `:fogo`, `:arrow`, `:check`). |
| `;` | Snippets | Dynamic text snippets expanding `{date}`, `{time}`, `{iso}`, `{uuid}`, and `{clipboard}` (`;iso`, `;sig`). |
| `?` | Quick AI | Streaming inline Quick AI in the side preview pane (local Ollama or Gemini/OpenAI/Anthropic BYOK via env vars or `~/.config/spotlight/ai.env` `0600`; supports `{clipboard}`). |
| `clipboard`, `clip` | Clipboard | Persistent (SQLite `0600`) rich clipboard vault for text, colors, and images with pinning and password-manager exclusion. |
| `buffer` | File Buffer | Multi-file staging buffer (`Alt+Up` to stage, `Alt+Down` for batch ZIP/copy/trash/multi-URI drag). |

### Examples

| Query | Result |
| --- | --- |
| `2+2`, `(3+4)*5`, `sqrt(16)`, `15% of 200` | Evaluates the expression. `Enter` copies the result and saves it to `ans`. |
| `a = 15` | Saves a session variable (`a`) and copies its value for reuse in expressions. |
| `10 km to mi`, `32 f to c`, `$100 to brl` | Converts units or currencies. `to`, `in`, `em`, and `para` are accepted. |
| `x.com`, `https://example.com/a` | Opens that address or a recent visit to that domain. |
| `google: text` | Google results for the text. |
| `grok: text`, `chatgpt: text`, `claude: text`, `deepseek: text`, `qwen: text`, `gemini: text` | Opens that site with the text in the link. |
| `!command`, `> command` | Searches Shell/command plugins and system quick actions. |

### Navigation & Shortcuts

- `Enter`: activates or opens the selected row (or copies the value for calculator, converter, emoji, snippet, and clipboard results).
- `Shift+Enter`: copies and pastes directly into the previously focused window (Clipboard, Snippets, Emojis).
- `Esc`: exits contextual action mode / buffer mode if active, or closes the panel.
- `Up` / `Down` / `PageUp` / `PageDown` / `Ctrl+Home` / `Ctrl+End`: moves selection across the lazy-hydrated scrollable results list and updates the universal side preview pane.
- `Tab` or `Ctrl+Enter`: opens **contextual actions** for the selected file, folder, app, window, clipboard item, process, quicklink, snippet, AI answer, web/history link, or plugin result.
- `Alt+Up` / `Alt+Down` / `Alt+BackSpace`: add/remove file in **File Buffer**, open batch buffer actions (ZIP, copy, trash, drag all together), or clear buffer.
- `Alt+Left`: returns from contextual actions/buffer or goes back to the previous browser history page.
- `F5`: retries the current browser history search.
- Drag and drop: file results (or all staged files in the **File Buffer**) can be dragged directly (`text/uri-list`) onto the desktop or other applications.

## Files, Preview, and Tags

Spotlight runs an incremental SQLite + FTS5 indexer in the background (`$XDG_DATA_HOME/spotlight/index.db`, defaulting to `~/.local/share/spotlight/index.db`) at low CPU and I/O priority (`nice` + idle `ioprio`), keeping the index updated via `gio::FileMonitor` directory watches.

- **Smart ranking**: combines filename/path matches, FTS5 full-text snippet matches (up to 32 KiB for text/code/config files), file modification time, `~/.local/share/recently-used.xbel`, priority user folders, and Spotlight open frequency.
- **Universal preview pane**: selecting a result expands a side preview pane for images, animated GIFs (up to 2 MiB and 800×800 px), silent looping videos (via `ffmpeg` at 20 fps), PDF page 1 (via `pdftoppm`), line-numbered text/code files (up to 8 KiB / 45 lines), folder listings, live color swatches, clipboard items, calculator outputs, decoded JWT payloads, script command output, and streaming Quick AI responses.
- **Contextual file actions (`Tab` / `Ctrl+Enter`)**: Open, Terminal here, Copy path, Reveal in folder, Duplicate, Move to Trash, Open with `<app>` (detected MIME handlers plus VS Code/VSCodium if installed), and `tag <name>` to attach `#name` tags searchable via `#`.

## Quick Actions & System Commands (`>`)

Type `>` to browse and filter built-in desktop actions or run shell commands:

- **Desktop & hardware**: Open Terminal, Dark mode / Light mode, Wi-Fi on / off (`nmcli`), Mute toggle and `volume <0-150>%` (`wpctl` / `pactl`), Lock screen, Sleep now, and scheduled suspend (`sleep in <1-1440> min` / `sleep em <N> min`).
- **Spotlight maintenance**: Clipboard history (`clipboard:list`), Clear clipboard history, Reindex files now, and Refresh currency exchange rates.
- **Ad-hoc shell execution**: any typed command in `>` offers options to run it in the default terminal or in the background (`sh -c`).

![Quick Actions and System Commands](docs/screenshots/commands.png)

## Calculator & Unit Converter

- **Math**: `+`, `-`, `*`, `/`, `%`, `^`, parentheses, `×`, `÷`, `,` decimal separator, percentages (`15% de 200` / `15% of 200`), constants (`pi`, `e`), and functions (`sqrt`, `abs`, `sin`, `cos`, `tan`, `ln`, `log`, `round`, `floor`, `ceil`).
- **Session variables**: assign with `name = expr` (up to 24 alphanumeric/underscore characters) and reuse in later calculations. Copying or assigning a result also updates `ans`.
- **Units**: temperature (`c`, `f`, `k`), length (`mm`, `cm`, `m`, `km`, `in`, `ft`, `yd`, `mi`), mass (`g`, `kg`, `oz`, `lb`), data (`kb`, `mb`, `gb`, `tb`), time (`ms`, `s`, `min`, `h`, `d`, `sem`/`wk`), speed (`m/s`, `km/h`, `mph`), volume (`ml`, `l`, `gal`), and area (`m2`/`m²`, `km2`/`km²`, `ha`, `ft2`/`ft²`).
- **Currencies**: built-in offline fallback rates for `usd`, `brl`, `eur`, `gbp`, `jpy`, `cad`, `aud`, `chf`, `ars`, `mxn`, and `btc` (with aliases like `$`, `r$`, `us$`, `€`, `£`, `dolar`, `real`, `euro`). Run `> Refresh Currency Rates` (`> Atualizar cotações de moedas`) to fetch live rates via `curl` and cache them in `$XDG_DATA_HOME/spotlight/rates.json`.

![Calculator and Percentage Evaluation](docs/screenshots/calculator.png)

## Clipboard History

Spotlight maintains a persistent private SQLite vault (`0700` directory, `0600` database and cached images under `$XDG_STATE_HOME/spotlight/clipboard.db` and `$XDG_STATE_HOME/spotlight/clipboard-media`) storing up to 100 copied text/color items (up to 64 KiB each, deduplicated) and up to 25 images, with pinning (`Tab` → Pin) and automatic exclusion of password managers / secret MIME types (`x-kde-passwordManagerHint`). When disk persistence is disabled, copied images stay strictly in a private ephemeral runtime directory (`$XDG_RUNTIME_DIR`) wiped on exit. On Wayland, Spotlight also tracks clipboard changes via `wl-paste --watch` when available.

- Search copied items with `clipboard <filter>`, `clip <filter>`, or `> Clipboard History`.
- Press `Enter` to copy the selected item back to the clipboard, or `Shift+Enter` to paste directly into the previous window.
- Toggle disk persistence anytime in the Settings popover (`Persist Clipboard history to disk (0600)`), or clear all items with `> Clear Clipboard History`.

![Persistent Clipboard History Vault](docs/screenshots/clipboard.png)

## Window Switcher & Tiling (`w `)

Spotlight lists, focuses, closes, and quick-tiles (left, right, maximize, center) open windows asynchronously across Linux desktop backends:

- **KDE Plasma 5/6**: zero-install KWin D-Bus scripting.
- **GNOME Wayland**: uses the embedded companion extension `spotlight-windows@mmlo.dev`. Run `> Install GNOME Window Integration` to install it into `~/.local/share/gnome-shell/extensions/spotlight-windows@mmlo.dev` and enable it via GSettings / `gnome-extensions` (requires one logout/login to activate on Wayland).
- **Hyprland, Sway/i3, Niri**: native compositor IPC.
- **wlroots (Labwc, Wayfire, River)**: via `wlrctl` when installed.
- **X11 / XWayland**: via `xprop` / `xdotool` (plus `wmctrl` to clear maximized state before tiling), with AT-SPI2 fallback.

![Window Switcher and Quick Tiling](docs/screenshots/windows.png)

## Quick AI (`?`)

Type `?<prompt>` (supports `{clipboard}`) to stream answers directly in the side preview pane. Configure a backend via environment variables or `~/.config/spotlight/ai.env` (private `0600` file):

- **Supported variables**: `GEMINI_API_KEY`, `OPENAI_API_KEY`, `OPENAI_BASE_URL`, `ANTHROPIC_API_KEY`, `SPOTLIGHT_AI_MODEL`, `OLLAMA_HOST`, and `SPOTLIGHT_OLLAMA_MODEL`.
- **Priority order & defaults**: `Gemini` (`gemini-2.5-flash`) → `OpenAI` (`gpt-4o-mini`) → `Anthropic` (`claude-3-5-haiku-latest`) → local `Ollama` (auto-probes `127.0.0.1:11434/api/tags` when `OLLAMA_HOST` or default endpoint is reachable).
- **Security**: credentials and prompts are passed to `curl -K -` over stdin (never in process `argv` / `/proc/<pid>/cmdline`). Custom `OPENAI_BASE_URL` values accept `https://` everywhere and allow cleartext `http://` only on loopback hosts; non-loopback `http://` endpoints fail closed.

![Quick AI Inline Preview](docs/screenshots/quick-ai.png)

## Inline DevTools

Built-in developer utilities work directly in normal search and `>` command mode:

- **Colors**: `#hex`, `rgb(...)`, and `hsl(...)` with a live color swatch preview.
- **Timestamps**: Unix timestamps (seconds/ms) decode to local/UTC dates; `timestamp`, `epoch`, or `unixtime` shows the current epoch.
- **UUIDs**: `uuid`, `uuid4`, and `uuid7` generate random v4 or time-ordered v7 UUIDs.
- **JWT**: paste a JWT to inspect decoded header and payload JSON in the preview pane.
- **Encoding**: `b64 <text>`, `b64d <base64>`, `urlenc <text>`, and `urldec <text>`.
- **Ports & processes**: `port <N>`, `> port <N>`, or `> kill <name>` lists matching listeners/processes and lets you terminate them.

![Inline DevTools Color Swatch Preview](docs/screenshots/devtools-color.png)

## Quicklinks & Dynamic Snippets (`;`)

- **Quicklinks**: type `<key> <query>` (or `<key>: <query>`) to expand parameterized `http://`/`https://` URL templates. Built-in keys: `gh`, `yt`, `crates`, `npm`, `wiki`, `maps`, and `trad`. Manage custom entries in `~/.config/spotlight/quicklinks.json` or via `> quicklink add <key> <url>`.
- **Dynamic Snippets**: type `;` to search and expand templates stored in `~/.config/spotlight/snippets.json` (plus locale defaults) or created via `> snippet add <key> <template>`.
- **Template tokens**: Quicklinks expand `{query}`, `{raw}`, `{1}`, `{2}`, and `{clipboard}` (URL-encoded); Snippets expand `{date}`, `{time}`, `{iso}`, `{datetime}`, `{uuid}`, and `{clipboard}` in a single pass so literal tokens inside clipboard data are never re-expanded.

![Emoji Picker](docs/screenshots/emoji.png)

## Drop-in Script Commands

Spotlight scans executable scripts carrying `# @spotlight.*` or `# @raycast.*` headers (also supporting `//` and `--` comments) from:

- `~/.local/share/spotlight/scripts`
- `~/.config/spotlight/scripts`
- `$XDG_DATA_DIRS/spotlight/scripts`

Supported header fields: `title`, `description`, `packageName`, `icon`, `mode` (`silent`, `compact`, `fullOutput`), and `argument1` (JSON with `placeholder`). Execution enforces a 10s timeout and a 64 KiB output cap. Run `> Create Sample Script Command` to generate a ready-to-use `system-status.sh` example.

## Plugins & Integrations

- **Native D-Bus plugins (`org.freedesktop.Spotlight.Plugin1`)**: out-of-process plugins defined via `.json` manifests in `$XDG_DATA_HOME/spotlight/plugins/` and `$XDG_DATA_DIRS/spotlight/plugins/`, supporting hot-reload, lazy spawn/autostart, per-plugin timeouts, short-lived caching, and `Tab` contextual actions. See [docs/plugins.md](docs/plugins.md) and [docs/creating-plugins-with-ai.md](docs/creating-plugins-with-ai.md).
- **Included `spotlight-shell-plugin`**: exposes user-defined commands from `~/.local/share/spotlight/commands/*.toml` and shell aliases from `~/.bashrc` / `~/.zshrc` under `!` and `>`.
- **GNOME `SearchProvider2`**: automatically queries installed GNOME Shell search providers (skipping providers Spotlight already handles natively, such as Files, Calculator, Settings, and Software).
- **Editor workspaces**: indexes recent workspaces from VS Code, VSCodium, and Cursor (`state.vscdb`, read-only) so you can jump straight to a project.
- **Simple JSON prefix plugins**: `~/.config/spotlight/plugins/*.json` files with `name`, `prefix`, `command`, and optional `icon` run `<command> <arg>` and parse JSON result arrays.

## Settings & Spotlight Lite

Click the gear icon in the search bar to configure preferences (stored in `$XDG_CONFIG_HOME/spotlight/preferences.ini`, defaulting to `~/.config/spotlight/preferences.ini`):

- **Search browser history and bookmarks**: turn browser history and bookmarks search on or off.
- **Show recent apps and query learning**: turn recent app tracking and frecency learning on or off (turning off clears Spotlight's local recents and frecency database).
- **Persist Clipboard history to disk (0600)**: toggle persistent SQLite clipboard storage (`$XDG_STATE_HOME/spotlight/clipboard.db`) on or off; turning off purges disk data immediately.
- **Spotlight Lite (maximum CPU/RAM savings)**: disables the background SQLite/FTS5 indexer, directory/plugin/script monitors, persistent clipboard disk writes, VS Code recents, GNOME Search Providers, and native D-Bus plugins, using only a shallow bounded home scan (depth 2, max 2,000 entries).
- **Plugin toggles**: enable or disable each discovered native D-Bus plugin individually.

## Web, Browser History & Bookmarks (Zero Extensions)

Spotlight reads browsing history and bookmarks **directly from local browser profiles with no browser extension required** — across Chrome, Chromium, Brave, Edge, Vivaldi, Opera, Thorium, Ungoogled Chromium, Firefox, Zen Browser, LibreWolf, and Waterfox (native, Flatpak, and Snap packages).

- **All mode (normal search)**: typing any domain/URL (`x.com`, `https://example.com/a`) shows `Open <target>` followed by matching visits and bookmarks; typing any search phrase (`>= 2` characters, e.g. `youtube`, `github`, `rust book`) also surfaces matching browser history and bookmarks alongside apps and files — no `.com` or prefix required.
- **Dedicated Browser mode (`b <query>`, `hist <query>`, `bookmarks`, `favoritos`)**: filters exclusively to browser page titles, URLs, and bookmarks across all detected browsers (diacritic-insensitive) with pagination. Each hit displays the originating browser's icon and name, relative/exact local visit time, and opens directly in that browser.
- **Works while browsers are open**: Spotlight first tries a fast zero-copy read-only SQLite open (`PRAGMA query_only = ON`). When a running browser holds an exclusive SQLite lock (`PRAGMA locking_mode = EXCLUSIVE` on Chromium or WAL/journal locks on Firefox), Spotlight transparently copies the database and sidecars into a session-scoped private RAM directory (`$XDG_RUNTIME_DIR/spotlight-browser`, `0700`/`0600`) reused while typing and immediately wiped when the Spotlight panel closes — never modifying or blocking the browser and retaining zero browsing data.
- **Privacy & profile safety**: reads only one unambiguous normal profile per browser (refusing Guest/System profiles and ambiguous multi-profile directories), never copies history permanently, and can be toggled off anytime in Spotlight Settings. Up to 120 matches per browser per query are returned with pagination (**See more** / `Alt+Left` / `F5` retry).

![Zero-Extension Browser History and Bookmarks](docs/screenshots/browser-history.png)

## Translations & Languages

Spotlight defaults to **English (`en`)** and automatically matches your system locale (`LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, or `LANG`). All UI strings, built-in commands, emoji keywords, unit connectors, and default snippets are loaded from JSON locale packs (`locales/en.json`, `locales/pt-BR.json`) with zero hardcoded user-facing strings.

- **Force a language for testing**: `SPOTLIGHT_LANG=en spotlight` or `SPOTLIGHT_LANG=pt-BR spotlight`.
- **Add or customize a language without recompiling**: drop a `<lang>.json` file in `~/.config/spotlight/locales/` (or `/usr/share/spotlight/locales/`). Missing keys automatically fall back to English (`en.json`).
- **Contribute a translation**: see [docs/translations.md](docs/translations.md) for the schema and PR checklist.

## Download

The latest release is <https://github.com/mmlo/spotlight/releases/latest>. GitHub Actions builds the Fedora, Debian, Arch Linux, and openSUSE packages into that one release. The packages depend on GTK 3. The openSUSE package is built on Tumbleweed.

```sh
curl -fsSL https://raw.githubusercontent.com/mmlo/spotlight/main/install.sh | sudo bash
```

The script reads `/etc/os-release`, downloads the matching package from the newest version release, and installs it. It enforces HTTPS-only downloads, verifies `SHA256SUMS` / GitHub release SHA-256 digests before installing, and supports optional GPG signature verification when `SPOTLIGHT_GPG_KEYRING` (or `/usr/share/keyrings/spotlight-archive-keyring.gpg`) or `SPOTLIGHT_GPG_FINGERPRINT` is set. Packages are built for x86_64. `debian/`, `fedora/spotlight.spec`, and `arch/PKGBUILD` are the package definitions Actions uses.

## Build

GTK 3 (and `gdk-pixbuf`) development files are required, along with a Rust toolchain. Optional runtime utilities used by specific features: `ffmpeg` (video preview), `pdftoppm` (`poppler-utils`, PDF page 1 preview), `curl` (live currency rates and Quick AI), `nmcli` (Wi-Fi toggles), `wpctl` or `pactl` (volume/mute controls), `wl-paste` / `wtype` / `ydotool` (Wayland clipboard watch and direct paste), `wlrctl` (wlroots window switching/tiling), and `xdotool` / `wmctrl` (X11 direct paste and window management/tiling).

```sh
cargo build --release
install -Dm755 target/release/spotlight ~/.local/bin/spotlight
install -Dm755 target/release/spotlight-shell-plugin ~/.local/bin/spotlight-shell-plugin
install -Dm644 data/org.spotlight.shell.json ~/.local/share/spotlight/plugins/org.spotlight.shell.json
install -Dm644 locales/en.json ~/.local/share/spotlight/locales/en.json
install -Dm644 locales/pt-BR.json ~/.local/share/spotlight/locales/pt-BR.json
install -Dm644 data/spotlight.desktop ~/.local/share/applications/dev.mmlo.Spotlight.desktop
install -Dm644 data/spotlight.svg ~/.local/share/icons/hicolor/scalable/apps/spotlight.svg
update-desktop-database ~/.local/share/applications
```

Run `cargo test --locked` for unit and integration tests (including D-Bus plugin and lock-free Chromium/Firefox browser history tests) or `tests/ui-smoke.sh` for the GTK smoke test with synthetic data (requires Python 3, Xvfb, `dbus-run-session`, and the GNOME desktop GSettings schemas). Optional live Firefox integration checks can be run in an isolated VM via `tests/firefox-smoke.py`.

## Shortcut

Point a custom shortcut at `spotlight`. `Ctrl+Super+Space` is a useful choice. `Super+Space` is often reserved by the desktop for switching keyboard layouts.

`spotlight --bind` asks the desktop portal to bind `Ctrl+Super+Space`. The portal may show a dialog. Use either that binding or a custom shortcut, not both: each press toggles the panel.

## License

MIT. Copyright 2026 mmlo. The source is at <https://github.com/mmlo/spotlight>.
