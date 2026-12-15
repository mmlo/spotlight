# Spotlight

Spotlight opens a search panel from any desktop that can run GTK 3. It finds applications, settings, files, recent editor workspaces, and clipboard items; previews images and videos; evaluates calculations and unit/currency conversions; runs system actions and plugins; and searches sites or browser history.

The panel has no dependency on a particular desktop environment. A custom shortcut, or `spotlight` from a launcher, shows and hides it. A second launch toggles the same process. When `DISPLAY` is set, Spotlight uses the X11/XWayland backend so it can center itself on screen.

The panel is a centred card. A dark desktop gets a charcoal card; a light desktop gets an off-white one. Spotlight reads that choice when it starts.

![Spotlight open](docs/spotlight.png)

## Search

Type to search across applications, settings, files, calculations, conversions, web shortcuts, browser history, VS Code/VSCodium/Cursor recent workspaces, GNOME `SearchProvider2` providers, and native D-Bus plugins.

An empty field shows recent applications. On GNOME, Spotlight uses the desktop's last-focus data if usage tracking is enabled. Otherwise it shows the apps launched through Spotlight, most recent first. If there are no recents, it falls back to the alphabetical list.

### Search Modes

Prefixes switch Spotlight into dedicated modes (indicated by a pill in the search bar):

| Prefix | Mode | What it searches |
| --- | --- | --- |
| *(none)* | All | Everything enabled (apps, settings, files, math, web, history, workspaces, plugins). |
| `@` | Apps | Applications and system settings only (`@firefox`). |
| `/` | Files | Indexed files and folders only, including path substring matching (`/notes`, `/etc/hosts`). |
| `#` | Tags | Files tagged with `#tag` in Spotlight's index (`#work`). |
| `=` | Calculator | Expressions, session variables, percentages, and unit/currency conversions (`= 2+2`, `= a * 3.5`). |
| `>` | Commands | Built-in quick system actions, shell execution, and command-category native plugins (`> dark`, `> volume 50`). |
| `!` | Shell | Shell/command native plugins directly (e.g., `spotlight-shell-plugin`, `!deploy`). |
| `clipboard`, `clip` | Clipboard | In-memory clipboard history (`clip token`). |

### Examples

| Query | Result |
| --- | --- |
| `2+2`, `(3+4)*5`, `sqrt(16)`, `15% de 200` | Evaluates the expression. `Enter` copies the result and saves it to `ans`. |
| `a = 15` | Saves a session variable (`a`) and copies its value for reuse in expressions. |
| `10 km to mi`, `32 f to c`, `10 usd em brl` | Converts units or currencies. `to`, `em`, `para`, and `in` are accepted. |
| `x.com`, `https://example.com/a` | Opens that address or a recent visit to that domain. |
| `google: text` | Google results for the text. |
| `grok: text`, `chatgpt: text`, `claude: text`, `deepseek: text`, `qwen: text`, `gemini: text` | Opens that site with the text in the link. |
| `!command`, `> command` | Searches Shell/command plugins and system quick actions. |

### Navigation & Shortcuts

- `Enter`: activates or opens the selected row (or copies the value for calculator, converter, and clipboard results).
- `Esc`: exits contextual action mode if active, or closes the panel.
- `Up` / `Down`: moves the selection (and updates the media preview pane).
- `Tab` or `Ctrl+Enter`: opens **contextual actions** for the selected file, folder, app, web/history link, or plugin result (type to filter actions; `Esc` or `Alt+Left` returns).
- `Alt+Left`: returns from contextual actions or goes back to the previous browser history page.
- `F5`: retries the current browser history search.
- Drag and drop: file results can be dragged directly (`text/uri-list`) onto the desktop or other applications.

## Files, Preview, and Tags

Spotlight runs an incremental SQLite + FTS5 indexer in the background (`$XDG_DATA_HOME/spotlight/index.db`, defaulting to `~/.local/share/spotlight/index.db`) at low CPU and I/O priority (`nice` + idle `ioprio`), keeping the index updated via `gio::FileMonitor` directory watches.

- **Smart ranking**: combines filename/path matches, FTS5 full-text snippet matches (up to 32 KiB for text/code/config files), file modification time, `~/.local/share/recently-used.xbel`, priority user folders, and Spotlight open frequency.
- **Media preview pane**: selecting an image (including animated GIFs up to 12 MB) or video expands a side preview pane showing the image or a silent, looping video preview (via `ffmpeg` at 20 fps) alongside resolution and file size.
- **Contextual file actions (`Tab` / `Ctrl+Enter`)**: Open, Terminal here, Copy path, Reveal in folder, Duplicate, Move to Trash, Open with `<app>` (detected MIME handlers plus VS Code/VSCodium if installed), and `tag <name>` to attach `#name` tags searchable via `#`.

## Quick Actions & System Commands (`>`)

