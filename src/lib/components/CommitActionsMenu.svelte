<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Copy from "@lucide/svelte/icons/copy";
  import Filter from "@lucide/svelte/icons/filter";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import Plus from "@lucide/svelte/icons/plus";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import SearchCode from "@lucide/svelte/icons/search-code";
  import StickyNote from "@lucide/svelte/icons/sticky-note";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import Archive from "@lucide/svelte/icons/archive";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { filterStore } from "../stores/filterStore";
  import {
    createBranchAt,
    editCommitNote,
    exportArchiveAction,
    removeCommitNote,
    replayCommit,
    resetKeepTo,
    startBisectFrom,
    suggestedArchiveName,
  } from "../branches/commitActions";
  import { shortHash } from "../format";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";

  export interface CommitActionRow {
    id: string;
    summary: string;
    authorName: string;
  }

  let {
    open,
    anchor,
    row,
    label,
    onClose,
  }: {
    open: boolean;
    anchor: { x: number; y: number };
    row: CommitActionRow;
    /** Optional reflog selector label (e.g. `HEAD@{2}`) forwarded to branch/reset prompts. */
    label?: string;
    onClose: () => void;
  } = $props();

  const hasAuthor = $derived(row.authorName.trim().length > 0);

  const dismissal = $derived({
    anchor: { kind: "point" as const, x: anchor.x, y: anchor.y },
    estimate: { width: 220, height: 340 },
    dismiss: { pointer: "click" as const, escape: "capture" as const },
    menuKeyboard: true,
    onDismiss: onClose,
  });

  async function handleCopySha() {
    const id = row.id;
    onClose();
    if (!(await copyText(id))) {
      toastStore.error("Couldn't copy the commit SHA.");
      return;
    }
    toastStore.info(`Copied SHA ${id.slice(0, 7)}`, undefined, 2000);
  }

  async function handleCopyMessage() {
    const summary = row.summary;
    onClose();
    if (!summary) return;
    if (await copyText(summary)) {
      toastStore.info("Copied commit message", undefined, 2000);
    } else {
      toastStore.error("Couldn't copy the commit message.");
    }
  }

  async function createBranchHere() {
    const id = row.id;
    const actionLabel = label;
    onClose();
    await createBranchAt(id, actionLabel);
  }

  async function resetHere() {
    const id = row.id;
    const actionLabel = label;
    onClose();
    await resetKeepTo(id, actionLabel);
  }

  async function checkoutHere() {
    const id = row.id;
    onClose();
    const outcome = await repoStore.checkoutDetached(id);
    reportFailure(outcome, "Couldn't check out the commit");
  }

  function cherryPickHere() {
    const id = row.id;
    onClose();
    void replayCommit("cherry-pick", id);
  }

  function cherryPickWithOriginHere() {
    const id = row.id;
    onClose();
    void replayCommit("cherry-pick", id, true);
  }

  function revertHere() {
    const id = row.id;
    onClose();
    void replayCommit("revert", id);
  }

  async function bisectHere() {
    const id = row.id;
    const actionLabel = label;
    onClose();
    await startBisectFrom(id, actionLabel);
  }

  async function editNoteHere() {
    const id = row.id;
    const actionLabel = label;
    onClose();
    await editCommitNote(id, actionLabel);
  }

  async function removeNoteHere() {
    const id = row.id;
    const actionLabel = label;
    onClose();
    await removeCommitNote(id, actionLabel);
  }

  function filterByAuthor() {
    const author = row.authorName.trim();
    onClose();
    if (author) {
      filterStore.setSearch(`author:${author}`);
    }
  }

  async function exportArchiveHere() {
    const id = row.id;
    const repoPath = $repoStore.currentPath;
    onClose();
    await exportArchiveAction(id, suggestedArchiveName(repoPath, shortHash(id)));
  }
</script>

{#if open}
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
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void handleCopySha()}
    >
      <Copy size={12} class="text-textMuted" />
      <span>Copy full SHA</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      disabled={!row.summary}
      onclick={() => void handleCopyMessage()}
    >
      <Copy size={12} class="text-textMuted" />
      <span>Copy message</span>
    </button>
    <div class="gp-menu-sep" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void createBranchHere()}
    >
      <Plus size={12} class="text-textMuted" />
      <span>Create branch here…</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void resetHere()}
    >
      <RotateCcw size={12} class="text-textMuted" />
      <span>Reset Branch Here (keep changes)…</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void checkoutHere()}
    >
      <GitBranch size={12} class="text-textMuted" />
      <span>Check out commit</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={cherryPickHere}
    >
      <GitCommit size={12} class="text-textMuted" />
      <span>Cherry-pick onto current branch</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={cherryPickWithOriginHere}
    >
      <GitCommit size={12} class="text-textMuted" />
      <span>Cherry-pick with origin (-x)</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={revertHere}
    >
      <Undo2 size={12} class="text-textMuted" />
      <span>Revert this commit</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void bisectHere()}
    >
      <SearchCode size={12} class="text-textMuted" />
      <span>Start bisect from here…</span>
    </button>
    <div class="gp-menu-sep" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void editNoteHere()}
    >
      <StickyNote size={12} class="text-textMuted" />
      <span>Add or edit note…</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void removeNoteHere()}
    >
      <Trash2 size={12} class="text-textMuted" />
      <span>Remove note</span>
    </button>
    <div class="gp-menu-sep" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      disabled={!hasAuthor}
      onclick={filterByAuthor}
    >
      <Filter size={12} class="text-textMuted" />
      <span>Filter by this author</span>
    </button>
    <div class="gp-menu-sep" role="separator"></div>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      onclick={() => void exportArchiveHere()}
    >
      <Archive size={12} class="text-textMuted" />
      <span>Export archive…</span>
    </button>
  </div>
{/if}
