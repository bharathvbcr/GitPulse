<script lang="ts">
  /**
   * Preflight restore preview modal for an agent turn checkpoint.
   *
   * Runs `previewTurnCheckpointRestore` (strictly read-only, never creates op
   * snapshots) when opened so the user sees exact file impact, dirty-tree
   * conflicts, parked-operation blockers, and checkpoint omissions before
   * confirming a restore.
   */
  import { fade, scale } from "svelte/transition";
  import {
    AlertTriangle,
    FileText,
    OctagonAlert,
    RefreshCw,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { shortHash } from "../format";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { describeError } from "../ui/copy/describeFailure";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import {
    formatOmissionSummary,
    formatRelativeTurnTime,
    previewTurnCheckpointRestore,
    restoreTurnCheckpoint,
    type TurnCheckpointRestore,
    type TurnCheckpointRestorePreview,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";
  import {
    canConfirmRestore,
    deriveRestoreDialogPhase,
    displayBranchName,
    formatBranchSafetyCopy,
    formatParkedOpRemediation,
  } from "../diff/turnRestoreDialog";
  import Checkbox from "./Checkbox.svelte";

  interface Props {
    repoPath: string;
    checkpoint: TurnCheckpointSummary;
    onClose: () => void;
    onRestored: (result: TurnCheckpointRestore, checkpoint: TurnCheckpointSummary) => void;
  }

  let { repoPath, checkpoint, onClose, onRestored }: Props = $props();

  let loading = $state(true);
  let restoring = $state(false);
  let previewError = $state<string | null>(null);
  let restoreError = $state<string | null>(null);
  let preview = $state<TurnCheckpointRestorePreview | null>(null);
  let overwriteUncommitted = $state(false);

  let previewGuard: AsyncGuard | null = null;

  const dialogState = $derived({
    loading,
    restoring,
    error: previewError,
    preview,
    overwriteUncommitted,
  });
  const phase = $derived(deriveRestoreDialogPhase(dialogState));
  const confirmAllowed = $derived(canConfirmRestore(dialogState));
  const safetyCopy = $derived(preview ? formatBranchSafetyCopy(preview) : null);
  const omissionNotes = $derived(
    preview && preview.has_omissions ? formatOmissionSummary(preview.omissions) : [],
  );
  const subtitleBranch = $derived(displayBranchName(checkpoint.branch));

  async function loadPreview() {
    previewGuard?.cancel();
    const guard = createAsyncGuard();
    previewGuard = guard;
    loading = true;
    previewError = null;
    restoreError = null;
    overwriteUncommitted = false;
    try {
      const next = await previewTurnCheckpointRestore(repoPath, checkpoint.ref_name);
      if (guard.isLive()) {
        preview = next;
      }
    } catch (err) {
      if (guard.isLive()) {
        preview = null;
        previewError = describeError(err, "history");
      }
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  $effect(() => {
    void repoPath;
    void checkpoint.ref_name;
    void loadPreview();
    return () => {
      previewGuard?.cancel();
    };
  });

  function handleClose() {
    if (restoring) return;
    onClose();
  }

  async function confirmRestore() {
    if (!confirmAllowed || !preview) return;
    restoring = true;
    restoreError = null;
    try {
      const result = await restoreTurnCheckpoint(repoPath, checkpoint.ref_name, {
        force: preview.dirty && overwriteUncommitted,
      });
      onRestored(result, checkpoint);
    } catch (err) {
      restoreError = describeError(err, "history");
    } finally {
      restoring = false;
    }
  }
</script>

<div
  role="dialog"
  aria-modal="true"
  aria-labelledby="turn-restore-modal-title"
  tabindex="-1"
  onclick={(e) => e.target === e.currentTarget && handleClose()}
  onkeydown={(e) => {
    if (isDialogEscape(e)) {
      e.preventDefault();
      e.stopPropagation();
      handleClose();
    }
  }}
  in:fade={backdropFade()}
  out:fade={backdropFadeOut()}
  class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
  style="z-index: {LAYERS.MODAL}"
  data-testid="turn-restore-dialog"
>
  <div
    use:trapFocus
    in:scale={cardScale()}
    out:scale={cardScaleOut()}
    class="w-[540px] max-w-full gp-card shadow-float rounded-xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
  >
    <!-- Header -->
    <div class="px-4 pt-4 pb-2 flex items-start justify-between gap-3">
      <div class="min-w-0">
        <h2 id="turn-restore-modal-title" class="text-sm font-semibold text-textPrimary leading-snug">
          Restore turn checkpoint
        </h2>
        <p class="mt-0.5 font-mono text-micro text-textMuted truncate">
          {checkpoint.label || checkpoint.id}
          {#if formatRelativeTurnTime(checkpoint.created_at)}
            · {formatRelativeTurnTime(checkpoint.created_at)}
          {/if}
          {#if subtitleBranch}
            · branch {subtitleBranch}
          {/if}
          · {shortHash(checkpoint.commit)}
        </p>
      </div>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Close"
        disabled={restoring}
        onclick={handleClose}
      >
        <X size={14} />
      </button>
    </div>

    <!-- Body -->
    <div class="p-4 flex flex-col gap-3 max-h-[65vh] overflow-y-auto">
      {#if phase === "loading"}
        <div class="flex items-center gap-2 py-4 text-meta text-textMuted" data-testid="turn-restore-loading">
          <RefreshCw size={13} class="animate-spin shrink-0" />
          <span>Running preflight check on working tree and checkpoint…</span>
        </div>
      {:else if phase === "error" || !preview}
        <div class="gp-notice space-y-2" data-tone="danger" role="alert" data-testid="turn-restore-preview-error">
          <div>{previewError ?? "Couldn't inspect checkpoint restore impact."}</div>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadPreview()}>
            Try again
          </button>
        </div>
      {:else}
        {#if safetyCopy}
          <div class="flex items-center gap-2 text-micro text-textPrimary">
            <ShieldCheck size={14} class="text-ok shrink-0" />
            <span>
              {safetyCopy.prefix}<span class="font-mono text-accent">{safetyCopy.target}</span>{safetyCopy.suffix}
            </span>
          </div>
        {/if}

        {#if preview.parked_operation}
          <div
            class="rounded-lg border border-danger/35 bg-danger/10 p-3 flex flex-col gap-1"
            role="alert"
            data-testid="turn-restore-parked-alert"
          >
            <div class="flex items-center gap-1.5 text-danger text-meta font-semibold">
              <OctagonAlert size={14} class="shrink-0" />
              <span>Restore blocked: {preview.parked_operation} in progress</span>
            </div>
            <p class="pl-5 text-micro text-textPrimary leading-snug">
              {formatParkedOpRemediation(preview.parked_operation)}
            </p>
          </div>
        {/if}

        {#if preview.dirty}
          <div
            class="rounded-lg border border-warn/35 bg-warn/10 p-3 flex flex-col gap-2"
            data-testid="turn-restore-dirty-callout"
          >
            <div class="flex items-center gap-1.5 text-warn text-meta font-semibold">
              <AlertTriangle size={14} class="shrink-0" />
              <span>
                Uncommitted changes at risk ({preview.dirty_files.length}{preview.dirty_files_truncated ? "+" : ""}
                {preview.dirty_files.length === 1 && !preview.dirty_files_truncated ? "file" : "files"})
              </span>
            </div>
            <div class="flex flex-col gap-1 pl-5 max-h-36 overflow-y-auto">
              {#each preview.dirty_files as file (file.path)}
                <div class="flex items-center justify-between gap-2 font-mono text-micro">
                  <span class="text-textPrimary truncate" title={file.path}>{file.path}</span>
                  <span class="shrink-0 tabular-nums">
                    {#if file.additions !== null && file.deletions !== null}
                      <span class="text-ok">+{file.additions}</span>
                      <span class="text-danger ml-1.5">-{file.deletions}</span>
                    {:else}
                      <span class="text-textMuted">{file.status === "??" ? "untracked" : file.status.trim()}</span>
                    {/if}
                  </span>
                </div>
              {/each}
              {#if preview.dirty_files_truncated}
                <div class="text-micro text-textMuted">Additional uncommitted files omitted from list.</div>
              {/if}
            </div>
          </div>
        {/if}

        <div class="flex flex-col gap-1.5" data-testid="turn-restore-changed-files">
          <div class="text-meta font-semibold text-textPrimary">
            Files restored from checkpoint ({preview.changed_file_count}
            {preview.changed_file_count === 1 ? "file" : "files"})
          </div>
          {#if preview.changed_file_count === 0}
            <div class="rounded-lg bg-surface/60 border border-border px-3 py-2 text-micro text-textMuted">
              Working tree already matches this checkpoint.
            </div>
          {:else}
            <div class="rounded-lg bg-surface/60 border border-border/65 p-1 flex flex-col gap-0.5 max-h-40 overflow-y-auto">
              {#each preview.changed_files as path (path)}
                <div class="px-2 py-1 rounded font-mono text-micro text-textMuted flex items-center gap-1.5">
                  <FileText size={12} class="text-accent shrink-0" />
                  <span class="truncate" title={path}>{path}</span>
                </div>
              {/each}
              {#if preview.changed_files_truncated}
                <div class="px-2 py-1 text-micro text-textMuted">
                  Showing {preview.changed_files.length} of {preview.changed_file_count} files.
                </div>
              {/if}
            </div>
          {/if}
        </div>

        {#if omissionNotes.length > 0}
          <p class="text-micro text-textMuted leading-snug" data-testid="turn-restore-omissions">
            {omissionNotes.join(" · ")} from checkpoint.
          </p>
        {/if}

        {#if restoreError}
          <div class="gp-notice" data-tone="danger" role="alert" data-testid="turn-restore-exec-error">
            {restoreError}
          </div>
        {/if}
      {/if}
    </div>

    <!-- Footer -->
    <div class="px-4 py-3 bg-surface/60 flex items-center justify-between gap-3 flex-wrap">
      <div class="min-w-0">
        {#if preview?.dirty && !preview.parked_operation}
          <Checkbox
            label="Overwrite uncommitted changes"
            checked={overwriteUncommitted}
            disabled={restoring}
            testId="turn-restore-overwrite-checkbox"
            onchange={(next) => (overwriteUncommitted = next)}
          />
        {/if}
      </div>
      <div class="flex items-center gap-2 shrink-0">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={restoring}
          onclick={handleClose}
        >
          Cancel
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={!confirmAllowed}
          data-testid="turn-restore-confirm-btn"
          onclick={() => void confirmRestore()}
        >
          {restoring ? "Restoring…" : "Restore checkpoint"}
        </button>
      </div>
    </div>
  </div>
</div>
