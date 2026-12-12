import { isAbsolute } from "node:path";
import { object, ToolError } from "./stdio.js";
import type {
  BrowserDesktop, BrowserDownload, BrowserPage, BrowserPrepareOptions, BrowserProfile, BrowserUpload, Fields,
  PreparedBrowser, Result, WindowInfo,
} from "./types.js";

export function prepareArgs(options: BrowserPrepareOptions): BrowserPrepareOptions {
  const { allow_launch, profile, headless } = options;
  if (Object.keys(options).some(k => !["allow_launch", "profile", "headless"].includes(k))) {
    throw new TypeError("Unexpected browserPrepare option");
  }
  if (headless !== undefined && (allow_launch !== true || typeof headless !== "boolean")) {
    throw new TypeError("headless requires an isolated browser and a boolean");
  }
  if (profile === undefined && allow_launch === true) return { allow_launch, headless };
  if (object(profile)) {
    const { mode, name } = profile;
    if (mode === "isolated_named" && allow_launch === true && Object.keys(profile).length === 2
      && typeof name === "string" && /^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$/.test(name)) {
      return { allow_launch, profile: { mode, name }, headless };
    }
    if (Object.keys(profile).length === 1) {
      if (mode === "isolated_new" && allow_launch === true) return { allow_launch, profile: { mode }, headless };
      if (mode === "existing" && allow_launch === false) return { allow_launch, profile: { mode } };
    }
  }
  throw new TypeError("Invalid browser profile or launch consent");
}

export function browserData(result: Fields) {
  const data = result.structuredContent;
  if (!object(data) || typeof result.isError !== "boolean") throw new Error("Invalid MCP browser result");
  if (result.isError) throw new ToolError(data);
  if (data.outcome_unknown || data.final_outcome === "outcome_unknown" || "error" in data) {
    throw new Error("Unconfirmed browser result");
  }
  return data;
}

function checkBinding(data: Fields, mode: unknown, headless: unknown): asserts data is Fields & PreparedBrowser {
  const { target_id, tab_id, tabs, lifecycle } = data;
  if ((mode !== "isolated_new" && mode !== "isolated_named" && mode !== "existing")
    || data.profile !== mode || data.headless !== headless
    || (mode === "existing" ? headless !== null : typeof headless !== "boolean")
    || typeof target_id !== "string" || !target_id.trim() || typeof tab_id !== "string" || !tab_id.trim()
    || !Array.isArray(tabs) || !tabs.some(tab => tab.tab_id === tab_id)
    || !tabs.every(tab => typeof tab.tab_id === "string" && tab.tab_id.trim())) {
    throw new Error("Unexpected browser binding");
  }
  if (lifecycle !== undefined && (!object(lifecycle)
    || lifecycle.process_ends_with_session !== (mode !== "existing")
    || lifecycle.profile_persists_after_session !== (mode !== "isolated_new"))) {
    throw new Error("Unexpected browser lifecycle");
  }
}

export function browserBinding(data: PreparedBrowser) {
  // Keep only identifiers copied out of the mutable public result.
  const { target_id, profile, headless, tabs } = data;
  return { target_id, profile, headless, tabs: new Set(tabs.map(tab => tab.tab_id)) };
}

export function decodePrepared(result: Fields, expected:
  | { mode: BrowserProfile["mode"]; headless: boolean | null }
  | { target_id: string; previous?: ReturnType<typeof browserBinding> },
): Result<PreparedBrowser> {
  const data = browserData(result);
  if ("mode" in expected) checkBinding(data, expected.mode, expected.headless);
  else checkBinding(data, expected.previous?.profile ?? data.profile,
    expected.previous ? expected.previous.headless : data.headless);
  if ("target_id" in expected) {
    const { target_id, previous } = expected;
    if (data.target_id === target_id || previous && (previous.target_id !== target_id
      || data.tabs.some(tab => previous.tabs.has(tab.tab_id)))) {
      throw new Error("Reconnect did not rotate the browser binding");
    }
  }
  return { data };
}

export function checkWait(wait_ms?: number) {
  if (wait_ms !== undefined && (!Number.isInteger(wait_ms) || wait_ms < 0 || wait_ms > 10_000)) {
    throw new RangeError("wait_ms must be an integer between 0 and 10000");
  }
}

export function decodeDesktop(result: Fields, page: BrowserPage): Result<BrowserDesktop> {
  const { target_id, tab_id, window_id, window, active, tab_visible } = browserData(result);
  if (target_id !== page.target_id || tab_id !== page.tab_id || typeof window_id !== "string" || !window_id.trim()
    || !object(window) || window.id !== window_id || typeof active !== "boolean" || active !== window.active
    || typeof tab_visible !== "boolean") {
    throw new Error("Unconfirmed browser window");
  }
  return { data: { ...page, window_id, active, tab_visible, window: window as WindowInfo } };
}

export function absolutePath(path: string): string {
  if (typeof path !== "string" || !isAbsolute(path) || /[\0\uD800-\uDFFF]/u.test(path)) {
    throw new TypeError("An absolute UTF-8 browser file path is required");
  }
  return path;
}

export function decodeFile(result: Fields, page: BrowserPage, count: number): Result<BrowserUpload>;
export function decodeFile(result: Fields, page: BrowserPage): Result<BrowserDownload>;
export function decodeFile(result: Fields, page: BrowserPage, count?: number): Result<BrowserUpload | BrowserDownload> {
  const data = browserData(result);
  if (data.target_id !== page.target_id || data.tab_id !== page.tab_id || data.effect !== "dispatched") {
    throw new Error("Unconfirmed browser file dispatch");
  }
  if (count !== undefined) {
    if (data.file_count !== count) throw new Error("Unexpected upload count");
    return { data: { ...page, effect: "dispatched", file_count: count } };
  }
  const { download_id, bytes } = data;
  if (typeof download_id !== "string" || !/^[A-Za-z0-9_.-]+$/.test(download_id) || [".", ".."].includes(download_id)
    || typeof bytes !== "number" || !Number.isSafeInteger(bytes) || bytes < 0) {
    throw new Error("Invalid download confirmation");
  }
  return { data: { ...page, effect: "dispatched", download_id, bytes } };
}

export function redactToolError(error: unknown): never {
  if (!(error instanceof ToolError)) throw error;
  const code = /^(?:[A-Z][A-Z0-9_]{0,95}|-?[0-9]+)$/.test(error.code) ? error.code : "TOOL_ERROR";
  throw new ToolError({ error: { code, outcome_unknown: error.outcome_unknown, retryable: false } });
}
