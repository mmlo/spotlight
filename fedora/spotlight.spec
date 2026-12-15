Name:           spotlight
Version:        1.1.0
Release:        1%{?dist}
Summary:        Search applications, files, calculations, and the web
License:        MIT
URL:            https://github.com/mmlo/spotlight
Source0:        spotlight-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  gtk3-devel
%if 0%{?suse_version}
BuildRequires:  gdk-pixbuf-devel
%else
BuildRequires:  gdk-pixbuf2-devel
%endif
BuildRequires:  pkgconf
%if 0%{?suse_version}
Requires:       libgtk-3-0
%else
Requires:       gtk3
%endif

%description
Spotlight opens a panel that finds applications and files, evaluates a
calculation, converts a unit, and opens a typed site in the default browser.

%prep
%autosetup -n spotlight-%{version}

%build
cargo build --release --locked

%install
install -Dm755 target/release/spotlight %{buildroot}%{_bindir}/spotlight
install -Dm755 target/release/spotlight-shell-plugin %{buildroot}%{_bindir}/spotlight-shell-plugin
install -Dm644 data/spotlight.desktop %{buildroot}%{_datadir}/applications/spotlight.desktop
install -Dm644 data/spotlight.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/spotlight.svg

%check
cargo test --release --locked

%files
%license LICENSE
%{_bindir}/spotlight
%{_bindir}/spotlight-shell-plugin
%{_datadir}/applications/spotlight.desktop
%{_datadir}/icons/hicolor/scalable/apps/spotlight.svg

%changelog
* Sun Dec 13 2026 mmlo <https://github.com/mmlo/spotlight> - 1.1.0-1
- Show the site logo beside a web shortcut.

* Sun Dec 13 2026 mmlo <https://github.com/mmlo/spotlight> - 1.0.0-1
- Search applications, files, calculations and sites from a desktop panel.
