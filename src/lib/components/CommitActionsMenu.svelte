<script lang="ts">
  import {
    Copy,
    Filter,
    GitBranch,
    GitCommit,
    Plus,
    RotateCcw,
    Undo2,
  } from "@lucide/svelte";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { filterStore } from "../stores/filterStore";
  import { createBranchAt, resetKeepTo } from "../branches/commitActions";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";

  export interface CommitActionRow {
    id: string;
    summary: string;
    author_name: string;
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

  let menuEl = $state<HTMLDivElement | undefined>();

  const hasAuthor = $derived(row.author_name.trim().length > 0);

  const dismissal = $derived({
    anchor: { kind: "point" as const, x: anchor.x, y: anchor.y },
    estimate: { width: 220, height: 280 },
    dismiss: { pointer: "click" as const, escape: "none" as const },
    onDismiss: onClose,
  });

  function handleMenuKeydown(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    }
  }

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
    void repoStore.cherryPick([id]);
  }

  function revertHere() {
    const id = row.id;
    onClose();
    void repoStore.revertCommits([id]);
  }

  function filterByAuthor() {
    const author = row.author_name.trim();
    onClose();
    if (author) {
      filterStore.setSearch(`author:${author}`);
    }
  }

  $effect(() => {
    if (!open) return;
    const focusTimer = setTimeout(() => {
      menuEl?.querySelector<HTMLElement>('[role="menuitem"]:not([disabled])')?.focus();
    }, 0);
    return () => clearTimeout(focusTimer);
  });
</script>

{#if open}
  <div
    bind:this={menuEl}
    use:portal={"body"}
    use:popover={dismissal}
    out:popoverExit
    class="fixed min-w-48 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden shadow-float"
    style="z-index: {LAYERS.MENU};"
    role="menu"
    aria-orientation="vertical"
    tabindex="-1"
    onkeydown={handleMenuKeydown}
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
      onclick={revertHere}
    >
      <Undo2 size={12} class="text-textMuted" />
      <span>Revert this commit</span>
    </button>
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
  </div>
{/if}
