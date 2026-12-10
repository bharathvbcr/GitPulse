<script module lang="ts">
  import type { HeldReason } from "../branches/types";
  import type { WorktreeMergeBatchOutcome } from "../workbench/attemptWorktree";

  export const CONFLICT_PREVIEW_LIMIT = 5;

  const HELD_REASON_LABELS: Record<HeldReason, string> = {
    checkout_dirty: "Held: checkout has uncommitted changes",
    checkout_unreadable: "Held: checkout could not be read",
    checkout_locked: "Held: checkout is locked",
    commit_hooks: "Held: commit hooks are active",
  };

  const ERROR_CODE_LABELS: Record<string, string> = {
    conflict: "Merge conflict",
    held: "Held",
    moved: "Branch moved",
    base_mismatch: "Base branch changed",
    squash_parked: "Squash staged",
    refused: "Refused",
    candidate_failed: "Verification failed",
    write_tree_unavailable: "Git 2.38+ required",
    commit_hooks: "Held: commit hooks are active",
  };

  export function formatHeldReason(reason: HeldReason | null | undefined): string | null {
    if (!reason) return null;
    return HELD_REASON_LABELS[reason] ?? reason;
  }

  export function formatBatchOutcomeStatus(outcome: WorktreeMergeBatchOutcome): string {
    if (outcome.ok) {
      return outcome.already_landed ? "Already landed" : "Landed";
    }
    if (outcome.held_reason) {
      return "Held";
    }
    if (outcome.error_code) {
      return ERROR_CODE_LABELS[outcome.error_code] ?? outcome.error_code;
    }
    return "Failed";
  }

  export function outcomeHasWarnings(outcome: WorktreeMergeBatchOutcome): boolean {
    return Boolean(
      !outcome.ok ||
        outcome.error ||
        outcome.held_reason ||
        outcome.conflict_paths.length > 0 ||
        outcome.removal_error ||
        outcome.branch_error ||
        outcome.checkout_note ||
        outcome.green_ref_note ||
        outcome.would_refuse,
    );
  }
</script>

<script lang="ts">
  import { ChevronDown, ChevronRight, ExternalLink, X } from "@lucide/svelte";
  import type { WorktreeMergeBatchResult } from "../workbench/attemptWorktree";

  let {
    result,
    onDismiss,
    onOpen,
  }: {
    result: WorktreeMergeBatchResult;
    onDismiss: () => void;
    onOpen?: (worktreePath: string) => void;
  } = $props();

  let expandedKeys = $state<Record<string, boolean>>({});
  let expandedConflicts = $state<Record<string, boolean>>({});

  const landedCount = $derived(result.outcomes.filter((o) => o.ok).length);
  const failedCount = $derived(result.outcomes.length - landedCount);

  function rowKey(out: WorktreeMergeBatchOutcome, idx: number): string {
    return out.worktree_path ? `${out.branch}:${out.worktree_path}` : `${out.branch}:${idx}`;
  }

  function isExpanded(key: string, out: WorktreeMergeBatchOutcome): boolean {
    if (key in expandedKeys) return expandedKeys[key];
    return outcomeHasWarnings(out);
  }

  function toggleExpanded(key: string, out: WorktreeMergeBatchOutcome) {
    expandedKeys = { ...expandedKeys, [key]: !isExpanded(key, out) };
  }

  function toggleConflicts(key: string) {
    expandedConflicts = { ...expandedConflicts, [key]: !expandedConflicts[key] };
  }

  function shortOid(oid: string | null | undefined): string | null {
    return oid ? oid.slice(0, 7) : null;
  }
</script>

<div
  class="mx-1 mb-1.5 rounded-xl bg-surface/65 border border-edge-soft px-2 py-1.5 space-y-1.5 text-micro min-w-0"
  data-testid="worktrees-land-queue-result"
  role="region"
  aria-label="Land Queue summary"
