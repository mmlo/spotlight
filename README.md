# Spotlight

Spotlight opens a search panel from any desktop that can run GTK 3. It finds applications and files, evaluates a calculation, converts a unit, and opens a site in the default browser.

The panel has no dependency on a particular desktop environment. A custom shortcut, or `spotlight` from a launcher, shows and hides it. A second launch toggles the same process.

The panel is a centred card. A dark desktop gets a charcoal card; a light desktop gets an off-white one. Spotlight reads that choice when it starts.

![Spotlight open](docs/spotlight.png)

## Search

Type to filter applications and files. An empty field lists the first applications.

| Query | Result |
| --- | --- |
| `2+2`, `(3+4)*5` | The value. Enter copies it. |
| `10 km to mi`, `32 f to c`, `1kg para g` | A unit conversion. `to`, `em`, `para`, and `in` are accepted. |
| `google.com`, `https://example.com/a` | Opens that address. |
| `google: text` | Google results for the text. |
| `grok: text`, `chatgpt: text`, `claude: text`, `deepseek: text`, `qwen: text`, `gemini: text` | Opens that site with the text in the link. |

Enter opens the selected row. Esc closes the panel. The arrow keys move the selection.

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

## Shortcut

Point a custom shortcut at `spotlight`. Ctrl+Super+Space is a useful choice. Super+Space is often reserved by the desktop for switching keyboard layouts.

`spotlight --bind` asks the desktop portal to bind Ctrl+Super+Space. The portal may show a dialog. Use either that binding or a custom shortcut, not both: each press toggles the panel.

## License

MIT. Copyright 2026 mmlo. The source is at <https://github.com/mmlo/spotlight>.
