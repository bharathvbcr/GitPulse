import { describe, expect, it, vi, afterEach } from "vitest";
import { readFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

import {
  getWaylodeUiAdapter,
  registerWaylodeUiAdapter,
  resetWaylodeUiAdapter,
} from "../src/adapters";
import {
  CONTEXT_EXPAND_ALL,
  CONTEXT_EXPAND_STEP,
  canExpandAllContext,
  contextExpansionTargets,
  fileSectionHashes,
  inlineSide,
  nextContextRequest,
  viewedProgressFiles,
} from "../src/components/DiffViewer.svelte";
import {
  resolvePrimaryRepoPath,
  runStartTaskWorktree,
  type TaskWorktreeRepoStore,
} from "../src/components/TaskEditor.svelte";

const PKG_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const COMPONENTS_DIR = resolve(PKG_ROOT, "src/components");

function readComponent(relPath: string): string {
  return readFileSync(resolve(COMPONENTS_DIR, relPath), "utf8");
}

afterEach(() => {
  resetWaylodeUiAdapter();
});

describe("@waylode/ui package contract & host adapter", () => {
  it("declares MIT OR Apache-2.0 license and exports adapter helpers", () => {
    const pkg = JSON.parse(readFileSync(resolve(PKG_ROOT, "package.json"), "utf8"));
    expect(pkg.name).toBe("@waylode/ui");
    expect(pkg.license).toBe("MIT OR Apache-2.0");
  });

  it("defaults to Primary edition adapter and allows Labs adapter registration", () => {
    expect(getWaylodeUiAdapter().edition).toBe("primary");
    expect(getWaylodeUiAdapter().features?.isFeatureVisible("account_cloud")).toBe(true);

    registerWaylodeUiAdapter({
      edition: "labs",
      features: {
        isFeatureVisible: (id) => id === "account_cloud",
        isFeatureEnabled: (id) => id === "account_cloud",
      },
      agentInbox: {
        isUntrustedSpacePeer: (fromAgent) => fromAgent.startsWith("space:"),
      },
    });

    const active = getWaylodeUiAdapter();
    expect(active.edition).toBe("labs");
    expect(active.features?.isFeatureVisible("account_cloud")).toBe(true);
    expect(active.features?.isFeatureVisible("other")).toBe(false);
    expect(active.agentInbox?.isUntrustedSpacePeer?.("space:peer-1")).toBe(true);
    expect(active.agentInbox?.isUntrustedSpacePeer?.("local-agent")).toBe(false);
  });
});

describe("Reconciled shared UI components", () => {
  it("RunnersPanel sends undefined (not null) for blank instance_type and uses RunnerBringBackReview", () => {
    const src = readComponent("runners/RunnersPanel.svelte");
    expect(src).toContain("instance_type: cfgInstanceType.trim() || undefined");
    expect(src).not.toContain("instance_type: cfgInstanceType.trim() || null");
    expect(src).toContain("RunnerBringBackReview");
  });

  it("AgentDefaultsSettings preserves data-setting='agent-defaults' and 'Agent launch defaults'", () => {
    const src = readComponent("AgentDefaultsSettings.svelte");
    expect(src).toContain('data-setting="agent-defaults"');
    expect(src).toContain("Agent launch defaults");
  });

  it("AgentInbox uses Waylode Mobile branding and typed Labs snippet slots", () => {
    const src = readComponent("AgentInbox.svelte");
    expect(src).toContain("Waylode Mobile");
    expect(src).not.toContain("Graft Mobile");
    expect(src).not.toContain("mobile companion");
    expect(src).toContain("AgentInboxLabsSlots");
    expect(src).toContain("@render peerBadge");
    expect(src).toContain("@render detailPeerBadge");
    expect(src).toContain("@render proposalPanel");
  });

  it("CommitComposer appends active worktree task trailer and lazy-loads HookRunNotice/IdentityPrompt", () => {
    const src = readComponent("CommitComposer.svelte");
    expect(src).toContain("appendTaskTrailer");
    expect(src).toContain('"cmd_worktree_task"');
    expect(src).toContain("loadHookRunNotice");
    expect(src).toContain("loadIdentityPrompt");
  });

  it("PullRequestDetail exposes filesTabExtra slot without invoking Labs-only PR review IPC commands", () => {
    const src = readComponent("github/PullRequestDetail.svelte");
    expect(src).toContain("filesTabExtra");
    expect(src).not.toContain("cmd_github_pr_review_comments");
    expect(src).not.toContain("cmd_github_pr_post_review_comment");
  });

  it("TerminalPanel exposes typed Labs overlays slot", () => {
    const src = readComponent("TerminalPanel.svelte");
    expect(src).toContain("TerminalPanelLabsSlots");
    expect(src).toContain("labsSlots?.overlays?.()");
  });

  it("SettingsModal exposes typed Labs snippet slots for extra sections such as account_cloud", () => {
    const src = readComponent("SettingsModal.svelte");
    expect(src).toContain("SettingsModalLabsSlots");
    expect(src).toContain("labsSlots?.extraSections");
    expect(src).toContain("labsSlots?.navExtra");
    expect(src).toContain("labsSlots?.sectionContent");
    expect(src).toContain("data-settings-extra-tab");
    expect(src).toContain("data-settings-extra-panel");
  });
});

describe("DiffViewer reconciled module helpers", () => {
  it("computes nextContextRequest for step and expand-all modes", () => {
    expect(nextContextRequest(0, "step")).toBe(CONTEXT_EXPAND_STEP);
    expect(nextContextRequest(CONTEXT_EXPAND_STEP, "step")).toBe(CONTEXT_EXPAND_STEP * 2);
    expect(nextContextRequest(0, "all")).toBe(CONTEXT_EXPAND_ALL);
    expect(nextContextRequest(CONTEXT_EXPAND_ALL, "step")).toBe(CONTEXT_EXPAND_ALL);
  });

  it("resolves contextExpansionTargets and canExpandAllContext accurately", () => {
    expect(contextExpansionTargets({ canExpandAbove: 10, canExpandBelow: true }, "all")).toEqual([
      "above",
      "below",
    ]);
    expect(contextExpansionTargets({ canExpandAbove: 0, canExpandBelow: true }, "above")).toEqual([]);
    expect(
      canExpandAllContext({ canExpandAbove: 5, canExpandBelow: true, canExpandBelowCount: 5 }),
    ).toBe(true);
    expect(
      canExpandAllContext({ canExpandAbove: 5, canExpandBelow: false, canExpandBelowCount: 0 }),
    ).toBe(false);
    expect(
      canExpandAllContext({ canExpandAbove: 25, canExpandBelow: false, canExpandBelowCount: 0 }),
    ).toBe(true);
  });

  it("hashes per-file diff sections and resolves viewedProgressFiles and inlineSide", () => {
    const hashes = fileSectionHashes(
      [{ content: "diff a" }, { content: "+1" }, { content: "diff b" }, { content: "+2" }],
      { files: [{ path: "a.ts", index: 0 }, { path: "b.ts", index: 2 }] },
      null,
      "",
    );
    expect(hashes.size).toBe(2);
    expect(hashes.get("a.ts")).toBeTruthy();
    expect(hashes.get("b.ts")).toBeTruthy();
    expect(hashes.get("a.ts")).not.toBe(hashes.get("b.ts"));

    const progress = viewedProgressFiles(["a.ts", "b.ts"], ["fallback.ts"], hashes);
    expect(progress.map((p) => p.path)).toEqual(["a.ts", "b.ts"]);
    expect(inlineSide("old")).toBe("old");
    expect(inlineSide("new")).toBe("new");
    expect(inlineSide("context")).toBe("new");
  });
});

describe("TaskEditor reconciled worktree helpers", () => {
  it("resolves primary repo path from active tab or fallback", () => {
    const resolved = resolvePrimaryRepoPath({
      repositoryId: undefined,
      repositories: [],
      openTabs: [],
      storeTabs: [{ path: "/repo/wt", familyRoot: "/repo", isActive: true }],
      currentPath: "/repo/wt",
      pathOpts: { caseInsensitive: false },
    });
    expect(resolved).toBe("/repo");
  });

  it("creates a task worktree, binds task, and records provenance", async () => {
    const bindWorktreeTask = vi.fn().mockResolvedValue(undefined);
    const recordProvenance = vi.fn().mockResolvedValue(undefined);
    const store: TaskWorktreeRepoStore = {
      currentPath: "/repo",
      openRepo: vi.fn().mockResolvedValue(true),
      targetForPath: vi.fn().mockResolvedValue({ path: "/repo", epoch: 1 } as never),
      captureTarget: vi.fn().mockReturnValue({ path: "/repo", epoch: 1 } as never),
      targetIsActive: vi.fn().mockReturnValue(true),
      addWorktree: vi.fn().mockResolvedValue({
        ok: true,
        output: { path: "/repo/.gitpulse/worktrees/task-abc-123" },
      } as never),
    };

    const result = await runStartTaskWorktree({
      taskId: "ABC-123",
      repoPath: "/repo",
      issueNumber: 42,
      store,
      bindWorktreeTask,
      recordProvenance,
    });

    expect(result).toEqual({
      ok: true,
      branch: "task/abc-123",
      worktreePath: "/repo/.gitpulse/worktrees/task-abc-123",
    });
    expect(bindWorktreeTask).toHaveBeenCalledWith({
      repoPath: "/repo",
      worktreePath: "/repo/.gitpulse/worktrees/task-abc-123",
      taskId: "ABC-123",
    });
    expect(recordProvenance).toHaveBeenCalledWith({
      task_id: "ABC-123",
      branch: "task/abc-123",
      issue_number: 42,
    });
  });
});
