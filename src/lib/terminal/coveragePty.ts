import { invoke } from "../ipc/invoke";
import { harnessStore } from "../stores/harnessStore";
import { repoStore } from "../stores/repoStore";
import { ptyBus, type PtyBus, type TerminalExitEvent } from "./ptyBus.tauri";
import { terminalLaunchRequests } from "./launchRequests";
import {
  runPassed,
  type CoveragePtyStarted,
  type TerminalRunResult,
  type TerminalSpawned,
} from "./runResult";

/** Default timeout for a managed coverage PTY action, in seconds (15 minutes). */
export const COVERAGE_PTY_TIMEOUT_SECS = 900;

/** Default initial terminal geometry for the embedded coverage PTY viewport. */
export const DEFAULT_COVERAGE_PTY_ROWS = 18;
export const DEFAULT_COVERAGE_PTY_COLS = 100;

export type CoveragePtyActionRequest = {
  repoPath: string;
  argv: string[];
  /** Policy bucket: `coverage` or `coverage_generator`. */
  actionKind: "coverage" | "coverage_generator";
  /** Journal entry kind (`coverage-script`, `coverage-step`, ...). */
  journalKind: string;
  /** Human-readable command/step label. */
  label: string;
  rows?: number;
  cols?: number;
  timeoutSecs?: number;
  /** Live ANSI output byte callback. Credits are repaid via `cmd_terminal_ack`. */
  onOutput?: (bytes: Uint8Array) => void;
  /** Live exit payload callback (`reaped`, `ended_by_gitpulse`, `exit_code`, `signal`). */
  onExit?: (event: TerminalExitEvent) => void;
  /** Notice callback when the host skips output under backpressure (`terminal-loss`). */
  onNotice?: (message: string) => void;
};

export interface CoveragePtySessionHandle {
  readonly sessionId: string;
  readonly runId: string;
  readonly command: string;
  readonly label: string;
  /** True once handed off to the dock Console (pinned so unmount/repo-switch will not kill it). */
  readonly handedOff: boolean;
  /** Last exit event received from the managed PTY host, if the session has exited. */
  readonly lastExit: TerminalExitEvent | null;
  /** Resolves with the finalized `TerminalRunResult` once the session finishes, stops, or times out. */
  readonly result: Promise<TerminalRunResult>;
  /** Stops the running PTY session, terminating and reaping its process group. */
  stop(): Promise<TerminalRunResult>;
  /** Re-attaches a fresh output channel (e.g. after expanding/remounting) and replays the ring buffer. */
  reattach(rows: number, cols: number, onOutput: (bytes: Uint8Array) => void): Promise<TerminalSpawned>;
  /** Resizes the live coverage PTY grid. */
  resize(rows: number, cols: number): Promise<void>;
  /**
   * Hands this live coverage PTY session off to the dock Console without
   * interrupting the running test suite, marking it pinned so closing or
   * navigating away from the Coverage page does not kill it.
   */
  handoffToConsole(): Promise<void>;
}

/** Injectable dependencies for unit tests. */
export interface CoveragePtyDeps {
  invokeFn?: typeof invoke;
  bus?: PtyBus;
  recordAction?: typeof harnessStore.recordAction;
  openConsoleTab?: (repoPath: string, sessionId: string, name: string) => Promise<void>;
}

const defaultOpenConsoleTab = async (repoPath: string, sessionId: string, name: string) => {
  const opened = terminalLaunchRequests.requestAttach(repoPath, sessionId, { name });
  repoStore.setTerminalOpen(true);
  await opened;
};

/**
 * Starts an allowlist-gated, fixed-argv coverage command inside Waylode's
 * managed PTY host.
 *
 * Streams live ANSI bytes through `OutputSink::channel` with flow-control
 * credit repayment (`cmd_terminal_ack`), bridges `TerminalExitPayload` back to
 * `harnessStore.recordAction`, and resolves `handle.result` with a
 * `TerminalRunResult` suitable for `planCoverageRecovery` and diagnostics.
 */
