/**
 * The pressure-relief supervisor's status as Health and the status bar read it
 * (`cmd_host_relief_status`, from `host-relief.v1.json`).
 *
 * The rule they share: a status that is stale or could not be read is never
 * shown as "nothing is paused". It says it could not be checked.
 */
import { get, readable, writable, type Readable } from "svelte/store";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { humanBytes } from "../storage/format";
import { askConfirm } from "../stores/modalStore";
import { explainError } from "../workbench/client";

export type ReliefMode = "off" | "advise" | "act";
export type ReliefRung = "none" | "slow" | "freeze";
export type ReliefBinding = "swap" | "compressor_segments" | "compressor_thrash" | "memory_pressure";

export interface FrozenTree {
  pid: number;
  start_us: number;
  agent_root_pid: number;
  terminal_session_id: string | null;
  repo_path: string;
  command: string;
  footprint_bytes: number;
  since_ms: number;
  /** Advise mode: what Act would have paused. Nothing is stopped. */
  advised_only: boolean;
  /**
   * Set on an offer: why the supervisor will not pause this tree by itself.
   * "observed": the agent is one GitPulse did not launch, and a person may ask
   * for the pause. "untrusted": the repository is not trusted, and there is no
   * pause. Absent on a paused tree.
   */
  why?: OfferWhy;
}

export type OfferWhy = "observed" | "untrusted";

export type ReliefActionKind =
  | "slow"
  | "freeze"
  | "resume"
  | "cap_resume"
  | "refused"
  | "terminate";

export interface ReliefAction {
  at_ms: number;
  kind: ReliefActionKind;
  detail: string;
}

export interface ReliefFailure {
  at_ms: number;
  pid: number;
  what: string;
}

export interface ReliefStatus {
  version: number;
  /** Unix epoch milliseconds, as every `*_ms` here. */
  written_at_ms: number;
  writer_pid: number;
  writer_start_us: number;
  mode: ReliefMode;
  rung: ReliefRung;
  binding: ReliefBinding | null;
  /** Processes actually slowed; 0 in Advise mode. */
  slowed: number;
  /** Processes Act would have slowed; 0 in Act mode. */
  would_slow: number;
  frozen: FrozenTree[];
  last_action: ReliefAction | null;
  failures: ReliefFailure[];
  cap_hits: number;
  /** Trees the supervisor would have paused but may not unasked. Absent when none. */
  offers?: FrozenTree[];
  /** Trees every process of which was confirmed gone. Absent when none. */
  ended?: FrozenTree[];
  /** Trees it asked to end (SIGTERM sent, grace running), not yet confirmed. Absent when none. */
  ending?: FrozenTree[];
}

/** The trees asked to end and not yet confirmed gone; absent from a file with none. */
export function reliefEnding(status: ReliefStatus): FrozenTree[] {
  return status.ending ?? [];
}

/** The trees confirmed ended; absent from a file with none. */
export function reliefEnded(status: ReliefStatus): FrozenTree[] {
  return status.ended ?? [];
}

const sameTree = (a: FrozenTree, b: FrozenTree) =>
  a.pid === b.pid && a.start_us === b.start_us;

/**
 * What became of a request to end `tree`, read from the status published
 * since. "ended" only when the supervisor confirmed it; "refused" carries its
 * reason. "waiting" is the state before the supervisor has answered: it is
 * never shown as done.
 */
export type EndRequestOutcome =
  | { state: "waiting" }
  | { state: "ending" }
  | { state: "ended" }
  | { state: "refused"; detail: string };

export function endRequestOutcome(status: ReliefStatus, tree: FrozenTree, requestedAtMs: number): EndRequestOutcome {
  if (reliefEnded(status).some((t) => sameTree(t, tree) && t.since_ms >= requestedAtMs)) return { state: "ended" };
  if (reliefEnding(status).some((t) => sameTree(t, tree))) return { state: "ending" };
  const last = status.last_action;
  if (last && last.kind === "refused" && last.at_ms >= requestedAtMs && last.detail.includes(`pid ${tree.pid}`)) {
    return { state: "refused", detail: last.detail };
  }
  return { state: "waiting" };
}

/** Why a status that claims activity cannot be relied on. */
export type ReliefStaleCause = "age" | "writer_gone" | "clock_ahead";

