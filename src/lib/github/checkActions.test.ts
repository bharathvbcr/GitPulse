// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke, askConfirm } = vi.hoisted(() => ({ invoke: vi.fn(), askConfirm: vi.fn() }));
vi.mock("../ipc/invoke", () => ({ invoke }));
vi.mock("../stores/modalStore", () => ({ askConfirm }));

import { checkRowActions, confirmAndRunCheckAction, failedRunActions, sameCheckAction, type CheckAction } from "./checkActions";
import type { PullRequestCheckRun } from "./types";

const job = (id: number, bucket: string, over: Partial<PullRequestCheckRun> = {}): PullRequestCheckRun => ({
  name: `job ${id}`,
  status: "",
  conclusion: "",
  check_run_id: id,
  workflow_run_id: 100,
  is_actions_job: true,
  details_url: "",
  workflow_name: "CI",
  bucket,
  ...over,
});

describe("what a check offers", () => {
  it("re-runs a job only once its whole run is finished, and cancels only one that is not", () => {
    const failed = job(1, "fail");
    expect(checkRowActions(failed, [failed, job(2, "pass")])).toEqual({
      rerun: { kind: "rerun_job", runId: 100, jobId: 1, workflow: "CI", job: "job 1" },
      cancel: null,
    });
    const running = job(3, "pending");
    expect(checkRowActions(failed, [failed, running])).toEqual({ rerun: null, cancel: null });
    expect(checkRowActions(running, [failed, running])).toEqual({
      rerun: null,
      cancel: { kind: "cancel_run", runId: 100, workflow: "CI" },
    });
  });

  it("offers nothing for a check that is not a GitHub Actions job", () => {
    const external = job(1, "fail", { is_actions_job: false });
    expect(checkRowActions(external, [external])).toEqual({ rerun: null, cancel: null });
    expect(failedRunActions([external])).toEqual([]);
  });

  it("offers the failed jobs of each finished run once", () => {
    const other = { workflow_run_id: 200, workflow_name: "Docs" };
    expect(failedRunActions([job(1, "fail"), job(2, "fail"), job(3, "fail", other), job(4, "pending", other)])).toEqual([
      { kind: "rerun_failed", runId: 100, workflow: "CI" },
    ]);
  });
});

it("knows an action again by what it names", () => {
  const one: CheckAction = { kind: "rerun_job", runId: 1, jobId: 2, workflow: "CI", job: "a" };
  expect(sameCheckAction({ ...one }, one)).toBe(true);
  expect(sameCheckAction({ ...one, jobId: 3 }, one)).toBe(false);
  expect(sameCheckAction(null, one)).toBe(false);
});

describe("confirmAndRunCheckAction", () => {
  const actions: [CheckAction, string, unknown[]][] = [
    [{ kind: "rerun_failed", runId: 100, workflow: "CI" }, "every failed job of CI", ["cmd_github_rerun_run", { mode: "failed" }]],
    [
      { kind: "rerun_job", runId: 100, jobId: 9, workflow: "CI", job: "test" },
      "the job test of CI",
      ["cmd_github_rerun_run", { mode: "job", jobId: 9 }],
    ],
    [{ kind: "cancel_run", runId: 100, workflow: "CI" }, "Every job of this run", ["cmd_github_cancel_run", {}]],
  ];
  beforeEach(() => {
    invoke.mockReset().mockResolvedValue({ policy: null, output: "" });
    askConfirm.mockReset();
  });

  it("sends nothing when the person says no", async () => {
    askConfirm.mockResolvedValue(false);
    for (const [action] of actions) expect(await confirmAndRunCheckAction("/r", action, "acme/app")).toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("names the run and the repository, then sends exactly that", async () => {
    askConfirm.mockResolvedValue(true);
    for (const [action, says, [command, extra]] of actions) {
      await confirmAndRunCheckAction("/r", action, "acme/app");
      const { message } = askConfirm.mock.lastCall![0];
      expect(message).toContain(says);
      expect(message).toContain("workflow run 100");
      expect(message).toContain("acme/app");
      expect(invoke).toHaveBeenLastCalledWith(command, { repoPath: "/r", runId: 100, repository: "acme/app", ...(extra as object) });
    }
  });
});
