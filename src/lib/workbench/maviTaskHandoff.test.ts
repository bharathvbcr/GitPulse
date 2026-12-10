import { beforeEach, describe, expect, it, vi } from "vitest";

const { composeMaviThread, getTaskBrief } = vi.hoisted(() => ({
  composeMaviThread: vi.fn(),
  getTaskBrief: vi.fn(),
}));

vi.mock("../mavi/navigate", () => ({
  composeMaviThread,
}));

vi.mock("./client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./client")>();
  return {
    ...actual,
    getTaskBrief,
  };
});

import { formatFallbackTaskBrief, handoffTaskToMavi, suggestedTaskBranch } from "./maviTaskHandoff";

describe("handoffTaskToMavi", () => {
  beforeEach(() => {
    composeMaviThread.mockReset();
    getTaskBrief.mockReset();
  });

  it("loads the saved brief and calls composeMaviThread with checkout path and branch slug", async () => {
    getTaskBrief.mockResolvedValueOnce({
      markdown: "# Task brief v1\n\n## Title\nAdd retry backoff",
    });

    await handoffTaskToMavi({
      taskId: "task-42",
      revision: 3,
      title: "Add retry backoff",
      repoPath: "/work/secondary",
      now: 1_700_000_000_000,
    });

    expect(getTaskBrief).toHaveBeenCalledWith("task-42", 3);
    expect(composeMaviThread).toHaveBeenCalledTimes(1);
    const [message, options] = composeMaviThread.mock.calls[0]!;
    expect(message).toContain("# Task brief v1");
    expect(message).toContain("Add retry backoff");
    expect(options).toEqual({
      repoPath: "/work/secondary",
      newWorktree: true,
      branchName: suggestedTaskBranch("Add retry backoff", 1_700_000_000_000),
    });
    expect(options.branchName).toMatch(/^mavi\/add-retry-backoff-[a-z0-9]{4}$/);
  });

  it("falls back to inline task fields when getTaskBrief fails", async () => {
    getTaskBrief.mockRejectedValueOnce(new Error("offline"));

    await handoffTaskToMavi({
      taskId: "task-9",
      revision: 1,
      title: "Fix worktree picker",
      description: "Allow selecting any open repo.",
      acceptanceCriteria: ["Lists open tabs", "Disables busy checkouts"],
      repoPath: "  /work/app  ",
      now: 1_700_000_000_000,
    });

    expect(composeMaviThread).toHaveBeenCalledTimes(1);
    const [message, options] = composeMaviThread.mock.calls[0]!;
    expect(message).toBe(
      formatFallbackTaskBrief({
        taskId: "task-9",
        revision: 1,
        title: "Fix worktree picker",
        description: "Allow selecting any open repo.",
        acceptanceCriteria: ["Lists open tabs", "Disables busy checkouts"],
      }),
    );
    expect(options).toEqual({
      repoPath: "/work/app",
      newWorktree: true,
      branchName: suggestedTaskBranch("Fix worktree picker", 1_700_000_000_000),
    });
  });
});
