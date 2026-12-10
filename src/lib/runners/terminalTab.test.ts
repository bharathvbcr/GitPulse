import { describe, expect, it, vi } from "vitest";
import { openRunnerTerminalTab, type RunnerTerminalTabDeps } from "./terminalTab";

function makeDeps(overrides: Partial<RunnerTerminalTabDeps> = {}): RunnerTerminalTabDeps {
  return {
    enqueue: vi.fn(),
    showRepositorySurface: vi.fn(),
    setTerminalOpen: vi.fn(),
    currentRepoPath: vi.fn(() => "/work/repo"),
    openRepo: vi.fn(async (_path, options) => {
      options.onReady?.();
      return true;
    }),
    caseInsensitive: () => false,
    ...overrides,
  };
}

describe("openRunnerTerminalTab", () => {
  it("enqueues an attach request and immediately opens the repository dock when the repo is active", async () => {
    const deps = makeDeps({ currentRepoPath: () => "/work/repo" });
    await openRunnerTerminalTab(
      {
        sessionId: "pty-42",
        repoPath: "/work/repo",
        launcher: "claude",
        title: "Dev Box · claude",
        runId: "run-9",
      },
      deps,
    );

    expect(deps.enqueue).toHaveBeenCalledWith({
      runId: "run-9",
      repoPath: "/work/repo",
      provider: "claude",
      title: "Dev Box · claude",
      attach: { sessionId: "pty-42" },
    });
    expect(deps.showRepositorySurface).toHaveBeenCalledTimes(1);
    expect(deps.setTerminalOpen).toHaveBeenCalledWith(true);
    expect(deps.openRepo).not.toHaveBeenCalled();
  });

  it("opens the target repository before surfacing the dock when another repo is active", async () => {
    const deps = makeDeps({ currentRepoPath: () => "/work/other" });
    await openRunnerTerminalTab(
      {
        sessionId: "pty-99",
        repoPath: "/work/repo",
        launcher: "codex",
        title: "GPU Box · codex",
      },
      deps,
    );

    expect(deps.enqueue).toHaveBeenCalledWith({
      runId: "pty-99",
      repoPath: "/work/repo",
      provider: "codex",
      title: "GPU Box · codex",
      attach: { sessionId: "pty-99" },
    });
    expect(deps.openRepo).toHaveBeenCalledWith("/work/repo", expect.objectContaining({ onReady: expect.any(Function) }));
    expect(deps.showRepositorySurface).toHaveBeenCalledTimes(1);
    expect(deps.setTerminalOpen).toHaveBeenCalledWith(true);
  });

  it("falls back to shell launcher for unrecognized launcher names and no-ops on blank repoPath", async () => {
    const deps = makeDeps();
    await openRunnerTerminalTab(
      {
        sessionId: "pty-1",
        repoPath: "   ",
        launcher: "claude",
        title: "Empty",
      },
      deps,
    );
    expect(deps.enqueue).not.toHaveBeenCalled();

    await openRunnerTerminalTab(
      {
        sessionId: "pty-2",
        repoPath: "/work/repo",
        launcher: "unknown-agent",
        title: "Custom",
      },
      deps,
    );
    expect(deps.enqueue).toHaveBeenCalledWith(expect.objectContaining({ provider: "shell" }));
  });
});
