// Compile the packaged declarations as a consumer. This file is never executed.
import { Computer, type Action } from "@alice-computer/sdk";

declare const computer: Computer;
const selected = { window_id: "target", files: ["/approved/report.txt"] } as const;
const opened = await computer.openFiles(selected);
const performed: "performed" = opened.data.final_outcome;
const dropped = await computer.dropFiles({ ...selected, x: 20, y: 15.5 });
const delivered: boolean = dropped.data.verification.verified;
// @ts-expect-error a drop needs a window-local point
await computer.dropFiles(selected);
// @ts-expect-error desktop file delivery cannot request takeover
await computer.openFiles({ ...selected, execution_mode: "takeover_only" });
// @ts-expect-error a desktop file request must identify a window
await computer.openFiles({ files: selected.files });
const shot = await computer.screenshot({ window_id: "w" });
const scope: "window" | "display" | undefined = shot.data.metadata.capture_scope;
await computer.observe({ window_id: "w", screenshot_scope: "window", include_screenshot: true });
// @ts-expect-error window and display selectors are mutually exclusive
await computer.screenshot({ window_id: "w", screen_id: "d" });
const { data: layout } = await computer.observe({ display_metadata: true });
const bounds = layout.display_topology?.virtual_desktop_bounds;
const widths: number[] = layout.display.map(display => display.physical_size.width);
const actions: Action[] = [
  { type: "wait", duration_ms: 0 },
  { type: "drag", path: [[1, 1], { x: 2, y: 3 }] },
];
await computer.act(actions, { execution_mode: "background_only" });
const view = await computer.observe({
  window_id: "w", semantic: true, compact: true, query: { actionable_only: true }, wait_ms: 200,
});
const element_id = view.data.semantic?.elements[0]?.id;
if (element_id) {
  await computer.validate({ element_id });
  await computer.execute({ operation: "invoke", element_id });
}
if (view.capture_id) await computer.click(1, 2, { capture_id: view.capture_id });

// @ts-expect-error click requires an explicit binding
await computer.click(1, 2);
// @ts-expect-error semantic value must be a number
await computer.execute({ operation: "set_range_value", element_id: "e", value: "1" });
// @ts-expect-error validation requires a window or element id
await computer.validate({});
// @ts-expect-error unknown execution modes must be rejected
await computer.act(actions, { execution_mode: "auto" });

