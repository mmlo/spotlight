Name:           spotlight
Version:        2.0.0
Release:        1%{?dist}
Summary:        Fast Linux desktop launcher and search panel
License:        MIT
URL:            https://github.com/mmlo/spotlight
Source0:        spotlight-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  gtk3-devel
%if 0%{?suse_version}
BuildRequires:  gdk-pixbuf-devel
BuildRequires:  dbus-1
%else
BuildRequires:  gdk-pixbuf2-devel
BuildRequires:  dbus-daemon
%endif
BuildRequires:  pkgconf
%if 0%{?suse_version}
Requires:       libgtk-3-0
Recommends:     libgtk-layer-shell0
Suggests:       curl ffmpeg poppler-tools wl-clipboard wlrctl wmctrl wtype xprop xdotool
%else
Requires:       gtk3
Recommends:     gtk-layer-shell
Suggests:       curl ffmpeg poppler-utils wl-clipboard wlrctl wmctrl wtype xprop xdotool
%endif

%description
Spotlight opens a centered search panel for applications, settings, files,
extension-free browser history and bookmarks, open windows with quick tiling,
calculations and conversions, inline devtools, quicklinks, snippets, script
commands, emojis, persistent clipboard history, Quick AI, and native D-Bus
plugins.

%prep
%autosetup -n spotlight-%{version}

%build
cargo build --release --locked

%install
install -Dm755 target/release/spotlight %{buildroot}%{_bindir}/spotlight
install -Dm755 target/release/spotlight-shell-plugin %{buildroot}%{_bindir}/spotlight-shell-plugin
install -Dm644 data/spotlight.desktop %{buildroot}%{_datadir}/applications/dev.mmlo.Spotlight.desktop
install -Dm644 data/spotlight.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/spotlight.svg
install -Dm644 data/org.spotlight.shell.json %{buildroot}%{_datadir}/spotlight/plugins/org.spotlight.shell.json
install -Dm644 locales/en.json %{buildroot}%{_datadir}/spotlight/locales/en.json
install -Dm644 locales/pt-BR.json %{buildroot}%{_datadir}/spotlight/locales/pt-BR.json

%check
cargo test --release --locked

%files
%license LICENSE
%{_bindir}/spotlight
%{_bindir}/spotlight-shell-plugin
%{_datadir}/applications/dev.mmlo.Spotlight.desktop
%{_datadir}/icons/hicolor/scalable/apps/spotlight.svg
%{_datadir}/spotlight/plugins/org.spotlight.shell.json
%{_datadir}/spotlight/locales/en.json
%{_datadir}/spotlight/locales/pt-BR.json

%changelog
* Sun Dec 27 2026 mmlo <https://github.com/mmlo/spotlight> - 2.0.0-1
- Read browser history and bookmarks directly without a browser extension.
- Add Wayland layer-shell overlay loader, multi-backend Window Switcher and tiling (with GNOME Wayland companion extension), Quick AI, inline devtools, quicklinks, dynamic snippets, script commands, emoji picker, File Buffer, persistent SQLite clipboard vault, universal preview pane, live theme tracking, and JSON i18n.
- Switch desktop ID to dev.mmlo.Spotlight.desktop and bundle spotlight-shell-plugin and locales.
- Add GitHub Actions CI, harden release workflow and install.sh checksum verification, and add dbus/wmctrl/wlrctl package metadata.

* Sun Dec 13 2026 mmlo <https://github.com/mmlo/spotlight> - 1.1.0-1
- Show the site logo beside a web shortcut.

* Sun Dec 13 2026 mmlo <https://github.com/mmlo/spotlight> - 1.0.0-1
- Search applications, files, calculations and sites from a desktop panel.
