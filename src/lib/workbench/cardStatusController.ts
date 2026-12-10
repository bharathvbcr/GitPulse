/**
 * Reactive controller for card-level status signals on the task board:
 * verification verdicts (`verifications.board`), task-tree lineage
 * (`items.lineage`), and DAG dependency readiness (`items.readiness`).
 *
 * Driven from the deduplicated set of card IDs currently in `columns`:
 * - A new board generation or `boardKey` re-reads all loaded card IDs.
 * - Appending pages within the same generation (background fill, Load more,
 *   Load all) requests only the newly added card IDs and merges them.
 * - Cards that leave `columns` are pruned immediately so memory stays bounded.
 * - Each channel owns its own `busyGrace` tracker so transient host busy
 *   bursts hold last good answers without flickering chips or banners.
 * - Readiness fails closed: thrown errors past `busyGrace` and partial
 *   `{ ok: false }` entries both surface an explicit unknown state.
 */

import { writable, type Readable } from "svelte/store";
import { createBusyGrace, type BusyGrace } from "./busyGrace";
import { explainError } from "./client";
import { getBoardLineage, sameLineage, type CardLineage } from "./lineage";
import { checkTasksReadiness, type ReadinessCheck, type TaskReadiness } from "./readiness";
import { getBoardVerdicts, sameVerdicts, type CardVerdict } from "./verification";

export const RETRY_CHECKS_LABEL = "Retry checks";

export interface CardStatusHeld {
  verdicts: number | null;
  lineage: number | null;
  readiness: number | null;
}

export interface CardStatusState {
  verdicts: ReadonlyMap<string, CardVerdict>;
  verdictError: string;
  lineage: ReadonlyMap<string, CardLineage>;
  lineageError: string;
  readiness: ReadonlyMap<string, ReadinessCheck>;
  readinessError: string;
  held: CardStatusHeld;
  retrying: boolean;
}

export interface CardStatusSyncInput {
  ids: readonly string[];
  generation: number;
  boardKey: string;
}

export interface CardStatusControllerDeps {
  readVerdicts: (ids: readonly string[]) => Promise<ReadonlyMap<string, CardVerdict>>;
  readLineage: (ids: readonly string[]) => Promise<ReadonlyMap<string, CardLineage>>;
  readReadiness: (ids: readonly string[]) => Promise<ReadonlyMap<string, ReadinessCheck>>;
  clock: () => number;
  onHeld?: () => void;
}

export interface CardStatusController extends Readable<CardStatusState> {
  /** Synchronize card status reads with the active card IDs for a board generation and key. */
  sync(input: CardStatusSyncInput): void;
  /** Re-run only the failed or held card status channels without reloading the board. */
  retryFailed(): Promise<void>;
  /** Resolve once all currently in-flight status reads have settled. */
  waitForPending(): Promise<void>;
  /** Whether any channel is currently holding prior data through a busy refusal. */
  hasHeld(): boolean;
  /** Drop all busy-grace holds (e.g. on scope or search change). */
  forgetGrace(): void;
  /** Invalidate any in-flight reads so stale responses are ignored. */
  cancel(): void;
  /** Permanently dispose the controller and ignore all subsequent responses. */
  dispose(): void;
}

export type ReadinessBadge =
  | { kind: "blocked"; label: string; title: string }
  | { kind: "unknown"; label: "Readiness unknown"; title: string };

/**
 * Pure badge decision for a single card's readiness mark.
 *
 * Returns `null` while an initial readiness fetch is still in flight
 * (`check === undefined && !readinessError`) so cards never flash unknown
 * during normal loading. Fails closed whenever `check?.ok === false` or when
 * a readiness error is active for a card without a good check.
 */
