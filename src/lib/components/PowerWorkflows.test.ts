// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DiffFileRail from "./DiffFileRail.svelte";
import OperationBanner from "./OperationBanner.svelte";
import SessionAlertSettings from "./SessionAlertSettings.svelte";
import ToastContainer from "./ToastContainer.svelte";
import { buildFileRail } from "../diff/fileRail";
import {
  buildResolvedProposalTree,
  landResolvedProposal,
  loadConflictProposal,
} from "../diff/conflictSession";
import { notificationRoutingStore } from "../notifications/routing";
import { toastStore } from "../stores/toastStore";
import type { OperationState } from "../repos/operation";

describe("DiffFileRail viewed tracking & comment pills", () => {
  it("renders Viewed checkmarks, Collapse all viewed toggle, and comment counts", () => {
    const rail = buildFileRail({
      selectionKind: "commit",
      commitFiles: [
        { path: "src/a.ts", status_code: "M", additions: 4, deletions: 1 },
        { path: "src/b.ts", status_code: "M", additions: 2, deletions: 0 },
      ],
      commitFilesTruncated: false,
      commitFilesTotal: 2,
      statuses: [],
    });

    const { body } = render(DiffFileRail, {
      props: {
        rail,
        currentPath: "src/b.ts",
        currentIsStaged: false,
        changeLabel: "feat: power workflow",
        comparing: null,
        onOpen: () => {},
        onCollapse: () => {},
        viewedPaths: new Set(["src/a.ts"]),
        collapseViewed: false,
        commentCounts: new Map([["src/b.ts", 2]]),
      },
    });

    expect(body).toContain('data-testid="rail-collapse-viewed"');
    expect(body).toContain("Collapse all viewed");
    expect(body).toContain('data-testid="rail-file-viewed"');
    expect(body).toContain('data-testid="rail-file-comments"');
    expect(body).toContain("2");
  });

  it("hides viewed non-active files when collapseViewed is true", () => {
    const rail = buildFileRail({
      selectionKind: "commit",
      commitFiles: [
        { path: "src/done.ts", status_code: "M", additions: 1, deletions: 0 },
        { path: "src/todo.ts", status_code: "M", additions: 1, deletions: 0 },
      ],
      commitFilesTruncated: false,
      commitFilesTotal: 2,
      statuses: [],
    });

    const { body } = render(DiffFileRail, {
      props: {
        rail,
        currentPath: "src/todo.ts",
        currentIsStaged: false,
        changeLabel: "feat: collapse",
        comparing: null,
        onOpen: () => {},
        onCollapse: () => {},
        viewedPaths: new Set(["src/done.ts"]),
        collapseViewed: true,
      },
    });

    expect(body).toContain("todo.ts");
    expect(body).not.toContain("done.ts");
  });
});

describe("ToastContainer & SessionAlertSettings severity-tiered routing", () => {
  beforeEach(() => {
    notificationRoutingStore.setFocusDnd(false);
    notificationRoutingStore.setAllowBlockingInFocus(true);
    notificationRoutingStore.clearMutes();
    toastStore.clear();
  });

  it("renders severity badges on routed toasts", () => {
    toastStore.add({ kind: "warning", message: "Approval needed on Bash", severity: "blocking" });
    const { body } = render(ToastContainer);
    expect(body).toContain('data-toast-severity="blocking"');
    expect(body).toContain("Blocking Permission/Conflict");
    expect(body).toContain("Approval needed on Bash");
  });

  it("renders Focus / DND toggle and per-repo mute controls in SessionAlertSettings", () => {
    const { body } = render(SessionAlertSettings);
    expect(body).toContain('data-testid="session-alerts-routing"');
    expect(body).toContain('data-testid="session-alerts-dnd-toggle"');
    expect(body).toContain("Focus / DND off");
    expect(body).toContain("Blocking Permission/Conflict");
    expect(body).toContain("Error");
    expect(body).toContain("Turn Complete");
  });
});

describe("OperationBanner bisect controls", () => {
  it("renders Good, Bad, Skip, and End bisect buttons during a git bisect", () => {
    const operationState: OperationState = {
      probeFailed: false,
      operation: {
        kind: "Bisect",
        current_step: 2,
        total_steps: 5,
        head_ref: "abc1234",
        incoming_ref: "refs/bisect/bad",
        conflicted_paths: [],
        conflicted_total: 0,
        available: ["abort"],
      },
    };
    const { body } = render(OperationBanner, {
      props: { operationState },
    });
    expect(body).toContain('data-testid="bisect-good"');
    expect(body).toContain('data-testid="bisect-bad"');
    expect(body).toContain('data-testid="bisect-skip"');
    expect(body).toContain("Good");
    expect(body).toContain("Bad");
    expect(body).toContain("Skip");
    expect(body).toContain("End bisect");
  });
});

