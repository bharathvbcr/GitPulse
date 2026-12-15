<script lang="ts">
  /**
   * Two-mode confirmation dialog for rewinding a Mavi turn:
   *  - Restore files only: restores the worktree to the turn's checkpoint while keeping the live agent running.
   *  - Restore files and rewind chat: restores the worktree, stops the active agent, records a rewind boundary,
   *    and starts a fresh replacement session seeded with a compact handoff up to the target turn.
   */
  import { untrack } from "svelte";
  import { History, LoaderCircle } from "@lucide/svelte";
  import Dialog from "../Dialog.svelte";
  import Checkbox from "../Checkbox.svelte";
  import { listPostCheckpointUntracked } from "../../diff/turnCheckpoints";

  let {
    open = $bindable(false),
    turn,
    repoPath,
    checkpointRef,
    onConfirm,
    onclose,
  }: {
    open?: boolean;
    turn: number;
    repoPath: string | null;
    checkpointRef: string | null;
    onConfirm: (options: {
      turn: number;
      mode: "files_only" | "files_and_chat";
      removeUntracked: string[];
    }) => Promise<void>;
    onclose?: () => void;
  } = $props();

  let mode = $state<"files_only" | "files_and_chat">("files_and_chat");
  let removeUntracked = $state(false);
  let untrackedFiles = $state<string[]>([]);
  let loadingUntracked = $state(false);
  let submitting = $state(false);
  let errorMsg = $state<string | null>(null);

  $effect(() => {
    if (!open) return;
    const targetRepo = repoPath;
    const targetRef = checkpointRef;
    untrack(() => {
      mode = "files_and_chat";
      removeUntracked = false;
      errorMsg = null;
      submitting = false;
      untrackedFiles = [];
    });
    if (!targetRepo || !targetRef) return;
    let cancelled = false;
    loadingUntracked = true;
    void listPostCheckpointUntracked(targetRepo, targetRef)
      .then((files) => {
        if (!cancelled) untrackedFiles = files;
      })
      .catch(() => {
        if (!cancelled) untrackedFiles = [];
      })
      .finally(() => {
        if (!cancelled) loadingUntracked = false;
      });
    return () => {
      cancelled = true;
    };
  });

  function cancel() {
    if (submitting) return;
    open = false;
    onclose?.();
  }

  async function submit() {
    if (submitting) return;
    submitting = true;
    errorMsg = null;
    try {
      await onConfirm({
        turn,
        mode,
        removeUntracked: removeUntracked ? [...untrackedFiles] : [],
      });
      open = false;
      onclose?.();
    } catch (e) {
      errorMsg = e instanceof Error ? e.message : String(e);
    } finally {
      submitting = false;
    }
  }
</script>

