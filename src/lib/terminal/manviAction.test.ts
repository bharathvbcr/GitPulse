import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
const recordAction = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../stores/harnessStore", () => ({ harnessStore: { recordAction: (...a: unknown[]) => recordAction(...a) } }));

import { MANVI_ACTION_GRACE_MS, MANVI_ACTION_TIMEOUT_SECS, runManviAction } from "./manviAction";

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

  it("sends cancel immediately if signal is already aborted", async () => {
    const controller = new AbortController();
    controller.abort();
    invoke.mockImplementation((cmd: string) =>
      cmd === "cmd_manvi_cancel_action"
        ? Promise.resolve(false)
        : Promise.resolve(result({ cancelled: true, exit_code: null })),
    );

    const res = await runManviAction({ ...request, signal: controller.signal });
    expect(res.cancelled).toBe(true);
    const cancelCall = invoke.mock.calls.find(([cmd]) => cmd === "cmd_manvi_cancel_action");
    const runCall = invoke.mock.calls.find(([cmd]) => cmd === "cmd_manvi_run_action");
    expect(cancelCall).toBeDefined();
    expect(runCall).toBeDefined();
    expect((cancelCall![1] as { runId: string }).runId).toBe((runCall![1] as { runId: string }).runId);
  });
});
