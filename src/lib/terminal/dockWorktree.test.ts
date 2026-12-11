import { describe, expect, it, vi } from "vitest";
import {
  generateDockWorktreeSlug,
  hasRunningAgentInCheckout,
  launchDockAgentWithWorktree,
  planSiblingWorktree,
  planUniqueSiblingWorktree,
} from "./dockWorktree";
import type { DockAgentRow } from "./dockAgents";

describe("planSiblingWorktree & planUniqueSiblingWorktree", () => {
  it("computes sibling path and wt/<slug> branch for POSIX and Windows repo paths", () => {
    expect(planSiblingWorktree("/Users/dev/repo/", "Claude 1")).toEqual({
      path: "/Users/dev/repo.wt-claude-1",
      branch: "wt/claude-1",
      slug: "claude-1",
    });
    expect(planSiblingWorktree("C:\\src\\repo", "codex-a1f2")).toEqual({
      path: "C:\\src\\repo.wt-codex-a1f2",
      branch: "wt/codex-a1f2",
      slug: "codex-a1f2",
    });
    expect(planSiblingWorktree("/", "agent-1")).toBeNull();
    expect(planSiblingWorktree("/Users/dev/repo", "..")).toBeNull();
  });

  it("appends a numeric suffix when the generated sibling directory collides with an existing path", () => {
    const existing = [
      "/Users/dev/repo.wt-claude-a1f2",
      "/Users/dev/repo.wt-claude-a1f2-2",
    ];
    expect(planUniqueSiblingWorktree("/Users/dev/repo", "claude-a1f2", existing)).toEqual({
      path: "/Users/dev/repo.wt-claude-a1f2-3",
      branch: "wt/claude-a1f2-3",
      slug: "claude-a1f2-3",
    });
  });

  it("generates a deterministic sanitized slug from launcher and timestamp", () => {
    const slug = generateDockWorktreeSlug("claude", 1_700_000_000_000);
    expect(slug).toMatch(/^claude-[a-z0-9]{4}$/);
  });
});

describe("hasRunningAgentInCheckout", () => {
  const repo = "/Users/dev/repo";

  it("detects running agents in the shared checkout and ignores isolated or idle agents", () => {
    const runningShared: DockAgentRow = { id: "t1", launcher: "claude", title: "Claude", running: true };
    const runningIsolated: DockAgentRow = { id: "t2", launcher: "codex", title: "Codex", running: true };
    const idleShared: DockAgentRow = { id: "t3", launcher: "grok", title: "Grok", running: false };

    expect(
      hasRunningAgentInCheckout(
        [runningIsolated, idleShared],
        [
          { id: "t2", checkout: "/Users/dev/repo.wt-codex-1" },
          { id: "t3", checkout: undefined },
        ],
        repo,
      ),
    ).toBe(false);

    expect(
      hasRunningAgentInCheckout(
        [runningShared, runningIsolated],
        [
          { id: "t1", checkout: undefined },
          { id: "t2", checkout: "/Users/dev/repo.wt-codex-1" },
        ],
        repo,
      ),
    ).toBe(true);
  });
});

