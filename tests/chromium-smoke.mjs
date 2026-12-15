// Run only on the designated test VM. Arguments: Chrome for Testing binary,
// built Spotlight binary, built chromium-history Rust test binary.
// Use SPOTLIGHT_CFT_NO_SANDBOX=1 ONLY on the isolated VM if it disallows user
// namespaces. Chrome can visit only the local HTTP fixture; no real profile.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import { mkdtemp, mkdir, readdir, readFile, rm, writeFile, cp } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as sleep } from "node:timers/promises";

const [chrome, spotlight, rustTests] = process.argv.slice(2).map(arg => resolve(arg));
assert(chrome && spotlight && rustTests, "Provide Chrome, Spotlight, and Rust integration-test binary");
const base = await mkdtemp("/var/tmp/sl-chrome-");
const runtime = join(base, "r");
const home = join(base, "h");
const config = join(home, ".config");
const extension = join(base, "extension");
const server = createServer((req, res) => {
  res.setHeader("Content-Type", "text/html");
  res.end('<title>demo.test - synthetic history</title><p>Spotlight fixture</p>');
});
await new Promise(ok => server.listen(0, "127.0.0.1", ok));
const port = server.address().port;
const env = { ...process.env, HOME: home, XDG_CONFIG_HOME: config, XDG_RUNTIME_DIR: runtime,
  XDG_DATA_HOME: join(base, "d"), XDG_STATE_HOME: join(base, "s"), XDG_CACHE_HOME: join(base, "c"),
  CHROME_CONFIG_HOME: config, SPOTLIGHT_CFT_FIXTURE: "synthetic" };
const browsers = [];

function cli(file, args) {
  const result = spawnSync(file, args, {env, encoding:"utf8", timeout:7000});
  assert.equal(result.status, 0, [file, result.error, result.stdout, result.stderr].join(" "));
  process.stdout.write(result.stdout);
}

function start(label) {
  const child = spawn(chrome, [
    "--headless=new", "--remote-debugging-pipe", "--no-first-run", "--no-default-browser-check",
    "--disable-background-networking", "--disable-sync", "--disable-component-update", "--no-proxy-server",
    "--host-resolver-rules=MAP demo.test 127.0.0.1,MAP other.test 127.0.0.1,MAP * ~NOTFOUND,EXCLUDE localhost",
    ...(process.env.SPOTLIGHT_CFT_NO_SANDBOX === "1" ? ["--no-sandbox"] : []),
    "--disable-dev-shm-usage", "--disable-gpu", "--disable-features=HttpsUpgrades",
    "--user-data-dir=" + join(base, label), "--load-extension=" + extension,
    "--disable-extensions-except=" + extension, "about:blank"
  ], {env, stdio:["ignore","ignore","pipe","pipe","pipe"]});
  browsers.push(child);
  let nextId = 0;
  let queue = "";
  let diagnostics = "";
  const pending = new Map();
  child.stderr.on("data", data => { diagnostics = (diagnostics + data).slice(-4000); });
  child.stdio[3].on("error", () => {});
  child.stdio[4].on("data", data => {
    queue += data.toString("utf8");
    for (let end; (end = queue.indexOf("\0")) >= 0;) {
      const m = JSON.parse(queue.slice(0, end));
      queue = queue.slice(end + 1);
      const waiter = pending.get(m.id);
      if (!waiter) continue;
      pending.delete(m.id);
      clearTimeout(waiter.timer);
      if (m.error) waiter.reject(new Error(JSON.stringify(m.error)));
      else waiter.resolve(m.result);
    }
  });
  child.on("exit", code => {
    for (const job of pending.values()) {
      clearTimeout(job.timer);
      job.reject(new Error("Chrome exited: " + code + "\n" + diagnostics));
    }
    pending.clear();
  });
  return (method, params = {}, sessionId) => new Promise((resolve, reject) => {
    const id = ++nextId;
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error("VM Chrome timed out: " + method + "\n" + diagnostics));
    }, 9000);
    pending.set(id, {resolve,reject,timer});
    child.stdio[3].write(JSON.stringify({id, method, params, sessionId}) + "\0");
  });
}

async function waitFor(check, message) {
  for (let i = 0; i < 70; i++) {
    const result = await check();
    if (result) return result;
    await sleep(100);
  }
  throw new Error(message);
}

async function nativeConnections(count) {
  return waitFor(async () => {
    const names = await readdir(join(runtime, "spot-hist")).catch(() => []);
    return names.filter(n => n.startsWith("google-chrome-for-testing-")).length === count;
  }, "Wrong number of connected synthetic profiles: " + count);
}

