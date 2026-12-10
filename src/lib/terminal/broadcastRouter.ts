/**
 * Typed broadcast-intent dispatcher and normalized visible-pane routing.
 *
 * Split-pane broadcast forwards verified user intents (`key`, `paste`, `insert`)
 * rather than raw PTY byte streams. Automatic terminal replies (focus, cursor,
 * device-attribute, mode, OSC, and mouse reports) are stripped before routing,
 * target visibility is enforced through `visiblePaneIds` (so zoomed splits
 * disable broadcast), source membership is verified (so background tabs never
 * inject into a visible split), and every target pane applies its own
 * `pasteGuard` rules (`planPaste` / `planInsert`) based on its live
 * `bracketedPasteMode`.
 */

import { planInsert, planPaste } from "./pasteGuard";
import { stripTerminalReplies } from "./sessionActivity";
import { visiblePaneIds, type SplitNode } from "./splitTree";

export type BroadcastIntent =
  | { kind: "key"; data: string }
  | { kind: "paste"; text: string }
  | { kind: "insert"; text: string };

export interface BroadcastTabDescriptor {
  id: string;
  launcher: string;
}

export interface BroadcastEligibilityInput {
  splitRoot: SplitNode | null;
  activeId: string | null;
  zoomedPaneId: string | null;
  tabs: readonly BroadcastTabDescriptor[];
}

export interface BroadcastTargetQuery {
  enabled: boolean;
  sourceTabId: string;
  eligibleIds: readonly string[];
  intent: BroadcastIntent;
}

export interface BroadcastDispatchInput extends BroadcastTargetQuery {
  deliver: (targetId: string, intent: BroadcastIntent) => boolean | void;
}

export interface BroadcastTargetSink {
  disposed: boolean;
  exited: boolean;
  launcher: string;
  term: {
    modes: { bracketedPasteMode: boolean };
    paste(text: string): void;
    input(data: string, wasUserInput?: boolean): void;
  } | null;
  lifecycle: {
    write(data: string, binary?: boolean): void;
  } | null;
  withoutBroadcastEmission<T>(fn: () => T): T;
  onWarning?: (message: string) => void;
}

/** Terminal panes can receive broadcast intents; file and browser panes cannot. */
export function isBroadcastEligibleLauncher(launcher: string): boolean {
  return launcher !== "file" && launcher !== "browser";
}

/**
 * Converts a raw `xterm.onData` chunk into a typed `key` intent after stripping
 * any automatic terminal replies. Returns `null` when nothing user-typed remains.
 */
export function keyIntentFromOnData(data: string): { kind: "key"; data: string } | null {
  const cleaned = stripTerminalReplies(data);
  if (!cleaned) return null;
  return { kind: "key", data: cleaned };
}

/**
 * Normalizes a broadcast intent before routing so reply sequences never cross
 * the dispatcher boundary even if a caller constructs a `key` intent directly.
 */
export function normalizeBroadcastIntent(intent: BroadcastIntent): BroadcastIntent | null {
  if (intent.kind === "key") {
    return keyIntentFromOnData(intent.data);
  }
  return intent.text ? intent : null;
}

/**
 * Returns the currently visible terminal pane IDs in the active split group.
 * When a split pane is zoomed, `visiblePaneIds` returns only `[zoomedPaneId]`,
 * yielding fewer than two eligible targets so broadcast automatically turns off.
 */
export function eligibleBroadcastPaneIds(input: BroadcastEligibilityInput): string[] {
  if (!input.splitRoot) return [];
  const visible = visiblePaneIds(input.splitRoot, input.activeId, input.zoomedPaneId);
  const launchersById = new Map<string, string>();
  for (const tab of input.tabs) launchersById.set(tab.id, tab.launcher);

  const eligible: string[] = [];
  for (const id of visible) {
    const launcher = launchersById.get(id);
    if (launcher !== undefined && isBroadcastEligibleLauncher(launcher)) {
      eligible.push(id);
    }
  }
  return eligible;
}

export function canBroadcastToPanes(eligibleIds: readonly string[]): boolean {
  return eligibleIds.length >= 2;
}

/**
 * Computes the sibling pane IDs that should receive `intent`.
 * Rejects events when broadcast is disabled, fewer than two eligible panes are
 * visible, the source pane is not a visible eligible member, or the normalized
 * intent is empty.
 */
export function resolveBroadcastTargets(query: BroadcastTargetQuery): string[] {
  if (!query.enabled) return [];
  if (!canBroadcastToPanes(query.eligibleIds)) return [];
  if (!query.eligibleIds.includes(query.sourceTabId)) return [];
  if (!normalizeBroadcastIntent(query.intent)) return [];
  return query.eligibleIds.filter((id) => id !== query.sourceTabId);
}

/**
 * Normalizes `intent`, resolves visible sibling targets, and delivers the
 * normalized intent to each target pane. Returns the target pane IDs dispatched.
 */
export function dispatchBroadcastIntent(input: BroadcastDispatchInput): string[] {
  const normalized = normalizeBroadcastIntent(input.intent);
  if (!normalized) return [];
  const targets = resolveBroadcastTargets({
    enabled: input.enabled,
    sourceTabId: input.sourceTabId,
    eligibleIds: input.eligibleIds,
    intent: normalized,
  });
  for (const targetId of targets) {
    input.deliver(targetId, normalized);
  }
  return targets;
}

/**
 * Applies a received `BroadcastIntent` to a target terminal session sink.
 * Every write through `term.input` / `term.paste` runs inside
 * `withoutBroadcastEmission` so target panes never re-emit `onBroadcastIntent`.
 */
export function applyBroadcastIntent(sink: BroadcastTargetSink, intent: BroadcastIntent): boolean {
  if (sink.disposed || sink.exited) return false;
  const normalized = normalizeBroadcastIntent(intent);
  if (!normalized) return false;

  if (normalized.kind === "key") {
    if (!sink.lifecycle) return false;
    if (sink.term) {
      sink.withoutBroadcastEmission(() => sink.term!.input(normalized.data, true));
    } else {
      sink.lifecycle.write(normalized.data);
    }
    return true;
  }

  if (normalized.kind === "paste") {
    if (sink.term) {
      const plan = planPaste(normalized.text, sink.term.modes.bracketedPasteMode);
      if (plan.question) {
        sink.onWarning?.(plan.question.message);
        return false;
      }
      if (!plan.text) return false;
      sink.withoutBroadcastEmission(() => sink.term!.paste(plan.text));
      return true;
    }
    if (!sink.lifecycle) return false;
    const plan = planPaste(normalized.text, false);
    if (plan.question) {
      sink.onWarning?.(plan.question.message);
      return false;
    }
    if (!plan.text) return false;
    sink.lifecycle.write(plan.text);
    return true;
  }

  // normalized.kind === "insert"
  if (sink.term) {
    const plan = planInsert(normalized.text, {
      bracketed: sink.term.modes.bracketedPasteMode,
      shell: sink.launcher === "shell",
    });
    if (plan.kind === "refuse") {
      sink.onWarning?.(plan.reason);
      return false;
    }
    sink.withoutBroadcastEmission(() => {
      if (plan.kind === "paste") sink.term!.paste(plan.text);
      else sink.term!.input(plan.text, true);
    });
    return true;
  }
  if (!sink.lifecycle) return false;
  const plan = planInsert(normalized.text, {
    bracketed: false,
    shell: sink.launcher === "shell",
  });
  if (plan.kind === "refuse") {
    sink.onWarning?.(plan.reason);
    return false;
  }
  sink.lifecycle.write(plan.text);
  return true;
}
