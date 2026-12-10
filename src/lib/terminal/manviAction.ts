import { Channel } from "@tauri-apps/api/core";
import { invoke } from "../ipc/invoke";
import { harnessStore } from "../stores/harnessStore";
import { runPassed, type ManviActionOutputChunk, type TerminalRunResult } from "./runResult";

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

/** Bounded ring-buffer size (64 KiB) for live output rendered in the UI. */
export const LIVE_OUTPUT_BUFFER_CAP = 64 * 1024;

let nextRunSequence = 0;
const runScope =
  typeof globalThis.crypto?.randomUUID === "function"
    ? globalThis.crypto.randomUUID().slice(0, 8)
    : Math.random().toString(36).slice(2, 10);

function allocateManviRunId(): string {
  return `manvi-${runScope}-${++nextRunSequence}`;
}

/**
 * Appends `chunk` to a bounded live output buffer, keeping only the newest
 * `maxChars` characters so verbose builds never bloat webview memory.
 */
export function appendOutputTail(
  current: string,
  chunk: string,
  maxChars: number = LIVE_OUTPUT_BUFFER_CAP,
): { text: string; truncated: boolean } {
  if (!chunk) return { text: current, truncated: false };
  const combined = current + chunk;
  if (combined.length <= maxChars) {
    return { text: combined, truncated: false };
  }
  return {
    text: combined.slice(combined.length - maxChars),
    truncated: true,
  };
}

function createOutputChannel(
  onOutput: (chunk: ManviActionOutputChunk) => void,
): Channel<ManviActionOutputChunk> | { onmessage: (chunk: ManviActionOutputChunk) => void } {
  try {
    const channel = new Channel<ManviActionOutputChunk>();
    channel.onmessage = onOutput;
    return channel;
  } catch {
    // Non-Tauri test environments without `__TAURI_INTERNALS__`.
    return { onmessage: onOutput };
  }
}

export type ManviActionRequest = {
  repoPath: string;
  argv: string[];
  /** The backend's policy bucket: `coverage`, `coverage_generator`, `health`. */
  actionKind: string;
  /** The journal entry's kind (`coverage-step`, `remediation-step`, ...). */
  journalKind: string;
  /** The journal entry's label. */
  label: string;
  /** Optional abort signal; aborting sends `cmd_manvi_cancel_action` for this run's ID. */
  signal?: AbortSignal;
  /** Optional callback receiving throttled live stdout/stderr chunks while the command runs. */
  onOutput?: (chunk: ManviActionOutputChunk) => void;
};

/**
 * The single place a Manvi step crosses IPC from a panel. It runs the command
 * under one bounded wait, and files exactly one journal entry: the outcome
 * with its policy verdict when the command answered, a failure when it threw
 * or the wait ran out. The caller decides what the answer means for its own
 * state; a rejection is rethrown after being recorded.
 */
export async function runManviAction(request: ManviActionRequest): Promise<TerminalRunResult> {
  const { repoPath, argv, actionKind, journalKind, label, signal, onOutput } = request;
  if (signal?.aborted) {
    const cancelled: TerminalRunResult = {
      command: argv.join(" "),
      gated: false,
      policy: null,
      timed_out: false,
      cancelled: true,
      exit_code: null,
      stdout_tail: "",
      stderr_tail: "",
      truncated: false,
      truncation_reason: null,
      duration_ms: 0,
    };
    harnessStore.recordAction({ repoPath, kind: journalKind, label, ok: false, verdict: null });
    return cancelled;
  }

  const runId = allocateManviRunId();
  let cancelSent = false;
  const onAbort = () => {
    if (cancelSent) return;
    cancelSent = true;
    void invoke<boolean>("cmd_manvi_cancel_action", { runId }).catch(() => {});
  };
  signal?.addEventListener("abort", onAbort, { once: true });

  const invokeArgs: Record<string, unknown> = {
    repoPath,
    args: argv,
    actionKind,
    timeoutSecs: MANVI_ACTION_TIMEOUT_SECS,
    runId,
    onOutput: createOutputChannel(onOutput ?? (() => {})),
  };

  let res: TerminalRunResult;
  try {
    res = await invoke<TerminalRunResult>(
      "cmd_manvi_run_action",
      invokeArgs,
      { deadlineMs: MANVI_ACTION_TIMEOUT_SECS * 1000 + MANVI_ACTION_GRACE_MS },
    );
  } catch (err) {
    harnessStore.recordAction({ repoPath, kind: journalKind, label, ok: false });
    throw err;
  } finally {
    signal?.removeEventListener("abort", onAbort);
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
