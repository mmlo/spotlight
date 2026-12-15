"""On the designated VM, use Firefox and the Rust test harness with a clean profile."""
import http.server
import os
import pathlib
import subprocess
import sys
import tempfile
import threading

firefox, test = (str(pathlib.Path(arg).resolve()) for arg in sys.argv[1:3])


class Fixture(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        self.wfile.write(b"<title>Spotlight Firefox fixture</title>")
        if self.path == "/new-firefox-visit":
            served.set()

    def log_message(self, *args):
        pass


served = threading.Event()
with tempfile.TemporaryDirectory(prefix="sl-firefox-", dir="/var/tmp") as temp, \
        http.server.HTTPServer(("127.0.0.1", 0), Fixture) as server:
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    home = pathlib.Path(temp)
    config = home / "config"
    root = config / "mozilla/firefox"
    profile = root / "profile"
    profile.mkdir(parents=True)
    (root / "profiles.ini").write_text("[Profile0]\nName=Fixture\nIsRelative=1\nPath=profile\nDefault=1\n")
    (profile / "user.js").write_text('''
user_pref("toolkit.telemetry.enabled", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.startup.firstrunSkipsHomepage", true);
user_pref("network.dns.localDomains", "demo.test");
user_pref("network.proxy.type", 1);
user_pref("network.proxy.http", "127.0.0.1");
user_pref("network.proxy.http_port", 1);
user_pref("network.proxy.ssl", "127.0.0.1");
user_pref("network.proxy.ssl_port", 1);
user_pref("network.proxy.no_proxies_on", "localhost,127.0.0.1,demo.test");
user_pref("dom.security.https_only_mode", false);
user_pref("dom.security.https_first", false);
''')
    runtime = home / "r"
    runtime.mkdir(mode=0o700)
    env = dict(os.environ, HOME=temp, XDG_CONFIG_HOME=str(config), XDG_RUNTIME_DIR=str(runtime),
               XDG_CACHE_HOME=str(home/"cache"), MOZ_HEADLESS="1", SPOTLIGHT_FIREFOX_FIXTURE="synthetic")
    with (home / "browser.log").open("wb") as log:
        p = subprocess.Popen([firefox, "--headless", "--no-remote", "--profile", str(profile),
                              f"http://demo.test:{server.server_port}/new-firefox-visit"], env=env,
                             stdout=log, stderr=log)
        try:
            if not served.wait(22):
                raise RuntimeError("Synthetic Firefox page did not load: " + log.name
                    + "\n" + (home/"browser.log").read_text(errors="replace")[-3000:])
            for _ in range(20):
                assert p.poll() is None, "Firefox exited before the query"
                attempt = subprocess.run([test, "--ignored", "--exact",
                                          "live_firefox_history_requires_no_extension"],
                                         env=env, capture_output=True, text=True, timeout=8)
                if attempt.returncode == 0:
                    print(attempt.stdout, end="")
                    break
                threading.Event().wait(.25)
            else:
                if "Err` value: BrowserBusy" not in attempt.stdout:
                    raise RuntimeError(attempt.stdout + attempt.stderr)
                import sqlite3
                places = profile / "places.sqlite"
                print("Firefox aberto: Spotlight recebeu SQLITE_BUSY com a visita sintética.")
                with places.open("rb") as file:
                    print("Cabeçalho SQLite (modos escrita/leitura):", tuple(file.read(20)[18:20]))
                try:
                    with sqlite3.connect(places.as_uri() + "?mode=ro", uri=True, timeout=.15) as db:
                        print("SQLite independente, modo de journal:", db.execute("PRAGMA journal_mode").fetchone()[0])
                        db.execute("SELECT COUNT(*) FROM moz_places").fetchone()
                except sqlite3.OperationalError as error:
                    print("SQLite independente:", error)
                p.terminate()
                p.wait(timeout=8)
                closed = subprocess.run([test, "--ignored", "--exact",
                    "live_firefox_history_requires_no_extension"],env=env,text=True,capture_output=True,timeout=8)
                print("Firefox fechado:", closed.stdout.strip())
                if closed.returncode:
                    raise RuntimeError(closed.stderr + closed.stdout)
        finally:
            if p.poll() is None:
                p.terminate()
                try:
                    p.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()
            server.shutdown()
