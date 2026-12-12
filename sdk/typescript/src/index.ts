import { dirname, join } from "node:path";
import {
  absolutePath, browserBinding, browserData, checkWait, decodeDesktop, decodeFile, decodePrepared, prepareArgs, redactToolError,
} from "./browser.js";
import { checkEvents, decodeEvents } from "./events.js";
import { object, Stdio, ToolError } from "./stdio.js";
import { BROWSER_KEYS } from "./types.js";
import type {
  Action, ActOptions, Batch, Button, ConnectOptions, ExecuteOptions, Execution,
  ExecutionMode, Fields, Frame, Health, Intent, Observation, ObserveOptions, Result,
  BrowserDialogOptions, BrowserDialogState, BrowserDispatch, BrowserElement, BrowserPage, BrowserPointerOptions,
  BrowserKey, BrowserPrepareOptions, BrowserState, BrowserStateOptions, BrowserTabOptions, BrowserTabs, BrowserTarget,
  BrowserDesktop, BrowserEventsOptions, BrowserEventsRead, BrowserEventsResult, BrowserEventsStarted,
  BrowserEventsStopped, BrowserInput, BrowserTypeOptions, BrowserUploadOptions,
  DesktopFileOptions, DesktopFileReceipt, Point, PreparedBrowser, ScreenshotOptions, Tool, ValidateOptions,
} from "./types.js";

export * from "./types.js";
export { ComputerError, ToolError, TransportError } from "./stdio.js";

const protocolVersion = "2024-11-05";
const exe = process.platform === "win32" ? ".exe" : "";

function checkMode(mode: ExecutionMode) {
  if (!["background_preferred", "background_only", "takeover_only"].includes(mode)) {
    throw new TypeError("Invalid execution mode");
  }
  return mode;
}

function fileSelection(files: readonly string[]) {
  if (!Array.isArray(files) || files.length < 1 || files.length > 32) {
    throw new RangeError("Expected 1 to 32 files");
  }
  return Array.from(files, absolutePath);
}

function decodeDialog(result: Fields, page: BrowserPage, inspect: boolean): Result<BrowserDialogState | BrowserDispatch> {
  const data = browserData(result);
  if (data.target_id !== page.target_id || data.tab_id !== page.tab_id) {
    throw new Error("Unexpected browser dialog reply");
  }
  if (!inspect) {
    if (data.effect !== "dispatched") throw new Error("Missing dialog dispatch confirmation");
    return { data: { ...page, effect: "dispatched" } };
  }
  if (data.dialog === null) return { data: { ...page, dialog: null } };
  if (!object(data.dialog)) throw new Error("Missing browser dialog state");
  const { dialog_id, kind, message } = data.dialog;
  if (typeof dialog_id !== "string" || !dialog_id || typeof message !== "string"
    || (kind !== "alert" && kind !== "prompt" && kind !== "confirm" && kind !== "beforeunload")) {
    throw new Error("Invalid browser dialog state");
  }
  return { data: { ...page, dialog: { dialog_id, kind, message } } };
}

function decode<T>(name: string, result: Fields, binding?: Fields, windowCapture?: { id: string; image: boolean }): Result<T> {
  const data = name.startsWith("browser_") || binding ? browserData(result) : result.structuredContent;
  if (!object(data) || typeof result.isError !== "boolean") throw new Error("Invalid MCP tool result");
  if (result.isError) throw new ToolError(data);
  if (!Array.isArray(result.content)) throw new Error("Missing MCP tool content");
  if (name === "computer_use" && (!Array.isArray(data.actions) || !data.actions.length)) {
    throw new Error("Missing action progress");
  }
  if (name === "computer_execute" && data.final_outcome !== "performed") {
    throw new Error("Missing execution confirmation");
  }
  if (binding && (data.target_id !== binding.target_id
    || (name === "get_browser_state" || binding.tab_id !== undefined) && data.tab_id !== binding.tab_id)) {
    throw new Error("Unexpected browser page binding");
  }
  if (name === "browser_close") {
    if (data.closed !== true) throw new Error("Missing browser close confirmation");
  } else if (name.startsWith("browser_") && (data.effect !== "dispatched" || !data.tab_id)) {
    throw new Error("Missing browser dispatch confirmation");
  }
  const output: Result<T> = { data: data as T };
  const frame = data.screenshot ?? data.metadata;
  if (object(frame) && typeof frame.capture_id === "string") output.capture_id = frame.capture_id;
  for (const item of result.content) {
    if (item.type !== "image") continue;
    if (output.png || item.mimeType !== "image/png" || typeof item.data !== "string") {
      throw new Error("Unexpected MCP image");
    }
    const bytes = Buffer.from(item.data, "base64");
    if (!bytes.length || item.data.length % 4 || bytes.length !== Buffer.byteLength(item.data, "base64")) {
      throw new Error("Invalid image encoding");
    }
    output.png = bytes;
  }
  if (name === "computer_screenshot" && !output.png) throw new Error("Missing screenshot");
  if (windowCapture && (!object(frame) || frame.capture_scope !== "window"
    || frame.capture_window_id !== windowCapture.id || !!output.png !== windowCapture.image
    || (windowCapture.image && !output.capture_id))) {
    throw new Error("Unexpected window capture");
  }
  return output;
}