export function readinessBadgeState(
  check: ReadinessCheck | undefined,
  readinessError: string,
): ReadinessBadge | null {
  if (check?.ok) {
    if (check.readiness.ready) return null;
    const blockerCount = check.readiness.blocked_by.length;
    const blockerNames = check.readiness.blocked_by.map((b) => b.title || b.id).join(", ");
    const title = blockerCount > 0
      ? `Blocked by ${blockerCount} task${blockerCount === 1 ? "" : "s"}: ${blockerNames}`
      : `${check.readiness.open_subtask_count} open subtask${check.readiness.open_subtask_count === 1 ? "" : "s"}`;
    const label = blockerCount > 0
      ? `Blocked (${blockerCount})`
      : `Subtasks (${check.readiness.open_subtask_count})`;
    return { kind: "blocked", label, title };
  }
  if (check?.ok === false) {
    return {
      kind: "unknown",
      label: "Readiness unknown",
      title: `Couldn't verify task readiness: ${check.error}`,
    };
  }
  if (readinessError) {
    return {
      kind: "unknown",
      label: "Readiness unknown",
      title: `Couldn't verify task readiness: ${readinessError}`,
    };
  }
  return null;
}

function sameLinkedRefs(
  a: TaskReadiness["blocked_by"],
  b: TaskReadiness["blocked_by"],
): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].id !== b[i].id || a[i].title !== b[i].title || a[i].status !== b[i].status) return false;
  }
  return true;
}

function sameReadinessCheck(a: ReadinessCheck, b: ReadinessCheck): boolean {
  if (a.ok !== b.ok) return false;
  if (!a.ok && !b.ok) return a.error === b.error;
  if (a.ok && b.ok) {
    const ar = a.readiness, br = b.readiness;
    return ar.id === br.id
      && ar.ready === br.ready
      && ar.ready_with_subtasks === br.ready_with_subtasks
      && ar.readiness_reason === br.readiness_reason
      && ar.open_subtask_count === br.open_subtask_count
      && ar.total_subtask_count === br.total_subtask_count
      && sameLinkedRefs(ar.blocked_by, br.blocked_by)
      && sameLinkedRefs(ar.blocking, br.blocking)
      && sameLinkedRefs(ar.open_subtasks, br.open_subtasks);
  }
  return false;
}

export function sameReadiness(
  a: ReadonlyMap<string, ReadinessCheck>,
  b: ReadonlyMap<string, ReadinessCheck>,
): boolean {
  if (a.size !== b.size) return false;
  for (const [id, next] of b) {
    const prev = a.get(id);
    if (!prev || !sameReadinessCheck(prev, next)) return false;
  }
  return true;
}

function pruneMap<V>(map: ReadonlyMap<string, V>, active: ReadonlySet<string>): ReadonlyMap<string, V> {
  if (map.size === 0) return map;
  let removed = false;
  for (const id of map.keys()) {
    if (!active.has(id)) {
      removed = true;
      break;
    }
  }
  if (!removed) return map;
  const next = new Map<string, V>();
  for (const [id, value] of map) {
    if (active.has(id)) next.set(id, value);
  }
  return next;
}

function partialReadinessError(map: ReadonlyMap<string, ReadinessCheck>): string {
  for (const check of map.values()) {
    if (!check.ok) return check.error;
  }
  return "";
}

const DEFAULTS: CardStatusControllerDeps = {
  readVerdicts: getBoardVerdicts,
  readLineage: getBoardLineage,
  readReadiness: checkTasksReadiness,
  clock: () => Date.now(),
};

const EMPTY_HELD: CardStatusHeld = Object.freeze({ verdicts: null, lineage: null, readiness: null });

const EMPTY_STATE: CardStatusState = Object.freeze({
  verdicts: new Map(),
  verdictError: "",
  lineage: new Map(),
  lineageError: "",
  readiness: new Map(),
  readinessError: "",
  held: EMPTY_HELD,
  retrying: false,
});

interface ChannelTracking {
  grace: BusyGrace;
  /** IDs already fetched or currently in flight for `currentGeneration`. */
  requested: Set<string>;
  /** IDs whose response has landed for `currentGeneration` (protects out-of-order full + delta merges). */
  landed: Set<string>;
}

