/**
 * Centralized Mavi triage routing helpers:
 * - Single-listener `KEYMAP_ACTION_EVENT` routing scoped to MaviView visibility
 * - Focused-pane off-screen scroll-first safety for non-question approvals
 * - Cross-pane pending triage queue collection and next-item stepping
 * - Shared `[data-triage-request]` DOM target selection
 * - Bounded JSON payload preview + size formatting for large tool inputs
 */
import { KEYMAP_ACTION_EVENT } from "../stores/keymapStore";
import { ASK_TOOL, parseQuestions } from "./questions";
import { openApprovals } from "./reduce";
import type { ThreadRecord } from "./threads";
import type { ThreadState, ToolItem } from "./types";

export type MaviApprovalAction = "mavi.approve" | "mavi.deny";

export interface MountedMaviPane {
  readonly id: string;
  readonly key: string | null;
}

export interface PendingTriageItem {
  readonly paneId: string;
  readonly threadKey: string;
  readonly threadTitle: string;
  readonly requestId: string;
  readonly kind: "approval" | "question";
}

export interface MaviApprovalPaneHandle {
  handleApprovalAction(action: MaviApprovalAction): boolean;
}

export const TRIAGE_REQUEST_SELECTOR = "[data-triage-request]";
export const JSON_PREVIEW_LIMIT = 2000;

/**
 * True when an open tool item renders as a `MaviQuestion` card rather than
 * `MaviApproval`. Questions are answered only through explicit form controls,
 * never via `mavi.approve` or `mavi.deny`.
 */
export function isOpenQuestionTool(tool: ToolItem): boolean {
  return tool.name === ASK_TOOL && parseQuestions(tool.input) !== null;
}

/**
 * Collects all open approvals and open questions across mounted panes,
 * preserving pane order and chronological request order within each pane.
 */
export function collectPendingTriageItems(
  panes: readonly MountedMaviPane[],
  timelines: Readonly<Record<string, ThreadState | undefined>>,
  records: readonly ThreadRecord[],
): PendingTriageItem[] {
  const titles = new Map<string, string>();
  for (const record of records) {
    titles.set(record.key, record.title);
  }
  const items: PendingTriageItem[] = [];
  for (const pane of panes) {
    if (!pane.key) continue;
    const thread = timelines[pane.key];
    if (!thread) continue;
    const title = titles.get(pane.key) ?? "Conversation";
    for (const tool of openApprovals(thread)) {
      const requestId = tool.approval?.requestId;
      if (!requestId) continue;
      items.push({
        paneId: pane.id,
        threadKey: pane.key,
        threadTitle: title,
        requestId,
        kind: isOpenQuestionTool(tool) ? "question" : "approval",
      });
    }
  }
  return items;
}

/**
 * Selects the next pending triage item to jump to from the cross-pane bar.
 * When cycling from a previously jumped request, advances to the next item
 * (wrapping around). Otherwise prefers the first pending item in an unfocused
 * pane before falling back to the first pending item overall.
 */
export function selectNextPendingItem(
  items: readonly PendingTriageItem[],
  focusedPaneId: string | null,
  lastRequestId: string | null = null,
): PendingTriageItem | null {
  if (items.length === 0) return null;
  if (lastRequestId) {
    const currentIndex = items.findIndex((item) => item.requestId === lastRequestId);
    if (currentIndex >= 0) {
      return items[(currentIndex + 1) % items.length] ?? null;
    }
  }
  if (focusedPaneId) {
    const otherPaneItem = items.find((item) => item.paneId !== focusedPaneId);
    if (otherPaneItem) return otherPaneItem;
  }
  return items[0] ?? null;
}

export interface VisibilityElement {
  closest(selector: string): unknown;
}

/**
 * True only when the document is visible and the MaviView element is neither
 * inert nor inside a hidden surface container.
 */
export function isMaviViewVisible(
  viewEl: VisibilityElement | null | undefined,
  visibilityState: string = typeof document !== "undefined" ? document.visibilityState : "visible",
): boolean {
  if (!viewEl || visibilityState !== "visible") return false;
  return !viewEl.closest("[inert], [hidden], .hidden");
}

