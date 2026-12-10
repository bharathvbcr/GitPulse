/**
 * Client-free state and IPC wrappers for the History → Graph → Bisect
 * workspace.
 *
 * Kept separate from `BisectWorkspace.svelte` so eager callers (`StatusBar`,
 * `CommitRow`, `palette/catalog.ts`) can seed a range, navigate straight into
 * Bisect, or dispatch quick verdict commands without pulling the lazy
 * workspace component into the main entry bundle.
 */

import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import type { RepoOperation } from "../repos/operation";

export type BisectVerdict = "good" | "bad" | "skip";

/** Maximum retained output lines per bisect step in the renderer buffer. */
export const MAX_RUNNER_LOG_LINES_PER_STEP = 500;

/** Hard cap on total retained output lines across all steps in one session. */
export const MAX_RUNNER_LOG_TOTAL_LINES = 2500;

export interface BisectRunOutputEvent {
  run_id: string | null;
  repo_path: string;
  stream: "stdout" | "stderr" | string;
  line: string;
  step_index: number;
  commit_oid: string | null;
}

export interface BisectLogLine {
  id: number;
  stream: "stdout" | "stderr";
  line: string;
  stepIndex: number;
  commitOid: string | null;
}

export interface BisectCommandOutcome {
  output: string;
  operation: RepoOperation | null;
}

export interface BisectRunOutcome {
  output: string;
  exit_code: number;
  operation: RepoOperation | null;
  truncated_lines: number;
}

interface GuardedResponse<T> {
  output: T;
}

export interface BisectDraft {
  badRef: string;
  goodRef: string;
  testCommand: string;
}

export interface BisectRunnerState {
  repoPath: string | null;
  running: boolean;
  runId: string | null;
  lines: BisectLogLine[];
  linesPerStep: Record<number, number>;
  droppedLines: number;
  lastExitCode: number | null;
  lastMessage: string | null;
  error: string | null;
}

export interface BisectWorkspaceStoreState {
  repoPath: string | null;
  draft: BisectDraft;
  runner: BisectRunnerState;
}

function emptyDraft(): BisectDraft {
  return { badRef: "HEAD", goodRef: "", testCommand: "" };
}

function emptyRunner(repoPath: string | null = null): BisectRunnerState {
  return {
    repoPath,
    running: false,
    runId: null,
    lines: [],
    linesPerStep: {},
    droppedLines: 0,
    lastExitCode: null,
    lastMessage: null,
    error: null,
  };
}

let nextLineId = 1;
let nextRunSeq = 1;

function createBisectStore() {
  const { subscribe, update, set } = writable<BisectWorkspaceStoreState>({
    repoPath: null,
    draft: emptyDraft(),
    runner: emptyRunner(null),
  });

  function bindRepo(repoPath: string | null): void {
    update((state) => {
      if (state.repoPath === repoPath) return state;
      return {
        repoPath,
        draft: emptyDraft(),
        runner: emptyRunner(repoPath),
      };
    });
  }

  function setDraft(patch: Partial<BisectDraft>): void {
    update((state) => ({
      ...state,
      draft: { ...state.draft, ...patch },
    }));
  }

  function clearLog(): void {
    update((state) => ({
      ...state,
      runner: {
        ...state.runner,
        lines: [],
        linesPerStep: {},
        droppedLines: 0,
        error: null,
      },
    }));
  }

  /**
   * Appends one streamed output line while enforcing both the per-step line
   * cap and the overall renderer buffer ceiling.
   */
  function appendRunOutput(event: BisectRunOutputEvent): void {
    update((state) => {
      if (state.repoPath && event.repo_path !== state.repoPath) {
        return state;
      }
      if (state.runner.runId && event.run_id && event.run_id !== state.runner.runId) {
        return state;
      }
      const step = event.step_index;
      const stepCount = state.runner.linesPerStep[step] ?? 0;
      if (stepCount >= MAX_RUNNER_LOG_LINES_PER_STEP) {
        return {
          ...state,
          runner: {
            ...state.runner,
            droppedLines: state.runner.droppedLines + 1,
          },
        };
      }
      const nextLine: BisectLogLine = {
        id: nextLineId++,
        stream: event.stream === "stderr" ? "stderr" : "stdout",
        line: event.line,
        stepIndex: step,
        commitOid: event.commit_oid,
      };
      let nextLines = [...state.runner.lines, nextLine];
      let extraDropped = 0;
      if (nextLines.length > MAX_RUNNER_LOG_TOTAL_LINES) {
        extraDropped = nextLines.length - MAX_RUNNER_LOG_TOTAL_LINES;
        nextLines = nextLines.slice(extraDropped);
      }
      return {
        ...state,
        runner: {
          ...state.runner,
          lines: nextLines,
          linesPerStep: {
            ...state.runner.linesPerStep,
            [step]: stepCount + 1,
          },
          droppedLines: state.runner.droppedLines + extraDropped,
        },
      };
    });
  }

  function reset(): void {
    set({
      repoPath: null,
      draft: emptyDraft(),
      runner: emptyRunner(null),
    });
  }

  return {
    subscribe,
    bindRepo,
    setDraft,
    clearLog,
    appendRunOutput,
    reset,
    _setRunner: (patch: Partial<BisectRunnerState>) =>
      update((state) => ({ ...state, runner: { ...state.runner, ...patch } })),
  };
}

