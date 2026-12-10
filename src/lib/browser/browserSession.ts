/**
 * Browser sessions: a terminal-dock tab that shows a local dev server's page
 * in a native view laid over the tab (`src-tauri/src/browser`).
 *
 * The page is not in this document. It is a separate native webview with no
 * route to GitPulse's commands, and this module is the whole of what the
 * frontend says to it: the `cmd_browser_*` commands, the `browser-pane` page
 * events, and the pure rules for where the view goes and when it shows
 * (`BrowserSession.svelte` wires them to a tab).
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { bytesToBase64, MAX_CLIPBOARD_IMAGE_BYTES } from "../terminal/clipboardImage";

/** Where a pane sits, in window points from the content area's top-left. */
export interface PaneBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Scratch screenshot path paired with an inline PNG data URL for element-picker overlays. */
export interface BrowserSnapshotPreview {
  path: string;
  data_url: string;
}

/** Bounding box of a picked DOM element in the child webview's CSS viewport coordinates. */
export interface BrowserElementRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Per-side pixel measurements for CSS margin, border, or padding. */
export interface BrowserBoxSides {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

/** CSS box model measurements for an inspected element. */
export interface BrowserBoxModel {
  margin: BrowserBoxSides;
  border: BrowserBoxSides;
  padding: BrowserBoxSides;
}

/** Allowlisted, bounded DOM attribute key/value pair on an inspected element. */
export interface BrowserElementAttr {
  name: string;
  value: string;
}

/** Bounded subset of `getComputedStyle` properties for an inspected element. */
export interface BrowserComputedStyles {
  display: string;
  position: string;
  color: string;
  background_color: string;
  font_family: string;
  font_size: string;
  font_weight: string;
  line_height: string;
  border_radius: string;
  border: string;
  gap: string;
  flex_direction: string;
  justify_content: string;
  align_items: string;
  grid_template_columns: string;
  overflow: string;
  z_index: string;
  opacity: string;
}

/** Summary node for an ancestor, child, sibling, search match, or overlapping stack item at an inspected point. */
export interface BrowserElementNode {
  selector: string;
  short_selector: string;
  tag: string;
  id: string;
  classes: string[];
  test_id: string;
  role: string;
  text: string;
  rect: BrowserElementRect;
  in_shadow_dom?: boolean;
  shadow_host?: string;
  in_iframe?: boolean;
  frame_url?: string;
  pointer_events_none?: boolean;
}

/** Metadata returned by `cmd_browser_inspect_point` for the element at `(x, y)`. */
export interface BrowserElementPick {
  selector: string;
  tag: string;
  id: string;
  classes: string[];
  text: string;
  url: string;
  rect: BrowserElementRect;
  viewport_width: number;
  viewport_height: number;
  short_selector?: string;
  test_id?: string;
  role?: string;
  accessible_name?: string;
  attributes?: BrowserElementAttr[];
  box_model?: BrowserBoxModel;
  styles?: BrowserComputedStyles;
  html_snippet?: string;
  ancestors?: BrowserElementNode[];
  stack?: BrowserElementNode[];
  stack_index?: number;
  ancestor_depth?: number;
  in_shadow_dom?: boolean;
  shadow_host?: string;
  in_iframe?: boolean;
  frame_url?: string;
  scroll_x?: number;
  scroll_y?: number;
  device_pixel_ratio?: number;
  pointer_events_none?: boolean;
  children?: BrowserElementNode[];
  prev_sibling?: BrowserElementNode | null;
  next_sibling?: BrowserElementNode | null;
  interactive_ancestor?: BrowserElementNode | null;
  matches?: BrowserElementNode[];
}

/** What a session's page did, as `src-tauri/src/browser` reports it. */
export interface LocalServerInfo {
  url: string;
  port: number;
  label: string;
  source: "portless" | "lsof" | "run_script" | string;
  pid: number | null;
  process: string | null;
  hostname: string | null;
}

export interface RunScriptInfo {
  path: string;
  preview_url: string | null;
  preview_listening: boolean;
}

export interface LocalServerDiscovery {
  servers: LocalServerInfo[];
  run_script: RunScriptInfo | null;
}

export type PageEvent =
  | { id: string; kind: "loading"; url: string }
  | { id: string; kind: "loaded"; url: string }
  | { id: string; kind: "title"; title: string }
  | { id: string; kind: "refused"; url: string }
  | { id: string; kind: "unreachable"; url: string }
  | { id: string; kind: "terminated" };

export type HistoryStep = "back" | "forward" | "reload";

/** Local Chromium / Chrome / Edge binary availability and setup guidance. */
export interface ChromiumStatus {
  available: boolean;
  binary_path: string | null;
  flavor: string | null;
  setup_guidance: string | null;
}

/** Live CDP screencast frame streamed to the Svelte canvas. */
export interface BrowserFrameEvent {
  id: string;
  data_url: string;
  width: number;
  height: number;
  device_scale_factor: number;
}

/** Pointer, scroll, or keyboard input forwarded from the Svelte canvas to CDP `Input`. */
export type BrowserInputEvent =
  | { kind: "mouse_move"; x: number; y: number; buttons?: number; modifiers?: number }
  | { kind: "mouse_down"; x: number; y: number; button: string; click_count?: number; modifiers?: number }
  | { kind: "mouse_up"; x: number; y: number; button: string; click_count?: number; modifiers?: number }
  | { kind: "wheel"; x: number; y: number; delta_x: number; delta_y: number; modifiers?: number }
  | { kind: "key_down"; key: string; code: string; text?: string | null; key_code?: number; modifiers?: number }
  | { kind: "key_up"; key: string; code: string; key_code?: number; modifiers?: number };

/** A single CSS declaration inside an inline style or matched rule. */
export interface CssPropertyEntry {
  name: string;
  value: string;
  important: boolean;
  disabled: boolean;
}

/** Source range inside a CDP stylesheet. */
export interface CssSourceRange {
  startLine: number;
  startColumn: number;
  endLine: number;
  endColumn: number;
}

/** Worktree-relative source location resolved via Source Map v3 or component source attribute. */
export interface SourceLocation {
  file: string;
  line: number;
  column: number;
  source_url: string;
}

/** A matched CSS rule returned by `CSS.getMatchedStylesForNode`. */
export interface MatchedCssRule {
  style_sheet_id: string;
  selector_text: string;
  origin: string;
  properties: CssPropertyEntry[];
  range: CssSourceRange | null;
  source_url: string;
  source_location: SourceLocation | null;
}

/** Full live inspection payload for the Design Studio bottom split drawer. */
export interface ElementStyleInspection {
  node_id: number;
  selector: string;
  tag: string;
  text: string;
  outer_html: string;
  attributes: BrowserElementAttr[];
  inline_styles: CssPropertyEntry[];
  matched_rules: MatchedCssRule[];
  component_source: SourceLocation | null;
  is_sensitive_input: boolean;
}

/** A live DOM or CSS mutation applied through CDP. */
export type DomMutation =
  | { kind: "set_text"; selector: string; text: string }
  | { kind: "set_attribute"; selector: string; name: string; value: string | null }
  | { kind: "set_inline_style"; selector: string; property: string; value: string }
  | {
      kind: "set_css_rule_property";
      style_sheet_id: string;
      selector_text: string;
      property: string;
      value: string;
      source_file?: string | null;
      source_line?: number | null;
    };

/** One recorded reversible mutation in a worktree-scoped journal. */
export interface JournalEntry {
  id: number;
  timestamp_ms: number;
  session_id: string;
  actor: "user" | "agent";
  mutation: DomMutation;
  before_value: string | null;
  after_value: string | null;
  source_file: string | null;
  source_line: number | null;
  undone: boolean;
}

/** Preview of a pending source-file change derived from the mutation journal. */
export interface SourceFileDiff {
  file: string;
  mutation_count: number;
  unified_diff: string;
  appliable: boolean;
}

/** Snapshot of a session's mutation journal and live source diff preview. */
export interface MutationJournalState {
  entries: JournalEntry[];
  active_count: number;
  can_undo: boolean;
  can_redo: boolean;
  source_diffs: SourceFileDiff[];
}

export const browserIpc = {
  open: (id: string, url: string, bounds: PaneBounds) => invoke<void>("cmd_browser_open", { id, url, bounds }),
  setBounds: (id: string, bounds: PaneBounds) => invoke<void>("cmd_browser_set_bounds", { id, bounds }),
  setVisible: (id: string, visible: boolean) => invoke<void>("cmd_browser_set_visible", { id, visible }),
  navigate: (id: string, url: string) => invoke<void>("cmd_browser_navigate", { id, url }),
  go: (id: string, to: HistoryStep) => invoke<void>("cmd_browser_go", { id, to }),
  close: (id: string) => invoke<void>("cmd_browser_close", { id }),
  snapshot: (id: string) => invoke<string>("cmd_browser_snapshot", { id }),
  snapshotPreview: (id: string) => invoke<BrowserSnapshotPreview>("cmd_browser_snapshot_preview", { id }),
  studioStatus: () => invoke<ChromiumStatus>("cmd_browser_studio_status"),
  dispatchInput: (id: string, input: BrowserInputEvent) =>
    invoke<void>("cmd_browser_dispatch_input", { id, input }),
  highlight: (
    id: string,
    x: number,
    y: number,
    viewportWidth: number,
    viewportHeight: number,
    clear = false,
  ) =>
    invoke<void>("cmd_browser_highlight", {
      id,
      x,
      y,
      viewportWidth,
      viewportHeight,
      clear,
    }),
  inspectStyles: (id: string, selector: string, repoPath?: string | null) =>
    invoke<ElementStyleInspection>("cmd_browser_inspect_styles", {
      id,
      selector,
      repoPath: repoPath ?? null,
    }),
  mutate: (id: string, mutation: DomMutation, repoPath?: string | null) =>
    invoke<MutationJournalState>("cmd_browser_mutate", {
      id,
      repoPath: repoPath ?? null,
      mutation,
    }),
  undo: (id: string, repoPath?: string | null) =>
    invoke<MutationJournalState>("cmd_browser_undo", {
      id,
      repoPath: repoPath ?? null,
    }),
  redo: (id: string, repoPath?: string | null) =>
    invoke<MutationJournalState>("cmd_browser_redo", {
      id,
      repoPath: repoPath ?? null,
    }),
  journalState: (id: string, repoPath?: string | null) =>
    invoke<MutationJournalState>("cmd_browser_journal_state", {
      id,
      repoPath: repoPath ?? null,
    }),
  applySourceDiff: (id: string, repoPath: string, confirmed: boolean) =>
    invoke<string[]>("cmd_browser_apply_source_diff", {
      id,
      repoPath,
      confirmed,
    }),
  inspectPoint: (
    id: string,
    x: number,
    y: number,
    viewportWidth: number,
    viewportHeight: number,
    options?: {
      stackIndex?: number;
      ancestorDepth?: number;
      selector?: string;
      query?: string;
      frameUrl?: string;
      shadowHost?: string;
    },
  ) =>
    invoke<BrowserElementPick>("cmd_browser_inspect_point", {
      id,
      x,
      y,
      viewportWidth,
      viewportHeight,
      ...(options?.stackIndex !== undefined ? { stackIndex: options.stackIndex } : {}),
      ...(options?.ancestorDepth !== undefined ? { ancestorDepth: options.ancestorDepth } : {}),
      ...(options?.selector !== undefined ? { selector: options.selector } : {}),
      ...(options?.query !== undefined ? { query: options.query } : {}),
      ...(options?.frameUrl !== undefined ? { frameUrl: options.frameUrl } : {}),
      ...(options?.shadowHost !== undefined ? { shadowHost: options.shadowHost } : {}),
    }),
  discoverLocalServers: (repoPath?: string | null) =>
    invoke<LocalServerDiscovery>("cmd_browser_discover_local_servers", {
      repoPath: repoPath ?? null,
    }),
};

/**
 * What the pane says when nothing answered at `url` (an `unreachable` page
 * event): the server is not running, or no longer is. Without it the pane is
 * blank, since the web view reports no failed load.
 */
export function unreachableMessage(url: string): string {
  let where = url;
  try {
    where = new URL(url).host || url;
  } catch {
    // Not a URL the parser takes: name it as given.
  }
  return `Nothing is answering at ${where.slice(0, 200)}. Start the server, then reload.`;
}

/** The longest page text taken from an event; the backend caps it too. */
const MAX_EVENT_TEXT = 2048;

function text(value: unknown): string | null {
  return typeof value === "string" ? value.slice(0, MAX_EVENT_TEXT) : null;
}

/** A `browser-pane` payload, or null for anything that is not one. */
export function parsePageEvent(payload: unknown): PageEvent | null {
  if (!payload || typeof payload !== "object") return null;
  const raw = payload as Record<string, unknown>;
  const id = text(raw.id);
  if (!id) return null;
  switch (raw.kind) {
    case "loading":
    case "loaded":
    case "refused":
    case "unreachable": {
      const url = text(raw.url);
      return url === null ? null : { id, kind: raw.kind, url };
    }
    case "title": {
      const title = text(raw.title);
      return title === null ? null : { id, kind: "title", title };
    }
    case "terminated":
      return { id, kind: "terminated" };
    default:
      return null;
  }
}

const handlers = new Map<string, (event: PageEvent) => void>();
let listening: Promise<UnlistenFn> | null = null;

/**
 * Resolves once the app-wide page-event listener is registered. A load must
 * wait for it: the backend can say a page is unreachable within microseconds
 * of being asked, before a listener registered on the same tick is in place.
 */
export async function pageEventsReady(): Promise<void> {
  await listening?.catch(() => undefined);
}

/**
 * Calls `handler` with session `id`'s page events until the returned function
 * is called. One app-wide listener serves every session.
 */
export function onPageEvents(id: string, handler: (event: PageEvent) => void): () => void {
  handlers.set(id, handler);
  listening ??= listen("browser-pane", (event) => {
    const parsed = parsePageEvent(event.payload);
    if (parsed) handlers.get(parsed.id)?.(parsed);
  }).catch((error: unknown) => {
    listening = null;
    throw error;
  });
  return () => {
    if (handlers.get(id) === handler) handlers.delete(id);
  };
}

/** A `browser-frame` screencast payload, or null if malformed. */
export function parseFrameEvent(payload: unknown): BrowserFrameEvent | null {
  if (!payload || typeof payload !== "object") return null;
  const raw = payload as Record<string, unknown>;
  const id = text(raw.id);
  const dataUrl = typeof raw.data_url === "string" ? raw.data_url : null;
  const width = typeof raw.width === "number" && Number.isFinite(raw.width) ? raw.width : 0;
  const height = typeof raw.height === "number" && Number.isFinite(raw.height) ? raw.height : 0;
  const deviceScaleFactor =
    typeof raw.device_scale_factor === "number" && Number.isFinite(raw.device_scale_factor)
      ? raw.device_scale_factor
      : 1;
  if (!id || !dataUrl || !dataUrl.startsWith("data:image/")) return null;
  return { id, data_url: dataUrl, width, height, device_scale_factor: deviceScaleFactor };
}

const frameHandlers = new Map<string, (frame: BrowserFrameEvent) => void>();
let frameListening: Promise<UnlistenFn> | null = null;

/**
 * Subscribes to live CDP screencast frames for session `id` until the returned
 * cleanup function is called.
 */
export function onFrameEvents(id: string, handler: (frame: BrowserFrameEvent) => void): () => void {
  frameHandlers.set(id, handler);
  frameListening ??= listen("browser-frame", (event) => {
    const parsed = parseFrameEvent(event.payload);
    if (parsed) frameHandlers.get(parsed.id)?.(parsed);
  }).catch((error: unknown) => {
    frameListening = null;
    throw error;
  });
  return () => {
    if (frameHandlers.get(id) === handler) frameHandlers.delete(id);
  };
}

/**
 * Whether `raw` is an http(s) address on this machine (`localhost`,
 * `127.0.0.0/8`, `[::1]`) — the addresses a browser session opens. Only a
 * routing choice: the backend judges the address again before loading it.
 */
export function isLoopbackUrl(raw: string): boolean {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return false;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return false;
  const host = url.hostname.toLowerCase();
  return host === "localhost" || host === "[::1]" || /^127(\.\d{1,3}){3}$/.test(host);
}

/** What the address bar offers before anything has been typed. */
export const DEFAULT_ADDRESS = "http://localhost:3000/";

/**
 * What was typed, as a URL to load: a bare port or `host:port` is taken as
 * `http://` on that host (`3000`, `localhost:5173/app`). Anything else is
 * passed through for the backend to judge; only loopback is loaded.
 */
export function normalizeAddress(input: string): string {
  const typed = input.trim();
  if (/^\d{1,5}(\/.*)?$/.test(typed)) return `http://localhost:${typed}`;
  if (/^(localhost|127(\.\d{1,3}){3}|\[::1\])(:\d{1,5})?(\/.*)?$/i.test(typed)) return `http://${typed}`;
  return typed;
}

const LAST_ADDRESS_KEY = "gitpulse.browser.lastAddress";

/** The last address loaded in any session, or the default. */
export function lastAddress(): string {
  try {
    const stored = globalThis.localStorage?.getItem(LAST_ADDRESS_KEY);
    return stored && stored.length <= MAX_EVENT_TEXT ? stored : DEFAULT_ADDRESS;
  } catch {
    return DEFAULT_ADDRESS;
  }
}

export function rememberAddress(url: string): void {
  try {
    if (url.length <= MAX_EVENT_TEXT) globalThis.localStorage?.setItem(LAST_ADDRESS_KEY, url);
  } catch {
    /* A convenience only: a session works the same without it. */
  }
}

/** A DOM rectangle in CSS pixels, as `getBoundingClientRect` gives it. */
export interface CssRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * Window points for a rectangle measured in CSS pixels. The page's own zoom
 * (`uiScale.pageZoom`) scales CSS pixels on screen; the native view is placed
 * in unscaled window points, so it is multiplied back in.
 */
export function toWindowPoints(rect: CssRect, zoom: number): PaneBounds {
  const z = Number.isFinite(zoom) && zoom > 0 ? zoom : 1;
  return {
    x: rect.left * z,
    y: rect.top * z,
    width: Math.max(0, rect.width * z),
    height: Math.max(0, rect.height * z),
  };
}

/** Whether two placements differ by less than half a point everywhere. */
export function sameBounds(a: PaneBounds | null, b: PaneBounds | null): boolean {
  if (!a || !b) return a === b;
  return (
    Math.abs(a.x - b.x) < 0.5 &&
    Math.abs(a.y - b.y) < 0.5 &&
    Math.abs(a.width - b.width) < 0.5 &&
    Math.abs(a.height - b.height) < 0.5
  );
}

/** Hit-test points along one axis: both ends (pulled in by `inset`) and evenly between. */
function axisPoints(start: number, length: number, inset: number, spacing: number, max: number): number[] {
  const from = start + inset;
  const to = start + length - inset;
  if (to <= from) return [];
  const steps = Math.min(max - 1, Math.max(1, Math.ceil((to - from) / spacing)));
  return Array.from({ length: steps + 1 }, (_, i) => from + ((to - from) * i) / steps);
}

/**
 * Points (CSS pixels) to hit-test for something drawn over `rect`: a grid at
 * most `spacing` apart, or a ninth of the span once that would take more than
 * `maxPerAxis` points a side, edges pulled in by `inset` so a neighbour's border
 * is not mistaken for an overlay. An overlay at least one grid step wide and
 * tall is always hit; smaller ones are found by `overlapsRect` when they are
 * portaled to the body, which every menu, dialog and toast is.
 */
export function samplePoints(rect: CssRect, inset = 3, spacing = 64, maxPerAxis = 10): { x: number; y: number }[] {
  const xs = axisPoints(rect.left, rect.width, inset, spacing, maxPerAxis);
  const ys = axisPoints(rect.top, rect.height, inset, spacing, maxPerAxis);
  return xs.flatMap((x) => ys.map((y) => ({ x, y })));
}

/**
 * Whether `other` overlaps `rect` by any area. A box under `minSide` on
 * either side (a screen-reader live region, an empty wrapper) does not count.
 */
export function overlapsRect(rect: CssRect, other: CssRect, minSide = 4): boolean {
  if (other.width < minSide || other.height < minSide) return false;
  return (
    rect.left < other.left + other.width &&
    other.left < rect.left + rect.width &&
    rect.top < other.top + other.height &&
    other.top < rect.top + rect.height
  );
}

/**
 * Whether anything of GitPulse's own is drawn over `host` at any of `points`:
 * the topmost element there is neither `host` nor inside it. A native view
 * sits above every element of this page, so a menu, dialog or toast that
 * opens over the session would otherwise be hidden behind it.
 *
 * Hit-testing skips elements with `pointer-events: none`; portaled ones are
 * caught by their box instead (`overlapsRect`, `BrowserSession.svelte`).
 */
export function isOccluded(
  host: Element,
  points: readonly { x: number; y: number }[],
  topAt: (x: number, y: number) => Element | null,
): boolean {
  return points.some(({ x, y }) => {
    const top = topAt(x, y);
    return top !== null && top !== host && !host.contains(top);
  });
}

/** Whether a session's native view should be on screen. */
export function paneShown(state: {
  opened: boolean;
  onscreen: boolean;
  occluded: boolean;
  picking?: boolean;
  bounds: PaneBounds | null;
}): boolean {
  return (
    state.opened &&
    state.onscreen &&
    !state.occluded &&
    !state.picking &&
    state.bounds !== null &&
    state.bounds.width >= 1 &&
    state.bounds.height >= 1
  );
}

function sanitizeInlineToken(raw: string, maxChars: number): string {
  return raw
    .replace(/[\x00-\x1f\x7f]+/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, maxChars);
}

/**
 * Formats an inspected DOM element and its cropped screenshot path into a
 * single-line multimodal `@path` prompt reference for `claude` / `agy`.
 */
export function formatPickedElementReference(pngPath: string, pick: BrowserElementPick): string {
  const cleanPath = pngPath.replace(/[\x00-\x1f\x7f]+/g, "").trim();
  const formattedPath = /\s/.test(cleanPath) ? `"${cleanPath}"` : cleanPath;
  const cleanUrl = sanitizeInlineToken(pick.url, 512).replace(/[\[\]]/g, "");
  const cleanSelector = (sanitizeInlineToken(pick.selector || pick.tag || "element", 128) || "element")
    .replace(/[<>[\]]/g, "");
  const cleanText = sanitizeInlineToken(pick.text, 140).replace(/"/g, "'");
  const textPart = cleanText ? ` "${cleanText}"` : "";
  const urlPart = cleanUrl ? `${cleanUrl} ` : "";
  return `@${formattedPath} [${urlPart}<${cleanSelector}>${textPart}] `;
}

export interface ElementCropBox {
  sx: number;
  sy: number;
  sw: number;
  sh: number;
}

/**
 * Maps an element's CSS viewport rectangle onto pixel coordinates inside a
 * native snapshot PNG (accounting for Retina BackingScaleFactor and clamping a
 * small context border to the image bounds).
 */
export function computeElementCropBox(
  rect: BrowserElementRect,
  viewportWidth: number,
  viewportHeight: number,
  imageWidth: number,
  imageHeight: number,
  paddingCssPx = 8,
): ElementCropBox | null {
  if (
    !Number.isFinite(rect.x) ||
    !Number.isFinite(rect.y) ||
    !Number.isFinite(rect.width) ||
    !Number.isFinite(rect.height) ||
    rect.width < 1 ||
    rect.height < 1 ||
    !Number.isFinite(viewportWidth) ||
    !Number.isFinite(viewportHeight) ||
    viewportWidth < 1 ||
    viewportHeight < 1 ||
    !Number.isFinite(imageWidth) ||
    !Number.isFinite(imageHeight) ||
    imageWidth < 1 ||
    imageHeight < 1
  ) {
    return null;
  }
  const scaleX = imageWidth / viewportWidth;
  const scaleY = imageHeight / viewportHeight;
  const padX = Math.max(0, paddingCssPx) * scaleX;
  const padY = Math.max(0, paddingCssPx) * scaleY;
  const x0 = Math.max(0, Math.floor(rect.x * scaleX - padX));
  const y0 = Math.max(0, Math.floor(rect.y * scaleY - padY));
  const x1 = Math.min(imageWidth, Math.ceil((rect.x + rect.width) * scaleX + padX));
  const y1 = Math.min(imageHeight, Math.ceil((rect.y + rect.height) * scaleY + padY));
  const sw = x1 - x0;
  const sh = y1 - y0;
  if (sw < 1 || sh < 1) return null;
  return { sx: x0, sy: y0, sw, sh };
}

/**
 * Chooses crop context padding (in CSS pixels) around an element so tiny
 * controls keep enough visual surroundings while larger panels stay tight.
 */
export function computeSmartCropPadding(rect: BrowserElementRect): number {
  if (!Number.isFinite(rect.width) || !Number.isFinite(rect.height)) return 12;
  const minSide = Math.min(rect.width, rect.height);
  if (minSide < 40) return 24;
  if (minSide < 140) return 16;
  return 12;
}

/**
 * Crops `dataUrl` around `pick.rect` onto an offscreen 2D canvas and returns a
 * PNG `Blob`, or `null` if cropping is unavailable or exceeds the size limit.
 */
export async function cropSnapshotToElementBlob(
  dataUrl: string,
  pick: BrowserElementPick,
  paddingCssPx?: number,
): Promise<Blob | null> {
  if (typeof document === "undefined" || typeof fetch !== "function" || typeof createImageBitmap !== "function") {
    return null;
  }
  try {
    const response = await fetch(dataUrl);
    const blob = await response.blob();
    const bitmap = await createImageBitmap(blob);
    try {
      const pad = paddingCssPx ?? computeSmartCropPadding(pick.rect);
      const box = computeElementCropBox(
        pick.rect,
        pick.viewport_width,
        pick.viewport_height,
        bitmap.width,
        bitmap.height,
        pad,
      );
      if (!box) return null;
      const canvas = document.createElement("canvas");
      canvas.width = box.sw;
      canvas.height = box.sh;
      const ctx = canvas.getContext("2d");
      if (!ctx) return null;
      ctx.drawImage(bitmap, box.sx, box.sy, box.sw, box.sh, 0, 0, box.sw, box.sh);
      const pngBlob = await new Promise<Blob | null>((resolve) => {
        canvas.toBlob((out) => resolve(out), "image/png");
      });
      if (!pngBlob || pngBlob.size === 0 || pngBlob.size > MAX_CLIPBOARD_IMAGE_BYTES) {
        return null;
      }
      return pngBlob;
    } finally {
      bitmap.close();
    }
  } catch {
    return null;
  }
}

/**
 * Crops `dataUrl` around `pick.rect` onto an offscreen 2D canvas and returns
 * PNG base64, or `null` if cropping is unavailable so callers can fall back to
 * the full-viewport snapshot file.
 */
export async function cropSnapshotToElementBase64(
  dataUrl: string,
  pick: BrowserElementPick,
  paddingCssPx?: number,
): Promise<string | null> {
  const pngBlob = await cropSnapshotToElementBlob(dataUrl, pick, paddingCssPx);
  if (!pngBlob) return null;
  const buf = await pngBlob.arrayBuffer();
  return bytesToBase64(new Uint8Array(buf));
}