/** `ReliefOutcome` in `sysload/relief_status.rs`, as serialised. */
export type ReliefOutcome =
  | { state: "absent" }
  | { state: "fresh"; status: ReliefStatus }
  | { state: "stale"; status: ReliefStatus; age_ms: number; cause: ReliefStaleCause }
  | { state: "unreadable"; reason: string };

/** What a status really says is happening, from the counts and not the rung. */
export interface ReliefSummary {
  /** Trees actually stopped. */
  paused: number;
  /** Processes actually slowed. */
  slowed: number;
  /** Advise mode: trees Act would have stopped. */
  wouldPause: FrozenTree[];
  /** Advise mode: processes Act would have slowed. */
  wouldSlow: number;
  /** Trees it may not pause unasked (an observed agent, an untrusted repository). */
  offers: FrozenTree[];
  /** The rung is above none and something was tried and failed. */
  failedToAct: boolean;
  /** Nothing is happening and nothing was tried. */
  idle: boolean;
}

export function reliefSummary(status: ReliefStatus): ReliefSummary {
  const paused = pausedTrees(status).length;
  const wouldPause = status.frozen.filter((tree) => tree.advised_only);
  const offers = reliefOffers(status);
  const nothingDone =
    paused === 0 &&
    reliefEnding(status).length === 0 &&
    status.slowed === 0 &&
    wouldPause.length === 0 &&
    status.would_slow === 0 &&
    offers.length === 0;
  const failedToAct = nothingDone && status.rung !== "none" && status.failures.length > 0;
  return {
    paused,
    slowed: status.slowed,
    wouldPause,
    wouldSlow: status.would_slow,
    offers,
    failedToAct,
    idle: nothingDone && !failedToAct && status.rung === "none",
  };
}

/** The offered trees; the field is absent from a file with none. */
export function reliefOffers(status: ReliefStatus): FrozenTree[] {
  return status.offers ?? [];
}

/** How often a watching view rereads the file; it is small and local. */
export const HOST_RELIEF_POLL_MS = 5000;

/** The trees that are actually stopped; an advised-only entry is not one. */
export function pausedTrees(status: ReliefStatus): FrozenTree[] {
  return status.frozen.filter((tree) => !tree.advised_only);
}

export interface ReliefChipInput {
  paused: number;
  /** The count is the last thing known, or the status could not be read. */
  unverified: boolean;
}

export const NO_RELIEF_CHIP: ReliefChipInput = { paused: 0, unverified: false };

/** What the status bar needs from an outcome. */
export function reliefChipInput(outcome: ReliefOutcome | null): ReliefChipInput {
  if (!outcome || outcome.state === "absent") return NO_RELIEF_CHIP;
  if (outcome.state === "unreadable") return { paused: 0, unverified: true };
  return {
    paused: pausedTrees(outcome.status).length,
    unverified: outcome.state === "stale",
  };
}

/** What each binding means, in words. */
export function reliefBindingLabel(binding: ReliefBinding | null): string {
  switch (binding) {
    case "swap":
      return "swap is nearly full";
    case "compressor_segments":
      return "the memory compressor is nearly out of segments";
    case "compressor_thrash":
      return "the memory compressor is thrashing";
    case "memory_pressure":
      return "memory pressure is critical";
    default:
      return "memory is nearly exhausted";
  }
}

const MODE_LABEL: Record<ReliefMode, string> = {
  off: "Off",
  advise: "Advise only",
  act: "Act",
};

export function reliefModeLabel(mode: ReliefMode): string {
  return MODE_LABEL[mode];
}

/** What is happening now, from what was really done and not from the rung. */
export function reliefNowLabel(status: ReliefStatus): string {
  const s = reliefSummary(status);
  const parts: string[] = [];
  if (s.paused > 0) parts.push(`${s.paused} build or test paused`);
  const ending = reliefEnding(status).length;
  if (ending > 0) parts.push(`${ending} build or test asked to end, not yet confirmed gone`);
  if (s.slowed > 0) parts.push(`${s.slowed} agent process(es) slowed`);
  if (parts.length > 0) return parts.join(", ");
  const would: string[] = [];
  if (s.wouldPause.length > 0) would.push(`pause ${s.wouldPause.length} build or test`);
  if (s.wouldSlow > 0) would.push(`slow ${s.wouldSlow} agent process(es)`);
  if (would.length > 0) return `Nothing changed. In Advise mode it would ${would.join(" and ")}`;
  if (s.offers.length > 0) return `Nothing paused. ${s.offers.length} build or test could be paused if you ask`;
  if (s.failedToAct) return "Tried to act and couldn't; nothing is paused or slowed";
  if (status.rung !== "none") return "Engaged, but nothing is paused or slowed";
  return "Nothing slowed or paused";
}

