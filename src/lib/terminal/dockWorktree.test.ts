import { describe, expect, it } from "vitest";
import {
  DEFAULT_DOCK_WORKTREE_MODE,
  DOCK_WORKTREE_MODES,
  buildAutoWorktreeSlug,
  buildSiblingWorktreeTarget,
  canRemoveTabWorktree,
  formatWorktreeBadge,
  hasLiveMainCheckoutAgent,
  isDockWorktreeMode,
  isWorktreeTab,
  normalizeDockWorktreeMode,
  shouldIsolateDockAgentLaunch,
} from "./dockWorktree";

describe("dockWorktree mode validation", () => {
  it("defaults to auto and recognizes only auto, always, and main", () => {
    expect(DEFAULT_DOCK_WORKTREE_MODE).toBe("auto");
    expect(DOCK_WORKTREE_MODES.map((m) => m.value)).toEqual(["auto", "always", "main"]);
    expect(isDockWorktreeMode("auto")).toBe(true);
    expect(isDockWorktreeMode("always")).toBe(true);
    expect(isDockWorktreeMode("main")).toBe(true);
    expect(isDockWorktreeMode("worktree")).toBe(false);
    expect(isDockWorktreeMode(undefined)).toBe(false);
    expect(normalizeDockWorktreeMode("always")).toBe("always");
    expect(normalizeDockWorktreeMode("main")).toBe("main");
    expect(normalizeDockWorktreeMode("unknown")).toBe("auto");
    expect(normalizeDockWorktreeMode(null)).toBe("auto");
  });
});

describe("hasLiveMainCheckoutAgent", () => {
  const repo = "/work/acme-web";

  it("ignores shells, file/browser panes, exited/errored agents, and isolated worktree agents", () => {
    const tabs = [
      { id: "t1", launcher: "shell" as const },
      { id: "t2", launcher: "file" as const },
      { id: "t3", launcher: "browser" as const },
      { id: "t4", launcher: "claude" as const },
      { id: "t5", launcher: "agy" as const },
      { id: "t6", launcher: "codex" as const, checkout: "/work/acme-web.wt-codex-a1b2" },
    ];
    const statuses = {
      t1: "running",
      t4: "exited",
      t5: "error",
      t6: "running",
    };
    expect(hasLiveMainCheckoutAgent(tabs, statuses, repo)).toBe(false);
  });

  it("returns true when a live agent tab holds the main checkout implicitly or explicitly", () => {
    expect(
      hasLiveMainCheckoutAgent(
        [{ id: "t1", launcher: "claude" }],
        { t1: "running" },
        repo,
      ),
    ).toBe(true);
    expect(
      hasLiveMainCheckoutAgent(
        [{ id: "t2", launcher: "agy", checkout: "/work/acme-web" }],
        { t2: "starting" },
        repo,
      ),
    ).toBe(true);
  });
});

describe("shouldIsolateDockAgentLaunch", () => {
  it("never isolates plain shells, file panes, or browser panes in any mode", () => {
    for (const mode of ["auto", "always", "main"] as const) {
      for (const launcher of ["shell", "file", "browser"] as const) {
        expect(
          shouldIsolateDockAgentLaunch({
            mode,
            launcher,
            mainCheckoutBusy: true,
            multiAgentPreset: true,
          }),
        ).toBe(false);
      }
    }
  });

  it("never isolates agents in main mode", () => {
    expect(
      shouldIsolateDockAgentLaunch({
        mode: "main",
        launcher: "claude",
        mainCheckoutBusy: true,
        multiAgentPreset: true,
      }),
    ).toBe(false);
  });

  it("always isolates coding agents in always mode", () => {
    for (const launcher of ["claude", "agy", "codex", "manvi", "grok"] as const) {
      expect(
        shouldIsolateDockAgentLaunch({
          mode: "always",
          launcher,
          mainCheckoutBusy: false,
          multiAgentPreset: false,
        }),
      ).toBe(true);
    }
  });

  it("isolates in auto mode only when the main checkout is busy or for multi-agent presets", () => {
    expect(
      shouldIsolateDockAgentLaunch({
        mode: "auto",
        launcher: "claude",
        mainCheckoutBusy: false,
        multiAgentPreset: false,
      }),
    ).toBe(false);
    expect(
      shouldIsolateDockAgentLaunch({
        mode: "auto",
        launcher: "claude",
        mainCheckoutBusy: true,
        multiAgentPreset: false,
      }),
    ).toBe(true);
    expect(
      shouldIsolateDockAgentLaunch({
        mode: "auto",
        launcher: "claude",
        mainCheckoutBusy: false,
        multiAgentPreset: true,
      }),
    ).toBe(true);
  });
});

