import {PROTOCOL_VERSION as v, searchHistory, validRequest} from "./history.js";

const HOST = "com.mmlo.spotlight_history";
const RETRY = "spotlight-reconnect";
const HISTORY = {permissions: ["history"]};
let port = null;
let status = "disconnected";
let refresh = Promise.resolve();
let generation = 0;
let searchInFlight = false;
let retryMinutes = 1;

function active() {
  return Promise.all([
    chrome.storage.local.get("enabled"),
    chrome.permissions.contains(HISTORY)
  ]).then(([state, granted]) => state.enabled === true && granted);
}

function disconnected() {
  const old = port;
  port = null;
  if (old) old.disconnect();
}

async function scheduleRetry() {
  if (!await active() || port) return;
  await chrome.alarms.create(RETRY, {delayInMinutes: retryMinutes});
  retryMinutes = Math.min(8, retryMinutes * 2);
}

async function receive(connection, request) {
  if (!validRequest(request) || port !== connection) return;
  if (searchInFlight) {
    connection.postMessage({v, type: "error", id: request.id});
    return;
  }
  const started = generation;
  searchInFlight = true;
  try {
    if (!await active()) return;
    const reply = await searchHistory(request, chrome.history);
    if (await active() && port === connection && generation === started) {
      connection.postMessage(reply);
    }
  } catch {
    if (port === connection && generation === started) {
      try { connection.postMessage({v, type: "error", id: request.id}); }
      catch { /* Host disconnected. */ }
    }
  } finally {
    searchInFlight = false;
  }
}

async function reconcile() {
  if (!await active()) {
    generation++;
    status = "disabled";
    disconnected();
    await chrome.alarms.clear(RETRY);
    retryMinutes = 1;
    return;
  }
  if (port) return;
  try {
    status = "connecting";
    await chrome.alarms.clear(RETRY);
    if (!await active()) return;
    // Allow the browser to start only the installed, allowlisted native host.
    const connection = chrome.runtime.connectNative(HOST);
    port = connection;
    connection.onMessage.addListener(message => { void receive(connection, message); });
    connection.onDisconnect.addListener(() => {
      const error = chrome.runtime.lastError;
      if (port !== connection) return;
      port = null;
      generation++;
      status = error ? "host-unavailable" : "disconnected";
      void scheduleRetry().catch(() => {});
    });
    connection.postMessage({v, type: "ready"});
    status = "connected";
  } catch {
    disconnected();
    status = "host-unavailable";
    await scheduleRetry();
  }
}

function queueRefresh() {
  refresh = refresh.then(reconcile, reconcile);
  return refresh;
}

function update() { void queueRefresh().catch(() => {}); }
chrome.runtime.onStartup.addListener(update);
chrome.runtime.onInstalled.addListener(update);
chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && "enabled" in changes) update();
});
chrome.permissions.onRemoved.addListener(change => {
  if (change.permissions?.includes("history")) {
    generation++;
    status = "disabled";
    disconnected();
    // Revocation remains effective even if the browser grants it again later.
    void chrome.storage.local.set({enabled: false}).catch(() => {});
    update();
  }
});
chrome.alarms.onAlarm.addListener(alarm => { if (alarm.name === RETRY) update(); });
chrome.runtime.onMessage.addListener((request, sender, reply) => {
  if (sender.id !== chrome.runtime.id ||
      sender.url !== chrome.runtime.getURL("popup.html") ||
      !["refresh", "status"].includes(request?.type)) return false;
  const next = request.type === "refresh" ? queueRefresh() : Promise.resolve();
  next.then(async () => reply({enabled: await active(), status}))
    .catch(() => reply({enabled: false, status: "error"}));
  return true;
});
update();
