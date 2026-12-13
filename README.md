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

The latest release is <https://github.com/mmlo/spotlight/releases/latest>. GitHub Actions builds these packages when a version tag is pushed. Each command downloads the newest package for that system and installs it. All three depend on GTK 3.

Fedora:

```sh
curl -fsSL -o spotlight.rpm "$(curl -fsSL https://api.github.com/repos/mmlo/spotlight/releases | python3 -c '
import json, sys
for rel in json.load(sys.stdin):
    if rel["tag_name"].endswith("-fedora"):
        for asset in rel["assets"]:
            name = asset["name"]
            if name.endswith(".rpm") and not name.endswith(".src.rpm"):
                print(asset["browser_download_url"])
                raise SystemExit
')"
sudo dnf install ./spotlight.rpm
```

Debian:

```sh
curl -fsSL -o spotlight.deb "$(curl -fsSL https://api.github.com/repos/mmlo/spotlight/releases | python3 -c '
import json, sys
for rel in json.load(sys.stdin):
    if rel["tag_name"].endswith("-debian"):
        for asset in rel["assets"]:
            name = asset["name"]
            if name.endswith(".deb") and "dbgsym" not in name:
                print(asset["browser_download_url"])
                raise SystemExit
')"
sudo apt install ./spotlight.deb
```

Arch Linux:

```sh
curl -fsSL -o spotlight.pkg.tar.zst "$(curl -fsSL https://api.github.com/repos/mmlo/spotlight/releases | python3 -c '
import json, sys
for rel in json.load(sys.stdin):
    if rel["tag_name"].endswith("-arch"):
        for asset in rel["assets"]:
            name = asset["name"]
            if name.endswith(".pkg.tar.zst") and "-debug-" not in name:
                print(asset["browser_download_url"])
                raise SystemExit
')"
sudo pacman -U spotlight.pkg.tar.zst
```

`arch/PKGBUILD` builds the Arch package from the release tag.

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
