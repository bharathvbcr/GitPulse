<script lang="ts">
  import { CheckCircle2, RotateCcw, ShieldAlert, X } from "@lucide/svelte";
  import { shortHash } from "../format";
  import {
    formatOmissionSummary,
    formatRelativeTurnTime,
    totalOmittedFiles,
    type TurnCheckpointDiff,
    type TurnCheckpointRestorePreview,
    type TurnCheckpointSummary,
  } from "../diff/turnCheckpoints";

  export interface RestoreNotice {
    opSnapshotSeq: number;
    checkpointRef: string;
    commit: string;
    forced: boolean;
  }

  interface Props {
    turn: TurnCheckpointSummary;
    hasPreviousTurn: boolean;
    comparePrevious: boolean;
    diffData: TurnCheckpointDiff | null;
    reviewOpen: boolean;
    preview: TurnCheckpointRestorePreview | null;
    previewLoading: boolean;
    previewError: string | null;
    restoring: boolean;
    restoreError: string | null;
    restoreNotice: RestoreNotice | null;
    onCompareModeChange: (comparePrevious: boolean) => void;
    onOpenRestoreReview: () => void;
    onCancelRestoreReview: () => void;
    onRetryPreview: () => void;
    onConfirmRestore: () => void;
    onDismissNotice: () => void;
    onClose: () => void;
  }

  let {
    turn,
    hasPreviousTurn,
    comparePrevious,
    diffData,
    reviewOpen,
    preview,
    previewLoading,
    previewError,
    restoring,
    restoreError,
    restoreNotice,
    onCompareModeChange,
    onOpenRestoreReview,
    onCancelRestoreReview,
    onRetryPreview,
    onConfirmRestore,
    onDismissNotice,
    onClose,
  }: Props = $props();

  const omissionNotes = $derived(formatOmissionSummary(turn.omissions));
  const hasOmissions = $derived(totalOmittedFiles(turn.omissions) > 0 || Boolean(turn.omissions.wholesale));
</script>

