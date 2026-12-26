// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const recordAction = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../stores/harnessStore", () => ({ harnessStore: { recordAction: (...a: unknown[]) => recordAction(...a) } }));

import { MANVI_ACTION_GRACE_MS, MANVI_ACTION_TIMEOUT_SECS, MANVI_STOP_RETRY_MS, runManviAction } from "./manviAction";

const request = {
  repoPath: "/repo",
  argv: ["npm", "test"],
  actionKind: "coverage",
  journalKind: "coverage-step",
  label: "npm test",
};
const result = (over: Record<string, unknown> = {}) => ({
  command: "npm test", gated: false, policy: null, timed_out: false, cancelled: false, exit_code: 0,
  stdout_tail: "", stderr_tail: "", truncated: false, truncation_reason: null, duration_ms: 5, ...over,
});

describe("runManviAction", () => {
  beforeEach(() => { invoke.mockReset(); recordAction.mockReset(); });

  it("sends one bounded call with the shared timeout and the caller's action kind", async () => {
    invoke.mockResolvedValue(result());
    await runManviAction(request);
    expect(invoke).toHaveBeenCalledWith(
      "cmd_manvi_run_action",
      { repoPath: "/repo", args: ["npm", "test"], actionKind: "coverage", timeoutSecs: MANVI_ACTION_TIMEOUT_SECS },
      { deadlineMs: MANVI_ACTION_TIMEOUT_SECS * 1000 + MANVI_ACTION_GRACE_MS },
    );
  });

  it("journals the outcome once, with the verdict, and a non-zero exit as not ok", async () => {
    invoke.mockResolvedValue(result({ exit_code: 2, policy: { decision: "allow" } }));
    const res = await runManviAction(request);
    expect(res.exit_code).toBe(2);
    expect(recordAction).toHaveBeenCalledTimes(1);
    expect(recordAction).toHaveBeenCalledWith({
      repoPath: "/repo", kind: "coverage-step", label: "npm test", ok: false, verdict: { decision: "allow" },
    });
  });

  it("a timed-out command is not ok", async () => {
    invoke.mockResolvedValue(result({ timed_out: true, exit_code: null }));
    await runManviAction(request);
    expect(recordAction.mock.calls[0][0].ok).toBe(false);
  });

  it("journals a failure once and rethrows when the call rejects", async () => {
    const boom = new Error("ipc down");
    invoke.mockRejectedValue(boom);
    await expect(runManviAction(request)).rejects.toBe(boom);
    expect(recordAction).toHaveBeenCalledTimes(1);
    expect(recordAction).toHaveBeenCalledWith({ repoPath: "/repo", kind: "coverage-step", label: "npm test", ok: false });
  });
});

describe("stopping a Manvi action", () => {
  beforeEach(() => { vi.useFakeTimers(); invoke.mockReset(); recordAction.mockReset(); });
  afterEach(() => { vi.useRealTimers(); });

  /** A backend whose run answers when told to and whose cancel answers from `cancels`. */
  function backend(cancels: unknown[]) {
    let answer!: (value: unknown) => void;
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "cmd_manvi_run_action") return new Promise((resolve) => { answer = resolve; });
      const next = cancels.shift();
      return next instanceof Error ? Promise.reject(next) : Promise.resolve(next ?? true);
    });
    return { answer: (value: unknown) => answer(value) };
  }
  const calls = (cmd: string) => invoke.mock.calls.filter(([name]) => name === cmd);

  it("sends the cancel under the id the run was started with and waits for the run's own answer", async () => {
    const run = backend([true]);
    const abort = new AbortController();
    const pending = runManviAction({ ...request, signal: abort.signal });
    const { runId } = calls("cmd_manvi_run_action")[0][1] as { runId: string };
    expect(runId).toMatch(/^[A-Za-z0-9_:.-]{1,64}$/);
    expect(calls("cmd_cancel_read")).toEqual([]);

    abort.abort();
    await vi.advanceTimersByTimeAsync(MANVI_STOP_RETRY_MS * 4);
    expect(calls("cmd_cancel_read")).toEqual([["cmd_cancel_read", { requestId: runId }]]);

    run.answer(result({ cancelled: true, exit_code: null }));
    await expect(pending).resolves.toMatchObject({ cancelled: true });
    expect(recordAction).toHaveBeenCalledTimes(1);
    expect(recordAction.mock.calls[0][0].ok).toBe(false);
  });

  it("asks again while the backend does not know the run yet, and stops asking once it answered", async () => {
    const run = backend([false, new Error("ipc down"), false, false, false]);
    const abort = new AbortController();
    const pending = runManviAction({ ...request, signal: abort.signal });
    abort.abort();
    await vi.advanceTimersByTimeAsync(MANVI_STOP_RETRY_MS * 2);
    expect(calls("cmd_cancel_read")).toHaveLength(3);
    run.answer(result());
    await pending;
    await vi.advanceTimersByTimeAsync(MANVI_STOP_RETRY_MS * 4);
    expect(calls("cmd_cancel_read")).toHaveLength(3);
  });

  it("starts nothing when it was stopped before the call", async () => {
    backend([]);
    await expect(runManviAction({ ...request, signal: AbortSignal.abort() })).rejects.toBeDefined();
    expect(invoke).not.toHaveBeenCalled();
    expect(recordAction).not.toHaveBeenCalled();
  });

  it("sends no cancel for a run that ended before the abort", async () => {
    const run = backend([]);
    const abort = new AbortController();
    const pending = runManviAction({ ...request, signal: abort.signal });
    run.answer(result());
    await pending;
    abort.abort();
    await vi.advanceTimersByTimeAsync(MANVI_STOP_RETRY_MS);
    expect(calls("cmd_cancel_read")).toEqual([]);
  });
});