>
  <div class="flex items-center justify-between gap-1.5 min-w-0">
    <div class="min-w-0">
      <div class="font-medium text-textPrimary truncate">
        Land Queue · {result.target_branch}
      </div>
      <div class="text-textMuted">
        {landedCount} landed{#if failedCount > 0}{" · "}{failedCount} held or failed{/if}
      </div>
    </div>
    <button
      type="button"
      class="gp-btn px-1.5! text-micro shrink-0"
      data-size="sm"
      data-variant="ghost"
      data-testid="worktrees-batch-dismiss"
      aria-label="Dismiss Land Queue summary"
      onclick={onDismiss}
    >
      <X size={10} />
      <span>Dismiss</span>
    </button>
  </div>

  <div class="space-y-1 min-w-0">
    {#each result.outcomes as out, idx (rowKey(out, idx))}
      {@const key = rowKey(out, idx)}
      {@const expanded = isExpanded(key, out)}
      {@const showAllConflicts = Boolean(expandedConflicts[key])}
      {@const visibleConflicts = showAllConflicts
        ? out.conflict_paths
        : out.conflict_paths.slice(0, CONFLICT_PREVIEW_LIMIT)}
      {@const hiddenConflictCount = Math.max(0, out.conflict_paths.length - visibleConflicts.length)}
      {@const canOpen = Boolean(out.worktree_path && !out.worktree_removed && onOpen)}
      {@const heldLabel = formatHeldReason(out.held_reason)}
      {@const statusLabel = formatBatchOutcomeStatus(out)}
      <div
        class="rounded-xl bg-surface px-1.5 py-1 space-y-1 min-w-0"
        data-testid="worktrees-batch-outcome"
      >
        <div class="flex flex-wrap items-center justify-between gap-1 min-w-0">
          <button
            type="button"
            class="flex items-center gap-1 min-w-[80px] flex-1 text-left"
            aria-expanded={expanded}
            data-testid="worktrees-batch-toggle"
            onclick={() => toggleExpanded(key, out)}
          >
            {#if expanded}
              <ChevronDown size={10} class="shrink-0 text-textMuted" />
            {:else}
              <ChevronRight size={10} class="shrink-0 text-textMuted" />
            {/if}
            <span class="font-mono text-textPrimary truncate" title={out.branch}>{out.branch}</span>
          </button>
          <div class="flex items-center gap-1 shrink-0">
            <span
              class="font-medium {out.ok ? 'text-ok' : out.held_reason ? 'text-warn' : 'text-danger'}"
              data-testid="worktrees-batch-status"
            >
              {statusLabel}
            </span>
            {#if canOpen && out.worktree_path}
              <button
                type="button"
                class="gp-btn px-1.5! text-micro shrink-0"
                data-size="sm"
                data-variant="ghost"
                data-testid="worktrees-batch-open"
                title="Open {out.worktree_path}"
                aria-label="Open {out.branch} worktree"
                onclick={() => out.worktree_path && onOpen?.(out.worktree_path)}
              >
                <ExternalLink size={10} />
                <span>Open</span>
              </button>
            {/if}
          </div>
        </div>

        {#if expanded}
          <div class="pl-3.5 space-y-1 text-textMuted min-w-0 break-words" data-testid="worktrees-batch-details">
            {#if heldLabel}
              <p class="text-warn" data-testid="worktrees-batch-held">{heldLabel}</p>
            {/if}

            {#if out.error}
              <p class="text-danger break-words" data-testid="worktrees-batch-error">{out.error}</p>
            {/if}

            {#if out.conflict_paths.length > 0}
              <div class="space-y-0.5 min-w-0" data-testid="worktrees-batch-conflicts">
                <div class="text-textPrimary font-medium">
                  Conflicting files ({out.conflict_paths.length})
                </div>
                <ul class="space-y-0.5 font-mono text-danger">
                  {#each visibleConflicts as path (path)}
                    <li class="break-all">{path}</li>
                  {/each}
                </ul>
                {#if out.conflict_paths.length > CONFLICT_PREVIEW_LIMIT}
                  <button
                    type="button"
                    class="gp-btn px-1.5! text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="worktrees-batch-conflicts-toggle"
                    onclick={() => toggleConflicts(key)}
                  >
                    {showAllConflicts ? "Show fewer" : `Show ${hiddenConflictCount} more`}
                  </button>
                {/if}
              </div>
            {/if}

            {#if out.removal_error}
              <p class="text-warn break-words" data-testid="worktrees-batch-removal-error">
                Worktree removal failed: {out.removal_error}
              </p>
            {/if}

            {#if out.branch_error}
              <p class="text-warn break-words" data-testid="worktrees-batch-branch-error">
                Branch cleanup failed: {out.branch_error}
              </p>
            {/if}

            {#if out.checkout_note}
              <p class="text-textMuted break-words" data-testid="worktrees-batch-checkout-note">
                Checkout: {out.checkout_note}
              </p>
            {/if}

            {#if out.green_ref_note}
              <p class="text-textMuted break-words" data-testid="worktrees-batch-green-ref-note">
                Verification: {out.green_ref_note}
              </p>
            {/if}

            {#if out.would_refuse}
              <p class="text-warn break-words" data-testid="worktrees-batch-would-refuse">
                Unverified: {out.would_refuse}
              </p>
            {/if}

            <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-textMuted">
              {#if out.worktree_removed}
                <span>Worktree removed</span>
              {:else if out.worktree_path}
                <span>Worktree kept</span>
              {/if}
              {#if out.branch_deleted}
                <span>Branch deleted</span>
              {/if}
              {#if out.checkout_advanced}
                <span>Checkout updated</span>
              {/if}
            </div>

            {#if out.source_oid || out.landed_oid || out.before_oid || out.batch_tip}
              <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-textMuted">
                {#if shortOid(out.source_oid)}<span>source {shortOid(out.source_oid)}</span>{/if}
                {#if shortOid(out.before_oid)}<span>before {shortOid(out.before_oid)}</span>{/if}
                {#if shortOid(out.landed_oid)}<span>landed {shortOid(out.landed_oid)}</span>{/if}
                {#if shortOid(out.batch_tip)}<span>tip {shortOid(out.batch_tip)}</span>{/if}
              </div>
            {/if}

            {#if out.worktree_path}
              <div class="font-mono text-textMuted break-all" title={out.worktree_path}>
                {out.worktree_path}
              </div>
            {/if}
          </div>
        {/if}
      </div>
    {/each}
  </div>
</div>