<div class="shrink-0 font-sans" data-testid="turn-checkpoint-inspector">
  <!-- Top Checkpoint Inspector Header Bar -->
  <div class="px-4 py-2.5 border-b border-edge bg-surface/60 flex flex-wrap items-center justify-between gap-3">
    <div class="min-w-0">
      <div class="flex items-center gap-2 min-w-0">
        <h2 class="text-sm font-semibold text-textPrimary truncate">
          {turn.label || turn.id}
        </h2>
        <span class="gp-chip shrink-0 font-mono text-micro" data-tone="neutral">
          {#if diffData}
            {shortHash(diffData.base_commit)} → {shortHash(diffData.commit)}
          {:else}
            {shortHash(turn.commit)}
          {/if}
        </span>
      </div>
      <p class="text-micro text-textMuted mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5">
        <span>{formatRelativeTurnTime(turn.created_at)}</span>
        {#if turn.branch}
          <span>·</span>
          <span class="font-mono">{turn.branch}</span>
        {/if}
        <span>·</span>
        <span>{turn.files} {turn.files === 1 ? "file" : "files"}</span>
        <span>·</span>
        <span class="font-mono font-medium" title={turn.stats_complete ? undefined : "Stats truncated at capture limit"}>
          {#if !turn.stats_complete}~{/if}<span class="text-ok">+{turn.additions}</span>
          <span class="text-danger ml-0.5">−{turn.deletions}</span>
        </span>
        {#if turn.session_id}
          <span>·</span>
          <span class="font-mono opacity-80" title="Session {turn.session_id}">
            session {turn.session_id.slice(0, 8)}
          </span>
        {/if}
      </p>
    </div>

    <div class="flex items-center gap-2 shrink-0 flex-wrap">
      {#if hasPreviousTurn && turn.parent !== null}
        <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="Checkpoint diff base">
          <button
            type="button"
            class="gp-seg-btn px-2.5! py-1! text-micro"
            aria-pressed={comparePrevious}
            data-active={comparePrevious ? "true" : "false"}
            onclick={() => onCompareModeChange(true)}
          >
            Previous turn
          </button>
          <button
            type="button"
            class="gp-seg-btn px-2.5! py-1! text-micro"
            aria-pressed={!comparePrevious}
            data-active={!comparePrevious ? "true" : "false"}
            onclick={() => onCompareModeChange(false)}
          >
            Since HEAD
          </button>
        </div>
      {/if}

      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={restoring}
        data-testid="restore-turn-checkpoint-btn"
        onclick={onOpenRestoreReview}
      >
        <RotateCcw size={12} />
        <span>Restore to this turn</span>
      </button>

      <button
        type="button"
        class="gp-icon-btn text-textMuted hover:text-textPrimary"
        aria-label="Close checkpoint inspector"
        title="Exit checkpoint inspector (Esc)"
        onclick={onClose}
      >
        <X size={14} />
      </button>
    </div>
  </div>

  <!-- Restore success banner -->
  {#if restoreNotice}
    <div
      class="mx-4 mt-2.5 rounded-lg border border-ok/40 bg-ok/10 px-3.5 py-2 flex items-center justify-between gap-3 text-micro"
      role="status"
      data-testid="turn-restore-success-banner"
    >
      <div class="flex items-center gap-2 text-textPrimary min-w-0">
        <CheckCircle2 size={14} class="text-ok shrink-0" />
        <span class="truncate">
          Restored working tree to <strong>{turn.label || shortHash(restoreNotice.commit)}</strong>.
          Pre-restore undo snapshot <code class="font-mono">#{restoreNotice.opSnapshotSeq}</code> saved.
        </span>
      </div>
      <button
        type="button"
        class="gp-icon-btn text-textMuted hover:text-textPrimary shrink-0"
        aria-label="Dismiss restore notice"
        onclick={onDismissNotice}
      >
        <X size={12} />
      </button>
    </div>
  {/if}

  <!-- Two-Column Pre-Restore Review Panel -->
  {#if reviewOpen}
    <div
      class="mx-4 mt-2.5 mb-2 rounded-lg border border-warn/50 bg-warn/10 px-4 py-3 space-y-2"
      role="region"
      aria-label="Pre-restore review"
      data-testid="pre-restore-review-panel"
    >
      <div class="flex items-center gap-2">
        <span class="w-2 h-2 rounded-full bg-warn shrink-0" aria-hidden="true"></span>
        <span class="text-meta font-semibold text-textPrimary">Pre-restore review</span>
      </div>

      {#if previewLoading}
        <div class="text-micro text-textMuted">Checking working tree and repository state…</div>
      {:else if previewError}
        <div class="flex flex-wrap items-center justify-between gap-2 text-micro">
          <span class="text-danger">{previewError}</span>
          <div class="flex items-center gap-2">
            <button type="button" class="gp-btn" data-size="sm" onclick={onRetryPreview}>Try again</button>
            <button type="button" class="gp-btn" data-size="sm" onclick={onCancelRestoreReview}>Cancel</button>
          </div>
        </div>
      {:else if preview}
        <div class="grid grid-cols-1 md:grid-cols-2 gap-3 items-center text-micro">
          <!-- Left column: Worktree & Safety -->
          <div class="space-y-1 text-textPrimary">
            <p>
              <span class="font-semibold">Worktree:</span>
              {#if preview.parked_operation}
                <span class="text-danger font-medium">
                  Blocked — a {preview.parked_operation} is in progress. Finish or abort it first.
                </span>
              {:else if preview.dirty}
                {preview.dirty_file_count} uncommitted {preview.dirty_file_count === 1 ? "file" : "files"} will be overwritten
              {:else}
                Clean — no uncommitted edits will be overwritten
              {/if}
            </p>
            <p>
              <span class="font-semibold">Safety:</span>
              Pre-restore undo snapshot saved automatically
            </p>
          </div>

          <!-- Right column: Omissions & Actions -->
          <div class="flex flex-col sm:flex-row sm:items-center sm:justify-end gap-3">
            <p class="text-textPrimary">
              <span class="font-semibold">Omissions:</span>
              {#if hasOmissions}
                {omissionNotes.join(", ")} and left untouched
              {:else}
                None — all captured files will be restored
              {/if}
            </p>
            <div class="flex items-center gap-2 shrink-0">
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={!preview.can_restore || restoring}
                data-testid="confirm-turn-restore-btn"
                onclick={onConfirmRestore}
              >
                {#if restoring}
                  Restoring…
                {:else if preview.dirty}
                  Overwrite and restore
                {:else}
                  Restore checkpoint
                {/if}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={restoring}
                onclick={onCancelRestoreReview}
              >
                Cancel
              </button>
            </div>
          </div>
        </div>

        {#if restoreError}
          <div class="gp-notice text-micro mt-2" data-tone="danger" role="alert">
            {restoreError}
          </div>
        {/if}
      {/if}
    </div>
  {/if}

  <!-- Compact omission / redaction / truncation disclosure strip -->
  {#if (!reviewOpen && hasOmissions) || diffData?.redacted || diffData?.truncated}
    <div
      class="px-4 py-1.5 border-b border-edge bg-warn/5 flex flex-wrap items-center gap-x-3 gap-y-1 text-micro text-textMuted"
      data-testid="turn-omission-strip"
    >
      {#if !reviewOpen && hasOmissions}
        <span class="inline-flex items-center gap-1 text-textPrimary font-medium">
          <ShieldAlert size={12} class="text-warn shrink-0" />
          <span>Omissions:</span>
        </span>
        <span>{omissionNotes.join(" · ")}</span>
      {/if}
      {#if diffData?.redacted}
        <span class="text-warn">Potential secrets/env values redacted in preview.</span>
      {/if}
      {#if diffData?.truncated}
        <span class="text-warn">Diff output exceeded preview cap and was truncated.</span>
      {/if}
    </div>
  {/if}
</div>
