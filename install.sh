#!/usr/bin/env bash
# Download the newest Spotlight package for this distribution and install it.
set -euo pipefail

repo=mmlo/spotlight
raw=https://raw.githubusercontent.com/mmlo/spotlight/main/install.sh

die() {
  printf '%s\n' "$*" >&2
  exit 1
}

if [ "$(id -u)" -ne 0 ]; then
  die "Run this installer as root: curl -fsSL ${raw} | sudo bash"
fi

case "$(uname -m)" in
  x86_64|amd64) ;;
  *) die "Spotlight packages are built for x86_64." ;;
esac

if [ ! -f /etc/os-release ]; then
  die "Cannot detect the distribution because /etc/os-release is missing."
fi

# shellcheck disable=SC1091
. /etc/os-release
id=${ID:-}
like=${ID_LIKE:-}
family=
case "$id" in
  fedora|rhel|centos|nobara|rocky|almalinux|ol) family=fedora ;;
  opensuse*|sles|sled|suse) family=opensuse ;;
  debian|ubuntu|linuxmint|pop|elementary|zorin|raspbian|kali|parrot|neon) family=debian ;;
  arch|manjaro|endeavouros|cachyos|garuda|artix|archcraft) family=arch ;;
esac
if [ -z "$family" ]; then
  case " $like " in
    *" suse "*|*" opensuse "*) family=opensuse ;;
    *" fedora "*|*" rhel "*|*" centos "*) family=fedora ;;
    *" arch "*) family=arch ;;
    *" debian "*|*" ubuntu "*) family=debian ;;
  esac
fi
if [ -z "$family" ]; then
  die "Could not match ${id:-unknown} to Fedora, Debian, Arch Linux, or openSUSE."
fi

case "$family" in
  fedora)
    if [ "$id" != fedora ]; then
      printf '%s\n' "This package is built on Fedora." >&2
    fi
    ;;
  opensuse)
    if [ "$id" != opensuse-tumbleweed ]; then
      printf '%s\n' "This package is built on openSUSE Tumbleweed." >&2
    fi
    ;;
esac

if ! command -v python3 >/dev/null 2>&1; then
  case "$family" in
    fedora) dnf install -y python3 ;;
    opensuse) zypper --non-interactive --gpg-auto-import-keys install python3 ;;
    debian)
      export DEBIAN_FRONTEND=noninteractive
      apt-get update
      apt-get install -y python3
      ;;
    arch) pacman -Sy --noconfirm --needed python ;;
  esac
fi
command -v python3 >/dev/null 2>&1 || die "python3 is required to read the GitHub release list."
command -v curl >/dev/null 2>&1 || die "curl is required to download the package."

api="https://api.github.com/repos/${repo}/releases?per_page=100"
picked=$(curl -fsSL --retry 3 --retry-delay 2 \
  -H "Accept: application/vnd.github+json" \
  -H "User-Agent: spotlight-install" \
  "$api" | python3 -c '
import json, sys
family = sys.argv[1]
data = json.load(sys.stdin)
if isinstance(data, dict):
    sys.stderr.write(data.get("message", "GitHub API error") + "\n")
    raise SystemExit(1)

def version_tag(name):
    if not name.startswith("v"):
        return False
    rest = name[1:]
    if not rest or "-" in rest:
        return False
    return all(part.isdigit() for part in rest.split("."))

def version_key(name):
    return tuple(int(part) for part in name[1:].split("."))

def matches(name):
    if "debug" in name or "dbgsym" in name:
        return False
    if family == "fedora":
        return name.endswith(".rpm") and ".fc" in name and not name.endswith(".src.rpm")
    if family == "opensuse":
        return name.endswith(".rpm") and ".opensuse." in name
    if family == "debian":
        return name.endswith("_amd64.deb")
    if family == "arch":
        return name.endswith(".pkg.tar.zst")
    return False

chosen = None
for rel in data:
    if rel.get("draft") or rel.get("prerelease"):
        continue
    tag = rel.get("tag_name", "")
    if not version_tag(tag):
        continue
    if chosen is None or version_key(tag) > version_key(chosen["tag_name"]):
        chosen = rel
if chosen is None:
    sys.stderr.write("No Spotlight version release was found.\n")
    raise SystemExit(1)
for asset in chosen.get("assets", []):
    name = asset.get("name", "")
    if matches(name):
        print(chosen["tag_name"])
        print(asset["browser_download_url"])
        print(name)
        raise SystemExit
sys.stderr.write("Release " + chosen["tag_name"] + " has no package for " + family + ".\n")
raise SystemExit(1)
' "$family")

tag=$(printf '%s\n' "$picked" | sed -n '1p')
url=$(printf '%s\n' "$picked" | sed -n '2p')
name=$(printf '%s\n' "$picked" | sed -n '3p')
test -n "$tag"
test -n "$url"
test -n "$name"

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
curl -fL --retry 3 --retry-delay 2 -o "${workdir}/${name}" "$url"
package="${workdir}/${name}"
printf '%s\n' "Installing Spotlight ${tag} for ${family} (${name})."

case "$family" in
  fedora)
    dnf install -y --nogpgcheck "$package"
    ;;
  opensuse)
    zypper --non-interactive --gpg-auto-import-keys refresh
    zypper --non-interactive --gpg-auto-import-keys install --allow-unsigned-rpm "$package"
    ;;
  debian)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y "$package"
    ;;
  arch)
    pacman -Sy --noconfirm --needed gtk3
    pacman -U --noconfirm "$package"
    ;;
esac
