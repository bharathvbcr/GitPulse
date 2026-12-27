// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import { cancelRead } from "../ipc/sharedReads";
import { harnessStore } from "../stores/harnessStore";
import { runPassed, type TerminalRunResult } from "./runResult";

/**
 * The backend's own limit for one Manvi action, in seconds (it clamps the
 * request to [1s, 30min]). 900 is long enough for a cold install, build and
 * test cycle, which is the slowest thing a coverage generator or a Health
 * remediation step is asked to do. Coverage used 900 and Health 600 before
 * this was shared; a remediation step that is an install-then-build is the
 * same work, so Health does not get a shorter fuse than coverage.
 */
export const MANVI_ACTION_TIMEOUT_SECS = 900;

/**
 * How long past the backend's limit the UI keeps waiting. The backend answers
 * a timeout with `timed_out: true`; only a native call that never answers at
 * all reaches this bound, and it ends the wait rather than the command.
 */
export const MANVI_ACTION_GRACE_MS = 30_000;

/** How long to wait before asking again to stop a run the backend did not know yet. */
export const MANVI_STOP_RETRY_MS = 250;

export type ManviActionRequest = {
  repoPath: string;
  argv: string[];
  /** The backend's policy bucket: `coverage`, `coverage_generator`, `health`. */
  actionKind: string;
  /** The journal entry's kind (`coverage-step`, `remediation-step`, ...). */
  journalKind: string;
  /** The journal entry's label. */
  label: string;
  /**
   * Aborting stops the command and every process it started. The answer still
   * arrives, with `cancelled: true`, once they have ended; a command that had
   * already finished keeps its own result.
   */
  signal?: AbortSignal;
};

/**
 * Asks the backend to stop `runId` once `signal` aborts, again and again until
 * it says a live run was signalled: an abort can come before the backend has
 * registered the run (the call may still be waiting to be retried under load),
 * and a stop that finds nothing then would leave the command running behind a
 * button that says it is stopping. Returns the release to call when the run
 * has answered.
 */
function stopOnAbort(signal: AbortSignal, runId: string): () => void {
  let settled = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const stop = async () => {
    const signalled = await cancelRead(invoke, runId).catch(() => false);
    if (signalled !== true && !settled) timer = setTimeout(() => void stop(), MANVI_STOP_RETRY_MS);
  };
  const onAbort = () => void stop();
  signal.addEventListener("abort", onAbort, { once: true });
  return () => {
    settled = true;
    clearTimeout(timer);
    signal.removeEventListener("abort", onAbort);
  };
}

/**
 * The single place a Manvi step crosses IPC from a panel. It runs the command
 * under one bounded wait, and files exactly one journal entry: the outcome
 * with its policy verdict when the command answered, a failure when it threw
 * or the wait ran out. The caller decides what the answer means for its own
 * state; a rejection is rethrown after being recorded.
 */
export async function runManviAction(request: ManviActionRequest): Promise<TerminalRunResult> {
  const { repoPath, argv, actionKind, journalKind, label, signal } = request;
  // Nothing has run yet, so there is nothing to stop and nothing to journal.
  signal?.throwIfAborted();
  const runId = signal ? `manvi-${crypto.randomUUID()}` : undefined;
  const release = signal && runId ? stopOnAbort(signal, runId) : undefined;
  let res: TerminalRunResult;
  try {
    res = await invoke<TerminalRunResult>(
      "cmd_manvi_run_action",
      {
        repoPath,
        args: argv,
        actionKind,
        timeoutSecs: MANVI_ACTION_TIMEOUT_SECS,
        runId,
      },
      { deadlineMs: MANVI_ACTION_TIMEOUT_SECS * 1000 + MANVI_ACTION_GRACE_MS },
    );
  } catch (err) {
    harnessStore.recordAction({ repoPath, kind: journalKind, label, ok: false });
    throw err;
  } finally {
    release?.();
  }
  harnessStore.recordAction({
    repoPath,
    kind: journalKind,
    label,
    ok: runPassed(res),
    verdict: res.policy ?? null,
  });
  return res;
}