/** Whether the status deserves the calm tone: nothing is happening or was tried. */
export function reliefIsCalm(outcome: ReliefOutcome | null): boolean {
  return outcome?.state === "fresh" && reliefSummary(outcome.status).idle;
}

/**
 * A key that changes when the supervisor's account of things does, so a
 * "request sent" note can end when the status moves on.
 */
export function reliefStatusKey(outcome: ReliefOutcome | null): string {
  if (!outcome) return "none";
  if (outcome.state === "absent") return "absent";
  if (outcome.state === "unreadable") return `unreadable:${outcome.reason}`;
  const { status } = outcome;
  const trees = pausedTrees(status)
    .map((tree) => `${tree.pid}:${tree.start_us}`)
    .join(",");
  // Not the time it was written: that moves on every tick while a pause lasts,
  // and the note should last as long as the pause it was made for.
  return `${outcome.state}:${status.rung}:${trees}`;
}

/** "the last 3 min", or the stated age. */
export function reliefAge(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.round(seconds / 60);
  return minutes < 60 ? `${minutes} min` : `${Math.round(minutes / 60)} h`;
}

/** The repository's last path component: the whole path is in the title. */
export function repoName(path: string): string {
  const parts = path.split(/[\\/]/).filter((part) => part.length > 0);
  return parts.length > 0 ? parts[parts.length - 1] : path;
}

export interface PausedRow {
  /** The tree itself, for the buttons that name it by pid and start time. */
  tree: FrozenTree;
  key: string;
  command: string;
  repo: string;
  repoPath: string;
  agent: string;
  footprint: string;
  since: string;
}

/** One row per paused tree, `now` supplied so the age is testable. */
export function pausedRows(status: ReliefStatus, now: number): PausedRow[] {
  return pausedTrees(status).map((tree) => rowOf(tree, now));
}

function rowOf(tree: FrozenTree, now: number): PausedRow {
  return {
    tree,
    key: `${tree.pid}:${tree.start_us}`,
    command: tree.command,
    repo: repoName(tree.repo_path),
    repoPath: tree.repo_path,
    agent: tree.terminal_session_id
      ? `session ${tree.terminal_session_id}`
      : `agent pid ${tree.agent_root_pid}`,
    footprint: humanBytes(tree.footprint_bytes),
    since: `${reliefAge(now - tree.since_ms)} ago`,
  };
}

export interface OfferRow extends PausedRow {
  /** Whether a "Pause" is on offer: an observed agent's tree, in Act mode. */
  canPause: boolean;
  /** What is said when there is no pause to offer. */
  note: string | null;
}

/** One row per offered tree. An untrusted repository's has no pause. */
export function offerRows(status: ReliefStatus, now: number): OfferRow[] {
  return reliefOffers(status).map((tree) => {
    const canPause = tree.why === "observed" && status.mode === "act";
    return {
      ...rowOf(tree, now),
      canPause,
      note: canPause
        ? null
        : tree.why === "untrusted"
          ? "Waylode does not trust this repository, so it will not pause this build."
          : "Memory protection is not in Act mode, so there is no pause to offer.",
    };
  });
}

/** One row per tree asked to end and not yet confirmed gone; `since` is when it was asked. */
export function endingRows(status: ReliefStatus, now: number): PausedRow[] {
  return reliefEnding(status).map((tree) => rowOf(tree, now));
}

/** One row per tree confirmed ended; `since` is when that was confirmed. */
export function endedRows(status: ReliefStatus, now: number): PausedRow[] {
  return reliefEnded(status).map((tree) => rowOf(tree, now));
}

/** What the confirm before "End" says: the command and what the agent will see. */
export function endConfirmCopy(tree: FrozenTree): { title: string; message: string; confirmLabel: string } {
  return {
    title: "End this paused build?",
    message: `This stops ${tree.command} (pid ${tree.pid}). The agent will see it fail.`,
    confirmLabel: "End it",
  };
}