export class Computer {
  #browserBinding?: ReturnType<typeof browserBinding>;
  private constructor(private readonly rpc: Stdio, private readonly mode: ExecutionMode,
                      private readonly windowCaptureSupported: boolean) {}

  static async connect(options: ConnectOptions = {}): Promise<Computer> {
    const { mcpPath = "target/release/alice-computer-mcp" + exe,
      sidecarPath = join(dirname(mcpPath), "alice-computer" + exe),
      executionMode = "background_preferred" } = options;
    checkMode(executionMode);
    const rpc = new Stdio({ ...options, mcpPath, sidecarPath });
    try {
      const windowCapture = await rpc.request("initialize", {
        protocolVersion, capabilities: {},
        clientInfo: { name: "alice-computer-typescript", version: "0.1.0" },
      }, reply => {
        if (reply.protocolVersion !== protocolVersion) throw new Error("Unsupported MCP protocol");
        const capabilities = reply.capabilities;
        return object(capabilities) && object(capabilities.experimental)
          && object(capabilities.experimental["alice/windowCapture"]);
      });
      rpc.initialized();
      return new Computer(rpc, executionMode, windowCapture);
    } catch (error) {
      await rpc.close();
      throw error;
    }
  }

  close() { return this.rpc.close(); }

  tools(): Promise<Tool[]> {
    return this.rpc.request("tools/list", {}, result => {
      if (!Array.isArray(result.tools)) throw new Error("Invalid tool list");
      return result.tools;
    });
  }

