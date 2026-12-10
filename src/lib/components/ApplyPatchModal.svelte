<script lang="ts">
  import { AlertTriangle, CheckCircle2, FileDiff, Loader2, X } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import Checkbox from "./Checkbox.svelte";
  import { backdropFade, backdropFadeOut, cardScale } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { formatError } from "../ui/formatError";
  import {
    applyPatchModal,
    closeApplyPatchDialog,
  } from "../patches/applyPatchModalStore";
  import {
    checkPatchSession,
    type PatchApplyMode,
    type PatchDryRunReport,
  } from "../patches/patchActions";

  let modal = $derived($applyPatchModal);
  let selectedMode = $state<PatchApplyMode>("working_tree");
  let threeWay = $state(false);
  let dryRun = $state<PatchDryRunReport | null>(null);
  let checking = $state(false);
  let applying = $state(false);
  let checkError = $state<string | null>(null);

  $effect(() => {
    if (!modal) {
      checking = false;
      applying = false;
      checkError = null;
      dryRun = null;
      return;
    }
    selectedMode = modal.summary.default_mode;
    threeWay = modal.summary.default_mode === "mailbox";
    dryRun = {
      files_changed: modal.summary.files_changed,
      additions: modal.summary.additions,
      deletions: modal.summary.deletions,
      clean: modal.summary.clean,
      warnings: modal.summary.warnings,
    };
    checkError = null;
  });

  function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function selectMode(nextMode: PatchApplyMode) {
    if (!modal || applying || nextMode === selectedMode) return;
    selectedMode = nextMode;
    if (nextMode === "mailbox") {
      threeWay = true;
    }
    const current = modal;
    checking = true;
    checkError = null;
    try {
      const report = await checkPatchSession(
        current.repoPath,
        current.summary.session_token,
        nextMode,
      );
      if ($applyPatchModal?.summary.session_token === current.summary.session_token) {
        dryRun = report;
      }
    } catch (error: unknown) {
      checkError = formatError(error);
    } finally {
      checking = false;
    }
  }

  function handleCancel() {
    if (applying) return;
    closeApplyPatchDialog(modal?.summary.session_token);
  }

  async function handleConfirm(event?: SubmitEvent) {
    event?.preventDefault();
    if (!modal || applying) return;
    const current = modal;
    applying = true;
    try {
      const outcome = await repoStore.applyPatchSession(
        current.summary.session_token,
        selectedMode,
        selectedMode === "mailbox" ? true : threeWay,
        current.target,
      );
      if (outcome.ok) {
        const detail = outcome.output;
        closeApplyPatchDialog();
        if (detail?.conflicted) {
          toastStore.warning(detail.summary);
        } else {
          toastStore.success(detail?.summary ?? "Applied patch successfully.");
        }
      } else if (outcome.error && !outcome.surfaced) {
        toastStore.error(outcome.error);
      }
    } finally {
      applying = false;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      handleCancel();
    }
  }

  const MODES: readonly {
    id: PatchApplyMode;
    label: string;
    detail: string;
  }[] = [
    {
      id: "working_tree",
      label: "Working tree",
      detail: "Apply changes to files on disk without staging (`git apply`).",
    },
    {
      id: "index",
      label: "Index",
      detail: "Apply changes directly to the staging area (`git apply --cached`).",
    },
    {
      id: "mailbox",
      label: "Commit series (git am)",
      detail: "Create commits with preserved author metadata (`git am --3way`).",
    },
  ];
</script>

