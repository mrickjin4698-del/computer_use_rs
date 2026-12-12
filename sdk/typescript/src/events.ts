import { browserData, checkWait } from "./browser.js";
import { object } from "./stdio.js";
import type {
  BrowserEvent, BrowserEventKind, BrowserEventsOptions, BrowserEventsResult, Fields, Result,
} from "./types.js";

function uint(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

export function checkEvents(options: BrowserEventsOptions) {
  const { target_id, action, tab_id, network, after, limit, wait_ms } = options;
  if (typeof target_id !== "string" || !target_id.trim() || !["start", "read", "stop"].includes(action)) {
    throw new TypeError("Browser events require a target_id and start, read or stop");
  }
  if (action !== "start" && (tab_id !== undefined || network !== undefined)) {
    throw new TypeError("Only start accepts tab_id and network");
  }
  if (tab_id !== undefined && (typeof tab_id !== "string" || !tab_id.trim())) throw new TypeError("Invalid tab_id");
  if (network !== undefined && typeof network !== "boolean") throw new TypeError("network must be a boolean");
  if (action !== "read" && [after, limit, wait_ms].some(v => v !== undefined)) {
    throw new TypeError("Only read accepts after, limit and wait_ms");
  }
  if (after !== undefined && !uint(after)) throw new RangeError("after must be a non-negative safe integer");
  if (limit !== undefined && (!uint(limit) || limit < 1 || limit > 256)) throw new RangeError("limit must be 1 to 256");
  checkWait(wait_ms);
}

const kinds = new Set<BrowserEventKind>([
  "tab_opened", "tab_changed", "tab_closed", "request", "response", "finished", "failed",
]);

export function decodeEvents(result: Fields, args: BrowserEventsOptions): Result<BrowserEventsResult> {
  const data = browserData(result);
  const { target_id, active, tab_id, network, next_after } = data;
  if (target_id !== args.target_id || active !== (args.action !== "stop")) {
    throw new Error("Unexpected event listener state");
  }
  if (args.action === "stop") return { data: { target_id, active: false } };
  if ((tab_id !== null && (typeof tab_id !== "string" || !tab_id.trim()))
    || typeof network !== "boolean" || !uint(next_after)) throw new Error("Invalid event listener binding");
  const state = { target_id, active: true as const, tab_id, network, next_after };
  if (args.action === "start") {
    if (tab_id !== (args.tab_id ?? null) || network !== (args.network ?? false) || next_after !== 0) {
      throw new Error("Unconfirmed event listener");
    }
    return { data: state };
  }
  const { events, has_more, dropped, timed_out, tabs_truncated, network_partial } = data;
  if (!Array.isArray(events) || events.length > (args.limit ?? 64) || !uint(dropped) || typeof has_more !== "boolean"
    || typeof timed_out !== "boolean" || typeof tabs_truncated !== "boolean" || typeof network_partial !== "boolean") {
    throw new Error("Invalid event page");
  }
  // Copy only recognized metadata. Raw traffic never belongs in the public event log.
  let prev = args.after ?? 0;
  const filtered: BrowserEvent[] = [];
  for (const item of events) {
    if (!object(item) || !uint(item.seq) || item.seq <= prev || typeof item.kind !== "string"
      || !kinds.has(item.kind as BrowserEventKind) || (!network && !item.kind.startsWith("tab_"))
      || typeof item.tab_id !== "string" || !item.tab_id.trim() || (tab_id !== null && tab_id !== item.tab_id)) {
      throw new Error("Unexpected browser event");
    }
    const event: BrowserEvent = { seq: item.seq, kind: item.kind as BrowserEventKind, tab_id: item.tab_id };
    for (const key of ["origin", "request_id", "method", "resource_type"] as const) {
      if (item[key] === undefined) continue;
      if (typeof item[key] !== "string") throw new Error("Invalid event metadata");
      event[key] = item[key];
    }
    if (event.origin !== undefined && !/^https?:\/\/[^/@?#\s]+$/.test(event.origin)) {
      throw new Error("Invalid event origin");
    }
    for (const key of ["status", "duration_ms", "encoded_bytes"] as const) {
      if (item[key] === undefined) continue;
      if (!uint(item[key])) throw new Error("Invalid numeric event metadata");
      event[key] = item[key];
    }
    if (item.from_disk_cache !== undefined) {
      if (typeof item.from_disk_cache !== "boolean") throw new Error("Invalid event cache metadata");
      event.from_disk_cache = item.from_disk_cache;
    }
    filtered.push(event);
    prev = event.seq;
  }
  if (next_after !== prev) throw new Error("Invalid event cursor");
  return { data: { ...state, events: filtered, has_more, dropped, timed_out, tabs_truncated, network_partial } };
}
