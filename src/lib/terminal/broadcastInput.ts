/**
 * Explicit broadcast input model and dispatch helpers.
 *
 * Unlike implicit pane-to-pane PTY mirroring, every broadcast dispatch starts
 * from the dedicated broadcast bar, targets only explicitly selected visible
 * split terminal panes (`visiblePaneIds`), and routes text through each target
 * pane's `insertChecked` (`planInsert`) so every session enforces its own
 * `bracketedPasteMode` without leaking terminal replies or raw paste markers.
 */

import { leafPaneIds, visiblePaneIds, type SplitNode } from "./splitTree";
import { tabLabel, type TabKind, type TerminalTab } from "./tabs";

export interface BroadcastPaneTarget {
  id: string;
  label: string;
  launcher: TabKind;
  /** 1-based visible split slot index, or null when hidden while zoomed. */
  slot: number | null;
  /** True when the pane is currently rendered on screen in the split layout. */
  visible: boolean;
  /** True when the pane is visible and not explicitly excluded by the user. */
  selected: boolean;
}

export interface BroadcastState {
  /** Total terminal panes (excluding `file` and `browser`) in the active split group. */
  eligibleCount: number;
  /** Currently visible terminal pane IDs from `visiblePaneIds(splitRoot, activeId, zoomedPaneId)`. */
  visibleTerminalIds: string[];
  /** Split terminal pane IDs hidden from view (e.g. siblings while a pane is zoomed). */
  hiddenTerminalIds: string[];
  /** All split terminal panes in leaf order, with visibility and selection state. */
  panes: BroadcastPaneTarget[];
  /** True when zooming leaves fewer than two visible terminal panes. */
  pausedForZoom: boolean;
  /** Effective pane IDs that will receive broadcast dispatches right now. */
  dispatchTargetIds: string[];
  /** True when the active split group has at least two terminal panes to broadcast across. */
  canBroadcast: boolean;
}

export interface BroadcastTargetSession {
  insertChecked(text: string, options?: { focus?: boolean }): string | null;
  sendRawInput(data: string, binary?: boolean): boolean;
}

export interface BroadcastPaneFailure {
  id: string;
  label: string;
  reason: string;
}

export interface BroadcastDispatchResult {
  sentIds: string[];
  failures: BroadcastPaneFailure[];
}

export type BroadcastSignal = "ctrl-c" | "ctrl-d" | "enter";

export const BROADCAST_SIGNAL_BYTES: Readonly<Record<BroadcastSignal, string>> = {
  "ctrl-c": "\x03",
  "ctrl-d": "\x04",
  enter: "\r",
};

function isBroadcastableLauncher(launcher: TabKind): boolean {
  return launcher !== "file" && launcher !== "browser";
}

/**
 * Computes the visible, hidden, and active dispatch targets for the broadcast
 * bar strictly from the active split group's tree and `visiblePaneIds`.
 *
 * Background tabs, floating/popout panes, and `file`/`browser` panes are never
 * included. Hidden siblings while zoomed remain visible as disabled entries so
 * the user can see why they are excluded from dispatch.
 */
export function resolveBroadcastState(input: {
  splitRoot: SplitNode | null;
  activeId: string | null;
  zoomedPaneId: string | null;
  tabs: readonly TerminalTab[];
  excludedIds: ReadonlySet<string>;
  labelFor?: (tab: TerminalTab) => string;
}): BroadcastState {
  const { splitRoot, activeId, zoomedPaneId, tabs, excludedIds, labelFor = tabLabel } = input;
  if (!splitRoot || splitRoot.kind !== "branch") {
    return {
      eligibleCount: 0,
      visibleTerminalIds: [],
      hiddenTerminalIds: [],
      panes: [],
      pausedForZoom: false,
      dispatchTargetIds: [],
      canBroadcast: false,
    };
  }

  const tabById = new Map<string, TerminalTab>();
  for (const tab of tabs) tabById.set(tab.id, tab);

  const allLeafIds = leafPaneIds(splitRoot);
  const currentVisibleIds = visiblePaneIds(splitRoot, activeId, zoomedPaneId);
  const visibleSet = new Set(currentVisibleIds);
  const visibleSlotById = new Map<string, number>();
  currentVisibleIds.forEach((id, idx) => visibleSlotById.set(id, idx + 1));

  const visibleTerminalIds: string[] = [];
  const hiddenTerminalIds: string[] = [];
  const panes: BroadcastPaneTarget[] = [];

  for (const id of allLeafIds) {
    const tab = tabById.get(id);
    if (!tab || !isBroadcastableLauncher(tab.launcher)) continue;
    const visible = visibleSet.has(id);
    const selected = visible && !excludedIds.has(id);
    if (visible) visibleTerminalIds.push(id);
    else hiddenTerminalIds.push(id);
    panes.push({
      id,
      label: labelFor(tab),
      launcher: tab.launcher,
      slot: visible ? (visibleSlotById.get(id) ?? null) : null,
      visible,
      selected,
    });
  }

  const eligibleCount = panes.length;
  const pausedForZoom = zoomedPaneId !== null && visibleTerminalIds.length < 2;
  const dispatchTargetIds = pausedForZoom
    ? []
    : visibleTerminalIds.filter((id) => !excludedIds.has(id));

  return {
    eligibleCount,
    visibleTerminalIds,
    hiddenTerminalIds,
    panes,
    pausedForZoom,
    dispatchTargetIds,
    canBroadcast: eligibleCount >= 2,
  };
}