describe("Source wiring contracts for DiffViewer, FileViewer, WorktreesPanel, ConflictEditor, RebaseModal, MaviBridge, StatusBar", () => {
  it("wires DiffViewer keyboard staging, unviewed jump, editor launch, 4k notice, font-scaled ROW_HEIGHT, and review comments", () => {
    const source = readFileSync(new URL("./DiffViewer.svelte", import.meta.url), "utf8");
    expect(source).toContain('scaledRowHeight(rowHeight("diff", $densityStore), Math.round(($interfaceStore.uiFontScale || 1) * 100))');
    expect(source).toContain('lower === "s"');
    expect(source).toContain('lower === "u"');
    expect(source).toContain("stepUnviewed(delta)");
    expect(source).toContain('data-testid="diff-open-in-editor"');
    expect(source).toContain('data-testid="diff-wrap-limit-notice"');
    expect(source).toContain('data-testid="diff-wrap-override-btn"');
    expect(source).toContain('data-testid="diff-send-review-comments"');
  });

  it("wires FileViewer preferred editor button and O shortcut", () => {
    const source = readFileSync(new URL("./FileViewer.svelte", import.meta.url), "utf8");
    expect(source).toContain("openInPreferredEditor");
    expect(source).toContain('data-testid="file-open-in-editor"');
    expect(source).toContain('e.key.toLowerCase() === "o"');
  });

  it("wires WorktreesPanel dirty queue stepper ([l/]l), lazy LandQueueDrawer launcher, and Land Queue batch merge (cmd_worktree_merge_batch) with scratch verification", () => {
    const source = readFileSync(new URL("./WorktreesPanel.svelte", import.meta.url), "utf8");
    expect(source).toContain("stepReviewQueue");
    expect(source).toContain('data-testid="worktree-queue-prev"');
    expect(source).toContain('data-testid="worktree-queue-next"');
    expect(source).toContain('data-testid="worktrees-open-land-queue-btn"');
    expect(source).toContain('() => import("./LandQueueDrawer.svelte")');
    expect(source).toContain('data-testid="worktrees-land-queue-btn"');
    expect(source).toContain('"cmd_worktree_merge_batch"');
    expect(source).toContain("let batchVerifyInScratch = $state(true);");
    expect(source).toContain('label="Verify in scratch"');
    expect(source).toContain("{ verifyInScratch: batchVerifyInScratch }");

    const drawerSource = readFileSync(new URL("./LandQueueDrawer.svelte", import.meta.url), "utf8");
    expect(drawerSource).toContain('data-testid="land-queue-drawer"');
    expect(drawerSource).toContain('data-testid="land-queue-compatible-batches"');
    expect(drawerSource).toContain('data-testid="land-queue-conflict-matrix"');
    expect(drawerSource).toContain('data-testid="land-queue-degraded-notice"');
    expect(drawerSource).toContain('data-testid="land-queue-outcomes"');
    expect(drawerSource).toContain('data-testid="land-queue-proposals"');
    expect(drawerSource).toContain("openConflicts({ proposalRef: trimmed })");
  });

  it("wires ConflictEditor pure-ODB proposal listing (cmd_list_conflict_proposals), deep-link handoff, tree builder, and Verify & Land using $currentRepoPath", async () => {
    const source = readFileSync(new URL("./ConflictEditor.svelte", import.meta.url), "utf8");
    expect(source).toContain("listConflictProposals");
    expect(source).toContain("loadConflictProposal");
    expect(source).toContain("buildResolvedProposalTree");
    expect(source).toContain("landResolvedProposal");
    expect(source).not.toContain("nonStandardRefInventory");
    expect(source).toContain("takePendingConflictProposalRef");
    expect(source).toContain('data-testid="odb-proposal-panel"');
    expect(source).toContain('data-testid="proposal-target-branch"');
    expect(source).toContain('data-testid="proposal-build-tree-btn"');
    expect(source).toContain('data-testid="proposal-verify-land-btn"');
    expect(source).toContain('data-testid="proposal-landed-outcome"');
    expect(source).toContain('data-testid="proposal-error"');

    // Guard against passing serialized `reviewedRepository` instead of raw `$currentRepoPath`.
    const proposalSection = source.slice(
      source.indexOf("async function refreshProposalRefs"),
      source.indexOf("async function verifyAndLandProposal") + 900,
    );
    expect(proposalSection).not.toContain("const repo = reviewedRepository;");
    expect(proposalSection.match(/const repo = \$currentRepoPath;/g)?.length).toBe(4);

    const invokeMock = vi.fn();
    vi.stubGlobal("window", {
      __TAURI_INTERNALS__: {
        invoke: invokeMock,
      },
    });
    try {
      invokeMock.mockResolvedValueOnce({
        repo_path: "/real/repo",
        proposal_ref: "refs/gitpulse/proposals/p1",
        target_branch: "main",
        files: [],
      });
      await loadConflictProposal("/real/repo", "refs/gitpulse/proposals/p1");
      expect(invokeMock).toHaveBeenCalledWith(
        "cmd_load_conflict_proposal",
        {
          repoPath: "/real/repo",
          proposalRef: "refs/gitpulse/proposals/p1",
        },
        undefined,
      );

      invokeMock.mockResolvedValueOnce({ tree_oid: "abc123", resolved_files: ["a.ts"] });
      await buildResolvedProposalTree("/real/repo", {
        proposal_ref: "refs/gitpulse/proposals/p1",
        expected_proposal_commit_oid: "deadbeef",
        target_tip_oid: "cafebabe",
        resolutions: [{ file_path: "a.ts", revision: null, choice: "AcceptProposal" }],
      });
      expect(invokeMock).toHaveBeenCalledWith(
        "cmd_build_resolved_proposal_tree",
        {
          repoPath: "/real/repo",
          request: {
            proposal_ref: "refs/gitpulse/proposals/p1",
            expected_proposal_commit_oid: "deadbeef",
            target_tip_oid: "cafebabe",
            resolutions: [{ file_path: "a.ts", revision: null, choice: "AcceptProposal" }],
          },
        },
        undefined,
      );

      invokeMock.mockResolvedValueOnce({
        proposal_ref: "refs/gitpulse/proposals/p1",
        target_branch: "main",
        source_commit_oid: "deadbeef",
        tree_oid: "abc123",
        verified_tree_oid: "abc123",
        landed_oid: "fedcba98",
        green_ref_advanced: true,
        green_ref_note: null,
        checkout_advanced: false,
        checkout_note: null,
        proposal_dropped: true,
        proposes: true,
      });
      const landed = await landResolvedProposal("/real/repo", {
        proposal_ref: "refs/gitpulse/proposals/p1",
        target_branch: "main",
        expected_proposal_commit_oid: "deadbeef",
        expected_target_tip_oid: "cafebabe",
        tree_oid: "abc123",
        resolutions: [{ file_path: "a.ts", revision: null, choice: "AcceptProposal" }],
        resolver: "test-model",
        requested_by: "tester",
        commit_message: null,
      });
      expect(landed.landed_oid).toBe("fedcba98");
      expect(invokeMock).toHaveBeenCalledWith(
        "cmd_land_resolved_proposal",
        {
          repoPath: "/real/repo",
          request: {
            proposal_ref: "refs/gitpulse/proposals/p1",
            target_branch: "main",
            expected_proposal_commit_oid: "deadbeef",
            expected_target_tip_oid: "cafebabe",
            tree_oid: "abc123",
            resolutions: [{ file_path: "a.ts", revision: null, choice: "AcceptProposal" }],
            resolver: "test-model",
            requested_by: "tester",
            commit_message: null,
          },
        },
        undefined,
      );
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("guards window shortcuts in FileViewer, DiffViewer, and WorktreesPanel against hidden surfaces and modals", () => {
    const fileSource = readFileSync(new URL("./FileViewer.svelte", import.meta.url), "utf8");
    const diffSource = readFileSync(new URL("./DiffViewer.svelte", import.meta.url), "utf8");
    const wtSource = readFileSync(new URL("./WorktreesPanel.svelte", import.meta.url), "utf8");

    expect(fileSource).toContain("isSurfaceShortcutVisible(fileViewRoot)");
    expect(fileSource).toContain("isSurfaceShortcutEligible(fileViewRoot, e.target)");
    expect(diffSource).toContain("isSurfaceShortcutVisible(rootEl)");
    expect(diffSource).toContain("isSurfaceShortcutEligible(rootEl, target)");
    expect(wtSource).toContain("isSurfaceShortcutEligible(panelRoot, event.target)");
    expect(wtSource).toContain("<div bind:this={panelRoot}>");
  });

  it("wires expanded EditorChoice presets and Custom command template UI in SettingsModal", () => {
    const source = readFileSync(new URL("./SettingsModal.svelte", import.meta.url), "utf8");
    expect(source).toContain('data-testid="preferred-editor-select"');
    expect(source).toContain('data-testid="preferred-editor-custom-input"');
    expect(source).toContain("EDITOR_SEGMENT_OPTIONS");
    expect(source).toContain("interfaceStore.setPreferredEditor");
  });

  it("wires RebaseModal Alt+ArrowUp/Down commit reordering & buttons", () => {
    const source = readFileSync(new URL("./RebaseModal.svelte", import.meta.url), "utf8");
    expect(source).toContain("moveRebaseItem");
    expect(source).toContain("reorderCommit(idx, -1)");
    expect(source).toContain("reorderCommit(idx, 1)");
    expect(source).toContain('title="Move up (Alt+↑)"');
    expect(source).toContain('title="Move down (Alt+↓)"');
  });

  it("wires MaviBridge severity routing and StatusBar Focus / DND toggle", () => {
    const bridgeSource = readFileSync(new URL("./mavi/MaviBridge.svelte", import.meta.url), "utf8");
    const statusSource = readFileSync(new URL("./StatusBar.svelte", import.meta.url), "utf8");
    expect(bridgeSource).toContain("routeNotification");
    expect(bridgeSource).toContain('severity: "blocking"');
    expect(statusSource).toContain("notificationRoutingStore");
    expect(statusSource).toContain('data-testid="statusbar-dnd-toggle"');
  });
});
