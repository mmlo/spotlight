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

arch_pacman_install() {
  pacman -Syu --noconfirm --needed "$@"
}

need_pkgs=()
command -v python3 >/dev/null 2>&1 || need_pkgs+=(python3)
command -v curl >/dev/null 2>&1 || need_pkgs+=(curl)
if [ "${#need_pkgs[@]}" -gt 0 ]; then
  case "$family" in
    fedora) dnf install -y ca-certificates "${need_pkgs[@]}" ;;
    opensuse) zypper --non-interactive --gpg-auto-import-keys install ca-certificates "${need_pkgs[@]}" ;;
    debian)
      export DEBIAN_FRONTEND=noninteractive
      apt-get update
      apt-get install -y ca-certificates "${need_pkgs[@]}"
      ;;
    arch)
      arch_pkgs=(ca-certificates)
      for p in "${need_pkgs[@]}"; do
        if [ "$p" = python3 ]; then
          arch_pkgs+=(python)
        else
          arch_pkgs+=("$p")
        fi
      done
      arch_pacman_install "${arch_pkgs[@]}"
      ;;
  esac
fi
command -v python3 >/dev/null 2>&1 || die "python3 is required to read the GitHub release list."
command -v curl >/dev/null 2>&1 || die "curl is required to download the package."

api="https://api.github.com/repos/${repo}/releases?per_page=100"
picked=$(curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --retry-delay 2 \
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
sums_url = ""
sums_asc_url = ""
for asset in chosen.get("assets", []):
    if asset.get("name") == "SHA256SUMS":
        sums_url = asset.get("browser_download_url", "")
    elif asset.get("name") == "SHA256SUMS.asc":
        sums_asc_url = asset.get("browser_download_url", "")
for asset in chosen.get("assets", []):
    name = asset.get("name", "")
    if matches(name):
        digest = asset.get("digest") or ""
        api_sha = digest[7:].lower() if digest.startswith("sha256:") else ""
        print(chosen["tag_name"])
        print(asset["browser_download_url"])
        print(name)
        print(api_sha)
        print(sums_url)
        print(sums_asc_url)
        raise SystemExit
sys.stderr.write("Release " + chosen["tag_name"] + " has no package for " + family + ".\n")
raise SystemExit(1)
' "$family")

tag=$(printf '%s\n' "$picked" | sed -n '1p')
url=$(printf '%s\n' "$picked" | sed -n '2p')
name=$(printf '%s\n' "$picked" | sed -n '3p')
api_sha=$(printf '%s\n' "$picked" | sed -n '4p')
sums_url=$(printf '%s\n' "$picked" | sed -n '5p')
sums_asc_url=$(printf '%s\n' "$picked" | sed -n '6p')
test -n "$tag"
test -n "$url"
test -n "$name"
case "$url" in
  https://*) ;;
  *) die "Refusing non-HTTPS package URL: ${url}" ;;
esac
if [ -n "$sums_url" ]; then
  case "$sums_url" in
    https://*) ;;
    *) die "Refusing non-HTTPS SHA256SUMS URL: ${sums_url}" ;;
  esac
fi
if [ -n "$sums_asc_url" ]; then
  case "$sums_asc_url" in
    https://*) ;;
    *) die "Refusing non-HTTPS SHA256SUMS.asc URL: ${sums_asc_url}" ;;
  esac