{#if modal && dryRun}
  <div
    role="dialog"
    aria-modal="true"
    aria-label="Apply patch"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && handleCancel()}
    onkeydown={handleKeydown}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.PROMPT}"
  >
    <div
      use:trapFocus={{ autofocus: false }}
      in:scale={cardScale()}
      class="w-full max-w-lg gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-4 py-3 gp-section-edge flex items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <FileDiff size={15} class="text-accent shrink-0" />
          <span class="text-sm font-semibold text-textPrimary truncate">
            {selectedMode === "mailbox" ? "Apply mailbox series" : "Apply patch file"}
          </span>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          onclick={handleCancel}
          disabled={applying}
          aria-label="Close"
        >
          <X size={14} />
        </button>
      </div>

      <form class="p-4 space-y-3" onsubmit={handleConfirm}>
        <!-- File & Dry-run summary -->
        <div class="rounded-lg border border-border bg-surface/60 px-3 py-2.5 space-y-1.5">
          <div class="flex items-center justify-between gap-2">
            <span class="font-mono text-textPrimary truncate" title={modal.summary.file_name}>
              {modal.summary.file_name}
            </span>
            <span class="text-micro font-mono text-textMuted shrink-0">
              {formatBytes(modal.summary.byte_size)}
            </span>
          </div>

          <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono">
            <span class="text-textMuted">
              {dryRun.files_changed} {dryRun.files_changed === 1 ? "file" : "files"} ·
              <span class="text-ok">+{dryRun.additions}</span>
              <span class="mx-0.5">/</span>
              <span class="text-danger">−{dryRun.deletions}</span>
            </span>

            {#if checking}
              <span class="inline-flex items-center gap-1 text-textMuted">
                <Loader2 size={11} class="animate-spin" /> Checking…
              </span>
            {:else if dryRun.clean}
              <span class="inline-flex items-center gap-1 text-ok">
                <CheckCircle2 size={11} /> Clean dry-run
              </span>
            {:else}
              <span class="inline-flex items-center gap-1 text-warn">
                <AlertTriangle size={11} /> Conflicts or warnings
              </span>
            {/if}
          </div>

          {#if checkError}
            <p role="alert" class="text-micro text-danger pt-1">{checkError}</p>
          {:else if dryRun.warnings.length > 0}
            <div class="mt-1.5 rounded border border-warn/35 bg-warn/10 px-2 py-1.5 space-y-0.5 text-micro font-mono text-warn max-h-28 overflow-auto">
              {#each dryRun.warnings as warning}
                <div class="break-words">{warning}</div>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Target mode selector -->
        <fieldset class="space-y-1.5" disabled={applying}>
          <legend class="gp-label">
            Target
          </legend>
          <div class="space-y-1.5">
            {#each MODES as option}
              <label
                class="flex items-start gap-2.5 rounded-lg border px-3 py-2 cursor-pointer transition-colors {selectedMode === option.id ? 'border-accent bg-accent/10' : 'border-border hover:bg-surfaceHover'}"
              >
                <input
                  type="radio"
                  name="patch-apply-mode"
                  value={option.id}
                  checked={selectedMode === option.id}
                  onchange={() => void selectMode(option.id)}
                  class="mt-0.5 accent-accent"
                />
                <span class="min-w-0">
                  <span class="block font-medium text-textPrimary">{option.label}</span>
                  <span class="block text-micro text-textMuted">{option.detail}</span>
                </span>
              </label>
            {/each}
          </div>
        </fieldset>

        {#if selectedMode !== "mailbox"}
          <Checkbox
            label="Fall back to 3-way merge (--3way)"
            description="Run a 3-way merge when hunks do not apply cleanly."
            checked={threeWay}
            disabled={applying}
            onchange={(next) => (threeWay = next)}
          />
        {/if}

        <div class="flex justify-end gap-2 pt-1">
          <button
            type="button"
            onclick={handleCancel}
            disabled={applying}
            class="gp-btn"
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={applying || checking}
            class="gp-btn-primary inline-flex items-center gap-1.5"
          >
            {#if applying}
              <Loader2 size={12} class="animate-spin" />
              Applying…
            {:else if selectedMode === "mailbox"}
              Apply series
            {:else}
              Apply patch
            {/if}
          </button>
        </div>
      </form>
    </div>
  </div>
{/if}
