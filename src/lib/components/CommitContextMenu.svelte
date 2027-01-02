<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { VisualCommitRow } from "../canvas/GraphRenderer";
  import Copy from "@lucide/svelte/icons/copy";
  import Plus from "@lucide/svelte/icons/plus";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import SearchCode from "@lucide/svelte/icons/search-code";
  import Filter from "@lucide/svelte/icons/filter";
  import Archive from "@lucide/svelte/icons/archive";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { filterStore } from "../stores/filterStore";
  import {
    createBranchAt,
    exportArchiveAction,
    forceMoveBranchTo,
    replayCommit,
    resetKeepTo,
    startBisectFrom,
    suggestedArchiveName,
  } from "../branches/commitActions";
  import { shortHash } from "../format";
  import { MAX_REPLAY_COMMITS } from "../graph/commitSelection";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";

  let {
    row,
    anchor,
    batchReplayCommitIds = [],
    onClose,
    onCopySha,
  }: {
    row: VisualCommitRow;
    anchor: { x: number; y: number };
    batchReplayCommitIds?: string[];
    onClose: () => void;
    onCopySha?: (row: VisualCommitRow) => void | Promise<void>;
  } = $props();

  const dismissal = $derived({
    anchor: { kind: "point" as const, x: anchor.x, y: anchor.y },
    estimate: { width: 200, height: 280 },
    dismiss: { pointer: "click" as const, escape: "capture" as const },
    menuKeyboard: true,
    onDismiss: onClose,
  });

  const replayCommitIds = $derived(
    batchReplayCommitIds.length > 1 ? batchReplayCommitIds : [row.id],
  );
  const isBatchReplay = $derived(replayCommitIds.length > 1);

  async function copySha() {
    onClose();
    if (onCopySha) {
      await onCopySha(row);
      return;
    }
    if (!(await copyText(row.id))) {
      toastStore.error("Couldn't copy the commit SHA.");
      return;
    }
    toastStore.info(`Copied SHA ${row.id.slice(0, 7)}`, undefined, 2000);
  }

  async function copyMessage() {
    onClose();
    if (row.summary) {
      if (await copyText(row.summary)) {
        toastStore.info("Copied commit message", undefined, 2000);
      } else {
        toastStore.error("Couldn't copy the commit message.");
      }
    }
  }

  async function createBranchHere() {
    onClose();
    await createBranchAt(row.id);
  }

  async function moveBranchHere() {
    onClose();
    await forceMoveBranchTo(row.id);
  }

  async function resetHere() {
    onClose();
    await resetKeepTo(row.id);
  }

  async function checkoutHere() {
    onClose();
    const outcome = await repoStore.checkoutDetached(row.id);
    reportFailure(outcome, "Couldn't check out the commit");
  }

  async function bisectHere() {
    onClose();
    await startBisectFrom(row.id);
  }

  async function exportArchiveHere() {
    const id = row.id;
    const repoPath = $repoStore.currentPath;
    onClose();
    await exportArchiveAction(id, suggestedArchiveName(repoPath, shortHash(id)));
  }

  function cherryPickSelection(recordOrigin = false) {
    onClose();
    if (replayCommitIds.length > MAX_REPLAY_COMMITS) {
      toastStore.error(
        `Too many commits selected (${replayCommitIds.length}); the limit is ${MAX_REPLAY_COMMITS}.`,
      );
      return;
    }
    if (!isBatchReplay) {
      void replayCommit("cherry-pick", row.id, recordOrigin);
      return;
    }
    void repoStore.cherryPick(replayCommitIds, false, recordOrigin);
  }

  function revertSelection() {
    onClose();
    if (replayCommitIds.length > MAX_REPLAY_COMMITS) {
      toastStore.error(
        `Too many commits selected (${replayCommitIds.length}); the limit is ${MAX_REPLAY_COMMITS}.`,
      );
      return;
    }
    if (!isBatchReplay) {
      void replayCommit("revert", row.id);
      return;
    }
    void repoStore.revertCommits(replayCommitIds);
  }

  function filterByAuthor() {
    onClose();
    if (row.author_name) {
      filterStore.setSearch(`author:${row.author_name}`);
    }
  }