describe("buildAutoWorktreeSlug & buildSiblingWorktreeTarget", () => {
  it("generates <agent>-<short-id> and skips colliding existing checkouts", () => {
    const ids = ["a1b2", "c3d4"];
    let idx = 0;
    const slug = buildAutoWorktreeSlug(
      "claude",
      ["/work/acme-web.wt-claude-a1b2"],
      () => ids[idx++] ?? "ffff",
    );
    expect(slug).toBe("claude-c3d4");
  });

  it("resolves sibling directory and wt/ branch for POSIX and Windows paths", () => {
    expect(buildSiblingWorktreeTarget("/work/acme-web/", "claude-a1b2")).toEqual({
      targetPath: "/work/acme-web.wt-claude-a1b2",
      newBranch: "wt/claude-a1b2",
    });
    expect(buildSiblingWorktreeTarget("C:\\repos\\acme-web", "agy-b2")).toEqual({
      targetPath: "C:\\repos\\acme-web.wt-agy-b2",
      newBranch: "wt/agy-b2",
    });
    expect(buildSiblingWorktreeTarget("/", "claude-a1")).toBeNull();
  });
});

describe("formatWorktreeBadge & canRemoveTabWorktree", () => {
  const repo = "/work/acme-web";

  it("formats sibling .wt- worktrees as wt/<slug> and hides the main checkout", () => {
    expect(formatWorktreeBadge(undefined, repo)).toBeNull();
    expect(formatWorktreeBadge(repo, repo)).toBeNull();
    expect(formatWorktreeBadge("/work/acme-web.wt-claude-a1", repo)).toBe("wt/claude-a1");
    expect(formatWorktreeBadge("/work/acme-web.wt-agy-b2", repo)).toBe("wt/agy-b2");
    expect(formatWorktreeBadge("/work/custom-worktree", repo)).toBe("custom-worktree");
  });

  it("allows removing a tab worktree only when no live process tab remains in it", () => {
    const wt = "/work/acme-web.wt-claude-a1";
    const agentTab = { id: "t1", launcher: "claude" as const, checkout: wt };
    const shellTab = { id: "t2", launcher: "shell" as const, checkout: wt };
    const fileTab = { id: "t3", launcher: "file" as const, checkout: wt };
    const mainTab = { id: "t4", launcher: "claude" as const };

    expect(isWorktreeTab(agentTab, repo)).toBe(true);
    expect(isWorktreeTab(mainTab, repo)).toBe(false);

    // Still running -> cannot remove
    expect(
      canRemoveTabWorktree(agentTab, [agentTab, shellTab, fileTab], { t1: "running", t2: "exited" }, repo),
    ).toBe(false);

    // Companion shell still running -> cannot remove
    expect(
      canRemoveTabWorktree(agentTab, [agentTab, shellTab, fileTab], { t1: "exited", t2: "running" }, repo),
    ).toBe(false);

    // All process tabs exited (file pane does not block) -> can remove
    expect(
      canRemoveTabWorktree(agentTab, [agentTab, shellTab, fileTab], { t1: "exited", t2: "exited" }, repo),
    ).toBe(true);
  });
});
