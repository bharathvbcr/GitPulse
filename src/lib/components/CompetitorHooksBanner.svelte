<script lang="ts">
  import { Download, X } from "@lucide/svelte";
  import type { CompetitorHooksCandidate } from "../branches/types";
  import { competitorSourceLabel } from "../worktrees/hooksEditor";

  interface Props {
    candidates: CompetitorHooksCandidate[];
    active: CompetitorHooksCandidate;
    overwriteConfirm: boolean;
    busy: boolean;
    error: string | null;
    onSelect: (sourceFile: string) => void;
    onDismiss: () => void;
    onCancelOverwrite: () => void;
    onImport: (candidate: CompetitorHooksCandidate) => void;
  }

  let {
    candidates,
    active,
    overwriteConfirm,
    busy,
    error,
    onSelect,
    onDismiss,
    onCancelOverwrite,
    onImport,
  }: Props = $props();
</script>

<div
  class="rounded-xl border border-accent/35 bg-surface p-2 space-y-1.5 text-micro"
  data-testid="competitor-hooks-import-banner"
>
  <div class="flex items-center justify-between gap-1.5">
    <span class="font-medium text-textPrimary flex items-center gap-1 min-w-0 truncate">
      <Download size={11} class="shrink-0 text-accent" />
      Import {competitorSourceLabel(active.source)} hooks ({active.source_file})
    </span>
    <button
      type="button"
      class="p-0.5 rounded hover:bg-surfaceHover text-textMuted"
      aria-label="Dismiss hook import banner"
      onclick={onDismiss}
    >
      <X size={11} />
    </button>
  </div>
  {#if candidates.length > 1}
    <div class="flex flex-wrap gap-1">
      {#each candidates as candidate (candidate.source_file)}
        <button
          type="button"
          class="px-1.5 py-0.5 rounded text-micro border transition-colors {candidate.source_file === active.source_file ? 'border-accent text-accent bg-accent/10' : 'border-edge-soft text-textMuted hover:text-textPrimary'}"
          onclick={() => onSelect(candidate.source_file)}
        >
          {candidate.source_file}
        </button>
      {/each}
    </div>
  {/if}
  <p class="text-textMuted">
    One-time import converts <code class="font-mono text-textPrimary">{active.source_file}</code> into <code class="font-mono text-textPrimary">.waylode/hooks.json</code> and approves it.
  </p>
  <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
    <div class="min-w-0">
      <div class="text-textMuted mb-0.5 font-mono truncate">{active.source_file}</div>
      <pre class="max-h-24 overflow-auto rounded bg-bg/70 p-1.5 whitespace-pre-wrap break-all font-mono text-textSecondary">{active.source_content}</pre>
    </div>
    <div class="min-w-0">
      <div class="text-textMuted mb-0.5 font-mono truncate">.waylode/hooks.json</div>
      <pre class="max-h-24 overflow-auto rounded bg-bg/70 p-1.5 whitespace-pre-wrap break-all font-mono text-textPrimary" data-testid="competitor-hooks-converted-preview">{active.converted_content}</pre>
    </div>
  </div>
  {#if active.warnings.length > 0}
    <ul class="space-y-0.5 text-warning">
      {#each active.warnings as warning}
        <li>{warning}</li>
      {/each}
    </ul>
  {/if}
  {#if error}
    <p class="text-danger">{error}</p>
  {/if}
  {#if active.target_exists && overwriteConfirm}
    <p class="text-warning">
      .waylode/hooks.json already exists. Click again to overwrite and approve.
    </p>
  {/if}
  <div class="flex items-center justify-end gap-1.5">
    {#if overwriteConfirm}
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        disabled={busy}
        onclick={onCancelOverwrite}
      >
        Cancel
      </button>
    {/if}
    <button
      type="button"
      class="gp-btn"
      data-variant={overwriteConfirm ? "danger" : "primary"}
      data-size="sm"
      data-testid="competitor-hooks-import-btn"
      disabled={busy}
      onclick={() => onImport(active)}
    >
      {busy
        ? "Importing…"
        : active.target_exists && overwriteConfirm
          ? "Overwrite & Approve"
          : "Import & Approve"}
    </button>
  </div>
</div>
