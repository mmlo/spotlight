import test from "node:test";
import assert from "node:assert/strict";
import {searchHistory, validRequest} from "../history.js";

const req = {v: 1, type: "search", id: 5, host: "demo.test", limit: 2};
const search = rows => ({search(params) {
  assert.deepEqual(params, {text: req.host, startTime: 0, maxResults: 5000});
  return Promise.resolve(rows);
}});
const row = (url, lastVisitTime = 1700000000123, title = "Teste") => ({url, lastVisitTime, title});

test("rejects malformed, foreign message types and arbitrary URL queries", () => {
  assert.ok(validRequest(req));
  for (const bad of [
    null, {...req, type: "delete"}, {...req, v: 2}, {...req, id: -1},
    {...req, id: Number.MAX_SAFE_INTEGER + 1}, {...req, limit: 202}, {...req, limit: 0},
    {...req, host: "https://demo.test"}, {...req, host: "/demo.test"}, {...req, host: "demo.test:443"},
    {...req, host: "demo.test."}, {...req, host: "UPPER.test"}, {...req, host: "-demo.test"}
  ]) assert.equal(validRequest(bad), false);
});

test("strict HTTP(S) host acceptance, canonical deduplication, exact visit time and recency", async () => {
  const result = await searchHistory(req, search([
    row("https://demo.test/path", 1_690_000_000_123),
    row("https://demo.test/path", 1_695_000_000_999, "Revisita"),
    row("https://www.demo.test/"),
    row("https://another.test/demo.test"),
    row("https://another.test/", 1_790_000_000_999, "demo.test"),
    row("https://notdemo.test/"),
    row("https://demo.test.other.test/"),
    row("https://demo.test@another.test/"),
    row("https://user:pass@demo.test/"),
    row("ftp://demo.test/"),
    row("https://demo.test/badtime", Infinity)
  ]));
  assert.deepEqual(result, {v: 1, type: "results", id: 5, truncated: false, items: [
    {url: "https://www.demo.test/", title: "Teste", last_visit_unix_seconds: 1_700_000_000},
    {url: "https://demo.test/path", title: "Revisita", last_visit_unix_seconds: 1_695_000_000}
  ]});
});

test("query, result and wire caps are reported without partial URLs", async () => {
  const result = await searchHistory(req, search([
    row("https://demo.test/new"), row("https://demo.test/also"), row("https://demo.test/extra")
  ]));
  assert.equal(result.items.length, 2);
  assert.equal(result.truncated, true);
  const scanned = await searchHistory(req, search(Array.from({length: 5000},
    (_, n) => row("https://other.test/path" + n))));
  assert.deepEqual(scanned.items, []);
  assert.equal(scanned.truncated, true);
  const oversized = await searchHistory(req, search([row("https://demo.test/" + "a".repeat(5000))]));
  assert.deepEqual(oversized.items, []);
  assert.equal(oversized.truncated, true);
  const large = await searchHistory({...req, limit: 201}, search(Array.from({length: 201},
    (_, n) => row("https://demo.test/p/" + n + "/" + "a".repeat(4000),
      1_700_000_000_123, "😀".repeat(256)))));
  assert.equal(large.truncated, true);
  assert.ok(large.items.every(x => x.url.endsWith("a".repeat(4000))));
  assert.ok(new TextEncoder().encode(JSON.stringify(large)).length < 500 * 1024);
});
