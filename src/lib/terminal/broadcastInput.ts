/**
 * Safe opt-in split-pane broadcast input controller.
 *
 * Broadcast input lets a user intentionally fan out keystrokes across multiple
 * live terminal splits at once. Safety invariants enforced unconditionally:
 *
 * 1. Opt-in by default (`enabled: false`).
 * 2. Non-terminal panes (browser, file, diff) are NEVER broadcast targets.
 * 3. `blocked` panes (awaiting human permission / approval input) are ALWAYS
 *    excluded—even if explicitly selected—so broadcast typing can never
 *    accidentally answer a permission dialog.
 * 4. `ended` and `readOnly` (observer) panes are always excluded.
 */

export type BroadcastPaneKind = "terminal" | "browser" | "file" | "diff";

export type BroadcastPaneState =
  | "working"
  | "idle"
  | "done"
  | "blocked"
  | "ended"
  | "starting";

export interface BroadcastPaneDescriptor {
  readonly id: string;
  readonly kind: BroadcastPaneKind;
  readonly state: BroadcastPaneState;
  readonly label?: string;
  readonly readOnly?: boolean;
}

export type BroadcastSkipReason =
  | "non_terminal"
  | "blocked_permission"
  | "ended"
  | "read_only"
  | "not_selected";

export interface BroadcastExclusion {
  readonly paneId: string;
  readonly reason: BroadcastSkipReason;
}

export type BroadcastScope = "all_splits" | "selected";

export interface BroadcastState {
  readonly enabled: boolean;
  readonly scope: BroadcastScope;
  readonly selectedPaneIds: readonly string[];
}

export interface BroadcastPlan {
  readonly enabled: boolean;
  readonly targets: readonly string[];
  readonly excluded: readonly BroadcastExclusion[];
  readonly blockedCount: number;
}

export interface BroadcastDispatchFailure {
  readonly paneId: string;
  readonly error: string;
}

export interface BroadcastDispatchResult {
  readonly suppressed: boolean;
  readonly sentTo: readonly string[];
  readonly excluded: readonly BroadcastExclusion[];
  readonly blockedCount: number;
  readonly failures: readonly BroadcastDispatchFailure[];
}

export function createBroadcastState(
  initial: Partial<BroadcastState> = {},
): BroadcastState {
  return {
    enabled: initial.enabled ?? false,
    scope: initial.scope ?? "all_splits",
    selectedPaneIds: initial.selectedPaneIds ? [...new Set(initial.selectedPaneIds)] : [],
  };
}

export function enableBroadcast(
  state: BroadcastState,
  scope: BroadcastScope = state.scope,
): BroadcastState {
  return {
    ...state,
    enabled: true,
    scope,
  };
}

export function disableBroadcast(state: BroadcastState): BroadcastState {
  if (!state.enabled) return state;
  return { ...state, enabled: false };
}

export function toggleBroadcast(state: BroadcastState): BroadcastState {
  return state.enabled ? disableBroadcast(state) : enableBroadcast(state);
}

export function toggleBroadcastPaneSelection(
  state: BroadcastState,
  paneId: string,
): BroadcastState {
  if (!paneId) return state;
  const exists = state.selectedPaneIds.includes(paneId);
  const next = exists
    ? state.selectedPaneIds.filter((id) => id !== paneId)
    : [...state.selectedPaneIds, paneId];
  return {
    ...state,
    scope: "selected",
    selectedPaneIds: next,
  };
}

/**
 * Evaluates which panes in `panes` are safe broadcast recipients under `state`.
 *
 * Non-terminal, `blocked`, `ended`, and `readOnly` panes are ALWAYS excluded
 * with an explicit reason so the UI can show a clear safety badge.
 */
export function planBroadcastTargets(
  state: BroadcastState,
  panes: readonly BroadcastPaneDescriptor[],
): BroadcastPlan {
  const selectedSet = new Set(state.selectedPaneIds);
  const targets: string[] = [];
  const excluded: BroadcastExclusion[] = [];
  let blockedCount = 0;

  for (const pane of panes) {
    if (pane.kind !== "terminal") {
      excluded.push({ paneId: pane.id, reason: "non_terminal" });
      continue;
    }
    if (pane.state === "blocked") {
      blockedCount += 1;
      excluded.push({ paneId: pane.id, reason: "blocked_permission" });
      continue;
    }
    if (pane.state === "ended") {
      excluded.push({ paneId: pane.id, reason: "ended" });
      continue;
    }
    if (pane.readOnly) {
      excluded.push({ paneId: pane.id, reason: "read_only" });
      continue;
    }
    if (state.scope === "selected" && !selectedSet.has(pane.id)) {
      excluded.push({ paneId: pane.id, reason: "not_selected" });
      continue;
    }
    targets.push(pane.id);
  }

  return {
    enabled: state.enabled,
    targets,
    excluded,
    blockedCount,
  };
}

/**
 * Dispatches `data` to every safe broadcast target when broadcast mode is
 * enabled. Never sends anything when disabled or when `data` is empty.
 */
export function dispatchBroadcastInput(
  state: BroadcastState,
  panes: readonly BroadcastPaneDescriptor[],
  data: string,
  send: (paneId: string, payload: string) => void,
): BroadcastDispatchResult {
  const plan = planBroadcastTargets(state, panes);
  if (!state.enabled || data.length === 0) {
    return {
      suppressed: true,
      sentTo: [],
      excluded: plan.excluded,
      blockedCount: plan.blockedCount,
      failures: [],
    };
  }

  const sentTo: string[] = [];
  const failures: BroadcastDispatchFailure[] = [];

  for (const paneId of plan.targets) {
    try {
      send(paneId, data);
      sentTo.push(paneId);
    } catch (error) {
      failures.push({
        paneId,
        error: error instanceof Error ? error.message : String(error),
      });
    }
  }

  return {
    suppressed: false,
    sentTo,
    excluded: plan.excluded,
    blockedCount: plan.blockedCount,
    failures,
  };
}

const SKIP_REASON_LABELS: Record<BroadcastSkipReason, string> = {
  blocked_permission: "blocked awaiting approval",
  ended: "ended",
  read_only: "read-only",
  non_terminal: "non-terminal",
  not_selected: "unselected",
};

/**
 * Summarizes excluded panes into human-readable reason counts so the broadcast
 * banner can explain why specific panes are skipped without cluttering the bar.
 */
export function summarizeBroadcastExclusions(
  excluded: readonly BroadcastExclusion[],
): string[] {
  const counts = new Map<BroadcastSkipReason, number>();
  for (const entry of excluded) {
    counts.set(entry.reason, (counts.get(entry.reason) ?? 0) + 1);
  }
  const order: BroadcastSkipReason[] = [
    "blocked_permission",
    "ended",
    "read_only",
    "non_terminal",
    "not_selected",
  ];
  const parts: string[] = [];
  for (const reason of order) {
    const count = counts.get(reason) ?? 0;
    if (count > 0) {
      parts.push(`${count} ${SKIP_REASON_LABELS[reason]}`);
    }
  }
  return parts;
}
