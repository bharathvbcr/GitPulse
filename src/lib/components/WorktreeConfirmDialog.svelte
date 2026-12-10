<script lang="ts">
  import { tick } from "svelte";
  import { fade, scale } from "svelte/transition";
  import Checkbox from "./Checkbox.svelte";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale } from "../ui/transitions";
  import { MERGE_MODES } from "../branches/mergeSelection";
  import type { WorktreeInfo } from "../branches/types";

  export interface Props {
    kind: "remove" | "merge" | "fork";
    wt: WorktreeInfo;
    squash?: boolean;
    onSquashChange?: (next: boolean) => void;
    onCancel: () => void;
    onConfirm: () => void;
  }

  let {
    kind,
    wt,
    squash = false,
    onSquashChange,
    onCancel,
    onConfirm,
  }: Props = $props();

  let confirmSubmitEl: HTMLButtonElement | undefined = $state();

  const title = $derived(
    kind === "remove"
      ? "Remove worktree"
      : kind === "merge"
        ? "Merge and remove worktree"
        : "Fork worktree",
  );

  $effect(() => {
    void kind;
    void wt.path;
    void tick().then(() => {
      confirmSubmitEl?.focus();
    });
  });

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      onCancel();
    }
  }

  function submit(event?: SubmitEvent) {
    event?.preventDefault();
    onConfirm();
  }
</script>

<div
  use:portal={"body"}
  role="dialog"
  aria-modal="true"
  aria-label={title}
  data-testid="worktree-confirm-dialog"
  tabindex="-1"
  onclick={(e) => e.target === e.currentTarget && onCancel()}
  onkeydown={handleKeydown}
  in:fade={backdropFade()}
  out:fade={backdropFadeOut()}
  class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
  style="z-index: {LAYERS.PROMPT};"
>
  <div
    use:trapFocus={{ autofocus: false }}
    in:scale={cardScale()}
    class="w-full max-w-md gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
  >
    <div class="p-4 gp-section-edge flex items-center justify-between">
      <span class="text-sm font-semibold text-textPrimary">{title}</span>
    </div>

    <form class="p-4 space-y-3" onsubmit={submit}>
      {#if kind === "remove"}
        <p class="text-textMuted leading-relaxed wrap-break-word">
          {#if typeof wt.dirty_files === "number" && wt.dirty_files > 0}
            Remove <span class="font-mono text-textPrimary">{wt.name}</span> and permanently discard <span class="font-semibold text-danger">{wt.dirty_files} changed {wt.dirty_files === 1 ? "file" : "files"}</span>?
          {:else if wt.dirty_files === null || wt.dirty_files === undefined}
            <span class="font-mono text-textPrimary">{wt.name}</span> was not scanned for uncommitted changes. Try a clean remove without force?
          {:else}
            Remove worktree <span class="font-mono text-textPrimary">{wt.name}</span>? Its working directory will be deleted.
          {/if}
        </p>
      {:else if kind === "merge"}
        <p class="text-textMuted leading-relaxed wrap-break-word">
          Merge <span class="font-mono text-textPrimary">{wt.branch ?? wt.name}</span> into the default branch and remove this worktree?
        </p>
        <Checkbox
          label="Squash into one commit"
          description={MERGE_MODES.find((mode) => mode.mode === "squash")?.detail ?? ""}
          checked={squash}
          onchange={(next) => onSquashChange?.(next)}
        />
      {:else}
        <p class="text-textMuted leading-relaxed wrap-break-word" data-testid="worktree-fork-confirm">
          Fork <span class="font-mono text-textPrimary">{wt.branch ?? wt.name}</span> (HEAD, uncommitted changes, and saved Claude conversation) into a new worktree?
        </p>
      {/if}

      <div class="flex justify-end gap-2 pt-1">
        <button
          type="button"
          onclick={onCancel}
          class="gp-btn"
          data-testid="worktree-confirm-cancel"
        >
          Cancel
        </button>
        <button
          bind:this={confirmSubmitEl}
          type="submit"
          class={kind === "remove" || kind === "merge" ? "gp-btn-danger" : "gp-btn-primary"}
          data-testid="worktree-confirm-submit"
        >
          {#if kind === "remove"}
            {typeof wt.dirty_files === "number" && wt.dirty_files > 0 ? "Discard & remove" : "Remove"}
          {:else if kind === "merge"}
            Merge & remove
          {:else}
            Fork
          {/if}
        </button>
      </div>
    </form>
  </div>
</div>