const { data: ready } = await computer.browserPrepare({ allow_launch: true });
const fresh: "isolated_new" = ready.profile;
const headless: true = ready.headless;
const named = await computer.browserPrepare({ allow_launch: true, profile: { mode: "isolated_named", name: "docs" } });
const persists: boolean | undefined = named.data.lifecycle?.profile_persists_after_session;
const attached = await computer.browserPrepare({ allow_launch: false, profile: { mode: "existing" } });
const external: null = attached.data.headless;
const visible = await computer.browserPrepare({ allow_launch: true, headless: false });
const headed: false = visible.data.headless;
// @ts-expect-error existing instances keep their current UI mode
await computer.browserPrepare({ allow_launch: false, profile: { mode: "existing" }, headless: false });
// @ts-expect-error existing never launches
await computer.browserPrepare({ allow_launch: true, profile: { mode: "existing" } });
// @ts-expect-error named profiles require a name
await computer.browserPrepare({ allow_launch: true, profile: { mode: "isolated_named" } });
// @ts-expect-error caller-supplied endpoints are forbidden
await computer.browserPrepare({ allow_launch: false, profile: { mode: "existing", endpoint: "invalid" } });
const target = { target_id: ready.target_id };
const page = { ...target, tab_id: ready.tab_id };
const { data: desktop } = await computer.browserDesktop({ ...page, action: "inspect" });
const pid: number | null = desktop.window.process_id;
const binding = { window_id: desktop.window_id, browser_target_id: desktop.target_id, browser_tab_id: desktop.tab_id };
await computer.act(actions, binding);
await computer.click(10, 20, { ...binding, capture_id: "C" });
// @ts-expect-error browser input also requires the native window
await computer.act(actions, { browser_target_id: desktop.target_id, browser_tab_id: desktop.tab_id });
// @ts-expect-error browser input also requires the selected tab
await computer.act(actions, { window_id: desktop.window_id, browser_target_id: desktop.target_id });
// @ts-expect-error a browser target alone cannot select a native window
await computer.browserDesktop({ ...target, action: "activate" });
const started = await computer.browserEvents({ ...page, action: "start", network: true });
const listening: true = started.data.active;
const batch = await computer.browserEvents({ ...target, action: "read", after: started.data.next_after, wait_ms: 20 });
const statuses: (number | undefined)[] = batch.data.events.map(event => event.status);
const cached: boolean | undefined = batch.data.events[0]?.from_disk_cache;
const elapsed: number | undefined = batch.data.events[0]?.duration_ms;
const encoded: number | undefined = batch.data.events[0]?.encoded_bytes;
const partial: boolean = batch.data.network_partial;
const stopped: false = (await computer.browserEvents({ ...target, action: "stop" })).data.active;
// @ts-expect-error reads keep the original listener scope
await computer.browserEvents({ ...page, action: "read" });
// @ts-expect-error start takes no cursor
await computer.browserEvents({ ...target, action: "start", after: 0 });
// @ts-expect-error stop takes no network flag
await computer.browserEvents({ ...target, action: "stop", network: false });
// @ts-expect-error headers are excluded from event metadata
batch.data.events[0]!.headers;
const tabs = await computer.getBrowserState(target);
const urls: string[] = tabs.data.tabs.map(t => t.url);
await computer.browserNavigate({ ...page, url: "https://example.org/" });
const state = await computer.getBrowserState({ ...page, query: "Search", wait_ms: 500, include_screenshot: true });
const attempts: number | undefined = state.data.wait?.attempts;
const section = state.data.snapshot.content_refs[0]!;
const origin: string | undefined = section.origin;
const scoped = await computer.getBrowserState({ ...page, scope_ref: section.ref, query: "Search", max_elements: 8 });
const frameOrigin: string | undefined = scoped.data.snapshot.frame_origin;
const cursor: string | null = scoped.data.snapshot.continuation;
if (cursor) await computer.getBrowserState({ ...page, continuation: cursor, include_screenshot: true });
// @ts-expect-error continuation requires a tab
await computer.getBrowserState({ ...target, continuation: "C" });
// @ts-expect-error continuation already carries the page size
await computer.getBrowserState({ ...page, continuation: "C", max_elements: 10 });
// @ts-expect-error continuation cannot change scope
await computer.getBrowserState({ ...page, continuation: "C", scope_ref: section.ref });
// @ts-expect-error scoped snapshots cannot wait
await computer.getBrowserState({ ...page, query: "Search", scope_ref: section.ref, wait_ms: 1 });
// @ts-expect-error content references are read only
section.actions;
const ref = state.data.snapshot.refs[0]!.ref;
const multiple: boolean | undefined = state.data.snapshot.refs[0]!.multiple;
const upload = await computer.browserSetInputFiles({ ...page, ref, files: ["/approved/test.txt"] as const });
const fileCount: number = upload.data.file_count;
const zone = state.data.snapshot.refs.find(r => r.actions.includes("drop_files"));
if (zone) {
  const dropped = await computer.browserDropFiles({ ...page, ref: zone.ref, files: ["/drop/test.txt"] as const });
  const droppedCount: number = dropped.data.file_count;
  const dispatched: "dispatched" = dropped.data.effect;
  // @ts-expect-error a confirmed drop returns metadata only
  dropped.data.files;
}
// @ts-expect-error file drops require a list of paths
await computer.browserDropFiles({ ...page, ref, files: "/drop/test.txt" });
// @ts-expect-error file drops need an explicit target ref
await computer.browserDropFiles({ ...page, files: ["/drop/test.txt"] });
const download = await computer.browserDownload({ ...page, ref, destination_root: "/approved" });
const downloadId: string = download.data.download_id;
const bytes: number = download.data.bytes;
// @ts-expect-error a file list must be an array
await computer.browserSetInputFiles({ ...page, ref, files: "/approved/test.txt" });
// @ts-expect-error download must target a directory
await computer.browserDownload({ ...page, ref });
const frameDepth: number = state.data.snapshot.refs[0]!.frame_depth;
const skippedFrames: number = state.data.snapshot.coverage.skipped_frames;
const { data: { dialog } } = await computer.browserDialog({ ...page, action: "inspect" });
if (dialog && dialog.kind === "prompt") {
  const reply = await computer.browserDialog({ ...page, action: "accept", dialog_id: dialog.dialog_id, prompt_text: "" });
  const confirmed: "dispatched" = reply.data.effect;
}
// @ts-expect-error dialog mutation requires the current dialog ID
await computer.browserDialog({ ...page, action: "dismiss" });
// @ts-expect-error only accept takes prompt_text
await computer.browserDialog({ ...page, action: "dismiss", dialog_id: "D", prompt_text: "hello" });
// @ts-expect-error inspecting a dialog takes no previous dialog_id
await computer.browserDialog({ ...page, action: "inspect", dialog_id: "D" });
await computer.browserType({ ...page, ref, text: "Search", replace: true, wait_ms: 0 });
await computer.browserType({ ...page, ref, text: "Search", mode: "keystrokes" });
await computer.browserType({ ...page, ref, text: "搜索", mode: "insert_text" });
const key = await computer.browserPressKey({ ...page, ref, key: "Shift+Tab", wait_ms: 500 });
const stable: boolean | undefined = key.data.wait?.stable;
const keyEffect: "dispatched" = key.data.effect;
// @ts-expect-error no auto-fallback typing
await computer.browserType({ ...page, ref, text: "Search", mode: "auto" });
// @ts-expect-error no global browser key dispatch
await computer.browserPressKey({ ...page, key: "Enter" });
// @ts-expect-error unsupported keyboard shortcut
await computer.browserPressKey({ ...page, ref, key: "Ctrl+L" });
await computer.browserClick({ ...page, ref, wait_ms: 500 });
await computer.browserPointer({ ...page, ref, kind: "hover", wait_ms: 500 });
await computer.browserPointer({ ...page, ref, kind: "drag", destination_ref: "p1:2" });
// @ts-expect-error drag requires a destination ref
await computer.browserPointer({ ...page, ref, kind: "drag" });
// @ts-expect-error drag has no scroll deltas
await computer.browserPointer({ ...page, ref, kind: "drag", destination_ref: "p1:2", delta_y: 1 });
// @ts-expect-error only drag accepts destination_ref
await computer.browserPointer({ ...page, ref, kind: "hover", destination_ref: "p1:2" });
const created = await computer.browserTab({ ...target, action: "new" });
await computer.browserTab({ ...target, action: "close", tab_id: created.data.tab_id });
const reconnected = await computer.browserReconnect(target);
const freshTab: string = reconnected.data.tab_id;
await computer.browserClose({ target_id: reconnected.data.target_id });
// @ts-expect-error reconnect only takes a target
await computer.browserReconnect({ ...target, tab_id: page.tab_id });
// @ts-expect-error launch must be explicitly allowed
await computer.browserPrepare({});
// @ts-expect-error list-only calls have no snapshot
tabs.data.snapshot;
// @ts-expect-error taking a screenshot requires a tab
await computer.getBrowserState({ ...target, include_screenshot: true });
// @ts-expect-error waiting requires a browser query
await computer.getBrowserState({ ...page, wait_ms: 500 });
// @ts-expect-error tab close needs a tab ID
await computer.browserTab({ ...target, action: "close" });
// @ts-expect-error desktop capture IDs cannot target browser actions
await computer.browserClick({ ...page, capture_id: "C" });
