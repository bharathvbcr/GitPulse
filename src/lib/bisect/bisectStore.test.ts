import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const mockInvoke = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => mockInvoke(...args),
}));

import {
  bisectMark,
  bisectReplay,
  bisectReset,
  bisectRun,
  bisectStart,
  bisectStore,
  MAX_RUNNER_LOG_LINES_PER_STEP,
  openBisect,
} from "./bisectStore";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";

describe("bisectStore", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    mockInvoke.mockReset();
    bisectStore.reset();
  });

  it("caps retained runner output lines per step so verbose suites cannot exhaust memory", () => {
    bisectStore.bindRepo("/repo/a");
    for (let i = 0; i < MAX_RUNNER_LOG_LINES_PER_STEP + 75; i += 1) {
      bisectStore.appendRunOutput({
        run_id: null,
        repo_path: "/repo/a",
        stream: i % 2 === 0 ? "stdout" : "stderr",
        line: `line ${i}`,
        step_index: 0,
        commit_oid: "abc1234",
      });
    }
    const afterStep0 = get(bisectStore).runner;
    expect(afterStep0.lines).toHaveLength(MAX_RUNNER_LOG_LINES_PER_STEP);
    expect(afterStep0.droppedLines).toBe(75);

    // Step 1 gets its own fresh per-step allowance.
    bisectStore.appendRunOutput({
      run_id: null,
      repo_path: "/repo/a",
      stream: "stdout",
      line: "step 1 line 0",
      step_index: 1,
      commit_oid: "def5678",
    });
    const afterStep1 = get(bisectStore).runner;
    expect(afterStep1.lines).toHaveLength(MAX_RUNNER_LOG_LINES_PER_STEP + 1);
    expect(afterStep1.lines.at(-1)?.line).toBe("step 1 line 0");
  });

  it("ignores runner output events belonging to another repository", () => {
    bisectStore.bindRepo("/repo/a");
    bisectStore.appendRunOutput({
      run_id: null,
      repo_path: "/repo/b",
      stream: "stdout",
      line: "foreign output",
      step_index: 0,
      commit_oid: null,
    });
    expect(get(bisectStore).runner.lines).toHaveLength(0);
  });

  it("openBisect seeds the draft and navigates to History -> Graph -> Bisect", () => {
    const surfaceSpy = vi.spyOn(interfaceStore, "setGlobalSurface").mockImplementation(() => {});
    const tabSpy = vi.spyOn(repoStore, "setActiveTab").mockImplementation(() => {});
    const listSpy = vi.spyOn(repoStore, "setHistoryList").mockImplementation(() => {});

    openBisect({ badRef: "abc1234", goodRef: "v1.0.0" });

    expect(get(bisectStore).draft.badRef).toBe("abc1234");
    expect(get(bisectStore).draft.goodRef).toBe("v1.0.0");
    expect(surfaceSpy).toHaveBeenCalledWith("repository");
    expect(tabSpy).toHaveBeenCalledWith("history", "graph");
    expect(listSpy).toHaveBeenCalledWith("bisect");
  });

  it("invokes all five bisect IPC commands and refreshes repoStore", async () => {
    const refreshSpy = vi.spyOn(repoStore, "refresh").mockResolvedValue(undefined as never);
    mockInvoke.mockResolvedValue({
      output: { output: "ok", exit_code: 0, operation: null, truncated_lines: 0 },
    });

    await bisectStart("/repo/a", "HEAD", ["v1.0"]);
    expect(mockInvoke).toHaveBeenLastCalledWith("cmd_bisect_start", {
      repoPath: "/repo/a",
      badRef: "HEAD",
      goodRefs: ["v1.0"],
    });

    await bisectMark("/repo/a", "good");
    expect(mockInvoke).toHaveBeenLastCalledWith("cmd_bisect_mark", {
      repoPath: "/repo/a",
      verdict: "good",
      rev: null,
    });

    await bisectReplay("/repo/a", { undoLast: true });
    expect(mockInvoke).toHaveBeenLastCalledWith("cmd_bisect_replay", {
      repoPath: "/repo/a",
      logLines: null,
      undoLast: true,
    });

    await bisectRun("/repo/a", "npm test");
    expect(mockInvoke).toHaveBeenLastCalledWith(
      "cmd_bisect_run",
      expect.objectContaining({ repoPath: "/repo/a", command: "npm test" }),
    );

    await bisectReset("/repo/a");
    expect(mockInvoke).toHaveBeenLastCalledWith("cmd_bisect_reset", {
      repoPath: "/repo/a",
      commit: null,
    });

    expect(refreshSpy).toHaveBeenCalledTimes(5);
  });
});