fi
case "$name" in
  -*|*/*|*\\*|*..*)
    die "Refusing unsafe release asset name: ${name}"
    ;;
esac

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
curl --proto '=https' --proto-redir '=https' -fL --retry 3 --retry-delay 2 -o "${workdir}/${name}" "$url"
package="${workdir}/${name}"

actual_sha=$(sha256sum "$package" | awk '{print tolower($1)}')
verified=0

keyring="${SPOTLIGHT_GPG_KEYRING:-}"
if [ -z "$keyring" ] && [ -r /usr/share/keyrings/spotlight-archive-keyring.gpg ]; then
  keyring=/usr/share/keyrings/spotlight-archive-keyring.gpg
fi
if [ -n "$keyring" ] || [ -n "${SPOTLIGHT_GPG_FINGERPRINT:-}" ]; then
  test -n "$sums_url" || die "GPG verification is enabled, but release ${tag} has no SHA256SUMS asset."
  test -n "$sums_asc_url" || die "GPG verification is enabled, but release ${tag} has no SHA256SUMS.asc signature."
fi

if [ -n "$sums_url" ]; then
  curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --retry-delay 2 -o "${workdir}/SHA256SUMS" "$sums_url"
  if [ -n "$keyring" ]; then
    command -v gpgv >/dev/null 2>&1 || die "gpgv is required to verify SHA256SUMS.asc against ${keyring}."
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --retry-delay 2 -o "${workdir}/SHA256SUMS.asc" "$sums_asc_url"
    gpgv --keyring "$keyring" "${workdir}/SHA256SUMS.asc" "${workdir}/SHA256SUMS" \
      || die "GPG signature verification failed for SHA256SUMS.asc."
  elif [ -n "${SPOTLIGHT_GPG_FINGERPRINT:-}" ]; then
    command -v gpg >/dev/null 2>&1 || die "gpg is required when SPOTLIGHT_GPG_FINGERPRINT is set."
    expected_fp=$(printf '%s' "$SPOTLIGHT_GPG_FINGERPRINT" | tr -d ' \t\n\r' | tr '[:lower:]' '[:upper:]')
    case "$expected_fp" in
      *[!0-9A-F]*|"") die "Invalid SPOTLIGHT_GPG_FINGERPRINT (expected hex fingerprint)." ;;
    esac
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 3 --retry-delay 2 -o "${workdir}/SHA256SUMS.asc" "$sums_asc_url"
    gpg_status=$(gpg --batch --status-fd 1 --verify "${workdir}/SHA256SUMS.asc" "${workdir}/SHA256SUMS" 2>/dev/null) \
      || die "GPG signature verification failed for SHA256SUMS.asc."
    printf '%s\n' "$gpg_status" | awk -v fp="$expected_fp" '
      $1 == "[GNUPG:]" && $2 == "VALIDSIG" && (toupper($3) == fp || toupper($12) == fp) { found = 1 }
      END { exit(found ? 0 : 1) }
    ' || die "GPG signature did not match SPOTLIGHT_GPG_FINGERPRINT."
  fi
  sums_sha=$(awk -v target="$name" '{
    f = $2
    sub(/^\*/, "", f)
    if (f == target) { print tolower($1); exit }
  }' "${workdir}/SHA256SUMS")
  if [ -z "$sums_sha" ]; then
    die "SHA256SUMS does not contain an entry for ${name}."
  fi
  if [ "$actual_sha" != "$sums_sha" ]; then
    die "SHA-256 mismatch against SHA256SUMS for ${name}: expected ${sums_sha}, got ${actual_sha}."
  fi
  verified=1
fi

if [ -n "$api_sha" ]; then
  if [ "$actual_sha" != "$api_sha" ]; then
    die "SHA-256 mismatch against GitHub release digest for ${name}: expected ${api_sha}, got ${actual_sha}."
  fi
  verified=1
fi

if [ "$verified" -ne 1 ]; then
  if [ "${SPOTLIGHT_ALLOW_UNVERIFIED:-0}" = "1" ]; then
    printf '%s\n' "Warning: no SHA-256 checksum available for ${name}; proceeding because SPOTLIGHT_ALLOW_UNVERIFIED=1." >&2
  else
    die "Refusing to install unverified package ${name} (no SHA256SUMS or release digest found). Set SPOTLIGHT_ALLOW_UNVERIFIED=1 to override."
  fi
fi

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
    arch_pacman_install gtk3
    pacman -U --noconfirm "$package"
    ;;
esac