  #call<T>(name: string, args: object, windowCapture?: { id: string; image: boolean }) {
    if (windowCapture && !this.windowCaptureSupported) {
      throw new ToolError({ error: { code: "UNSUPPORTED", message: "MCP lacks isolated window capture" } });
    }
    const page = (name === "get_browser_state" || name.startsWith("browser_") && name !== "browser_close")
      && object(args) ? { target_id: args.target_id, tab_id: args.tab_id } : undefined;
    return this.rpc.request("tools/call", { name, arguments: args }, result => decode<T>(name, result, page, windowCapture),
      name === "computer_use" || name === "computer_execute" || name.startsWith("browser_"));
  }

  health() { return this.#call<Health>("computer_health", {}); }

  browserPrepare<H extends boolean = true>(options: {
    allow_launch: true; profile?: { mode: "isolated_new"; name?: never }; headless?: H;
  }): Promise<Result<PreparedBrowser & { profile: "isolated_new"; headless: H }>>;
  browserPrepare<H extends boolean = true>(options: {
    allow_launch: true; profile: { mode: "isolated_named"; name: string }; headless?: H;
  }): Promise<Result<PreparedBrowser & { profile: "isolated_named"; headless: H }>>;
  browserPrepare(options: Extract<BrowserPrepareOptions, { allow_launch: false }>):
    Promise<Result<PreparedBrowser & { profile: "existing"; headless: null }>>;
  browserPrepare(options: BrowserPrepareOptions): Promise<Result<PreparedBrowser>>;
  async browserPrepare(options: BrowserPrepareOptions) {
    const args = prepareArgs(options);
    return this.rpc.request("tools/call", { name: "browser_prepare", arguments: args }, result => {
      const prepared = decodePrepared(result, {
        mode: args.profile?.mode ?? "isolated_new", headless: args.allow_launch ? args.headless ?? true : null,
      });
      this.#browserBinding = browserBinding(prepared.data);
      return prepared;
    }, true);
  }

  async browserReconnect({ target_id }: BrowserTarget) {
    if (typeof target_id !== "string" || !target_id.trim()) throw new TypeError("Browser reconnect requires target_id");
    return this.rpc.request("tools/call", { name: "browser_reconnect", arguments: { target_id } }, result => {
      const prepared = decodePrepared(result, { target_id, previous: this.#browserBinding });
      this.#browserBinding = browserBinding(prepared.data);
      return prepared;
    }, true);
  }

  async browserDesktop({ target_id, tab_id, action }: BrowserPage & {
    action: "inspect" | "activate";
  }): Promise<Result<BrowserDesktop>> {
    if (!["inspect", "activate"].includes(action) || ![target_id, tab_id].every(id => typeof id === "string" && id.trim())) {
      throw new TypeError("Browser desktop requires a target_id, tab_id and inspect or activate");
    }
    const page = { target_id, tab_id };
    return this.rpc.request("tools/call", { name: "browser_desktop", arguments: { ...page, action } },
      result => decodeDesktop(result, page), action === "activate");
  }

  browserEvents(options: BrowserEventsOptions & { action: "start" }): Promise<Result<BrowserEventsStarted>>;
  browserEvents(options: BrowserEventsOptions & { action: "read" }): Promise<Result<BrowserEventsRead>>;
  browserEvents(options: BrowserEventsOptions & { action: "stop" }): Promise<Result<BrowserEventsStopped>>;
  browserEvents(options: BrowserEventsOptions): Promise<Result<BrowserEventsResult>>;
  async browserEvents(options: BrowserEventsOptions) {
    const args = { ...options };
    checkEvents(args);
    return this.rpc.request("tools/call", { name: "browser_events", arguments: args },
      result => decodeEvents(result, args), args.action !== "read");
  }

  getBrowserState(options: BrowserStateOptions): Promise<Result<BrowserState>>;
  getBrowserState(options: BrowserTarget & {
    tab_id?: never; scope_ref?: never; continuation?: never; query?: never;
    wait_ms?: never; include_screenshot?: never; max_elements?: never;
  }): Promise<Result<BrowserTabs>>;
  async getBrowserState(options: BrowserTarget & Partial<BrowserStateOptions>) {
    const { tab_id, query, max_elements, include_screenshot, wait_ms, scope_ref, continuation } = options;
    const snapshot = [query, max_elements, include_screenshot, wait_ms, scope_ref, continuation];
    if (tab_id === undefined && snapshot.some(v => v !== undefined)) {
      throw new TypeError("Browser snapshot options require tab_id");
    }
    if (tab_id !== undefined && (typeof tab_id !== "string" || !tab_id.trim())) {
      throw new TypeError("Invalid browser tab_id");
    }
    if (continuation !== undefined) {
      if (typeof continuation !== "string" || !continuation.trim()) throw new TypeError("Invalid browser continuation");
      if ([scope_ref, query, max_elements, wait_ms].some(v => v !== undefined)) {
        throw new TypeError("A continuation accepts only tab identity and include_screenshot");
      }
    }
    if (scope_ref !== undefined && (typeof scope_ref !== "string" || !scope_ref.trim() || wait_ms !== undefined)) {
      throw new TypeError("Provide a nonempty scope_ref without wait_ms");
    }
    if (wait_ms !== undefined) {
      if (!tab_id || typeof query !== "string" || !query.trim()) {
        throw new TypeError("wait_ms requires a browser tab_id and a nonempty query");
      }
      checkWait(wait_ms);
    }
    if (max_elements !== undefined && (!Number.isInteger(max_elements) || max_elements < 1 || max_elements > 256)) {
      throw new RangeError("max_elements must be an integer between 1 and 256");
    }
    return this.#call<BrowserTabs | BrowserState>("get_browser_state", options);
  }

  browserNavigate(options: BrowserPage & { url: string }) {
    return this.#call<BrowserDispatch>("browser_navigate", options);
  }

  async browserClick(options: BrowserInput) {
    checkWait(options.wait_ms);
    return this.#call<BrowserDispatch>("browser_click", options);
  }

  #browserFile<T>(name: string, { target_id, tab_id, ref }: BrowserElement,
    args: object, decode: (result: Fields, page: BrowserPage) => Result<T>) {
    if (![target_id, tab_id, ref].every(v => typeof v === "string" && v.trim())) {
      throw new TypeError("Browser file actions require a target_id, tab_id and ref");
    }
    const page = { target_id, tab_id };
    return this.rpc.request("tools/call", { name, arguments: { ...page, ref, ...args } },
      result => decode(result, page), true).catch(redactToolError);
  }

  async #browserUpload(name: "browser_set_input_files" | "browser_drop_files", options: BrowserUploadOptions) {
    const paths = fileSelection(options.files);
    return this.#browserFile(name, options, { files: paths },
      (result, page) => decodeFile(result, page, paths.length));
  }

  browserSetInputFiles(options: BrowserUploadOptions) {
    return this.#browserUpload("browser_set_input_files", options);
  }

  /** Drop approved file copies on a main-document drop_files ref. Verify acceptance on the page. */
  browserDropFiles(options: BrowserUploadOptions) {
    return this.#browserUpload("browser_drop_files", options);
  }

  async browserDownload(options: BrowserElement & { destination_root: string }) {
    const destination_root = absolutePath(options.destination_root);
    return this.#browserFile("browser_download", options, { destination_root },
      (result, page) => decodeFile(result, page));
  }

  async browserType({ target_id, tab_id, ref, text, replace, mode, wait_ms }: BrowserTypeOptions) {
    checkWait(wait_ms);
    if (typeof text !== "string" || (mode !== undefined && mode !== "insert_text" && mode !== "keystrokes")) {
      throw new TypeError("Invalid browser typing mode or text");
    }
    if (mode === "keystrokes" && !/^[\x20-\x7e]{1,256}$/.test(text)) {
      throw new RangeError("Keystrokes require 1 to 256 printable ASCII characters");
    }
    return this.#call<BrowserDispatch>("browser_type", { target_id, tab_id, ref, text, replace, mode, wait_ms });
  }

  async browserPressKey({ target_id, tab_id, ref, key, wait_ms }: BrowserInput & { key: BrowserKey }) {
    checkWait(wait_ms);
    if (![target_id, tab_id, ref].every(v => typeof v === "string" && v.trim())) {
      throw new TypeError("A browser key requires a target_id, tab_id and focusable ref");
    }
    if (!BROWSER_KEYS.includes(key)) throw new TypeError("Unsupported browser key");
    return this.#call<BrowserDispatch>("browser_press_key", { target_id, tab_id, ref, key, wait_ms });
  }

  async browserPointer(options: BrowserPointerOptions) {
    checkWait(options.wait_ms);
    const { kind, ref, destination_ref, delta_x, delta_y } = options;
    if (kind === "drag") {
      if (typeof ref !== "string" || !ref.trim() || typeof destination_ref !== "string"
        || !destination_ref.trim() || destination_ref === ref) {
        throw new TypeError("Drag requires distinct ref and destination_ref");
      }
      if (delta_x !== undefined || delta_y !== undefined) throw new TypeError("Drag takes no scroll deltas");
    } else if (destination_ref !== undefined) {
      throw new TypeError("Only drag accepts destination_ref");
    }
    return this.#call<BrowserDispatch>("browser_pointer", options);
  }

  async browserTab(options: BrowserTabOptions) {
    if (options.action === "close" && !options.tab_id) throw new TypeError("Closing a tab requires tab_id");
    if (options.action === "new" && options.tab_id !== undefined) throw new TypeError("Opening a tab takes no tab_id");
    return this.#call<BrowserDispatch>("browser_tab", options);
  }

  async browserClose(options: BrowserTarget) {
    const closed = await this.#call<{ closed: true }>("browser_close", options);
    this.#browserBinding = undefined;
    return closed;
  }

  browserDialog(options: BrowserDialogOptions & { action: "inspect" }): Promise<Result<BrowserDialogState>>;
  browserDialog(options: BrowserDialogOptions & { action: "accept" | "dismiss" }): Promise<Result<BrowserDispatch>>;
  browserDialog(options: BrowserDialogOptions): Promise<Result<BrowserDialogState | BrowserDispatch>>;
  async browserDialog(options: BrowserDialogOptions) {
    const { target_id, tab_id, action, dialog_id, prompt_text } = options;
    const inspect = action === "inspect";
    if (inspect) {
      if (dialog_id !== undefined) throw new TypeError("Inspect takes no dialog_id");
    } else if ((action !== "accept" && action !== "dismiss") || typeof dialog_id !== "string" || !dialog_id.trim()) {
      throw new TypeError("Accept and dismiss require a dialog_id");
    }
    if (prompt_text !== undefined) {
      if (action !== "accept" || typeof prompt_text !== "string") {
        throw new TypeError("prompt_text requires an accept action on a prompt");
      }
      if (/[\uD800-\uDFFF]/u.test(prompt_text)) throw new TypeError("Invalid UTF-8 prompt_text");
      if (Buffer.byteLength(prompt_text, "utf8") > 4096) throw new RangeError("prompt_text exceeds 4096 UTF-8 bytes");
    }
    const page = { target_id, tab_id };
    try {
      return await this.rpc.request("tools/call", {
        name: "browser_dialog", arguments: { ...page, action, dialog_id, prompt_text },
      }, result => decodeDialog(result, page, inspect), !inspect);
    } catch (error) {
      if (prompt_text === undefined) throw error;
      // Keep diagnostic payloads from echoing a prompt answer.
      redactToolError(error);
    }
  }

  async observe(options: ObserveOptions = {}) {
    if (options.screenshot_scope === "window") {
      if (typeof options.window_id !== "string" || !options.window_id.trim()
        || !(options.include_screenshot || options.screenshot_metadata)) {
        throw new TypeError("Window capture requires window_id and include_screenshot or screenshot_metadata");
      }
      return this.#call<Observation>("computer_observe", { ...options, window_id: options.window_id, screenshot_scope: "window" },
        { id: options.window_id, image: !!options.include_screenshot });
    }
    if (options.screenshot_scope !== undefined && options.screenshot_scope !== "display") {
      throw new TypeError("Invalid screenshot_scope");
    }
    return this.#call<Observation>("computer_observe", options);
  }

  async screenshot(options: ScreenshotOptions = {}) {
    const { window_id, screen_id } = options;
    if ("window_id" in options && window_id === undefined) throw new TypeError("Missing window_id");
    if (window_id !== undefined && screen_id !== undefined) throw new TypeError("Choose either window_id or screen_id");
    for (const id of [window_id, screen_id]) {
      if (id !== undefined && (typeof id !== "string" || !id.trim())) throw new TypeError("Capture requires a non-empty ID");
    }
    return this.#call<{ metadata: Frame }>("computer_screenshot", { ...options, window_id, screen_id },
      window_id !== undefined ? { id: window_id, image: true } : undefined);
  }

  validate(options: ValidateOptions) {
    return this.#call<{ valid: true; element_id?: string }>("computer_validate", options);
  }

  async act(actions: readonly Action[], { execution_mode = this.mode, ...options }: ActOptions = {}) {
    if (options.browser_target_id !== undefined || options.browser_tab_id !== undefined) {
      const ids = [options.window_id, options.browser_target_id, options.browser_tab_id];
      if (!ids.every(id => typeof id === "string" && id.trim())) {
        throw new TypeError("Browser input requires window_id, browser_target_id and browser_tab_id together");
      }
      if (!actions.some(a => a.type !== "wait" && a.type !== "screenshot")) {
        throw new TypeError("Browser-bound batches require a desktop input action");
      }
    }
    return this.#call<Batch>("computer_use", { ...options, actions, execution_mode: checkMode(execution_mode) });
  }

  async click(x: number, y: number, options: ActOptions & { capture_id: string; button?: Button }) {
    if (typeof options?.capture_id !== "string" || !options.capture_id) {
      throw new TypeError("click requires a capture_id from the latest PNG");
    }
    const { button = "left", ...args } = options;
    return this.act([{ type: "click", x, y, button }], args);
  }

  /** Ask the running app that owns the selected window to open approved file copies. */
  openFiles(options: DesktopFileOptions) {
    return this.#desktopFiles("open_files", options);
  }

  /** Send copies to a receiver at window-local points on macOS or physical pixels on Windows. */
  async dropFiles({ window_id, files, x, y }: DesktopFileOptions & Point) {
    if (![x, y].every(v => Number.isFinite(v) && v >= 0)) {
      throw new RangeError("Expected finite non-negative window coordinates");
    }
    return this.#desktopFiles("drop_files", { window_id, files }, { x, y });
  }

  async #desktopFiles(operation: "open_files" | "drop_files", { window_id, files }: DesktopFileOptions,
    point?: Point): Promise<Result<DesktopFileReceipt>> {
    if (typeof window_id !== "string" || !window_id.trim()) {
      throw new TypeError("Desktop file delivery requires a window_id");
    }
    const intent = { operation, target_window_id: window_id, files: fileSelection(files), ...point };
    const args = { intent, strategy: "pixel_only", execution_mode: "background_only", fallback_policy: "deny" };
    return this.rpc.request("tools/call", { name: "computer_execute", arguments: args }, (result): Result<DesktopFileReceipt> => {
      const { data, png } = decode<Execution>("computer_execute", result);
      const detail = data.verification?.detail;
      const verified = operation === "drop_files";
      if (data.fallback_used !== false || "error" in data || data.outcome_unknown || png
        || data.verification?.verified !== verified
        || (detail !== "backend=mac-native; route=background_" + operation
          && detail !== "backend=win-native; route=background_" + operation)) {
        throw new Error("Invalid desktop file receipt");
      }
      // Exclude echoed inputs and arbitrary diagnostics from the response.
      return { data: { final_outcome: "performed", fallback_used: false, verification: { detail, verified } } };
    }, true).catch(redactToolError);
  }

  async execute(intent: Intent, { execution_mode = this.mode, ...options }: ExecuteOptions = {}) {
    return this.#call<Execution>("computer_execute", { ...options, intent, execution_mode: checkMode(execution_mode) });
  }
}