/** What the confirm before "Pause" says. */
export function pauseConfirmCopy(tree: FrozenTree): { title: string; message: string; confirmLabel: string } {
  return {
    title: "Pause this build?",
    message: `This pauses ${tree.command} (pid ${tree.pid}) under an agent Waylode did not start. It resumes when memory pressure eases, or after 10 minutes.`,
    confirmLabel: "Pause it",
  };
}

type Confirm = (options: { title: string; message: string; confirmLabel: string; destructive?: boolean }) => Promise<boolean>;

/**
 * Asks the person first, then leaves the end request for the supervisor.
 * Resolves true when the request was left, false when they declined.
 */
export async function requestEndTree(tree: FrozenTree, confirm: Confirm = askConfirm): Promise<boolean> {
  if (!(await confirm({ ...endConfirmCopy(tree), destructive: true }))) return false;
  await invoke<void>("cmd_host_relief_request_terminate", {
    pid: tree.pid,
    startUs: tree.start_us,
    sinceMs: tree.since_ms,
  });
  return true;
}

/** Asks the person first, then leaves the pause request for the supervisor. */
export async function requestPauseTree(tree: FrozenTree, confirm: Confirm = askConfirm): Promise<boolean> {
  if (!(await confirm(pauseConfirmCopy(tree)))) return false;
  await invoke<void>("cmd_host_relief_request_pause", {
    pid: tree.pid,
    startUs: tree.start_us,
    sinceMs: tree.since_ms,
  });
  return true;
}

/**
 * The one sentence Health leads with, which never says "nothing is paused" for
 * a status that was not read.
 */
export function reliefHeadline(outcome: ReliefOutcome | null): string {
  if (!outcome) return "Reading the memory protection status.";
  switch (outcome.state) {
    case "absent":
      return "No memory protection status has been published. Nothing is known to be paused.";
    case "unreadable":
      return `The memory protection status couldn't be read, so whether anything is paused is unknown: ${outcome.reason}`;
    case "stale": {
      const why =
        outcome.cause === "writer_gone"
          ? "the process that wrote the memory protection status is no longer running"
          : outcome.cause === "clock_ahead"
            ? "the memory protection status is dated ahead of this computer's clock"
            : `the memory protection status was last written ${reliefAge(outcome.age_ms)} ago, so the supervisor may no longer be running`;
      return `${capitalise(why)}. What follows may be out of date, and a paused process may still be paused.`;
    }
    case "fresh": {
      const s = reliefSummary(outcome.status);
      if (s.paused > 0) return `${s.paused} build or test paused by memory protection. It resumes automatically.`;
      const ending = reliefEnding(outcome.status).length;
      if (ending > 0) {
        return `${ending} build or test asked to end by memory protection. It is not confirmed gone yet.`;
      }
      if (s.slowed > 0) return `${s.slowed} agent process(es) slowed; nothing is paused.`;
      if (s.offers.length > 0) {
        return `Memory is tight. ${s.offers.length} build or test could be paused if you ask. Waylode pauses nothing in an agent it did not start without your say-so.`;
      }
      if (s.wouldPause.length > 0 || s.wouldSlow > 0) {
        return "Memory is tight. Memory protection is in Advise mode, so nothing was paused or slowed.";
      }
      if (s.failedToAct) {
        return "Memory protection tried to act and couldn't: nothing is paused or slowed. See the failures below.";
      }
      if (!s.idle) return "Memory protection is engaged, but nothing is paused or slowed.";
      return "Memory protection is idle: nothing is slowed or paused.";
    }
  }
}

function capitalise(text: string): string {
  return text.length === 0 ? text : text[0].toUpperCase() + text.slice(1);
}

/** Asks the supervisor to resume everything it paused. */
export async function requestResumeAll(): Promise<void> {
  await invoke<void>("cmd_host_relief_request_resume");
}

/** Shared reactive state for memory-protection recovery actions. */
export interface HostReliefActionState {
  requesting: boolean;
  /** The status key `Resume all` was requested against; clears once the supervisor moves on. */
  requestedAgainst: string | null;
  error: string;
  note: string;
  endRequest: { tree: FrozenTree; at: number } | null;
}

