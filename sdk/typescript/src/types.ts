export type ExecutionMode = "background_preferred" | "background_only" | "takeover_only";
export interface ConnectOptions {
  /** Executable path, or a command on PATH. */
  mcpPath?: string;
  /** Extra arguments before --sidecar, e.g. for a wrapper script. */
  mcpArgs?: readonly string[];
  sidecarPath?: string;
  timeoutMs?: number;
  executionMode?: ExecutionMode;
}

export interface Point { x: number; y: number }
export interface Size { width: number; height: number }
export interface Rect { origin: Point; size: Size }
export type Button = "left" | "right" | "middle";
export interface Coordinate {
  space: "desktop_physical" | "display_physical" | "display_logical" | "screenshot_pixel" | "screen" | "window";
  point: Point;
  extent: Size;
  dpi: Point;
  display_id?: string;
  frame_id?: string;
}

export type Action =
  | { type: "wait"; duration_ms?: number }
  | { type: "screenshot" }
  | { type: "type"; text: string }
  | { type: "keypress"; keys: readonly string[] }
  | (Point & { type: "click" | "double_click"; button?: Button; keys?: readonly string[] })
  | (Point & { type: "move"; keys?: readonly string[] })
  | (Point & { type: "scroll"; scroll_x: number; scroll_y: number; keys?: readonly string[] })
  | { type: "drag"; path: readonly (Point | readonly [number, number])[]; button?: Button; keys?: readonly string[] };

export type ActOptions = {
  capture_id?: string;
  execution_mode?: ExecutionMode;
  include_screenshot?: boolean;
  include_action_details?: boolean;
} & (
  | { window_id?: string; browser_target_id?: never; browser_tab_id?: never }
  | { window_id: string; browser_target_id: string; browser_tab_id: string }
);

export type Intent =
  | { operation: "focus" | "invoke" | "toggle" | "select" | "expand" | "collapse" | "scroll_into_view"; element_id: string }
  | { operation: "set_value"; element_id: string; value: string }
  | { operation: "set_range_value"; element_id: string; value: number }
  | { operation: "focus_window"; target_window_id: string }
  | { operation: "key_down" | "key_up"; target_window_id: string; key: string }
  | { operation: "hold_key"; target_window_id: string; key: string; duration_ms: number }
  | { operation: "mouse_down" | "mouse_up"; target_window_id: string; at: Coordinate; button?: Button }
  | { operation: "middle_click" | "triple_click"; target_window_id: string; at: Coordinate }
  | { operation: "modifier_click"; target_window_id: string; at: Coordinate; button?: Button; modifier: string };

export interface ExecuteOptions {
  execution_mode?: ExecutionMode;
  strategy?: "semantic_only" | "pixel_only" | "prefer_semantic" | "prefer_pixel";
  fallback_policy?: "allow" | "deny" | "require_explicit";
}

export interface DesktopFileOptions {
  window_id: string;
  /** 1–32 absolute paths under the desktop file root authorized by the host. */
  files: readonly string[];
}

export interface DesktopFileReceipt {
  final_outcome: "performed";
  fallback_used: false;
  verification: { verified: boolean; detail: string };
}

export type ScreenshotOptions =
  | { screen_id?: string; window_id?: never }
  | { screen_id?: never; window_id: string };

export interface ObserveOptions {
  window_id?: string;
  semantic?: boolean;
  capabilities?: boolean;
  /** Read display layout without capturing a frame unless a screenshot option is also set. */
  display_metadata?: boolean;
  include_screenshot?: boolean;
  screenshot_metadata?: boolean;
  /** Default images cover the display. Window capture requires window_id on macOS and Windows. */
  screenshot_scope?: "display" | "window";
  max_depth?: number;
  max_elements?: number;
  compact?: boolean;
  query?: { role?: string; text?: string; actionable_only?: boolean };
  wait_ms?: number;
}

export type ValidateOptions =
  | { window_id: string; element_id?: string }
  | { window_id?: string; element_id: string };

export type Fields = Record<string, unknown>;
export interface Tool { name: string; description: string; inputSchema: Fields }
export interface Result<T> { data: T; png?: Uint8Array; capture_id?: string }