describe("launchDockAgentWithWorktree", () => {
  const repoPath = "/Users/dev/repo";

  it("auto-creates a unique sibling worktree and opens in it when dock_worktree_default is enabled", async () => {
    const createWorktree = vi.fn(async (targetPath: string) => ({ ok: true, path: targetPath }));
    const openInWorktree = vi.fn(() => true);
    const openInSharedCheckout = vi.fn(() => true);
    const askConfirm = vi.fn(async () => true);
    const onError = vi.fn();

    const now = 1_700_000_000_000;
    const expectedBase = generateDockWorktreeSlug("claude", now);

    const result = await launchDockAgentWithWorktree({
      repoPath,
      launcher: "claude",
      defaults: { permission: {} }, // default is on (true)
      agentRowsHere: [],
      tabs: [],
      existingPaths: [`/Users/dev/repo.wt-${expectedBase}`],
      createWorktree,
      askConfirm,
      openInWorktree,
      openInSharedCheckout,
      onError,
      now,
    });

    expect(createWorktree).toHaveBeenCalledWith(
      `/Users/dev/repo.wt-${expectedBase}-2`,
      `wt/${expectedBase}-2`,
    );
    expect(openInWorktree).toHaveBeenCalledWith(
      `/Users/dev/repo.wt-${expectedBase}-2`,
      `${expectedBase}-2`,
    );
    expect(openInSharedCheckout).not.toHaveBeenCalled();
    expect(askConfirm).not.toHaveBeenCalled();
    expect(onError).not.toHaveBeenCalled();
    expect(result).toEqual({
      launched: true,
      mode: "worktree",
      checkoutPath: `/Users/dev/repo.wt-${expectedBase}-2`,
      slug: `${expectedBase}-2`,
    });
  });

  it("prompts via askConfirm when dock_worktree_default is disabled and an agent is running in repoPath", async () => {
    const runningRow: DockAgentRow = { id: "t1", launcher: "claude", title: "Claude", running: true };

    // Case 1: user chooses to isolate in a worktree
    const createWorktree = vi.fn(async (targetPath: string) => ({ ok: true, path: targetPath }));
    const openInWorktree = vi.fn(() => true);
    const openInSharedCheckout = vi.fn(() => true);
    const askConfirmIsolate = vi.fn(async () => true);

    const isolated = await launchDockAgentWithWorktree({
      repoPath,
      launcher: "codex",
      defaults: { permission: {}, dock_worktree_default: false },
      agentRowsHere: [runningRow],
      tabs: [{ id: "t1" }],
      existingPaths: [],
      createWorktree,
      askConfirm: askConfirmIsolate,
      openInWorktree,
      openInSharedCheckout,
      onError: vi.fn(),
      now: 1_700_000_000_000,
    });

    expect(askConfirmIsolate).toHaveBeenCalledOnce();
    expect(createWorktree).toHaveBeenCalledOnce();
    expect(openInWorktree).toHaveBeenCalledOnce();
    expect(openInSharedCheckout).not.toHaveBeenCalled();
    expect(isolated.mode).toBe("worktree");

    // Case 2: user chooses to share the checkout
    const openShared = vi.fn(() => true);
    const askConfirmShare = vi.fn(async () => false);
    const shared = await launchDockAgentWithWorktree({
      repoPath,
      launcher: "codex",
      defaults: { permission: {}, dock_worktree_default: false },
      agentRowsHere: [runningRow],
      tabs: [{ id: "t1" }],
      existingPaths: [],
      createWorktree,
      askConfirm: askConfirmShare,
      openInWorktree: vi.fn(() => true),
      openInSharedCheckout: openShared,
      onError: vi.fn(),
    });

    expect(askConfirmShare).toHaveBeenCalledOnce();
    expect(openShared).toHaveBeenCalledOnce();
    expect(shared).toEqual({ launched: true, mode: "shared" });
  });

  it("launches directly in shared checkout without prompting when disabled and no agent is running in repoPath", async () => {
    const askConfirm = vi.fn(async () => true);
    const openInSharedCheckout = vi.fn(() => true);

    const result = await launchDockAgentWithWorktree({
      repoPath,
      launcher: "claude",
      defaults: { permission: {}, dock_worktree_default: false },
      agentRowsHere: [{ id: "t1", launcher: "claude", title: "Claude", running: false }],
      tabs: [{ id: "t1" }],
      existingPaths: [],
      createWorktree: vi.fn(),
      askConfirm,
      openInWorktree: vi.fn(() => true),
      openInSharedCheckout,
      onError: vi.fn(),
    });

    expect(askConfirm).not.toHaveBeenCalled();
    expect(openInSharedCheckout).toHaveBeenCalledOnce();
    expect(result).toEqual({ launched: true, mode: "shared" });
  });

  it("reports error and offers a direct shared-checkout fallback when worktree creation fails or is unavailable", async () => {
    const openInSharedCheckout = vi.fn(() => true);
    const onError = vi.fn();

    // Missing handler
    const missing = await launchDockAgentWithWorktree({
      repoPath,
      launcher: "claude",
      defaults: { permission: {} },
      agentRowsHere: [],
      tabs: [],
      existingPaths: [],
      createWorktree: undefined,
      askConfirm: vi.fn(async () => false),
      openInWorktree: vi.fn(() => true),
      openInSharedCheckout,
      onError,
    });
    expect(missing.mode).toBe("error");
    expect(onError).toHaveBeenCalledOnce();
    const firstFallback = onError.mock.calls[0][0];
    expect(firstFallback.message).toContain("unavailable");
    firstFallback.fallback();
    expect(openInSharedCheckout).toHaveBeenCalledOnce();

    // Creation failure response
    onError.mockClear();
    openInSharedCheckout.mockClear();
    const failed = await launchDockAgentWithWorktree({
      repoPath,
      launcher: "claude",
      defaults: { permission: {} },
      agentRowsHere: [],
      tabs: [],
      existingPaths: [],
      createWorktree: vi.fn(async () => ({ ok: false, error: "branch already exists" })),
      askConfirm: vi.fn(async () => false),
      openInWorktree: vi.fn(() => true),
      openInSharedCheckout,
      onError,
    });
    expect(failed.mode).toBe("error");
    expect(onError).toHaveBeenCalledOnce();
    expect(onError.mock.calls[0][0].message).toContain("branch already exists");
    onError.mock.calls[0][0].fallback();
    expect(openInSharedCheckout).toHaveBeenCalledOnce();
  });
});