export const bisectStore = createBisectStore();

/**
 * Navigates directly to `History → Graph → Bisect` and optionally seeds the
 * setup form (for example from `CommitRow` "Start bisect here").
 */
export function openBisect(seed?: Partial<BisectDraft>): void {
  const repoPath = get(repoStore).currentPath;
  bisectStore.bindRepo(repoPath);
  if (seed) {
    bisectStore.setDraft(seed);
  }
  interfaceStore.setGlobalSurface("repository");
  repoStore.setActiveTab("history", "graph");
  repoStore.setHistoryList("bisect");
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export async function bisectStart(
  repoPath: string,
  badRef?: string,
  goodRefs?: string[],
): Promise<{ ok: boolean; outcome?: BisectCommandOutcome; error?: string }> {
  try {
    const res = await invoke<GuardedResponse<BisectCommandOutcome>>("cmd_bisect_start", {
      repoPath,
      badRef: badRef?.trim() ? badRef.trim() : null,
      goodRefs: goodRefs?.map((r) => r.trim()).filter(Boolean) ?? [],
    });
    await repoStore.refresh(repoPath);
    bisectStore._setRunner({ error: null, lastMessage: res.output.output.trim() || "Bisect started." });
    return { ok: true, outcome: res.output };
  } catch (err) {
    const msg = errorMessage(err);
    bisectStore._setRunner({ error: msg });
    return { ok: false, error: msg };
  }
}

export async function bisectMark(
  repoPath: string,
  verdict: BisectVerdict,
  rev?: string,
): Promise<{ ok: boolean; outcome?: BisectCommandOutcome; error?: string }> {
  try {
    const res = await invoke<GuardedResponse<BisectCommandOutcome>>("cmd_bisect_mark", {
      repoPath,
      verdict,
      rev: rev?.trim() ? rev.trim() : null,
    });
    await repoStore.refresh(repoPath);
    bisectStore._setRunner({ error: null, lastMessage: res.output.output.trim() || `Marked ${verdict}.` });
    return { ok: true, outcome: res.output };
  } catch (err) {
    const msg = errorMessage(err);
    bisectStore._setRunner({ error: msg });
    return { ok: false, error: msg };
  }
}

export async function bisectReplay(
  repoPath: string,
  options: { undoLast?: boolean; logLines?: string[] },
): Promise<{ ok: boolean; outcome?: BisectCommandOutcome; error?: string }> {
  try {
    const res = await invoke<GuardedResponse<BisectCommandOutcome>>("cmd_bisect_replay", {
      repoPath,
      logLines: options.logLines ?? null,
      undoLast: options.undoLast ?? false,
    });
    await repoStore.refresh(repoPath);
    bisectStore._setRunner({
      error: null,
      lastMessage: res.output.output.trim() || "Restored previous bisect step.",
    });
    return { ok: true, outcome: res.output };
  } catch (err) {
    const msg = errorMessage(err);
    bisectStore._setRunner({ error: msg });
    return { ok: false, error: msg };
  }
}

export async function bisectReset(
  repoPath: string,
  commit?: string,
): Promise<{ ok: boolean; outcome?: BisectCommandOutcome; error?: string }> {
  try {
    const res = await invoke<GuardedResponse<BisectCommandOutcome>>("cmd_bisect_reset", {
      repoPath,
      commit: commit?.trim() ? commit.trim() : null,
    });
    await repoStore.refresh(repoPath);
    bisectStore._setRunner({
      running: false,
      runId: null,
      error: null,
      lastMessage: res.output.output.trim() || "Bisect ended.",
    });
    return { ok: true, outcome: res.output };
  } catch (err) {
    const msg = errorMessage(err);
    bisectStore._setRunner({ error: msg });
    return { ok: false, error: msg };
  }
}

export async function bisectRun(
  repoPath: string,
  command: string,
): Promise<{ ok: boolean; outcome?: BisectRunOutcome; error?: string }> {
  const runId = `bisect-run-${Date.now()}-${nextRunSeq++}`;
  bisectStore.bindRepo(repoPath);
  bisectStore._setRunner({
    running: true,
    runId,
    lines: [],
    linesPerStep: {},
    droppedLines: 0,
    lastExitCode: null,
    lastMessage: null,
    error: null,
  });
  try {
    const res = await invoke<GuardedResponse<BisectRunOutcome>>("cmd_bisect_run", {
      repoPath,
      command,
      runId,
    });
    await repoStore.refresh(repoPath);
    bisectStore._setRunner({
      running: false,
      lastExitCode: res.output.exit_code,
      droppedLines: get(bisectStore).runner.droppedLines + res.output.truncated_lines,
      lastMessage: res.output.output.trim() || `git bisect run exited with code ${res.output.exit_code}.`,
      error: null,
    });
    return { ok: true, outcome: res.output };
  } catch (err) {
    const msg = errorMessage(err);
    bisectStore._setRunner({ running: false, error: msg });
    return { ok: false, error: msg };
  }
}