export interface BrowserTarget { target_id: string }
export interface BrowserPage extends BrowserTarget { tab_id: string }
export interface BrowserTab { tab_id: string; title: string; url: string }
export interface BrowserTabs extends BrowserTarget { tabs: BrowserTab[]; tabs_truncated: boolean }
export type BrowserProfile =
  | { mode: "isolated_new"; name?: never }
  | { mode: "isolated_named"; name: string }
  | { mode: "existing"; name?: never };
export type BrowserPrepareOptions =
  | { allow_launch: true; profile?: Exclude<BrowserProfile, { mode: "existing" }>; headless?: boolean }
  | { allow_launch: false; profile: Extract<BrowserProfile, { mode: "existing" }>; headless?: never };
export interface BrowserLifecycle {
  process_ends_with_session: boolean;
  profile_persists_after_session: boolean;
}
export type PreparedBrowser = BrowserPage & BrowserTabs & { lifecycle?: BrowserLifecycle } & (
  | { profile: "isolated_new" | "isolated_named"; headless: boolean }
  | { profile: "existing"; headless: null }
);
export interface BrowserDesktop extends BrowserPage {
  window_id: string; active: boolean; tab_visible: boolean; window: WindowInfo;
}
export type BrowserEventsOptions = BrowserTarget & (
  | { action: "start"; tab_id?: string; network?: boolean; after?: never; limit?: never; wait_ms?: never }
  | { action: "read"; tab_id?: never; network?: never; after?: number; limit?: number; wait_ms?: number }
  | { action: "stop"; tab_id?: never; network?: never; after?: never; limit?: never; wait_ms?: never }
);
export type BrowserEventKind = "tab_opened" | "tab_changed" | "tab_closed" | "request" | "response" | "finished" | "failed";
export interface BrowserEvent {
  seq: number; kind: BrowserEventKind; tab_id: string;
  origin?: string; request_id?: string; method?: string; resource_type?: string; status?: number;
  duration_ms?: number; encoded_bytes?: number; from_disk_cache?: boolean;
}
export interface BrowserEventsStarted extends BrowserTarget {
  active: true; tab_id: string | null; network: boolean; next_after: number;
}
export interface BrowserEventsRead extends BrowserEventsStarted {
  events: BrowserEvent[]; has_more: boolean; dropped: number; timed_out: boolean;
  tabs_truncated: boolean; network_partial: boolean;
}
export interface BrowserEventsStopped extends BrowserTarget { active: false }
export type BrowserEventsResult = BrowserEventsStarted | BrowserEventsRead | BrowserEventsStopped;
interface BrowserRefInfo {
  ref: string; role: string; name: string; frame_depth: number; shadow_depth: number;
}
export interface BrowserContentRef extends BrowserRefInfo { origin?: string }
export type BrowserRefAction = "click" | "pointer" | "type" | "press_key" | "upload" | "drop_files" | "download";
export interface BrowserRef extends BrowserRefInfo, Fields {
  actions: BrowserRefAction[];
  pointer_kinds?: string[];
  multiple?: boolean;
}
export interface BrowserCoverage {
  frames: number; shadow_roots: number; skipped_frames: number;
}
export interface BrowserSnapshot extends Fields {
  title: string; outline: string; refs: BrowserRef[]; truncated: boolean;
  content_refs: BrowserContentRef[]; continuation: string | null; frame_origin?: string;
  coverage: BrowserCoverage;
}
export interface BrowserState extends BrowserPage, BrowserTabs {
  snapshot: BrowserSnapshot;
  wait?: { timed_out: boolean; attempts: number };
}
export type BrowserStateOptions = BrowserPage & {
  /** 1 to 256. */
  max_elements?: number;
  include_screenshot?: boolean;
} & (
  | { continuation: string; scope_ref?: never; query?: never; wait_ms?: never; max_elements?: never }
  | { scope_ref: string; query?: string; wait_ms?: never; continuation?: never }
  | { query: string; wait_ms?: number; scope_ref?: never; continuation?: never }
  | { query?: never; wait_ms?: never; scope_ref?: never; continuation?: never }
);
export interface BrowserElement extends BrowserPage { ref: string }
export interface BrowserUploadOptions extends BrowserElement { files: readonly string[] }
export interface BrowserInput extends BrowserElement {
  /** Wait for a stable, actionable element for up to 10000 ms. Defaults to 1000. */
  wait_ms?: number;
}
export const BROWSER_KEYS = Object.freeze([
  "Enter", "Tab", "Shift+Tab", "Escape", "Backspace", "Delete",
  "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "Space",
] as const);
export type BrowserKey = typeof BROWSER_KEYS[number];
export interface BrowserTypeOptions extends BrowserInput {
  text: string; replace?: boolean; mode?: "insert_text" | "keystrokes";
}
export type BrowserPointerOptions = BrowserInput & (
  | { kind: "drag"; destination_ref: string; delta_x?: never; delta_y?: never }
  | { kind: "hover" | "right_click" | "double_click" | "scroll";
      delta_x?: number; delta_y?: number; destination_ref?: never }
);
export interface BrowserDispatch extends BrowserPage {
  effect: "dispatched";
  wait?: { attempts: number; elapsed_ms: number; stable: boolean; timed_out: false };
}
export interface BrowserUpload extends BrowserDispatch { file_count: number }
export interface BrowserDownload extends BrowserDispatch { download_id: string; bytes: number }
export type BrowserTabOptions =
  | (BrowserTarget & { action: "new"; tab_id?: never })
  | (BrowserPage & { action: "close" });