</script>

<div
  use:portal={"body"}
  use:popover={dismissal}
  out:popoverExit
  class="fixed min-w-48 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden shadow-float"
  style="z-index: {LAYERS.MENU};"
  role="menu"
  aria-label="Commit actions"
  aria-orientation="vertical"
  tabindex="-1"
>
  <button role="menuitem" class="gp-menu-item" onclick={() => void copySha()}>
    <Copy size={12} class="text-textMuted" />
    <span>Copy full SHA</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => void copyMessage()}>
    <Copy size={12} class="text-textMuted" />
    <span>Copy message</span>
  </button>
  <div class="gp-menu-sep" role="separator"></div>
  <button role="menuitem" class="gp-menu-item" onclick={() => void createBranchHere()}>
    <Plus size={12} class="text-textMuted" />
    <span>Create branch here…</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => void moveBranchHere()}>
    <GitBranch size={12} class="text-textMuted" />
    <span>Move branch here…</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => void resetHere()}>
    <RotateCcw size={12} class="text-textMuted" />
    <span>Reset Branch Here (keep changes)…</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => void checkoutHere()}>
    <GitBranch size={12} class="text-textMuted" />
    <span>Check out commit</span>
  </button>
  <button
    role="menuitem"
    class="gp-menu-item"
    onclick={() => {
      onClose();
      repoStore.setCommitTarget({ kind: "fixup", commitId: row.id, summary: row.summary });
    }}
  >
    <GitCommit size={12} class="text-textMuted" />
    <span>Create fixup! commit</span>
  </button>
  <button
    role="menuitem"
    class="gp-menu-item"
    onclick={() => {
      onClose();
      repoStore.setCommitTarget({ kind: "fixup-amend", commitId: row.id, summary: row.summary });
    }}
  >
    <GitCommit size={12} class="text-textMuted" />
    <span>Create fixup=amend! commit</span>
  </button>
  <button
    role="menuitem"
    class="gp-menu-item"
    onclick={() => {
      onClose();
      repoStore.setCommitTarget({ kind: "fixup-reword", commitId: row.id, summary: row.summary });
    }}
  >
    <GitCommit size={12} class="text-textMuted" />
    <span>Create fixup=reword! commit</span>
  </button>
  <button
    role="menuitem"
    class="gp-menu-item"
    onclick={() => {
      onClose();
      repoStore.setCommitTarget({ kind: "squash", commitId: row.id, summary: row.summary });
    }}
  >
    <GitMerge size={12} class="text-textMuted" />
    <span>Create squash! commit</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => cherryPickSelection(false)}>
    <GitCommit size={12} class="text-textMuted" />
    <span>{isBatchReplay ? `Cherry-pick ${replayCommitIds.length} commits` : "Cherry-pick onto current branch"}</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => cherryPickSelection(true)}>
    <GitCommit size={12} class="text-textMuted" />
    <span>{isBatchReplay ? `Cherry-pick ${replayCommitIds.length} commits with origin (-x)` : "Cherry-pick with origin (-x)"}</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={revertSelection}>
    <Undo2 size={12} class="text-textMuted" />
    <span>{isBatchReplay ? `Revert ${replayCommitIds.length} commits` : "Revert this commit"}</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={() => void bisectHere()}>
    <SearchCode size={12} class="text-textMuted" />
    <span>Start bisect from here…</span>
  </button>
  <button role="menuitem" class="gp-menu-item" onclick={filterByAuthor}>
    <Filter size={12} class="text-textMuted" />
    <span>Filter by this author</span>
  </button>
  <div class="gp-menu-sep" role="separator"></div>
  <button role="menuitem" class="gp-menu-item" onclick={() => void exportArchiveHere()}>
    <Archive size={12} class="text-textMuted" />
    <span>Export archive…</span>
  </button>
</div>
