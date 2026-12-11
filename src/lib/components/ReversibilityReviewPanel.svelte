<script lang="ts">
  import type { Snippet } from "svelte";
  import { AlertCircle, ShieldAlert } from "@lucide/svelte";
  import { plural, shortHash } from "../format";
  import { formatOmissionSummary, totalOmittedFiles } from "../diff/turnCheckpoints";
  import type { SnapshotRefChange, WorktreeSnapshotPreview } from "../ops/model";

  interface Props {
    ariaLabel: string;
    title: string;
    subtitle: string;
    preview: WorktreeSnapshotPreview | null;
    previewLoading?: boolean;
    previewError?: string | null;
    actionError?: string | null;
    fallbackRefs?: readonly SnapshotRefChange[];
    headerActions?: Snippet;
    footer?: Snippet;
  }

  let {
    ariaLabel,
    title,
    subtitle,
    preview,
    previewLoading = false,
    previewError = null,
    actionError = null,
    fallbackRefs = [],
    headerActions,
    footer,
  }: Props = $props();

  const refsToRestore = $derived(preview ? preview.refs_to_restore : fallbackRefs);
  const refsToDelete = $derived(preview?.refs_to_delete ?? []);
  const omittedCount = $derived(preview ? totalOmittedFiles(preview.omissions) : 0);
  const hasOmissions = $derived(
    preview ? omittedCount > 0 || Boolean(preview.omissions.wholesale) : false,
  );
  const omissionNotes = $derived(preview ? formatOmissionSummary(preview.omissions) : []);

  function refTone(status: string): "neutral" | "warn" | "danger" {
    if (status === "unchanged") return "neutral";
    if (status === "will_delete") return "danger";
    return "warn";
  }

  function refStatusLabel(status: string): string {
    if (status === "restore_deleted") return "restore";
    if (status === "will_delete") return "will delete";
    return status;
  }
</script>

<section
  class="gp-card overflow-hidden flex flex-col shrink-0"
  aria-label={ariaLabel}