Type `>` to browse and filter built-in desktop actions or run shell commands:

- **Desktop & hardware**: Open Terminal, Dark mode / Light mode, Wi-Fi on / off (`nmcli`), Mute toggle and `volume <0-150>%` (`wpctl` / `pactl`), Lock screen, Sleep now, and scheduled suspend (`sleep em <1-1440> min` / `suspender em <N> min`).
- **Spotlight maintenance**: Clipboard history (`clipboard:list`), Clear clipboard history, Reindex files now, and Refresh currency exchange rates.
- **Ad-hoc shell execution**: any typed command in `>` offers options to run it in the default terminal or in the background (`sh -c`).

## Calculator & Unit Converter

- **Math**: `+`, `-`, `*`, `/`, `%`, `^`, parentheses, `×`, `÷`, `,` decimal separator, percentages (`15% de 200` / `15% of 200`), constants (`pi`, `e`), and functions (`sqrt`, `abs`, `sin`, `cos`, `tan`, `ln`, `log`, `round`, `floor`, `ceil`).
- **Session variables**: assign with `name = expr` (up to 24 alphanumeric/underscore characters) and reuse in later calculations. Copying or assigning a result also updates `ans`.
- **Units**: temperature (`c`, `f`, `k`), length (`mm`, `cm`, `m`, `km`, `in`, `ft`, `yd`, `mi`), mass (`g`, `kg`, `oz`, `lb`), data (`kb`, `mb`, `gb`, `tb`), time (`ms`, `s`, `min`, `h`, `d`, `sem`/`wk`), speed (`m/s`, `km/h`, `mph`), volume (`ml`, `l`, `gal`), and area (`m2`/`m²`, `km2`/`km²`, `ha`, `ft2`/`ft²`).
- **Currencies**: built-in offline fallback rates for `usd`, `brl`, `eur`, `gbp`, `jpy`, `cad`, `aud`, `chf`, `ars`, `mxn`, and `btc` (with aliases like `dolar`, `real`, `euro`, `$`, `r$`, `€`, `£`). Run `> Atualizar cotações de moedas` to fetch live rates via `curl` and cache them in `$XDG_DATA_HOME/spotlight/rates.json`.

## Clipboard History

While Spotlight is running, it keeps an in-memory circular history of the last 50 copied text items (up to 64 KiB each, deduplicated).

- Search copied items with `clipboard <filter>`, `clip <filter>`, or `> Histórico do Clipboard`.
- Press `Enter` to copy the selected item back to the clipboard.
- Clear the in-memory history anytime with `> Limpar histórico do Clipboard`.

## Plugins & Integrations

- **Native D-Bus plugins (`org.freedesktop.Spotlight.Plugin1`)**: out-of-process plugins defined via `.json` manifests in `$XDG_DATA_HOME/spotlight/plugins/` and `$XDG_DATA_DIRS/spotlight/plugins/`, supporting hot-reload, lazy spawn/autostart, per-plugin timeouts, short-lived caching, and `Tab` contextual actions. See [docs/plugins.md](docs/plugins.md) and [docs/creating-plugins-with-ai.md](docs/creating-plugins-with-ai.md).
- **Included `spotlight-shell-plugin`**: exposes user-defined commands from `~/.local/share/spotlight/commands/*.toml` and shell aliases from `~/.bashrc` / `~/.zshrc` under `!` and `>`.
- **GNOME `SearchProvider2`**: automatically queries installed GNOME Shell search providers (skipping providers Spotlight already handles natively, such as Files, Calculator, Settings, and Software).
- **Editor workspaces**: indexes recent workspaces from VS Code, VSCodium, and Cursor (`state.vscdb`, read-only) so you can jump straight to a project.
- **Simple JSON prefix plugins**: `~/.config/spotlight/plugins/*.json` files with `name`, `prefix`, `command`, and optional `icon` run `<command> <arg>` and parse JSON result arrays.

## Settings & Spotlight Lite

Click the gear icon in the search bar to configure preferences (stored in `$XDG_CONFIG_HOME/spotlight/preferences.ini`, defaulting to `~/.config/spotlight/preferences.ini`):

