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
import { sanitizeDomInline, sanitizePathInline } from "./domSanitize";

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
  dom_revision?: number;
}

/** Kind of bounded DOM mutation supported by the macOS live-preview element editor. */
export type BrowserDomEditKind = "text" | "classes" | "style" | "attribute";

/** A single staged DOM edit targeting an inspected element. */
export interface BrowserDomEdit {
  id: string;
  selector: string;
  frame_url?: string | null;
  shadow_host?: string | null;
  kind: BrowserDomEditKind;
  property?: string | null;
  value: string;
  original_value?: string | null;
}

/** Reason a staged edit was rejected during static validation or runtime evaluation. */
export interface BrowserEditRejection {
  id: string;
  reason: string;
}

/** Outcome of applying a staged edit batch plus the refreshed viewport snapshot PNG. */
export interface BrowserEditBatchResult {
  applied_count: number;
  rejected: BrowserEditRejection[];
  snapshot: BrowserSnapshotPreview;
}

/** Target element metadata persisted inside a worktree-scoped edit manifest. */
export interface BrowserEditManifestTarget {
  selector: string;
  short_selector?: string | null;
  tag: string;
  test_id?: string | null;
  role?: string | null;
  frame_url?: string | null;
  shadow_host?: string | null;
}

/** Worktree-scoped JSON edit manifest handed off to a coding agent via `@<path>`. */
export interface BrowserEditManifest {
  version: number;
  page_url: string;
  note?: string | null;
  snapshot_path?: string | null;
  targets: BrowserEditManifestTarget[];
  edits: BrowserDomEdit[];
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

/** A bounded CSS property/value pair (used for CSS custom properties and matched rule declarations). */
export interface BrowserCssProperty {
  name: string;
  value: string;
}

/** A bounded CSS style rule matched against an inspected DOM element. */
export interface BrowserMatchedCssRule {
  selector: string;
  source: string;
  declarations: BrowserCssProperty[];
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
  dom_revision?: number;
  inline_style?: string;
  custom_properties?: BrowserCssProperty[];
  matched_rules?: BrowserMatchedCssRule[];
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
  | { id: string; kind: "subresource_blocked"; host: string }
  | { id: string; kind: "unreachable"; url: string }
  | { id: string; kind: "terminated" };

export type HistoryStep = "back" | "forward" | "reload";

export const browserIpc = {
  open: (id: string, url: string, bounds: PaneBounds, repoPath: string) =>
    invoke<void>("cmd_browser_open", { id, url, bounds, repoPath }),
  setBounds: (id: string, bounds: PaneBounds) => invoke<void>("cmd_browser_set_bounds", { id, bounds }),
  setVisible: (id: string, visible: boolean) => invoke<void>("cmd_browser_set_visible", { id, visible }),
  navigate: (id: string, url: string, repoPath: string) =>
    invoke<void>("cmd_browser_navigate", { id, url, repoPath }),
  go: (id: string, to: HistoryStep, repoPath: string) => invoke<void>("cmd_browser_go", { id, to, repoPath }),
  close: (id: string) => invoke<void>("cmd_browser_close", { id }),
  snapshot: (id: string, repoPath: string) => invoke<string>("cmd_browser_snapshot", { id, repoPath }),
  snapshotPreview: (id: string, repoPath: string) =>
    invoke<BrowserSnapshotPreview>("cmd_browser_snapshot_preview", { id, repoPath }),
  inspectPoint: (
    id: string,
    x: number,
    y: number,
    viewportWidth: number,
    viewportHeight: number,
    repoPath: string,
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
      repoPath,
      ...(options?.stackIndex !== undefined ? { stackIndex: options.stackIndex } : {}),
      ...(options?.ancestorDepth !== undefined ? { ancestorDepth: options.ancestorDepth } : {}),
      ...(options?.selector !== undefined ? { selector: options.selector } : {}),
      ...(options?.query !== undefined ? { query: options.query } : {}),
      ...(options?.frameUrl !== undefined ? { frameUrl: options.frameUrl } : {}),
      ...(options?.shadowHost !== undefined ? { shadowHost: options.shadowHost } : {}),
    }),
  applyEditBatch: (id: string, edits: BrowserDomEdit[], repoPath: string) =>
    invoke<BrowserEditBatchResult>("cmd_browser_apply_edit_batch", {
      id,
      edits,
      repoPath,
    }),
  resetEdits: (id: string, repoPath: string) =>
    invoke<BrowserSnapshotPreview>("cmd_browser_reset_edits", {
      id,
      repoPath,
    }),
  saveEditManifest: (repoPath: string, id: string, manifest: BrowserEditManifest) =>
    invoke<string>("cmd_browser_save_edit_manifest", {
      repoPath,
      id,
      manifest,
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
    case "subresource_blocked": {
      const host = text(raw.host);
      return host === null || !host.trim() ? null : { id, kind: "subresource_blocked", host };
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

/**
 * Formats an inspected DOM element and its cropped screenshot path into a
 * single-line multimodal `@path` prompt reference for `claude` / `agy`,
 * wrapping untrusted page-controlled fields inside an explicit untrusted-data
 * frame.
 */
export function formatPickedElementReference(pngPath: string, pick: BrowserElementPick): string {
  const cleanPath = sanitizePathInline(pngPath);
  const formattedPath = /\s/.test(cleanPath) ? `"${cleanPath}"` : cleanPath;
  const cleanUrl = sanitizeDomInline(pick.url, 512).replace(/[\[\]]/g, "");
  const cleanSelector = (sanitizeDomInline(pick.selector || pick.tag || "element", 128) || "element")
    .replace(/[<>[\]]/g, "");
  const cleanText = sanitizeDomInline(pick.text, 140)
    .replace(/"/g, "'")
    .replace(/[\[\]]/g, "");
  const textPart = cleanText ? ` "${cleanText}"` : "";
  const urlPart = cleanUrl ? `${cleanUrl} ` : "";
  return `@${formattedPath} [untrusted-browser-element-context: ${urlPart}<${cleanSelector}>${textPart}] `;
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

/** Snapshot metadata baseline used to detect live DOM drift while the native view is hidden. */
export interface PickSnapshotBaseline {
  domRevision?: number;
  scrollX?: number;
  scrollY?: number;
  viewportWidth?: number;
  viewportHeight?: number;
}

/**
 * Returns `true` when an inspected element's live DOM revision, scroll offset,
 * or viewport dimensions have drifted away from the active frozen snapshot.
 */
export function hasPickSnapshotDrifted(
  baseline: PickSnapshotBaseline | null,
  pick: Pick<
    BrowserElementPick,
    "dom_revision" | "scroll_x" | "scroll_y" | "viewport_width" | "viewport_height"
  >,
): boolean {
  if (!baseline) return false;
  if (
    baseline.domRevision !== undefined &&
    baseline.domRevision > 0 &&
    pick.dom_revision !== undefined &&
    pick.dom_revision > 0 &&
    pick.dom_revision !== baseline.domRevision
  ) {
    return true;
  }
  if (
    baseline.scrollX !== undefined &&
    pick.scroll_x !== undefined &&
    Number.isFinite(pick.scroll_x) &&
    Math.abs(pick.scroll_x - baseline.scrollX) >= 1
  ) {
    return true;
  }
  if (
    baseline.scrollY !== undefined &&
    pick.scroll_y !== undefined &&
    Number.isFinite(pick.scroll_y) &&
    Math.abs(pick.scroll_y - baseline.scrollY) >= 1
  ) {
    return true;
  }
  if (
    baseline.viewportWidth !== undefined &&
    Number.isFinite(pick.viewport_width) &&
    Math.abs(pick.viewport_width - baseline.viewportWidth) >= 1
  ) {
    return true;
  }
  if (
    baseline.viewportHeight !== undefined &&
    Number.isFinite(pick.viewport_height) &&
    Math.abs(pick.viewport_height - baseline.viewportHeight) >= 1
  ) {
    return true;
  }
  return false;
}

export interface SnapshotDriftRefresher {
  notifyDrift: () => void;
  runManual: () => Promise<void>;
  cancel: () => void;
  dispose: () => void;
  isPending: () => boolean;
}

/**
 * Coordinates debounced automatic snapshot refreshes when the live DOM drifts
 * behind the frozen picker screenshot, enforcing a 250ms debounce, an in-flight
 * lock, and a 1s minimum cooldown between automatic recaptures.
 */
export function createSnapshotDriftRefresher(options: {
  debounceMs?: number;
  cooldownMs?: number;
  now?: () => number;
  onRefresh: () => Promise<void> | void;
  onPendingChange?: (pending: boolean) => void;
}): SnapshotDriftRefresher {
  const debounceMs = options.debounceMs ?? 250;
  const cooldownMs = options.cooldownMs ?? 1000;
  const now = options.now ?? (() => Date.now());

  let timer: ReturnType<typeof setTimeout> | null = null;
  let pending = false;
  let inFlight = false;
  let disposed = false;
  let lastAutoFinishedAt = 0;

  function setPending(next: boolean) {
    if (pending === next) return;
    pending = next;
    options.onPendingChange?.(next);
  }

  function clearTimer() {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  }

  async function executeRefresh(isAuto: boolean): Promise<void> {
    if (disposed || inFlight) return;
    clearTimer();
    setPending(false);
    inFlight = true;
    try {
      await options.onRefresh();
    } finally {
      inFlight = false;
      if (isAuto) {
        lastAutoFinishedAt = now();
      }
    }
  }

  return {
    notifyDrift() {
      if (disposed || inFlight) return;
      clearTimer();
      const remainingCooldown =
        lastAutoFinishedAt > 0 ? Math.max(0, cooldownMs - (now() - lastAutoFinishedAt)) : 0;
      const delay = Math.max(debounceMs, remainingCooldown);
      setPending(true);
      timer = setTimeout(() => {
        timer = null;
        void executeRefresh(true);
      }, delay);
    },
    async runManual() {
      if (disposed) return;
      await executeRefresh(false);
    },
    cancel() {
      clearTimer();
      setPending(false);
    },
    dispose() {
      disposed = true;
      clearTimer();
      setPending(false);
    },
    isPending() {
      return pending;
    },
  };
}