export function createCardStatusController(
  overrides: Partial<CardStatusControllerDeps> = {},
): CardStatusController {
  const deps: CardStatusControllerDeps = { ...DEFAULTS, ...overrides };
  const store = writable<CardStatusState>(EMPTY_STATE);

  let state: CardStatusState = EMPTY_STATE;
  let disposed = false;
  let currentGeneration = -1;
  let currentBoardKey = "";
  let cancelToken = 0;
  let activeIds: string[] = [];
  let activeSet = new Set<string>();
  let readinessThrowError = "";
  const inFlight = new Set<Promise<void>>();

  const channels: Record<"verdicts" | "lineage" | "readiness", ChannelTracking> = {
    verdicts: { grace: createBusyGrace(deps.clock), requested: new Set(), landed: new Set() },
    lineage: { grace: createBusyGrace(deps.clock), requested: new Set(), landed: new Set() },
    readiness: { grace: createBusyGrace(deps.clock), requested: new Set(), landed: new Set() },
  };

  function publish(patch: Partial<CardStatusState>): void {
    state = { ...state, ...patch };
    store.set(state);
  }

  function isCurrent(generation: number, boardKey: string, token: number): boolean {
    return !disposed
      && generation === currentGeneration
      && boardKey === currentBoardKey
      && token === cancelToken;
  }

  function track<T>(promise: Promise<T>): Promise<void> {
    const tracked = promise.then(() => undefined, () => undefined);
    inFlight.add(tracked);
    void tracked.finally(() => { inFlight.delete(tracked); });
    return tracked;
  }

  function updateHeld(channel: "verdicts" | "lineage" | "readiness", value: number | null): CardStatusHeld {
    if (state.held[channel] === value) return state.held;
    return { ...state.held, [channel]: value };
  }

  function mergeChannelMap<V>(
    existing: ReadonlyMap<string, V>,
    incoming: ReadonlyMap<string, V>,
    askedIds: readonly string[],
    full: boolean,
    landed: ReadonlySet<string>,
  ): Map<string, V> {
    const askedSet = new Set(askedIds);
    const next = new Map<string, V>();
    if (full) {
      // Preserve any delta entries that already landed for this generation while
      // replacing the full-refresh slice and dropping anything outside `activeSet`.
      for (const [id, value] of existing) {
        if (activeSet.has(id) && landed.has(id) && !askedSet.has(id)) {
          next.set(id, value);
        }
      }
    } else {
      for (const [id, value] of existing) {
        if (activeSet.has(id) && !askedSet.has(id)) {
          next.set(id, value);
        }
      }
    }
    for (const [id, value] of incoming) {
      if (activeSet.has(id)) next.set(id, value);
    }
    return next;
  }

  function fetchVerdicts(ids: readonly string[], generation: number, boardKey: string, token: number, full: boolean): Promise<void> {
    const ch = channels.verdicts;
    for (const id of ids) ch.requested.add(id);
    return track((async () => {
      try {
        const read = await deps.readVerdicts(ids);
        if (!isCurrent(generation, boardKey, token)) return;
        const merged = mergeChannelMap(state.verdicts, read, ids, full, ch.landed);
        for (const id of ids) ch.landed.add(id);
        ch.grace.succeeded();
        publish({
          verdicts: sameVerdicts(state.verdicts, merged) ? state.verdicts : merged,
          verdictError: "",
          held: updateHeld("verdicts", null),
        });
      } catch (cause) {
        if (!isCurrent(generation, boardKey, token)) return;
        for (const id of ids) ch.requested.delete(id);
        const holding = ch.grace.failed(cause);
        const heldAt = ch.grace.held();
        if (holding) {
          publish({ held: updateHeld("verdicts", heldAt) });
          deps.onHeld?.();
        } else {
          publish({
            verdicts: new Map(),
            verdictError: explainError(cause),
            held: updateHeld("verdicts", null),
          });
        }
      }
    })());
  }

  function fetchLineage(ids: readonly string[], generation: number, boardKey: string, token: number, full: boolean): Promise<void> {
    const ch = channels.lineage;
    for (const id of ids) ch.requested.add(id);
    return track((async () => {
      try {
        const read = await deps.readLineage(ids);
        if (!isCurrent(generation, boardKey, token)) return;
        const merged = mergeChannelMap(state.lineage, read, ids, full, ch.landed);
        for (const id of ids) ch.landed.add(id);
        ch.grace.succeeded();
        publish({
          lineage: sameLineage(state.lineage, merged) ? state.lineage : merged,
          lineageError: "",
          held: updateHeld("lineage", null),
        });
      } catch (cause) {
        if (!isCurrent(generation, boardKey, token)) return;
        for (const id of ids) ch.requested.delete(id);
        const holding = ch.grace.failed(cause);
        const heldAt = ch.grace.held();
        if (holding) {
          publish({ held: updateHeld("lineage", heldAt) });
          deps.onHeld?.();
        } else {
          publish({
            lineage: new Map(),
            lineageError: explainError(cause),
            held: updateHeld("lineage", null),
          });
        }
      }
    })());
  }

  function fetchReadiness(ids: readonly string[], generation: number, boardKey: string, token: number, full: boolean): Promise<void> {
    const ch = channels.readiness;
    for (const id of ids) ch.requested.add(id);
    return track((async () => {
      try {
        const read = await deps.readReadiness(ids);
        if (!isCurrent(generation, boardKey, token)) return;
        const merged = mergeChannelMap(state.readiness, read, ids, full, ch.landed);
        for (const id of ids) ch.landed.add(id);
        readinessThrowError = "";
        const partial = partialReadinessError(merged);
        if (!partial) ch.grace.succeeded();
        publish({
          readiness: sameReadiness(state.readiness, merged) ? state.readiness : merged,
          readinessError: partial,
          held: updateHeld("readiness", null),
        });
      } catch (cause) {
        if (!isCurrent(generation, boardKey, token)) return;
        for (const id of ids) ch.requested.delete(id);
        const holding = ch.grace.failed(cause);
        const heldAt = ch.grace.held();
        if (holding) {
          publish({ held: updateHeld("readiness", heldAt) });
          deps.onHeld?.();
        } else {
          readinessThrowError = explainError(cause);
          const nextReadiness = full ? new Map<string, ReadinessCheck>() : pruneMap(state.readiness, activeSet);
          publish({
            readiness: nextReadiness,
            readinessError: readinessThrowError,
            held: updateHeld("readiness", null),
          });
        }
      }
    })());
  }

  function resetGrace(): void {
    channels.verdicts.grace.forget();
    channels.lineage.grace.forget();
    channels.readiness.grace.forget();
    if (state.held.verdicts !== null || state.held.lineage !== null || state.held.readiness !== null) {
      publish({ held: EMPTY_HELD });
    }
  }

  function sync({ ids, generation, boardKey }: CardStatusSyncInput): void {
    if (disposed) return;

    const deduped: string[] = [];
    const nextSet = new Set<string>();
    for (const id of ids) {
      if (typeof id === "string" && id.length > 0 && !nextSet.has(id)) {
        nextSet.add(id);
        deduped.push(id);
      }
    }

    const boardChanged = boardKey !== currentBoardKey;
    const generationChanged = generation !== currentGeneration || boardChanged;

    activeIds = deduped;
    activeSet = nextSet;

    if (boardChanged) {
      channels.verdicts.grace.forget();
      channels.lineage.grace.forget();
      channels.readiness.grace.forget();
    }

    if (generationChanged) {
      currentGeneration = generation;
      currentBoardKey = boardKey;
      for (const ch of Object.values(channels)) {
        ch.requested.clear();
        ch.landed.clear();
      }
    } else {
      // Prune requested/landed sets for cards that left `columns`.
      for (const ch of Object.values(channels)) {
        for (const id of ch.requested) if (!activeSet.has(id)) ch.requested.delete(id);
        for (const id of ch.landed) if (!activeSet.has(id)) ch.landed.delete(id);
      }
    }

    const prunedVerdicts = pruneMap(state.verdicts, activeSet);
    const prunedLineage = pruneMap(state.lineage, activeSet);
    const prunedReadiness = pruneMap(state.readiness, activeSet);

    if (deduped.length === 0) {
      readinessThrowError = "";
      publish({
        verdicts: prunedVerdicts.size === 0 ? state.verdicts.size === 0 ? state.verdicts : new Map() : prunedVerdicts,
        verdictError: "",
        lineage: prunedLineage.size === 0 ? state.lineage.size === 0 ? state.lineage : new Map() : prunedLineage,
        lineageError: "",
        readiness: prunedReadiness.size === 0 ? state.readiness.size === 0 ? state.readiness : new Map() : prunedReadiness,
        readinessError: "",
        held: EMPTY_HELD,
      });
      return;
    }

    const nextReadinessError = boardChanged
      ? ""
      : readinessThrowError || partialReadinessError(prunedReadiness);

    if (
      prunedVerdicts !== state.verdicts
      || prunedLineage !== state.lineage
      || prunedReadiness !== state.readiness
      || nextReadinessError !== state.readinessError
      || boardChanged
    ) {
      if (boardChanged) readinessThrowError = "";
      publish({
        verdicts: prunedVerdicts,
        verdictError: boardChanged ? "" : state.verdictError,
        lineage: prunedLineage,
        lineageError: boardChanged ? "" : state.lineageError,
        readiness: prunedReadiness,
        readinessError: nextReadinessError,
        held: boardChanged ? EMPTY_HELD : state.held,
      });
    }

    const token = cancelToken;
    if (generationChanged) {
      void fetchVerdicts(deduped, generation, boardKey, token, true);
      void fetchLineage(deduped, generation, boardKey, token, true);
      void fetchReadiness(deduped, generation, boardKey, token, true);
      return;
    }

    const missingVerdicts = deduped.filter((id) => !channels.verdicts.requested.has(id));
    const missingLineage = deduped.filter((id) => !channels.lineage.requested.has(id));
    const missingReadiness = deduped.filter((id) => !channels.readiness.requested.has(id));

    if (missingVerdicts.length > 0) void fetchVerdicts(missingVerdicts, generation, boardKey, token, false);
    if (missingLineage.length > 0) void fetchLineage(missingLineage, generation, boardKey, token, false);
    if (missingReadiness.length > 0) void fetchReadiness(missingReadiness, generation, boardKey, token, false);
  }

  async function retryFailed(): Promise<void> {
    if (disposed || activeIds.length === 0 || currentGeneration < 0) return;

    const retryVerdicts = Boolean(state.verdictError || state.held.verdicts !== null);
    const retryLineage = Boolean(state.lineageError || state.held.lineage !== null);
    const failedReadinessIds = activeIds.filter((id) => {
      const check = state.readiness.get(id);
      return check ? !check.ok : !channels.readiness.requested.has(id);
    });
    const retryReadiness = Boolean(
      state.readinessError || state.held.readiness !== null || failedReadinessIds.length > 0,
    );

    if (!retryVerdicts && !retryLineage && !retryReadiness) return;

    const generation = currentGeneration;
    const boardKey = currentBoardKey;
    const token = cancelToken;
    const runs: Promise<void>[] = [];

    publish({ retrying: true });
    try {
      if (retryVerdicts) {
        runs.push(fetchVerdicts(activeIds, generation, boardKey, token, true));
      }
      if (retryLineage) {
        runs.push(fetchLineage(activeIds, generation, boardKey, token, true));
      }
      if (retryReadiness) {
        const fullReadiness = Boolean(readinessThrowError || state.held.readiness !== null);
        const targetIds = fullReadiness ? activeIds : failedReadinessIds;
        if (targetIds.length > 0) {
          runs.push(fetchReadiness(targetIds, generation, boardKey, token, fullReadiness));
        }
      }
      await Promise.all(runs);
    } finally {
      if (!disposed) publish({ retrying: false });
    }
  }

  async function waitForPending(): Promise<void> {
    while (inFlight.size > 0) {
      await Promise.all([...inFlight]);
    }
  }

  return {
    subscribe: store.subscribe,
    sync,
    retryFailed,
    waitForPending,
    hasHeld: () => state.held.verdicts !== null || state.held.lineage !== null || state.held.readiness !== null,
    forgetGrace: resetGrace,
    cancel() {
      cancelToken += 1;
    },
    dispose() {
      disposed = true;
      cancelToken += 1;
      channels.verdicts.grace.forget();
      channels.lineage.grace.forget();
      channels.readiness.grace.forget();
    },
  };
}