export async function startCoveragePtyAction(
  request: CoveragePtyActionRequest,
  deps: CoveragePtyDeps = {},
): Promise<CoveragePtySessionHandle> {
  const invokeFn = deps.invokeFn ?? invoke;
  const bus = deps.bus ?? ptyBus;
  const recordAction = deps.recordAction ?? harnessStore.recordAction.bind(harnessStore);
  const openConsoleTab = deps.openConsoleTab ?? defaultOpenConsoleTab;

  const {
    repoPath,
    argv,
    actionKind,
    journalKind,
    label,
    rows = DEFAULT_COVERAGE_PTY_ROWS,
    cols = DEFAULT_COVERAGE_PTY_COLS,
    timeoutSecs = COVERAGE_PTY_TIMEOUT_SECS,
  } = request;

  const releaseBus = await bus.prepare();
  const output = bus.openOutput();
  let started: CoveragePtyStarted;
  try {
    started = await invokeFn<CoveragePtyStarted>("cmd_coverage_pty_start", {
      repoPath,
      args: argv,
      actionKind,
      rows,
      cols,
      timeoutSecs,
      onOutput: output.channel,
    });
  } catch (err) {
    output.release();
    releaseBus();
    recordAction({ repoPath, kind: journalKind, label, ok: false });
    throw err;
  }

  const sessionId = started.id;
  let handedOff = false;
  let settled = false;
  let lastExit: TerminalExitEvent | null = null;
  let activeOnOutput = request.onOutput;
  let activeSubscription: (() => void) | null = null;
  let resolveResult!: (res: TerminalRunResult) => void;
  let rejectResult!: (err: unknown) => void;

  const result = new Promise<TerminalRunResult>((resolve, reject) => {
    resolveResult = resolve;
    rejectResult = reject;
  });

  const ackBytes = (bytes: number) => {
    if (bytes <= 0 || handedOff) return;
    void invokeFn("cmd_terminal_ack", { sessionId, bytes }).catch(() => {
      // Session may already have ended or been handed off.
    });
  };

  const cleanupSubscription = () => {
    activeSubscription?.();
    activeSubscription = null;
    releaseBus();
  };

  const settleWith = (res: TerminalRunResult) => {
    if (settled) return;
    settled = true;
    cleanupSubscription();
    recordAction({
      repoPath,
      kind: journalKind,
      label,
      ok: runPassed(res),
      verdict: res.policy ?? null,
    });
    resolveResult(res);
  };

  const settleError = (err: unknown) => {
    if (settled) return;
    settled = true;
    cleanupSubscription();
    recordAction({ repoPath, kind: journalKind, label, ok: false });
    rejectResult(err);
  };

  const subscribeSession = () => {
    activeSubscription?.();
    activeSubscription = bus.subscribe(sessionId, {
      onOutput(bytes) {
        if (handedOff) return;
        try {
          activeOnOutput?.(bytes);
        } finally {
          ackBytes(bytes.byteLength);
        }
      },
      onExit(event) {
        lastExit = event;
        request.onExit?.(event);
        if (settled) return;
        void invokeFn<TerminalRunResult>("cmd_coverage_pty_finish", { sessionId })
          .then(settleWith)
          .catch(settleError);
      },
      onNotice(message) {
        request.onNotice?.(message);
      },
      onError(message) {
        request.onNotice?.(message);
      },
    });
  };

  // Subscribe before binding so any early buffered bytes flush synchronously.
  subscribeSession();
  output.bind(sessionId);

  return {
    sessionId,
    runId: started.run_id,
    command: started.command,
    label,
    get handedOff() {
      return handedOff;
    },
    get lastExit() {
      return lastExit;
    },
    result,
    async stop(): Promise<TerminalRunResult> {
      if (settled) return result;
      try {
        const res = await invokeFn<TerminalRunResult>("cmd_coverage_pty_stop", { sessionId });
        settleWith(res);
        return res;
      } catch (err) {
        settleError(err);
        throw err;
      }
    },
    async reattach(
      nextRows: number,
      nextCols: number,
      onOutput: (bytes: Uint8Array) => void,
    ): Promise<TerminalSpawned> {
      activeOnOutput = onOutput;
      const nextOutput = bus.openOutput();
      try {
        const attached = await invokeFn<TerminalSpawned>("cmd_coverage_pty_attach", {
          sessionId,
          rows: nextRows,
          cols: nextCols,
          onOutput: nextOutput.channel,
        });
        nextOutput.bind(sessionId);
        return attached;
      } catch (err) {
        nextOutput.release();
        throw err;
      }
    },
    async resize(nextRows: number, nextCols: number): Promise<void> {
      if (settled || handedOff) return;
      await invokeFn("cmd_terminal_resize", { sessionId, rows: nextRows, cols: nextCols });
    },
    async handoffToConsole(): Promise<void> {
      if (handedOff || settled) return;
      handedOff = true;
      // Detach our embedded channel first so the dock Console's `cmd_terminal_attach`
      // can take over the live PTY session and replay its ring buffer cleanly.
      try {
        await invokeFn<boolean>("cmd_terminal_detach", { sessionId });
      } catch {
        // If already detached or exiting, still attempt to open the Console tab.
      }
      await openConsoleTab(repoPath, sessionId, `Coverage: ${label}`);
    },
  };
}