<Dialog bind:open size="md" title={`Rewind to Turn ${turn}`} {onclose}>
  <div class="flex flex-col gap-3" data-testid="mavi-rewind-dialog">
    <div class="flex flex-col gap-2" role="radiogroup" aria-label="Rewind mode">
      <button
        type="button"
        role="radio"
        aria-checked={mode === "files_only"}
        data-testid="mavi-rewind-mode-files-only"
        class="mavi-rewind-option flex items-start gap-3 text-left rounded-xl px-3.5 py-3 transition-colors"
        class:mavi-rewind-option-active={mode === "files_only"}
        disabled={submitting}
        onclick={() => (mode = "files_only")}
      >
        <span class="mavi-rewind-radio rounded-full mt-0.5 shrink-0" class:mavi-rewind-radio-active={mode === "files_only"} aria-hidden="true">
          {#if mode === "files_only"}
            <span class="mavi-rewind-radio-dot rounded-full"></span>
          {/if}
        </span>
        <span class="flex flex-col gap-0.5 min-w-0">
          <span class="text-xs font-medium text-textPrimary">Restore files only</span>
          <span class="text-micro text-textMuted">keeps the live agent conversation</span>
        </span>
      </button>

      <button
        type="button"
        role="radio"
        aria-checked={mode === "files_and_chat"}
        data-testid="mavi-rewind-mode-files-and-chat"
        class="mavi-rewind-option flex items-start gap-3 text-left rounded-xl px-3.5 py-3 transition-colors"
        class:mavi-rewind-option-active={mode === "files_and_chat"}
        disabled={submitting}
        onclick={() => (mode = "files_and_chat")}
      >
        <span class="mavi-rewind-radio rounded-full mt-0.5 shrink-0" class:mavi-rewind-radio-active={mode === "files_and_chat"} aria-hidden="true">
          {#if mode === "files_and_chat"}
            <span class="mavi-rewind-radio-dot rounded-full"></span>
          {/if}
        </span>
        <span class="flex flex-col gap-0.5 min-w-0">
          <span class="text-xs font-medium text-textPrimary">Restore files and rewind chat</span>
          <span class="text-micro text-textMuted">starts a fresh session from Turn {turn}</span>
        </span>
      </button>
    </div>

    {#if loadingUntracked}
      <div class="flex items-center gap-1.5 text-micro text-textMuted px-1">
        <LoaderCircle size={11} class="animate-spin shrink-0" aria-hidden="true" />
        <span>Checking untracked files created after Turn {turn}…</span>
      </div>
    {:else if untrackedFiles.length > 0}
      <div class="mavi-rewind-untracked rounded-xl bg-background/50 px-3 py-2.5 flex flex-col gap-1.5">
        <Checkbox
          label={`Remove ${untrackedFiles.length} untracked ${untrackedFiles.length === 1 ? "file" : "files"} created after Turn ${turn}`}
          description="Protected paths (.env*, .devcouncil/, .devmap/, ignored build outputs) are never removed."
          checked={removeUntracked}
          disabled={submitting}
          onchange={(next) => (removeUntracked = next)}
        />
        {#if removeUntracked}
          <ul class="pl-6 text-micro font-mono text-textMuted flex flex-col gap-0.5 max-h-24 overflow-y-auto">
            {#each untrackedFiles.slice(0, 8) as file (file)}
              <li class="truncate">{file}</li>
            {/each}
            {#if untrackedFiles.length > 8}
              <li class="text-textMuted/80">+{untrackedFiles.length - 8} more</li>
            {/if}
          </ul>
        {/if}
      </div>
    {/if}

    {#if errorMsg}
      <p class="gp-notice text-meta mx-0" data-tone="danger" role="alert">{errorMsg}</p>
    {/if}
  </div>

  {#snippet footer()}
    <button type="button" class="gp-btn" data-variant="ghost" disabled={submitting} onclick={cancel}>Cancel</button>
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-testid="mavi-rewind-confirm"
      disabled={submitting || !checkpointRef}
      onclick={() => void submit()}
    >
      {#if submitting}
        <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
        <span>Rewinding…</span>
      {:else}
        <History size={12} aria-hidden="true" />
        <span>Rewind</span>
      {/if}
    </button>
  {/snippet}
</Dialog>

<style>
  .mavi-rewind-option {
    background: rgb(var(--c-surface) / 0.55);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-rewind-option:hover:not(:disabled) {
    background: rgb(var(--c-surface-hover) / 0.65);
  }
  .mavi-rewind-option-active {
    background: rgb(var(--c-accent) / 0.08);
    border-color: rgb(var(--c-accent) / 0.65);
  }
  .mavi-rewind-untracked {
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-rewind-radio {
    width: 16px;
    height: 16px;
    border: 1.5px solid var(--gp-edge);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: transparent;
  }
  .mavi-rewind-radio-active {
    border-color: rgb(var(--c-accent));
  }
  .mavi-rewind-radio-dot {
    width: 8px;
    height: 8px;
    background: rgb(var(--c-accent));
  }
</style>
