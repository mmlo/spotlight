import test from "node:test";
import assert from "node:assert/strict";

function event() {
  const handlers = [];
  return {
    addListener: fn => handlers.push(fn),
    trigger: (...args) => handlers.map(fn => fn(...args))
  };
}
const flush = () => new Promise(resolve => setImmediate(resolve));

test("native bridge is opt-in, search only, and disconnects after revocation", async () => {
  let enabled = false;
  let granted = false;
  let connections = 0;
  let searches = 0;
  let disconnections = 0;
  const seen = [];
  const retries = new Set();
  const port = {
    onMessage: event(),
    onDisconnect: event(),
    postMessage: m => seen.push(m),
    disconnect: () => { disconnections++; port.onDisconnect.trigger(); }
  };
  globalThis.chrome = {
    storage: {
      local: {
        get: async () => ({enabled}),
        set: async state => {
          enabled = state.enabled;
          chrome.storage.onChanged.trigger({enabled: {}}, "local");
        }
      },
      onChanged: event()
    },
    permissions: {contains: async () => granted, onRemoved: event()},
    runtime: {
      onStartup: event(), onInstalled: event(), onMessage: event(),
      connectNative: name => {
        assert.equal(name, "com.mmlo.spotlight_history");
        connections++;
        return port;
      }
    },
    alarms: {
      onAlarm: event(),
      create: async name => retries.add(name),
      clear: async name => retries.delete(name)
    },
    history: {search: async () => {
      searches++;
      return [{url: "https://demo.test/a", lastVisitTime: 1700000000123}];
    }}
  };
  await import("../worker.js");
  await flush();
  assert.equal(connections, 0);
  assert.equal(retries.size, 0);
  await chrome.storage.local.set({enabled: true});
  await flush();
  assert.equal(connections, 0);

  granted = true;
  chrome.runtime.onStartup.trigger();
  await flush();
  assert.equal(connections, 1);
  assert.deepEqual(seen, [{v: 1, type: "ready"}]);

  port.onMessage.trigger({v: 1, type: "delete", id: 1, host: "demo.test", limit: 8});
  await flush();
  assert.equal(searches, 0);
  port.onMessage.trigger({v: 1, type: "search", id: 7, host: "demo.test", limit: 8});
  await flush();
  assert.equal(searches, 1);
  assert.deepEqual(seen.at(-1), {v: 1, id: 7, type: "results", truncated: false,
    items: [{url: "https://demo.test/a", title: "", last_visit_unix_seconds: 1700000000}]});

  granted = false;
  chrome.permissions.onRemoved.trigger({permissions: ["history"]});
  await flush();
  assert.equal(enabled, false);
  assert.equal(retries.size, 0);
  assert.equal(disconnections, 1);
  port.onMessage.trigger({v: 1, type: "search", id: 8, host: "demo.test", limit: 8});
  await flush();
  assert.equal(searches, 1);
});
