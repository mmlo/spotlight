export const PROTOCOL_VERSION = 1;
const SCAN_LIMIT = 5_000;
const RESPONSE_BUDGET = 480 * 1024;
const encoder = new TextEncoder();

function normalizedHost(host) {
  if (typeof host !== "string" || host.length > 253 ||
      !host.includes(".") ||
      !/^[a-z0-9-]+(?:\.[a-z0-9-]+)+$/.test(host) ||
      host.split(".").some(label => label.length > 63 ||
        label.startsWith("-") || label.endsWith("-"))) {
    return false;
  }
  try { return new URL("https://" + host).hostname === host; }
  catch { return false; }
}

export function validRequest(message) {
  return message?.v === PROTOCOL_VERSION && message.type === "search" &&
    Number.isSafeInteger(message.id) && message.id >= 0 &&
    Number.isInteger(message.limit) && message.limit >= 1 && message.limit <= 201 &&
    normalizedHost(message.host);
}

function historyItem(item, host) {
  if (!item || typeof item.url !== "string" || !Number.isFinite(item.lastVisitTime) || item.lastVisitTime <= 0) {
    return null;
  }
  let url;
  try { url = new URL(item.url); }
  catch { return null; }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password ||
      (url.hostname !== host && !url.hostname.endsWith("." + host))) {
    return null;
  }
  if (url.href.length > 4096) return {oversized: true};
  const timestamp = Math.trunc(item.lastVisitTime / 1000);
  if (!Number.isSafeInteger(timestamp) || timestamp <= 0) return null;
  return {
    sortTime: item.lastVisitTime,
    item: {
      url: url.href,
      title: typeof item.title === "string" ? item.title.slice(0, 512).replace(/[\x00-\x1f\x7f]/g, " ") : "",
      last_visit_unix_seconds: timestamp
    }
  };
}

export async function searchHistory(request, historyApi) {
  const raw = await historyApi.search({
    text: request.host,
    startTime: 0,
    maxResults: SCAN_LIMIT
  });
  const parsed = raw.slice(0, SCAN_LIMIT)
    .map(item => historyItem(item, request.host)).filter(Boolean);
  const candidates = parsed.filter(candidate => !candidate.oversized)
    .sort((left, right) => right.sortTime - left.sortTime);
  const seen = new Set();
  const items = [];
  let remaining = RESPONSE_BUDGET;
  let truncated = raw.length >= SCAN_LIMIT || parsed.some(candidate => candidate.oversized);
  for (const {item} of candidates) {
    if (seen.has(item.url)) continue;
    const size = encoder.encode(JSON.stringify(item)).byteLength + 1;
    if (items.length >= request.limit || size > remaining) {
      truncated = true;
      break;
    }
    seen.add(item.url);
    remaining -= size;
    items.push(item);
  }
  return {v: PROTOCOL_VERSION, type: "results", id: request.id, items, truncated};
}
