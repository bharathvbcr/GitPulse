import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const recordAction = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../stores/harnessStore", () => ({ harnessStore: { recordAction: (...a: unknown[]) => recordAction(...a) } }));

import {
  appendOutputTail,
  LIVE_OUTPUT_BUFFER_CAP,
  MANVI_ACTION_GRACE_MS,
  MANVI_ACTION_TIMEOUT_SECS,
  runManviAction,
} from "./manviAction";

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

  it("sends one bounded call with the shared timeout, runId, and the caller's action kind", async () => {
    invoke.mockResolvedValue(result());
    await runManviAction(request);
    expect(invoke).toHaveBeenCalledWith(
      "cmd_manvi_run_action",
      {
        repoPath: "/repo",
        args: ["npm", "test"],
        actionKind: "coverage",
        timeoutSecs: MANVI_ACTION_TIMEOUT_SECS,
        runId: expect.any(String),
        onOutput: expect.any(Object),
      },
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

  it("a timed-out or cancelled command is not ok", async () => {
    invoke.mockResolvedValue(result({ timed_out: true, exit_code: null }));
    await runManviAction(request);
    expect(recordAction.mock.calls[0][0].ok).toBe(false);

    recordAction.mockReset();
    invoke.mockResolvedValue(result({ cancelled: true, exit_code: null }));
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

  it("passes a generated runId and invokes cmd_manvi_cancel_action when signal aborts", async () => {
    const controller = new AbortController();
    let resolveRun!: (value: unknown) => void;
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "cmd_manvi_run_action") {
        return new Promise((resolve) => {
          resolveRun = resolve;
        });
      }
      if (cmd === "cmd_manvi_cancel_action") {
        return Promise.resolve(true);
      }
      return Promise.reject(new Error(`unexpected ${cmd}`));
    });

    const pending = runManviAction({ ...request, signal: controller.signal });
    const runCall = invoke.mock.calls.find(([cmd]) => cmd === "cmd_manvi_run_action");
    expect(runCall).toBeDefined();
    const runId = (runCall![1] as { runId?: string }).runId;
    expect(typeof runId).toBe("string");
    expect(runId!.length).toBeGreaterThan(0);

    controller.abort();
    expect(invoke).toHaveBeenCalledWith("cmd_manvi_cancel_action", { runId });

    resolveRun(result({ cancelled: true, exit_code: null, stdout_tail: "partial out" }));
    const res = await pending;
    expect(res.cancelled).toBe(true);
    expect(res.stdout_tail).toBe("partial out");
    expect(recordAction).toHaveBeenCalledWith({
      repoPath: "/repo",
      kind: "coverage-step",
      label: "npm test",
      ok: false,
      verdict: null,
    });
  });

  it("invokes cmd_manvi_cancel_action with the active runId when signal aborts", async () => {
    let resolveRun!: (value: unknown) => void;
    invoke.mockImplementation((cmd: string) => {
      if (cmd === "cmd_manvi_run_action") {
        return new Promise((resolve) => { resolveRun = resolve; });
      }
      return Promise.resolve(true);
    });

    const controller = new AbortController();
    const pending = runManviAction({ ...request, signal: controller.signal });
    const runArgs = invoke.mock.calls[0][1] as { runId: string };
    expect(runArgs.runId).toMatch(/^manvi-/);

    controller.abort();
    expect(invoke).toHaveBeenCalledWith("cmd_manvi_cancel_action", { runId: runArgs.runId });

    resolveRun(result({ cancelled: true, exit_code: null, stdout_tail: "partial log" }));
    const res = await pending;
    expect(res.cancelled).toBe(true);
    expect(res.stdout_tail).toBe("partial log");
  });

  it("short-circuits without spawning when signal is already aborted", async () => {
    const controller = new AbortController();
    controller.abort();
    const res = await runManviAction({ ...request, signal: controller.signal });
    expect(invoke).not.toHaveBeenCalled();
    expect(res.cancelled).toBe(true);
    expect(recordAction).toHaveBeenCalledWith({
      repoPath: "/repo", kind: "coverage-step", label: "npm test", ok: false, verdict: null,
    });
  });

  it("wires an onOutput channel when onOutput is provided", async () => {
    const chunks: Array<{ stream: string; text: string }> = [];
    invoke.mockImplementation((_cmd: string, args: { onOutput?: { onmessage: (c: { stream: string; text: string }) => void } }) => {
      args.onOutput?.onmessage({ stream: "stdout", text: "compiling..." });
      return Promise.resolve(result({ stdout_tail: "compiling..." }));
    });
    await runManviAction({ ...request, onOutput: (chunk) => chunks.push(chunk) });
    expect(chunks).toEqual([{ stream: "stdout", text: "compiling..." }]);
  });
});

describe("appendOutputTail", () => {
  it("keeps the newest bounded tail when output exceeds the 64 KiB cap", () => {
    const first = appendOutputTail("", "a".repeat(LIVE_OUTPUT_BUFFER_CAP));
    expect(first.truncated).toBe(false);
    expect(first.text.length).toBe(LIVE_OUTPUT_BUFFER_CAP);

    const next = appendOutputTail(first.text, "TAIL_END");
    expect(next.truncated).toBe(true);
    expect(next.text.length).toBe(LIVE_OUTPUT_BUFFER_CAP);
    expect(next.text.endsWith("TAIL_END")).toBe(true);
  });
});