export interface MaviKeymapRouterOptions {
  target: Pick<EventTarget, "addEventListener" | "removeEventListener">;
  isVisible: () => boolean;
  getFocusedPane: () => MaviApprovalPaneHandle | undefined;
}

/**
 * Registers a single `KEYMAP_ACTION_EVENT` listener owned by `MaviView`.
 * Routes `mavi.approve` and `mavi.deny` exclusively to the focused pane while
 * the view is visible and not inert.
 */
export function createMaviKeymapRouter(options: MaviKeymapRouterOptions): () => void {
  const onKeymapAction = (rawEvent: Event) => {
    if (rawEvent.defaultPrevented) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action !== "mavi.approve" && action !== "mavi.deny") return;
    if (!options.isVisible()) return;
    const pane = options.getFocusedPane();
    if (!pane) return;
    if (pane.handleApprovalAction(action)) {
      rawEvent.preventDefault();
    }
  };

  options.target.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  return () => options.target.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
}

/**
 * Resolves a `mavi.approve` / `mavi.deny` shortcut on the focused pane:
 * - Finds the oldest open non-question approval (`MaviQuestion` is skipped).
 * - If that card is off screen, scrolls to and focuses it without executing.
 * - If that card is on screen, triggers its approve/deny flow.
 */
export function resolveFocusedApprovalAction(
  approvals: readonly ToolItem[],
  onScreen: ReadonlySet<string>,
  handlers: {
    scrollTo: (requestId: string) => void;
    execute: (requestId: string) => boolean;
  },
): boolean {
  const target = approvals.find((tool) => !isOpenQuestionTool(tool));
  const requestId = target?.approval?.requestId;
  if (!requestId) return false;
  if (!onScreen.has(requestId)) {
    handlers.scrollTo(requestId);
    return true;
  }
  return handlers.execute(requestId);
}

export interface TriageTargetElement {
  readonly dataset: { readonly triageRequest?: string };
  scrollIntoView(options?: ScrollIntoViewOptions): void;
  focus(options?: FocusOptions): void;
}

export interface TriageQueryRoot {
  querySelectorAll(selector: string): Iterable<TriageTargetElement>;
}

/**
 * Locates the `[data-triage-request]` card to scroll to and focus:
 * 1. Exact `requestId` match when provided
 * 2. First off-screen `[data-triage-request]` element
 * 3. First `[data-triage-request]` element overall
 */
export function findTriageTarget(
  root: TriageQueryRoot | null | undefined,
  onScreen: ReadonlySet<string>,
  requestId?: string,
): TriageTargetElement | null {
  if (!root) return null;
  const elements = [...root.querySelectorAll(TRIAGE_REQUEST_SELECTOR)];
  if (elements.length === 0) return null;
  if (requestId) {
    const exact = elements.find((el) => el.dataset.triageRequest === requestId);
    if (exact) return exact;
  }
  return elements.find((el) => !onScreen.has(el.dataset.triageRequest ?? "")) ?? elements[0] ?? null;
}

/** Human-readable JSON payload size badge label (e.g. `6.4 KB JSON`). */
export function formatPayloadSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B JSON`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB JSON`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB JSON`;
}

export interface JsonPayloadView {
  readonly raw: string;
  readonly bytes: number;
  readonly sizeLabel: string;
  readonly truncated: boolean;
  readonly preview: string;
}

/**
 * Builds the bounded preview and full raw JSON view for non-Bash, non-Edit
 * tool approval inputs without losing characters in the expandable inspector.
 */
export function buildJsonPayloadView(
  input: Record<string, unknown>,
  limit: number = JSON_PREVIEW_LIMIT,
): JsonPayloadView {
  const raw = JSON.stringify(input, null, 2);
  const bytes = new TextEncoder().encode(raw).length;
  const truncated = raw.length > limit;
  return {
    raw,
    bytes,
    sizeLabel: formatPayloadSize(bytes),
    truncated,
    preview: truncated ? `${raw.slice(0, limit)}…` : raw,
  };
}
