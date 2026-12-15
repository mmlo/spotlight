# Spotlight

Spotlight opens a search panel from any desktop that can run GTK 3. It finds applications and files, evaluates a calculation, converts a unit, and opens a site in the default browser.

The panel has no dependency on a particular desktop environment. A custom shortcut, or `spotlight` from a launcher, shows and hides it. A second launch toggles the same process.

The panel is a centred card. A dark desktop gets a charcoal card; a light desktop gets an off-white one. Spotlight reads that choice when it starts.

![Spotlight open](docs/spotlight.png)

## Search

Type to filter applications and files. An empty field shows recent applications. On GNOME, Spotlight uses the desktop's last-focus data if usage tracking is enabled. Otherwise it shows the apps launched through Spotlight, most recent first. If there are no recents, it falls back to the alphabetical list.

| Query | Result |
| --- | --- |
| `2+2`, `(3+4)*5` | The value. Enter copies it. |
| `10 km to mi`, `32 f to c`, `1kg para g` | A unit conversion. `to`, `em`, `para`, and `in` are accepted. |
| `x.com`, `https://example.com/a` | Opens that address or a recent visit to that domain. |
| `google: text` | Google results for the text. |
| `grok: text`, `chatgpt: text`, `claude: text`, `deepseek: text`, `qwen: text`, `gemini: text` | Opens that site with the text in the link. |
| `!command`, `> command` | Searches Shell/command plugins (when installed). See [docs/plugins.md](docs/plugins.md) and [docs/creating-plugins-with-ai.md](docs/creating-plugins-with-ai.md). |

Enter opens the selected row. Esc closes the panel. The arrow keys move the selection.

For a domain such as `x.com`, the first row opens the address in the system's default browser. The other rows merge visits from detected supported browsers, newest first. Each visit displays the originating browser's icon and name and opens in that browser. The same URL can appear once per browser. Spotlight reads one normal profile per browser and shows up to 120 matches per browser per query. If more results are available, the last row is **Ver mais**, leaving room for six links on that page. Alt+Left returns to the previous page. Each result shows when it was last visited in the computer's local time. Visits in the past 24 hours also display how long ago they happened.

History is on by default. The direct reader uses the normal profile of the default browser, does not copy or upload the history, and never forces access to a locked database. Firefox is included even when it is not the default and uses the direct reader without an extension. A locked history does not erase results from other browsers. Its history can be busy while Firefox is running; Firefox 162 returned a SQLite lock in the test VM and worked after closing. If this happens, close the browser and press F5. The Chromium extension does not work in Firefox. If the browser or profile cannot be determined, the address can still be opened as usual. Use the gear to turn off browser history or app recents independently. Turning off recents clears only Spotlight's own fallback list.

### History while Chromium is open

The Chrome/Chromium family may hold the history database exclusively while running. Use the optional [Spotlight Histórico extension](browser-extension/README.md) and its per-user native bridge to search through the browser instead:

1. For development, open the browser extensions page, enable Developer mode, and load the unpacked \`browser-extension/\` directory. Copy the extension ID that the browser displays. There is no store listing yet.
2. Register the bridge in the installed Spotlight binary, using the actual ID and the default browser's native package name: \`spotlight --register-history-extension google-chrome <id-da-extensao>\`. Also accepted: \`chromium\`, \`brave\`, \`microsoft-edge\`, \`vivaldi\`, \`opera\`, \`google-chrome-beta\` and \`google-chrome-unstable\`. Browser support can differ by version. Flatpak and Snap native messaging are not supported by this bridge.
3. In the default browser's intended normal profile, open the extension and click **Conectar este perfil**, then approve history permission. Connect only one profile per browser. If more than one connects, Spotlight refuses instead of guessing. Type a domain in Spotlight, or press F5 to retry the current search.

The extension is only a local query provider: no port on the network, no access to cookies or page content, no saved copy of browsing history, and no collection or telemetry. The browser's history permission can technically allow edits, but the extension only calls the search method. Turn the feature off in Spotlight to stop requests, or disconnect in the extension to revoke the permission. To remove the native registration, delete its manifest and the \`spotlight-history-host-…\` symlink in that browser's user-level \`NativeMessagingHosts\` directory. After upload, use the Chrome Web Store's actual extension ID in the bridge registration; don't hard-code a temporary development ID into a release.


## Download

The latest release is <https://github.com/mmlo/spotlight/releases/latest>. GitHub Actions builds the Fedora, Debian, Arch Linux, and openSUSE packages into that one release. The packages depend on GTK 3. The openSUSE package is built on Tumbleweed.

```sh
curl -fsSL https://raw.githubusercontent.com/mmlo/spotlight/main/install.sh | sudo bash
```

The script reads `/etc/os-release`, downloads the matching package from the newest version release, and installs it. Packages are built for x86_64. `debian/`, `fedora/spotlight.spec`, and `arch/PKGBUILD` are the package definitions Actions uses.

## Build

GTK 3 and its development files are required, along with a Rust toolchain.

```sh
cargo build --release
install -Dm755 target/release/spotlight ~/.local/bin/spotlight
install -Dm644 data/spotlight.desktop ~/.local/share/applications/spotlight.desktop
install -Dm644 data/spotlight.svg ~/.local/share/icons/hicolor/scalable/apps/spotlight.svg
update-desktop-database ~/.local/share/applications
```

Run `cargo test --locked` for unit tests or `tests/ui-smoke.sh` for the GTK smoke test with synthetic data (requires Python 3, Xvfb, dbus-run-session and the GNOME desktop GSettings schemas). The browser integration checks use throwaway profiles in the test VM: `tests/chromium-smoke.mjs` (Chrome for Testing with a test-only pre-granted permission) and `tests/firefox-smoke.py`. The Web Store permission prompt is not automated by that smoke test.

## Shortcut

Point a custom shortcut at `spotlight`. Ctrl+Super+Space is a useful choice. Super+Space is often reserved by the desktop for switching keyboard layouts.

`spotlight --bind` asks the desktop portal to bind Ctrl+Super+Space. The portal may show a dialog. Use either that binding or a custom shortcut, not both: each press toggles the panel.

## License

MIT. Copyright 2026 mmlo. The source is at <https://github.com/mmlo/spotlight>.