- **Buscar no histórico do navegador**: turn browser history search on or off.
- **Mostrar apps recentes**: turn recent app tracking on or off (turning off clears Spotlight's own fallback list).
- **Spotlight Lite (economia máxima de CPU/RAM)**: disables the background SQLite/FTS5 indexer, directory/plugin file monitors, VS Code recents, GNOME Search Providers, and native D-Bus plugins, using only a shallow bounded home scan (depth 2, max 2,000 entries).
- **Plugin toggles**: enable or disable each discovered native D-Bus plugin individually.

## Web & Browser History

For a domain such as `x.com`, the first row opens the address in the system's default browser. The other rows merge visits from detected supported browsers, newest first. Each visit displays the originating browser's icon and name and opens in that browser. The same URL can appear once per browser. Spotlight reads one normal profile per browser and shows up to 120 matches per browser per query. If more results are available, the last row is **Ver mais**, leaving room for six links on that page. `Alt+Left` returns to the previous page. Each result shows when it was last visited in the computer's local time. Visits in the past 24 hours also display how long ago they happened.

History is on by default. The direct reader uses the normal profile of the default browser, does not copy or upload the history, and never forces access to a locked database. Firefox is included even when it is not the default and uses the direct reader without an extension. A locked history does not erase results from other browsers. Its history can be busy while Firefox is running; Firefox 162 returned a SQLite lock in the test VM and worked after closing. If this happens, close the browser and press `F5`. The Chromium extension does not work in Firefox. If the browser or profile cannot be determined, the address can still be opened as usual.

### History while Chromium is open

The Chrome/Chromium family may hold the history database exclusively while running. Use the optional [Spotlight Histórico extension](browser-extension/README.md) and its per-user native bridge to search through the browser instead:

1. For development, open the browser extensions page, enable Developer mode, and load the unpacked `browser-extension/` directory. Copy the extension ID that the browser displays. There is no store listing yet.
2. Register the bridge in the installed Spotlight binary, using the actual ID and the default browser's native package name: `spotlight --register-history-extension google-chrome <id-da-extensao>`. Also accepted: `chromium`, `brave`, `microsoft-edge`, `vivaldi`, `opera`, `google-chrome-beta` and `google-chrome-unstable`. Browser support can differ by version. Flatpak and Snap native messaging are not supported by this bridge.
3. In the default browser's intended normal profile, open the extension and click **Conectar este perfil**, then approve history permission. Connect only one profile per browser. If more than one connects, Spotlight refuses instead of guessing. Type a domain in Spotlight, or press `F5` to retry the current search.

The extension is only a local query provider: no port on the network, no access to cookies or page content, no saved copy of browsing history, and no collection or telemetry. The browser's history permission can technically allow edits, but the extension only calls the search method. Turn the feature off in Spotlight to stop requests, or disconnect in the extension to revoke the permission. To remove the native registration, delete its manifest and the `spotlight-history-host-…` symlink in that browser's user-level `NativeMessagingHosts` directory. After upload, use the Chrome Web Store's actual extension ID in the bridge registration; don't hard-code a temporary development ID into a release.

## Download

The latest release is <https://github.com/mmlo/spotlight/releases/latest>. GitHub Actions builds the Fedora, Debian, Arch Linux, and openSUSE packages into that one release. The packages depend on GTK 3. The openSUSE package is built on Tumbleweed.

```sh
curl -fsSL https://raw.githubusercontent.com/mmlo/spotlight/main/install.sh | sudo bash
```

The script reads `/etc/os-release`, downloads the matching package from the newest version release, and installs it. Packages are built for x86_64. `debian/`, `fedora/spotlight.spec`, and `arch/PKGBUILD` are the package definitions Actions uses.

## Build

GTK 3 (and `gdk-pixbuf`) development files are required, along with a Rust toolchain. Optional runtime utilities used by specific features: `ffmpeg` (video preview), `curl` (live currency rates), `nmcli` (Wi-Fi toggles), and `wpctl` or `pactl` (volume/mute controls).

```sh
cargo build --release
install -Dm755 target/release/spotlight ~/.local/bin/spotlight
install -Dm755 target/release/spotlight-shell-plugin ~/.local/bin/spotlight-shell-plugin
install -Dm644 data/spotlight.desktop ~/.local/share/applications/spotlight.desktop
install -Dm644 data/spotlight.svg ~/.local/share/icons/hicolor/scalable/apps/spotlight.svg
update-desktop-database ~/.local/share/applications
```

Run `cargo test --locked` for unit and integration tests (including D-Bus plugin tests), `node --test browser-extension/tests/*.test.mjs` for browser extension unit tests, or `tests/ui-smoke.sh` for the GTK smoke test with synthetic data (requires Python 3, Xvfb, `dbus-run-session`, and the GNOME desktop GSettings schemas). The browser integration checks use throwaway profiles in the test VM: `tests/chromium-smoke.mjs` (Chrome for Testing with a test-only pre-granted permission) and `tests/firefox-smoke.py`. The Web Store permission prompt is not automated by that smoke test.

## Shortcut

Point a custom shortcut at `spotlight`. `Ctrl+Super+Space` is a useful choice. `Super+Space` is often reserved by the desktop for switching keyboard layouts.

`spotlight --bind` asks the desktop portal to bind `Ctrl+Super+Space`. The portal may show a dialog. Use either that binding or a custom shortcut, not both: each press toggles the panel.

## License

MIT. Copyright 2026 mmlo. The source is at <https://github.com/mmlo/spotlight>.
