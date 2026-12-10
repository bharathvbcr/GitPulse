import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const invokeMock = vi.fn();
const warningMock = vi.fn();
const errorMock = vi.fn();
const setTerminalOpenMock = vi.fn();
const requestAttachMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("../stores/toastStore", () => ({
  toastStore: {
    warning: (...args: unknown[]) => warningMock(...args),
    error: (...args: unknown[]) => errorMock(...args),
  },
}));

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    setTerminalOpen: (...args: unknown[]) => setTerminalOpenMock(...args),
  },
}));

vi.mock("../terminal/launchRequests", () => ({
  terminalLaunchRequests: {
    requestAttach: (...args: unknown[]) => requestAttachMock(...args),
  },
}));

import {
  WORKTREE_HOOK_TEMPLATES,
  launchWorktreeRunAction,
  notifyWorktreeSetupNotices,
  worktreeSetupRequests,
} from "./setupRequests";

describe("worktree setupRequests & lifecycle helpers", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    warningMock.mockReset();
    errorMock.mockReset();
    setTerminalOpenMock.mockReset();
    requestAttachMock.mockReset();
    worktreeSetupRequests.close();
  });

  it("provides Node, Rust, Python, and Custom starter templates", () => {
    const ids = WORKTREE_HOOK_TEMPLATES.map((t) => t.id);
    expect(ids).toEqual(["node", "rust", "python", "custom"]);
    expect(WORKTREE_HOOK_TEMPLATES[0].config.run?.[0]).toContain("$WAYLODE_PORT");
  });

  it("attaches a Review hooks action to unapproved hook notices", () => {
    const hookNotice = "Hooks in .gitpulse/hooks.json have not been approved; skipped post_create.";
    notifyWorktreeSetupNotices(
      { hook_notice: hookNotice, cache_error: "disk full" },
      "create",
      "/repo/demo",
    );

    expect(warningMock).toHaveBeenCalledTimes(2);
    expect(warningMock.mock.calls[0][1]).toBeUndefined();
    const action = warningMock.mock.calls[1][1] as { label: string; onClick: () => void };
    expect(action.label).toBe("Review hooks");

    action.onClick();
    expect(get(worktreeSetupRequests)).toEqual({ repoPath: "/repo/demo", tab: "scripts" });
  });

  it("launches an approved worktree run script and attaches a terminal tab bound to the worktree", async () => {
    invokeMock.mockResolvedValue({
      session_id: "pty-run-1",
      port: 43210,
      worktree_path: "/repo/wt-feat",
      branch: "feat/demo",
      command: "npm run dev -- --port $WAYLODE_PORT",
    });
    requestAttachMock.mockResolvedValue(true);

    const launched = await launchWorktreeRunAction("/repo", "/repo/wt-feat", "feat/demo");

    expect(invokeMock).toHaveBeenCalledWith("cmd_run_worktree_action", {
      repoPath: "/repo",
      worktreePath: "/repo/wt-feat",
    });
    expect(setTerminalOpenMock).toHaveBeenCalledWith(true);
    expect(requestAttachMock).toHaveBeenCalledWith("/repo", "pty-run-1", {
      name: "Run · feat/demo :43210",
      checkout: "/repo/wt-feat",
    });
    expect(launched?.port).toBe(43210);
  });

  it("opens Worktree Setup action when run script is unapproved or missing", async () => {
    invokeMock.mockRejectedValue("Hooks in .gitpulse/hooks.json have not been approved for this repository.");

    const launched = await launchWorktreeRunAction("/repo", "/repo/wt-feat");
    expect(launched).toBeNull();
    expect(warningMock).toHaveBeenCalledTimes(1);
    const action = warningMock.mock.calls[0][1] as { label: string; onClick: () => void };
    expect(action.label).toBe("Worktree Setup");
    action.onClick();
    expect(get(worktreeSetupRequests)).toEqual({ repoPath: "/repo", tab: "scripts" });
  });
});
