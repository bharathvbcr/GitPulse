<script lang="ts">
  import { untrack } from "svelte";
  import { AlertCircle, RotateCcw } from "@lucide/svelte";
  import { popover, popoverExit, restoreFocusTo } from "../ui/popover";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { repoStore } from "../stores/repoStore";
  import { graphStore } from "../stores/graphStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { hostPlatform } from "../stores/platformStore";
  import { toastStore } from "../stores/toastStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { shortHash } from "../format";
  import {
    EMPTY_REPO_OP_UNDO_STATE,
    diffRefStatus,
    latestRestorableSnapshot,
    opUndoStore,
  } from "../ops/opUndoStore";
  import Checkbox from "./Checkbox.svelte";

  let triggerEl: HTMLButtonElement | undefined = $state();
  let confirmDirty = $state(false);

  const repoPath = $derived($repoStore.currentPath ?? "");
  const onRepository = $derived($interfaceStore.globalSurface === "repository");
  const repoState = $derived(
    repoPath
      ? ($opUndoStore.byRepo[repoPath] ?? EMPTY_REPO_OP_UNDO_STATE)
      : EMPTY_REPO_OP_UNDO_STATE,
  );
  const latestSnapshot = $derived(latestRestorableSnapshot(repoState.entries));
  const isOpen = $derived(
    $opUndoStore.reviewOpen && $opUndoStore.reviewRepoPath === repoPath && Boolean(repoPath),
  );
  const isMac = $derived($hostPlatform.os === "macos");
  const shortcut = $derived(shortcutTextLabel("⌘Z", $hostPlatform.os));
  const disabled = $derived(!repoPath || !latestSnapshot || repoState.undoing);

  const tooltip = $derived.by(() => {
    if (latestSnapshot) return `Undo ${latestSnapshot.command} (${shortcut})`;
    if (!isMac) return "No restorable Git snapshots on this host — open Reflog from the command palette";
    return "No restorable Git snapshots yet";
  });

  const ariaLabel = $derived(
    latestSnapshot ? `Undo ${latestSnapshot.command}` : "Undo last Git operation",
  );

  // Load snapshots when switching repositories on the repository surface.
  let loadedForRepo: string | null = null;
  $effect(() => {
    const repo = repoPath;
    const active = onRepository;
    untrack(() => {
      if (!repo || !active) return;
      if (loadedForRepo === repo) return;
      loadedForRepo = repo;
      void opUndoStore.load(repo);
    });
  });

  // Refresh snapshots when HEAD moves in the active repository.
  let seenHead: { repo: string | null; head: string | null } | null = null;
  $effect(() => {
    const repo = repoPath || null;
    const head = $graphStore.headId;
    untrack(() => {
      const prev = seenHead;
      seenHead = { repo, head };
      if (prev && prev.repo === repo && prev.head && head && prev.head !== head && repo) {
        void opUndoStore.load(repo);
      }
    });
  });

  // Refresh snapshots after Git mutations finish for the active repository.
  const mutationActivity = repoStore.mutationActivity;
  let wasMutating = false;
  $effect(() => {
    const repo = repoPath;
    const activeCount = repo ? ($mutationActivity[repo]?.length ?? 0) : 0;
    untrack(() => {
      if (wasMutating && activeCount === 0 && repo) {
        void opUndoStore.load(repo);
      }
      wasMutating = activeCount > 0;
    });
  });

  const popoverConfig = $derived({
    anchor: {
      kind: "element" as const,
      element: triggerEl,
      gap: 6,
      place: "below" as const,
      align: "end" as const,
    },
    dismiss: {
      inside: "[data-op-undo-popover], [data-op-undo-trigger]",
      escape: "capture" as const,
      resize: true,
    },
    onDismiss: (reason: string) => {
      closePopover();
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  function togglePopover() {
    if (!repoPath) return;
    if (isOpen) {
      closePopover();
      return;
    }
    confirmDirty = false;
    opUndoStore.openReview(repoPath);
  }

  function closePopover() {
    confirmDirty = false;
    if (repoPath) opUndoStore.clearUndoFeedback(repoPath);
    opUndoStore.closeReview();
  }

  function openReflog() {
    closePopover();
    interfaceStore.setGlobalSurface("repository");
    repoStore.setActiveTab("history", "graph");
    repoStore.setHistoryList("moves");
  }

  async function confirmUndo() {
    if (!repoPath || !latestSnapshot || repoState.undoing) return;
    const res = await opUndoStore.undo(repoPath, latestSnapshot, confirmDirty);
    if ($repoStore.currentPath !== repoPath) return;
    if (res.ok) {
      confirmDirty = false;
      opUndoStore.closeReview();
      toastStore.success(res.message);
      await repoStore.refresh(repoPath);
    }
  }
</script>

<button
  bind:this={triggerEl}
  type="button"
  class="gp-icon-btn shrink-0"
  data-testid="viewbar-undo"
  data-op-undo-trigger
  aria-label={ariaLabel}
  aria-expanded={isOpen}
  aria-haspopup="dialog"
  title={tooltip}
  {disabled}
  onclick={togglePopover}
>
  <RotateCcw size={14} aria-hidden="true" />
</button>

{#if isOpen}
  <div
    use:portal={"body"}
    use:popover={popoverConfig}
    out:popoverExit
    data-op-undo-popover
    data-testid="viewbar-undo-popover"
    class="fixed gp-menu gp-pop w-96 max-w-[calc(100vw-24px)] shadow-float text-xs"
    style="z-index: {LAYERS.MENU}"
    role="dialog"
    aria-label={latestSnapshot ? `Review undo for snapshot #${latestSnapshot.seq}` : "Review Git undo"}
  >
    <div class="flex flex-col gap-2.5 p-3">
      {#if latestSnapshot}
        <div class="flex items-start gap-2">
          <div class="min-w-0 flex-1">
            <div class="text-textPrimary font-medium truncate">
              Review undo · Snapshot #{latestSnapshot.seq}
              <span class="ml-1 font-mono text-textMuted">{latestSnapshot.op_ref}</span>
            </div>
            <div class="text-textMuted font-mono truncate">{latestSnapshot.command}</div>
            {#if latestSnapshot.stash_oid}
              <div class="text-meta text-textMuted mt-0.5">
                Pre-op worktree stash preserved at <span class="font-mono">{shortHash(latestSnapshot.stash_oid, 8)}</span>
              </div>
            {/if}
          </div>
        </div>

        {#if repoState.undoError}
          <div class="gp-notice" data-tone="unknown" role="alert">
            <AlertCircle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
            <span class="min-w-0 flex-1 break-words">{repoState.undoError}</span>
          </div>
        {/if}

        {#if latestSnapshot.refs.length === 0}
          <div class="text-meta text-textMuted">No branch or tag references were recorded in this snapshot.</div>
        {:else}
          <div class="max-h-40 overflow-auto flex flex-col gap-1">
            {#each latestSnapshot.refs as refEntry (refEntry.refname)}
              {@const status = diffRefStatus(refEntry)}
              <div class="flex items-center gap-2 text-meta font-mono">
                <span class="min-w-0 flex-1 truncate text-textPrimary">{refEntry.refname}</span>
                <span class="shrink-0 text-textMuted">{refEntry.current_oid ? shortHash(refEntry.current_oid, 8) : "deleted"}</span>
                <span class="shrink-0 text-textMuted">→</span>
                <span class="shrink-0 text-textPrimary">{shortHash(refEntry.oid, 8)}</span>
                <span class="gp-chip font-sans shrink-0" data-tone={status === "unchanged" ? "neutral" : "warn"}>{status}</span>
              </div>
            {/each}
          </div>
        {/if}

        <Checkbox
          checked={confirmDirty}
          disabled={repoState.undoing}
          onchange={(next) => {
            confirmDirty = next;
          }}
          label="Confirm dirty working tree overwrite if checked-out HEAD moves"
        />

        <div class="flex items-center justify-between gap-2 pt-1">
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={openReflog} disabled={repoState.undoing}>
            Open Reflog
          </button>
          <div class="flex items-center gap-1.5">
            <button type="button" class="gp-btn" data-size="sm" onclick={closePopover} disabled={repoState.undoing}>
              Cancel
            </button>
            <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={confirmUndo} disabled={repoState.undoing}>
              {repoState.undoing ? "Restoring…" : "Confirm undo"}
            </button>
          </div>
        </div>
      {:else}
        <div class="text-textPrimary font-medium">No restorable snapshots</div>
        <div class="text-meta text-textMuted">
          {isMac
            ? "No recent Git operations have changed references to restore."
            : "Pre-operation undo snapshots are not available on this host. Use Reflog to inspect HEAD moves."}
        </div>
        <div class="flex items-center justify-end gap-1.5 pt-1">
          <button type="button" class="gp-btn" data-size="sm" onclick={closePopover}>Close</button>
          <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={openReflog}>Open Reflog</button>
        </div>
      {/if}
    </div>
  </div>
{/if}