/** Toggles whether `paneId` is excluded from broadcast dispatch. */
export function toggleBroadcastPaneSelection(
  excludedIds: ReadonlySet<string>,
  paneId: string,
): Set<string> {
  const next = new Set(excludedIds);
  if (next.has(paneId)) next.delete(paneId);
  else next.add(paneId);
  return next;
}

/** Drops closed or non-split pane IDs from the exclusion set. */
export function pruneExcludedBroadcastIds(
  excludedIds: ReadonlySet<string>,
  eligibleIds: readonly string[],
): Set<string> {
  if (excludedIds.size === 0) return new Set();
  const valid = new Set(eligibleIds);
  const next = new Set<string>();
  for (const id of excludedIds) {
    if (valid.has(id)) next.add(id);
  }
  return next;
}

/**
 * Dispatches text to each selected visible target pane via `insertChecked`,
 * respecting each target's own `bracketedPasteMode` and `planInsert` guard.
 * Refused panes never receive a trailing newline.
 */
export function dispatchBroadcastText(
  text: string,
  targets: readonly Pick<BroadcastPaneTarget, "id" | "label">[],
  sessions: Readonly<Record<string, BroadcastTargetSession | undefined>>,
  options: { sendNewline: boolean },
): BroadcastDispatchResult {
  const sentIds: string[] = [];
  const failures: BroadcastPaneFailure[] = [];

  for (const target of targets) {
    const session = sessions[target.id];
    if (!session) {
      failures.push({
        id: target.id,
        label: target.label,
        reason: "That session is not ready for input yet.",
      });
      continue;
    }
    const refusal = session.insertChecked(text, { focus: false });
    if (refusal !== null) {
      failures.push({ id: target.id, label: target.label, reason: refusal });
      continue;
    }
    if (options.sendNewline) {
      const ok = session.sendRawInput("\r", false);
      if (!ok) {
        failures.push({
          id: target.id,
          label: target.label,
          reason: "Text was inserted, but the session ended before Enter could be sent.",
        });
        continue;
      }
    }
    sentIds.push(target.id);
  }

  return { sentIds, failures };
}

/**
 * Dispatches a control signal (such as Ctrl+C or Enter) to each selected
 * visible target pane via `sendRawInput`.
 */
export function dispatchBroadcastSignal(
  signal: BroadcastSignal,
  targets: readonly Pick<BroadcastPaneTarget, "id" | "label">[],
  sessions: Readonly<Record<string, BroadcastTargetSession | undefined>>,
): BroadcastDispatchResult {
  const bytes = BROADCAST_SIGNAL_BYTES[signal];
  const sentIds: string[] = [];
  const failures: BroadcastPaneFailure[] = [];

  for (const target of targets) {
    const session = sessions[target.id];
    if (!session) {
      failures.push({
        id: target.id,
        label: target.label,
        reason: "That session is not ready for input yet.",
      });
      continue;
    }
    if (!session.sendRawInput(bytes, false)) {
      failures.push({
        id: target.id,
        label: target.label,
        reason: "That session has ended.",
      });
      continue;
    }
    sentIds.push(target.id);
  }

  return { sentIds, failures };
}

export interface BroadcastFeedback {
  tone: "warn" | "danger";
  message: string;
}

/** Formats per-pane refusal/error feedback for display in the broadcast bar. */
export function formatBroadcastFeedback(result: BroadcastDispatchResult): BroadcastFeedback | null {
  if (result.failures.length === 0) return null;
  const details = result.failures.map((f) => `${f.label}: ${f.reason}`).join(" ");
  if (result.sentIds.length === 0) {
    return {
      tone: "danger",
      message: details,
    };
  }
  const sentWord = result.sentIds.length === 1 ? "1 pane" : `${result.sentIds.length} panes`;
  return {
    tone: "warn",
    message: `Sent to ${sentWord}; refused on ${details}`,
  };
}