const INITIAL_RELIEF_ACTION_STATE: HostReliefActionState = {
  requesting: false,
  requestedAgainst: null,
  error: "",
  note: "",
  endRequest: null,
};

const reliefActionState = writable<HostReliefActionState>({ ...INITIAL_RELIEF_ACTION_STATE });

export const hostReliefActionStore: Readable<HostReliefActionState> = {
  subscribe: reliefActionState.subscribe,
};

/**
 * Shared "Resume all" action for both the top runtime escalation strip and the
 * bottom `HostReliefSection`, keeping in-flight, requested, and error states aligned.
 */
export async function triggerResumeAll(outcome: ReliefOutcome | null): Promise<boolean> {
  if (get(reliefActionState).requesting) return false;
  reliefActionState.update((current) => ({ ...current, requesting: true, error: "" }));
  try {
    const against = reliefStatusKey(outcome);
    await requestResumeAll();
    // The list keeps showing what the supervisor publishes; this only says
    // the request was left for it.
    reliefActionState.update((current) => ({ ...current, requestedAgainst: against }));
    return true;
  } catch (cause) {
    reliefActionState.update((current) => ({ ...current, error: explainError(cause) }));
    return false;
  } finally {
    reliefActionState.update((current) => ({ ...current, requesting: false }));
  }
}

/**
 * Shared End or Pause one tree action: confirmation comes first (inside
 * `requestEndTree` / `requestPauseTree`), and state updates only after acceptance.
 */
export async function triggerReliefTreeAction(
  tree: FrozenTree,
  ask: (tree: FrozenTree) => Promise<boolean>,
  sent: string | null,
): Promise<boolean> {
  if (get(reliefActionState).requesting) return false;
  reliefActionState.update((current) => ({
    ...current,
    requesting: true,
    error: "",
    note: "",
    endRequest: null,
  }));
  try {
    const at = Date.now();
    if (await ask(tree)) {
      reliefActionState.update((current) =>
        sent === null
          ? { ...current, endRequest: { tree, at } }
          : { ...current, note: sent },
      );
      return true;
    }
    return false;
  } catch (cause) {
    reliefActionState.update((current) => ({ ...current, error: explainError(cause) }));
    return false;
  } finally {
    reliefActionState.update((current) => ({ ...current, requesting: false }));
  }
}

/** Test-only helper to reset shared relief action state. */
export function resetHostReliefActionForTests(): void {
  reliefActionState.set({ ...INITIAL_RELIEF_ACTION_STATE });
}

/** One read of the status. Outside the app there is nothing to read. */
export async function loadHostRelief(): Promise<ReliefOutcome | null> {
  if (!isTauri()) return null;
  return invoke<ReliefOutcome>("cmd_host_relief_status");
}

let reliefSetters = new Set<(value: ReliefOutcome | null) => void>();

/** Forces an immediate poll of `cmd_host_relief_status` into active `hostRelief` subscribers. */
export async function refreshHostRelief(): Promise<ReliefOutcome | null> {
  if (!isTauri()) return null;
  try {
    const outcome = await loadHostRelief();
    for (const set of reliefSetters) set(outcome);
    return outcome;
  } catch (cause: unknown) {
    const unreadable: ReliefOutcome = {
      state: "unreadable",
      reason: cause instanceof Error ? cause.message : String(cause),
    };
    for (const set of reliefSetters) set(unreadable);
    return unreadable;
  }
}

/**
 * The status as last read, kept fresh while anything subscribes. A read that
 * failed is an `unreadable` outcome, never the last good one: a status that
 * could not be read must not keep showing what it said before.
 */
export const hostRelief: Readable<ReliefOutcome | null> = readable<ReliefOutcome | null>(
  null,
  (set) => {
    if (!isTauri()) return () => {};
    let live = true;
    const apply = (outcome: ReliefOutcome | null) => {
      if (live) set(outcome);
    };
    reliefSetters.add(apply);
    const read = () => {
      void loadHostRelief()
        .then((outcome) => {
          apply(outcome);
        })
        .catch((cause: unknown) => {
          apply({
            state: "unreadable",
            reason: cause instanceof Error ? cause.message : String(cause),
          });
        });
    };
    read();
    const stop = createAdaptiveTimer(read, HOST_RELIEF_POLL_MS);
    return () => {
      live = false;
      reliefSetters.delete(apply);
      stop();
    };
  },
);
