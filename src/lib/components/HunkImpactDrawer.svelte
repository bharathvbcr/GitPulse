<script lang="ts">
  /**
   * Expandable two-column per-hunk DevMap impact drawer and slim amber
   * unattributed coverage-gap callout.
   *
   * Left column: inbound blast grouped by hop distance (`hop 1`, `hop 2`, …).
   * Right column: affected test files with hop distance `(hop N)`.
   * Amber callout: exact `UnattributedReason` explanation and lower-bound note.
   */
  import { AlertTriangle, FlaskConical, GitFork, X } from "@lucide/svelte";
  import { nodeLabel } from "../codeintel/codeMap";
  import { groupImpactedByHop, unattributedCalloutText } from "../codeintel/hunkImpact";
  import type { CodeintelHunkImpactItem } from "../codeintel/types";

  let {
    item,
    expanded = false,
    showSlimUnattributed = true,
    headerLabel,
    onClose,
  }: {
    item: CodeintelHunkImpactItem;
    expanded?: boolean;
    /** When true, unattributed hunks with no seeds show a slim amber callout even when collapsed. */
    showSlimUnattributed?: boolean;
    /** Optional heading shown when rendered in a floating/pinned drawer (e.g. DiffViewer). */
    headerLabel?: string;
    onClose?: () => void;
  } = $props();

  const hops = $derived(groupImpactedByHop(item.impacted));
  const hasUnattributed = $derived(item.unattributed.length > 0);
  const isFileFallback = $derived(item.basis_mode === "file_fallback");
  const isWorkingTreeApprox = $derived(item.basis_mode === "uncommitted_approximation");
  const showSlimCallout = $derived(
    !expanded && showSlimUnattributed && item.seeds.length === 0 && hasUnattributed,
  );
</script>

{#if expanded}
  <div
    class="bg-surface px-3 py-2.5 font-sans text-micro"
    data-testid="hunk-impact-drawer"
  >
    {#if headerLabel || onClose}
      <div class="mb-2 flex items-center justify-between gap-2 pb-1">
        <span class="truncate font-mono text-micro text-textSecondary">
          {headerLabel ?? `${item.file_path}:${item.start_line}-${item.end_line}`}
        </span>
        {#if onClose}
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            data-size="sm"
            aria-label="Close hunk impact drawer"
            onclick={onClose}
          >
            <X size={12} />
          </button>
        {/if}
      </div>
    {/if}

    <div class="grid grid-cols-1 gap-4 md:grid-cols-2">
      <!-- Left column: Inbound blast -->
      <div class="flex min-w-0 flex-col gap-1.5">
        <div class="flex items-center gap-1.5 font-medium text-textPrimary">
          <GitFork size={12} class="shrink-0 text-accent" />
          {#if isFileFallback}
            <span data-testid="hunk-drawer-fallback-heading">
              File-level estimate at indexed HEAD
            </span>
          {:else}
            <span>
              Inbound blast · {hops.length} {hops.length === 1 ? "hop" : "hops"}
            </span>
            {#if isWorkingTreeApprox}
              <span
                class="rounded border border-warn/65 bg-warn/10 px-1 py-0 font-mono text-micro text-warn"
                data-testid="hunk-drawer-basis-badge"
              >
                working-tree estimate
              </span>
            {:else if !item.complete}
              <span class="rounded border border-edge bg-background px-1 py-0 font-mono text-micro text-textMuted">
                lower bound
              </span>
            {/if}
          {/if}
        </div>
        {#if hops.length > 0}
          <div class="flex flex-col gap-1 pl-4">
            {#each hops as { hop, symbols } (hop)}
              <div class="flex items-baseline gap-2">
                <span class="w-10 shrink-0 font-mono text-micro text-textMuted">hop {hop}</span>
                <div class="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2.5 gap-y-0.5 font-mono text-micro">
                  {#each symbols.slice(0, 3) as sym (sym.qualified_name)}
                    {@const label = nodeLabel(sym.qualified_name)}
                    <span class="min-w-0 truncate" title={sym.qualified_name}>
                      <span class="text-accent">{label.symbol}</span>
                      {#if label.file}
                        <span class="text-textMuted">&nbsp;({label.file})</span>
                      {/if}
                    </span>
                  {/each}
                  {#if symbols.length > 3}
                    <span class="font-mono text-micro text-textMuted">
                      +{symbols.length - 3} more
                    </span>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        {:else}
          <p class="pl-4 text-micro text-textMuted">
            {item.complete
              ? "No inbound callers in the index."
              : "No inbound callers found (coverage is incomplete)."}
          </p>
        {/if}
      </div>

      <!-- Right column: Affected tests -->
      <div class="flex min-w-0 flex-col gap-1.5">
        <div class="flex items-center gap-1.5 font-medium text-textPrimary">
          <FlaskConical size={12} class="shrink-0 text-ok" />
          <span>Affected tests · {item.affected_tests.length}</span>
          <span class="ml-auto font-mono text-micro text-textMuted">
            tests: {item.test_signal}
          </span>
        </div>
        {#if item.affected_tests.length > 0}
          <div class="flex flex-col gap-1 pl-4 font-mono text-micro">
            {#each item.affected_tests.slice(0, 8) as test (test.path)}
              <div class="flex items-center justify-between gap-2">
                <span class="min-w-0 truncate text-accent" title={test.path}>{test.path}</span>
                <span class="shrink-0 tabular-nums text-textMuted">(hop {test.distance})</span>
              </div>
            {/each}
            {#if item.affected_tests.length > 8}
              <span class="text-textMuted">+{item.affected_tests.length - 8} more test files</span>
            {/if}
          </div>
        {:else}
          <p class="pl-4 text-micro text-textMuted">
            No reachable test files in the index.
          </p>
        {/if}
      </div>
    </div>

    {#if hasUnattributed}
      <div
        class="mt-2.5 flex flex-col gap-1 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-warn"
        data-testid="hunk-impact-unattributed-callout"
      >
        {#each item.unattributed as entry (`${entry.path}:${entry.start_line}:${entry.reason_kind}`)}
          <div class="flex items-start gap-1.5">
            <AlertTriangle size={12} class="mt-0.5 shrink-0" />
            <span class="min-w-0">{unattributedCalloutText(entry)}</span>
          </div>
        {/each}
      </div>
    {:else if item.walk_incomplete}
      <div
        class="mt-2.5 flex items-start gap-1.5 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-warn"
        data-testid="hunk-impact-incomplete-callout"
      >
        <AlertTriangle size={12} class="mt-0.5 shrink-0" />
        <span class="min-w-0">{item.walk_incomplete}</span>
      </div>
    {/if}
  </div>
{:else if showSlimCallout}
  <div
    class="flex items-center gap-1.5 bg-warn/10 px-2.5 py-1 font-sans text-micro text-warn"
    data-testid="hunk-impact-unattributed-callout"
  >
    <AlertTriangle size={12} class="shrink-0" />
    <span class="min-w-0 truncate">{unattributedCalloutText(item.unattributed[0])}</span>
  </div>
{/if}
