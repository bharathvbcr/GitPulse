import { isTerminalReplyOnly } from "./sessionActivity";
import { PASTE_END, PASTE_START, stripPasteMarkers } from "./pasteGuard";
import type { SplitNode } from "./splitTree";

export interface BroadcastTabLike {
  id: string;
  launcher?: string;
}

/**
 * Whether a PTY input event represents user-initiated input that may be
 * broadcast to sibling split panes. Binary reports (`onBinary`) and automatic
 * terminal replies (focus, cursor, device-attribute, mode, OSC, mouse reports)
 * are always local to the origin PTY and must never fan out.
 */
export function shouldBroadcastPtyInput(data: string, binary = false): boolean {
  if (binary) return false;
  return !isTerminalReplyOnly(data);
}

/**
 * Visible terminal panes in the active split group that can receive broadcast
 * input. Derives strictly from `visibleIds` so hidden panes (including sibling
 * panes hidden during single-pane zoom) and non-terminal panes (`file` and
 * `browser` launchers) are excluded.
 */
export function eligibleBroadcastPaneIds(
  splitRoot: SplitNode | null,
  visibleIds: readonly string[],
  tabs: readonly BroadcastTabLike[],
): string[] {
  if (!splitRoot) return [];
  return visibleIds.filter((id) => {
    const tab = tabs.find((candidate) => candidate.id === id);
    return Boolean(tab && tab.launcher !== "file" && tab.launcher !== "browser");
  });
}

/**
 * Sibling pane IDs that should receive broadcast input emitted by `sourceTabId`.
 * Returns an empty list unless broadcast is active in a split group and
 * `sourceTabId` is itself a member of `broadcastTargets` — preventing warm
 * background tabs or hidden panes from leaking bytes into the active split.
 */
export function resolveBroadcastRecipients(
  broadcastInput: boolean,
  splitRoot: SplitNode | null,
  broadcastTargets: readonly string[],
  sourceTabId: string,
): string[] {
  if (!broadcastInput || !splitRoot) return [];
  if (!broadcastTargets.includes(sourceTabId)) return [];
  return broadcastTargets.filter((targetId) => targetId !== sourceTabId);
}

/**
 * Adapts bracketed paste markers (`ESC[200~` / `ESC[201~`) in a broadcast
 * payload to match the target terminal's `bracketedPasteMode`. When the target
 * pane does not have bracketed paste enabled, the markers are stripped so raw
 * escape artifacts do not corrupt the sibling shell; regular keystrokes, binary
 * payloads, and pastes into bracketed-paste-enabled targets pass through intact.
 */
export function adaptBroadcastPaste(
  data: string,
  targetBracketedPasteMode: boolean,
  binary = false,
): string {
  if (binary) return data;
  if (!data.includes(PASTE_START) && !data.includes(PASTE_END)) return data;
  if (targetBracketedPasteMode) return data;
  return stripPasteMarkers(data);
}