export interface BrowserDialog {
  dialog_id: string;
  kind: "alert" | "prompt" | "confirm" | "beforeunload";
  message: string;
}
export interface BrowserDialogState extends BrowserPage { dialog: BrowserDialog | null }
export type BrowserDialogOptions = BrowserPage & (
  | { action: "inspect"; dialog_id?: never; prompt_text?: never }
  | { action: "accept"; dialog_id: string; prompt_text?: string }
  | { action: "dismiss"; dialog_id: string; prompt_text?: never }
);

export interface Health extends Fields {
  ready: boolean; initialized: boolean; session_open: boolean; session_count: number;
  sidecar_pid: number; input_monitor_available: boolean; background_only_supported: boolean;
  window_capture_supported?: boolean;
  approval_profile: "conservative" | "balanced" | "autonomous";
}
export interface Frame extends Fields {
  capture_scope?: "display" | "window";
  frame_id: string; display_id: string | null; width: number; height: number; format: string;
  capture_id?: string; capture_window_id?: string; desktop_origin: Point; pixel_to_desktop_scale: Point | null;
}
export interface DisplayInfo extends Fields {
  id: string; name: string | null; primary: boolean;
  physical_bounds: Rect; work_area: Rect; physical_size: Size; logical_size: Size;
  dpi: Point; scale: Point;
}
export interface DisplayTopology extends Fields {
  displays: DisplayInfo[]; primary_display_id: string | null;
  virtual_desktop_bounds: Rect; topology_generation: number;
}
export interface WindowInfo extends Fields {
  id: string; title: string; active: boolean; bounds: Coordinate;
  class_name?: string;
  process_id: number | null; screen_id: string | null;
}
export interface ElementInfo extends Fields {
  id: string; role: string; control_type: string; enabled: boolean; focused: boolean;
  name?: string | null; child_ids?: string[]; bounds?: Coordinate | null;
  value_summary?: string | null; text_summary?: string | null;
  capabilities: Record<string, boolean | undefined>;
}
export interface Observation extends Fields {
  session_id: string; windows: WindowInfo[]; target_window: WindowInfo | null;
  display: DisplayInfo[]; display_topology: DisplayTopology | null;
  capabilities: Record<string, boolean>; capability_profile: Fields | null;
  semantic: (Fields & { elements: ElementInfo[]; root_element_id: string }) | null;
  generation: number | null; truncated: boolean; screenshot: Frame | null;
  query?: { matched_count: number; scanned_count: number; timed_out: boolean; attempts: number };
}
export interface Execution extends Fields {
  final_outcome: string; explanation: string; fallback_used: boolean;
  verification: Fields & { verified: boolean };
}
export interface Progress {
  index: number; type: string; status?: string; duration_ms?: number;
  outcome?: string; verified?: boolean; fallback_used?: boolean; result?: Execution;
}
export interface Batch {
  actions: Progress[]; screenshot: Frame | null; window_id: string | null;
  coordinate_frame_id: string | null; result_frame_id: string | null;
}