async function evaluate(cdp, sessionId, expression) {
  const result = await cdp("Runtime.evaluate", { expression, awaitPromise:true, returnByValue:true }, sessionId);
  assert(!result.exceptionDetails, JSON.stringify(result.exceptionDetails));
  return result.result.value;
}

async function connect(cdp, id) {
  const popup = "chrome-extension://" + id + "/popup.html";
  const {targetId} = await cdp("Target.createTarget", {url:popup});
  const {sessionId} = await cdp("Target.attachToTarget", {targetId, flatten:true});
  await waitFor(() => evaluate(cdp,sessionId,
    "!!(globalThis.chrome?.permissions && document.getElementById('toggle') && !document.getElementById('toggle').disabled)"),
    "The unpacked extension popup did not initialize");
  assert.equal(await evaluate(cdp, sessionId,
    "chrome.permissions.contains({permissions:['history']})"), true);
  await evaluate(cdp, sessionId, "chrome.storage.local.set({enabled:true})");
  return sessionId;
}

async function navigate(cdp, hostname, path) {
  const {targetId} = await cdp("Target.createTarget", {url:"about:blank"});
  const {sessionId} = await cdp("Target.attachToTarget", {targetId, flatten:true});
  const url = "http://" + hostname + ":" + port + path;
  const opened = await cdp("Page.navigate", {url}, sessionId);
  assert(!opened.errorText, opened.errorText);
  await waitFor(() => evaluate(cdp, sessionId,
    "document.readyState === 'complete' && location.href === " + JSON.stringify(url) +
    " && document.title.includes('synthetic history')"), "Synthetic page did not load");
  await sleep(1250); // ensure distinct second-resolution last-visit timestamps
}

try {
  await mkdir(runtime, {mode:0o700}); await mkdir(config, {recursive:true});
  const source = join(dirname(fileURLToPath(import.meta.url)), "..", "browser-extension");
  await cp(source, extension, {recursive:true});
  // Test-only fixture: pregrant the optional history permission in an isolated
  // copy. This changes neither production worker nor ZIP and does not test the
  // browser UI consent prompt. Mock tests exercise permission routing.
  const manifestFile = join(extension, "manifest.json");
  const manifest = JSON.parse(await readFile(manifestFile));
  assert(manifest.optional_permissions.includes("history"));
  manifest.permissions.push("history");
  delete manifest.optional_permissions;
  await writeFile(manifestFile, JSON.stringify(manifest));
  const id = createHash("sha256").update(extension).digest("hex").slice(0,32)
    .replace(/[0-9a-f]/g, digit => String.fromCharCode(97+parseInt(digit,16)));
  cli(spotlight, ["--register-history-extension","google-chrome-for-testing",id]);

  const registration = join(config, "google-chrome-for-testing", "NativeMessagingHosts");
  for (const label of ["profile-1", "profile-2"]) {
    // An explicit --user-data-dir also relocates Chromium's user-level host manifest.
    const dir = join(base, label, "NativeMessagingHosts");
    await mkdir(dir, {recursive:true});
    const name = "com.mmlo.spotlight_history.json";
    await cp(join(registration, name), join(dir, name));
  }

  const browser = start("profile-1");
  const worker = await connect(browser, id);
  await nativeConnections(1);
  await navigate(browser, "demo.test", "/old");
  await navigate(browser, "other.test", "/ignored-title-match");
  await navigate(browser, "demo.test", "/new");
  cli(rustTests, ["--ignored","--exact","open_chromium_profile_returns_current_visit"]);

  const other = start("profile-2");
  const otherWorker = await connect(other,id);
  await nativeConnections(2);
  cli(rustTests, ["--ignored","--exact","ambiguous_chromium_profiles_are_not_queried"]);
  await evaluate(other, otherWorker, "chrome.storage.local.set({enabled:false})");
  await evaluate(browser, worker, "chrome.storage.local.set({enabled:false})");
  await nativeConnections(0);
  cli(rustTests, ["--ignored","--exact","disconnected_chromium_profile_does_not_provide_history"]);
} finally {
  for (const child of browsers) {
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGTERM");
      await new Promise(done => {
        const timer = setTimeout(() => { child.kill("SIGKILL"); done(); }, 2500);
        child.once("exit", () => { clearTimeout(timer); done(); });
      });
    }
  }
  await new Promise(done => server.close(done));
  await rm(base, {recursive:true, force:true});
}
