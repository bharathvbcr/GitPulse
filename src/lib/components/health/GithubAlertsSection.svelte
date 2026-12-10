<script lang="ts">
  import { LoaderCircle } from "@lucide/svelte";
  import HealthSection from "./HealthSection.svelte";
  import HealthTable from "./HealthTable.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import { healthSection } from "../../health/sections";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { formatLoadMoreLabel } from "../../github/pagination";
  import type { SectionCount } from "../../health/counts";
  import type { HealthTone } from "../../health/summary";
  import type { CodeScanningReport, DependabotReport } from "../../health/types";

  /**
   * Dependabot and code scanning alerts.
   *
   * These were two snippets in `HealthPanel.svelte` implementing the same
   * five-state contract — fetch failed, no `gh` CLI, no alerts, truncated,
   * alerts — in two hand-written copies, roughly eighty lines each. The copies
   * had already been fixed twice in lockstep: once when a failed IPC call was
   * being misreported as a missing CLI, and once when the "install gh" hint
   * needed gating on `is_github_remote`. A third divergence was a matter of
   * time.
   *
   * The branch order is the contract, and it is load-bearing: `error` must be
   * tested before `cli_present`, because a request that failed before it could
   * ask *anything* also reports no CLI, and reporting that as "install the
   * GitHub CLI" sends the reader to fix a tool that is already installed.
   * `requestFailed` is what distinguishes the two, and it gates the hint
   * rather than the branch.
   *
   * The two callers differ only in their columns and row markup, which arrive
   * as `columns` and the `row` snippet.
   */

  /**
   * The two wire types, not a structural copy of their common fields. A
   * component that redeclares a serde payload shape is how a backend field
   * rename reaches the UI as `undefined` with nothing to catch it, which is
   * why `wire-type-locality-contract` refuses one.
   */
  type AlertsReport = DependabotReport | CodeScanningReport;

  let {
    /** Catalog section id: "dependabot" or "code-scanning". */
    id,
    /**
     * Null when nothing has been fetched yet. That is a distinct state, and
     * rendering it as the blank space an empty result produced is how a clean
     * local audit came to read as an all-clear for a repository whose GitHub
     * alerts nobody had ever looked at.
     */
    report,
    /**
     * The fetch itself failed (IPC, spawn, network), as opposed to GitHub
     * answering with a refusal. Only a *successful* request that found no CLI
     * justifies telling the reader to install one.
     */
    requestFailed,
    /** How many alerts the report carries, with the truncation disclosed. */
    count,
    tone = null,
    summaryPresent = false,
    /** Lowercase noun for prose: "Dependabot alerts", "code scanning alerts". */
    noun,
    /**
     * Rows the report holds. `row` renders only the first few until the
     * reader expands the list; this is what "Show all" reveals.
     */
    rowCount,
    expanded = $bindable(false),
    collapsible = false,
    open = true,
    ontoggle,
    hasMore = false,
    loadingMore = false,
    loadMoreError = null,
    onLoadMore,
    onRefreshFromStart,
    columns,
    row,
  }: {
    id: string;
    report: AlertsReport | null;
    requestFailed: boolean;
    count: SectionCount;
    tone?: HealthTone | null;
    summaryPresent?: boolean;
    noun: string;
    rowCount: number;
    expanded?: boolean;
    collapsible?: boolean;
    open?: boolean;
    ontoggle?: (open: boolean) => void;
    hasMore?: boolean;
    loadingMore?: boolean;
    loadMoreError?: string | null;
    onLoadMore?: () => void;
    onRefreshFromStart?: () => void;
    columns: readonly { label: string; width?: string; hideLabel?: boolean }[];
    row: import("svelte").Snippet;
  } = $props();

  const spec = $derived(healthSection(id));
  const empty = $derived(count.shown === 0);
  /**
   * Severity tiers the fetch could not read. The list is then a lower bound,
   * and an empty one is not "no open alerts": it is shown beside the rows (or
   * instead of the all-clear), never as an unavailable report.
   */
  const missingTiers = $derived(report?.partial_tiers ?? []);
</script>

{#snippet partialNotice()}
  <div role="status" data-testid="github-alerts-partial" class="gp-notice" data-tone="warn">
    <div class="min-w-0 flex-1">
      Incomplete: the {missingTiers.join(", ")} severity
      {missingTiers.length === 1 ? "tier" : "tiers"} of {noun} couldn't be fetched, so alerts
      of {missingTiers.length === 1 ? "that severity" : "those severities"} may be missing.
      Check GitHub alerts again to fill the gap.
    </div>
  </div>
{/snippet}

<HealthSection {id} count={empty ? null : count} {tone} {summaryPresent} {collapsible} {open} {ontoggle}>
  {#if !report}
    <!-- Not checked is not "none": the notice is the unknown tone, drawn
         dashed, so it cannot be mistaken for a clean result. -->
    <div role="status" class="gp-notice" data-tone="unknown">
      <div class="min-w-0 flex-1">
        Not checked. Use <span class="font-medium">Check GitHub alerts</span>
        above to fetch them — no result has been loaded for this repository, which is
        not the same as there being none.
      </div>
    </div>
  {:else if report.error}
    {@const failure = describeFailure({ verb: "fetch", object: noun }, report.error)}
    <div role="alert" class="gp-notice" data-tone="warn">
      <div class="min-w-0 flex-1">
        <span class="font-medium">{failure.headline}</span>
        {#if failure.detail}{failure.detail}{/if}
      </div>
    </div>
    {#if !requestFailed && !report.cli_present && report.is_github_remote}
      <p class="text-textMuted">
        Install the <span class="font-mono">gh</span> CLI and run
        <span class="font-mono">gh auth login</span> before checking again.
      </p>
    {/if}
  {:else if !report.cli_present}
    <div role="status" class="gp-notice" data-tone="unknown">
      <div class="min-w-0 flex-1">
        Install the <span class="font-mono">gh</span> CLI and run
        <span class="font-mono">gh auth login</span> to fetch {noun} for
        {report.slug || "this repository"}.
      </div>
    </div>
  {:else if empty}
    {#if missingTiers.length > 0}
      {@render partialNotice()}
    {:else}
      <p class="text-textMuted">No open {noun} on {report.slug || "this repository"}.</p>
    {/if}
  {:else}
    {#if missingTiers.length > 0}
      {@render partialNotice()}
    {/if}
    <HealthTable caption={`${spec?.heading ?? id}: ${noun}`} {columns}>
      {@render row()}
    </HealthTable>
    <ListPreviewToggle total={rowCount} {noun} bind:expanded />
    {#if loadMoreError}
      <div role="status" class="gp-notice mt-2" data-tone="warn" data-testid={`github-alerts-page-error-${id}`}>
        <div class="min-w-0 flex-1">{loadMoreError}</div>
        {#if onRefreshFromStart}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            onclick={onRefreshFromStart}
            data-testid={`github-alerts-refresh-${id}`}
          >
            Refresh from page 1
          </button>
        {/if}
      </div>
    {/if}
    {#if hasMore && onLoadMore}
      <div class="mt-2 flex items-center gap-2">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          disabled={loadingMore}
          onclick={onLoadMore}
          data-testid={`github-alerts-load-more-${id}`}
        >
          {#if loadingMore}
            <LoaderCircle size={12} class="animate-spin" />
            <span>Loading more {noun}…</span>
          {:else}
            <span>{formatLoadMoreLabel(rowCount, report?.total_count, 50, "more alerts")}</span>
          {/if}
        </button>
      </div>
    {/if}
  {/if}
</HealthSection>