>
  <!-- Panel Header -->
  <div
    class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 bg-surface"
  >
    <div class="min-w-0 flex-1 flex flex-col gap-0.5">
      <div class="text-textPrimary font-semibold truncate">{title}</div>
      <div class="text-meta font-mono text-textMuted truncate">{subtitle}</div>
    </div>
    {#if headerActions}
      <div class="flex items-center gap-1.5 shrink-0">
        {@render headerActions()}
      </div>
    {/if}
  </div>

  {#if actionError}
    <div class="px-3 pt-2">
      <div class="gp-notice" data-tone="unknown" role="alert">
        <AlertCircle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="min-w-0 flex-1 break-words">{actionError}</span>
      </div>
    </div>
  {/if}

  {#if previewError}
    <div class="px-3 pt-2">
      <div class="gp-notice text-meta" data-tone="warn" role="alert">
        <AlertCircle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="min-w-0 flex-1 break-words">{previewError}</span>
      </div>
    </div>
  {/if}

  <!-- Two-Column Body -->
  <div class="grid grid-cols-1 lg:grid-cols-2 gap-3 p-3">
    <!-- Left Column: Reference impact -->
    <div class="flex flex-col gap-2 min-w-0">
      <h3 class="text-textPrimary font-semibold text-xs">Reference impact</h3>

      <div class="flex flex-col gap-1 min-w-0">
        <span class="text-micro font-medium text-textMuted">Refs to restore</span>
        {#if refsToRestore.length === 0}
          <div class="rounded border border-border bg-background/60 px-2.5 py-2 text-meta text-textMuted">
            {#if preview?.kind === "turn_checkpoint"}
              HEAD stays on {preview.head_ref ?? (preview.head_oid ? shortHash(preview.head_oid, 8) : "current commit")}; only worktree and index change.
            {:else}
              No branch or tag references were recorded in this snapshot.
            {/if}
          </div>
        {:else}
          <div class="rounded border border-border bg-background/60 p-1 flex flex-col gap-1 max-h-36 overflow-auto">
            {#each refsToRestore as refEntry (refEntry.refname)}
              <div class="flex items-center justify-between gap-2 px-1.5 py-1 rounded bg-surface/50 text-meta font-mono">
                <span class="min-w-0 flex-1 truncate text-textPrimary" title={refEntry.refname}>
                  {refEntry.refname}
                  <span class="ml-1.5 text-textMuted">
                    {refEntry.from_oid ? shortHash(refEntry.from_oid, 8) : "deleted"} → {refEntry.to_oid ? shortHash(refEntry.to_oid, 8) : "deleted"}
                  </span>
                </span>
                <span class="gp-chip font-sans shrink-0" data-tone={refTone(refEntry.status)}>
                  {refStatusLabel(refEntry.status)}
                </span>
              </div>
            {/each}
          </div>
        {/if}
      </div>

      {#if refsToDelete.length > 0}
        <div
          class="flex flex-col gap-1.5 rounded border border-danger/35 bg-danger/10 p-2 min-w-0"
          data-testid="refs-to-delete"
        >
          <span class="text-micro font-medium text-danger">Branches and tags to delete</span>
          <div class="flex flex-col gap-1 max-h-32 overflow-auto">
            {#each refsToDelete as refEntry (refEntry.refname)}
              <div class="flex items-center justify-between gap-2 px-1.5 py-1 rounded bg-background/40 text-meta font-mono">
                <span class="min-w-0 flex-1 truncate text-textPrimary" title={refEntry.refname}>
                  {refEntry.refname}
                  {#if refEntry.from_oid}
                    <span class="ml-1.5 text-textMuted">{shortHash(refEntry.from_oid, 8)}</span>
                  {/if}
                </span>
                <span class="gp-chip font-sans shrink-0" data-tone="danger">will delete</span>
              </div>
            {/each}
          </div>
        </div>
      {/if}
    </div>

    <!-- Right Column: Worktree and snapshot impact -->
    <div class="flex flex-col gap-2 min-w-0">
      <h3 class="text-textPrimary font-semibold text-xs">Worktree and snapshot impact</h3>

      {#if previewLoading && !preview}
        <div class="rounded border border-border bg-background/60 px-2.5 py-2 text-meta text-textMuted">
          Computing worktree and reference impact…
        </div>
      {:else if preview}
        <div class="rounded border border-border bg-background/60 p-1.5 flex flex-col gap-1 text-meta">
          <div class="px-1.5 py-1 rounded bg-surface/50 flex items-center justify-between gap-2">
            <span class="text-textPrimary">
              Staged index:
              <span class="text-textMuted">
                {#if preview.version >= 2}
                  {plural(preview.staged_files_changed, "file", "files")} restored
                {:else}
                  legacy v1 (resets index to HEAD)
                {/if}
              </span>
            </span>
          </div>
          <div class="px-1.5 py-1 rounded bg-surface/50 flex items-center justify-between gap-2">
            <span class="text-textPrimary">
              Working tree:
              <span class="text-textMuted">
                {plural(preview.worktree_files_changed, "tracked file", "tracked files")} restored
              </span>
            </span>
          </div>
          <div class="px-1.5 py-1 rounded bg-surface/50 flex items-center justify-between gap-2">
            <span class="text-textPrimary">
              Untracked files:
              <span class="text-textMuted">
                {preview.untracked_preserved} preserved in safety snapshot{#if preview.untracked_restored > 0}, {preview.untracked_restored} restored{/if}{#if preview.untracked_quarantined > 0}, {plural(preview.untracked_quarantined, "post-op file", "post-op files")} quarantined{/if}
              </span>
            </span>
          </div>
        </div>

        {#if hasOmissions}
          <div
            class="rounded border border-warn/35 bg-warn/10 p-2.5 flex flex-col gap-1"
            data-testid="partial-snapshot-omissions"
          >
            <div class="flex items-center gap-1.5 text-micro font-semibold text-warn">
              <ShieldAlert size={13} class="shrink-0" />
              <span>Partial snapshot omissions</span>
            </div>
            <p class="text-meta text-textMuted leading-snug">
              {#if omittedCount > 0}
                {plural(omittedCount, "untracked file was", "untracked files were")} omitted at capture
                {#if preview.omitted_samples.length > 0}
                  ({#each preview.omitted_samples as sample, i (sample)}<span class="font-mono text-textPrimary">{sample}</span>{#if i < preview.omitted_samples.length - 1}, {/if}{/each})
                {/if}
                and will remain untouched on disk.
              {:else if omissionNotes.length > 0}
                {omissionNotes.join(" · ")}. Omitted files remain untouched on disk.
              {/if}
            </p>
          </div>
        {/if}
      {:else}
        <div class="rounded border border-border bg-background/60 px-2.5 py-2 text-meta text-textMuted">
          Worktree impact preview unavailable; reference restoration can still be confirmed.
        </div>
      {/if}
    </div>
  </div>

  {#if footer}
    <div class="px-3 py-2 bg-surface flex items-center">
      {@render footer()}
    </div>
  {/if}
</section>
