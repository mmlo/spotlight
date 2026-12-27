#!/bin/sh
# Launch the real GTK panel callbacks against a throwaway home under Xvfb.
set -eu
ulimit -c 0
cd "$(dirname "$0")/.."
sandbox=$(mktemp -d)
trap 'rm -rf -- "$sandbox"' EXIT HUP INT TERM
mkdir -p "$sandbox/config/mozilla/firefox/Test" "$sandbox/config/google-chrome/Default" "$sandbox/data/applications" "$sandbox/state" "$sandbox/cache" "$sandbox/runtime"
chmod 700 "$sandbox/runtime"
ln -s /usr/share/icons "$sandbox/data/icons"
ln -s /usr/share/mime "$sandbox/data/mime"
touch "$sandbox/synthetic-fixture"
cat > "$sandbox/config/mimeapps.list" <<'EOF'
[Default Applications]
x-scheme-handler/http=google-chrome.desktop
x-scheme-handler/https=google-chrome.desktop
EOF
cat > "$sandbox/fake-browser" <<'EOF'
#!/bin/sh
printf '%s\n' "$1" > "$SPOTLIGHT_TEST_HOME/opened-url"
EOF
chmod 700 "$sandbox/fake-browser"
cat > "$sandbox/data/applications/google-chrome.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Spotlight Test Browser
Exec="$sandbox/fake-browser" %u
MimeType=x-scheme-handler/http;x-scheme-handler/https;
EOF
cat > "$sandbox/fake-firefox" <<'EOF'
#!/bin/sh
printf '%s\n' "$1" > "$SPOTLIGHT_TEST_HOME/opened-firefox-url"
EOF
chmod 700 "$sandbox/fake-firefox"
cat > "$sandbox/data/applications/org.mozilla.firefox.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Firefox Fixture
Icon=firefox
Exec="$sandbox/fake-firefox" %u
MimeType=x-scheme-handler/http;x-scheme-handler/https;
EOF
cat > "$sandbox/config/mozilla/firefox/profiles.ini" <<'EOF'
[Profile0]
Name=Test
IsRelative=1
Path=Test
Default=1
EOF
python3 - "$sandbox/config/mozilla/firefox/Test/places.sqlite" <<'PYDATA'
import sqlite3, sys, time
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, title TEXT, last_visit_date INTEGER, hidden INTEGER, visit_count INTEGER)")
    db.execute("INSERT INTO moz_places VALUES (1, ?, ?, ?, 0, 1)", ("https://fixture.test/page", "Firefox hit", time.time_ns() // 1000))
PYDATA
cat > "$sandbox/data/applications/spotlight-test-zebra.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Spotlight Test Zebra
Exec=/usr/bin/true
EOF
cat > "$sandbox/config/google-chrome/Local State" <<'EOF'
{"profile":{"last_used":"Default","info_cache":{"Default":{"name":"Synthetic"}}}}
EOF
python3 - "$sandbox/config/google-chrome/Default/History" <<'PY'
import sqlite3, sys, time
with sqlite3.connect(sys.argv[1]) as db:
    db.executescript("""
    CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, last_visit_time INTEGER, visit_count INTEGER, hidden INTEGER);
    CREATE TABLE visits (id INTEGER PRIMARY KEY, url INTEGER, visit_time INTEGER, transition INTEGER);
    """)
    windows_epoch_us = 11_644_473_600_000_000
    now_us = time.time_ns() // 1000 + windows_epoch_us
    for n in range(1, 10):
        age_s = ((10 - n) * 15) if n >= 5 else (86400 + (5 - n) * 60)
        stamp = now_us - age_s * 1_000_000
        db.execute("INSERT INTO urls VALUES (?, ?, ?, ?, 1, 0)", (n, f"https://x.com/page/{n}", f"Post {n}", stamp))
        db.execute("INSERT INTO visits VALUES (?, ?, ?, 0)", (n, n, stamp))
    db.execute("INSERT INTO urls VALUES (42, 'https://notx.com/fake', 'Not X', 42, 1, 0)")
    db.execute("INSERT INTO visits VALUES (42, 42, 42, 0)")
    db.execute("INSERT INTO urls VALUES (50, 'https://fixture.test/page', 'Fixture page', 50, 1, 0)")
    db.execute("INSERT INTO visits VALUES (50, 50, 50, 0)")
PY
# Resolve the test binary from Cargo's output without touching Cargo's normal HOME
# after switching to the fixture (which intentionally has no Rust toolchain).
if [ -n "${SPOTLIGHT_TEST_BIN:-}" ]; then
  binary="$SPOTLIGHT_TEST_BIN"
else
  binary=$(cargo test --locked --bin spotlight --no-run --message-format=json |
    python3 -c 'import json,sys; print(next(x["executable"] for x in map(json.loads, sys.stdin) if x.get("executable") and x["target"]["name"] == "spotlight"))')
fi
for test_name in \
  ui_tests::browser_history_and_app_recents_through_panel \
  ui_tests::image_and_silent_video_preview_and_modes_work \
  ui_tests::scrollable_results_lazy_hydration_and_navigation \
  ui_tests::universal_preview_buffer_emoji_devtools_and_live_theme
do
  rm -f "$sandbox/config/spotlight/preferences.ini"
  env HOME="$sandbox" SPOTLIGHT_TEST_HOME="$sandbox" SPOTLIGHT_LANG=pt-BR XDG_CONFIG_HOME="$sandbox/config" \
      XDG_DATA_HOME="$sandbox/data" XDG_STATE_HOME="$sandbox/state" XDG_CACHE_HOME="$sandbox/cache" \
      XDG_CONFIG_DIRS="$sandbox/config" XDG_DATA_DIRS="$sandbox/data:/usr/share" GSETTINGS_SCHEMA_DIR=/usr/share/glib-2.0/schemas \
      XDG_RUNTIME_DIR="$sandbox/runtime" GIO_USE_VFS=local GTK_USE_PORTAL=0 GDK_BACKEND=x11 NO_AT_BRIDGE=1 \
      XDG_CURRENT_DESKTOP=GNOME GSETTINGS_BACKEND=memory CHROME_CONFIG_HOME="$sandbox/config" \
      timeout 40s xvfb-run -a -s "-screen 0 1280x900x24" dbus-run-session -- "$binary" --ignored --exact "$test_name"
done
