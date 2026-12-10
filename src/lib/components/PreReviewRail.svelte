<script lang="ts">
  import { AlertTriangle, Check, ChevronRight, Plus, ShieldCheck, X } from "@lucide/svelte";
  import {
    filterPreReviewFindings,
    findingBasename,
    findingLocationLabel,
    formatPreReviewBytes,
    severityLabel,
    severityTone,
    type PreReviewFinding,
    type PreReviewResult,
    type PreReviewSeverityFilter,
  } from "../diff/preReview";

  interface Props {
    result: PreReviewResult | null;
    loading?: boolean;
    error?: string | null;
    selectedFindingId?: string | null;
    dismissedIds?: ReadonlySet<string>;
    promotedIds?: ReadonlySet<string>;
    onSelectFinding?: (finding: PreReviewFinding) => void;
    onPromoteFinding?: (finding: PreReviewFinding) => void;
    onDismissFinding?: (findingId: string) => void;
    onCollapse?: () => void;
    onRetry?: () => void;
  }

  let {
    result,
    loading = false,
    error = null,
    selectedFindingId = null,
    dismissedIds = new Set<string>(),
    promotedIds = new Set<string>(),
    onSelectFinding,
    onPromoteFinding,
    onDismissFinding,
    onCollapse,
    onRetry,
  }: Props = $props();

  let severityFilter = $state<PreReviewSeverityFilter>("all");

  const activeFindings = $derived(
    result ? result.findings.filter((f) => !dismissedIds.has(f.id)) : [],
  );
  const filteredFindings = $derived(
    result ? filterPreReviewFindings(result.findings, severityFilter, dismissedIds) : [],
  );

  const FILTER_OPTIONS: readonly { value: PreReviewSeverityFilter; label: string }[] = [
    { value: "all", label: "All" },
    { value: "critical", label: "Critical" },
    { value: "high", label: "High" },
    { value: "medium", label: "Medium" },
    { value: "low", label: "Low" },
  ];

  function countForFilter(filter: PreReviewSeverityFilter): number {
    if (filter === "all") return activeFindings.length;
    return activeFindings.filter((f) => f.severity === filter).length;
  }
</script>

<aside
  class="flex h-full min-h-0 flex-col bg-surface font-sans"
  aria-label="Pre-review findings"
  data-testid="pre-review-rail"
>
  <!-- Rail Header -->
  <div class="flex h-9 shrink-0 items-center justify-between gap-2 bg-surface px-3">
    <span class="flex items-center gap-1.5 text-xs font-semibold text-textPrimary truncate">
      <ShieldCheck size={13} class="shrink-0 text-ok" />
      <span>Pre-review findings ({activeFindings.length})</span>
    </span>
    {#if onCollapse}
      <button
        type="button"
        class="gp-icon-btn text-textMuted hover:text-textPrimary"
        data-size="sm"
        aria-label="Collapse findings rail"
        title="Collapse findings rail"
        data-testid="pre-review-collapse-rail"
        onclick={onCollapse}
      >
        <ChevronRight size={14} />
      </button>
    {/if}
  </div>

  <!-- Severity Filter Tabs -->
  <div class="flex shrink-0 flex-wrap items-center gap-1 bg-background/40 px-2.5 py-1.5" role="tablist" aria-label="Filter findings by severity">
    {#each FILTER_OPTIONS as opt (opt.value)}
      {@const count = countForFilter(opt.value)}
      {@const active = severityFilter === opt.value}
      <button
        type="button"
        role="tab"
        aria-selected={active}
        class="rounded px-2 py-0.5 text-micro font-medium transition-colors {active
          ? 'bg-surfaceHover text-textPrimary'
          : 'text-textMuted hover:bg-surfaceHover/60 hover:text-textPrimary'}"
        data-testid="pre-review-filter-{opt.value}"
        onclick={() => (severityFilter = opt.value)}
      >
        {opt.label}{#if opt.value !== "all" && count > 0} ({count}){/if}
      </button>
    {/each}
  </div>

  <!-- Scan Coverage / Partial-Scan Warning Banner -->
  {#if result}
    {@const used = formatPreReviewBytes(result.generation.diff_used_bytes)}
    {@const total = formatPreReviewBytes(result.generation.diff_total_bytes)}
    {#if result.generation.diff_truncated}
      <div
        class="mx-2 mt-2 shrink-0 rounded-lg border border-warn/35 bg-warn/10 px-2.5 py-2 text-micro text-textPrimary"
        role="status"
        data-testid="pre-review-partial-scan-banner"
      >
        <div class="flex items-center gap-1.5 font-semibold text-warn">
          <AlertTriangle size={12} class="shrink-0" />
          <span>Partial scan · {used} of {total} scanned</span>
        </div>
        <div class="mt-0.5 font-mono text-micro text-textMuted">
          {#if result.skipped_files > 0}
            {result.skipped_files} skipped file{result.skipped_files === 1 ? "" : "s"}
            {#if result.skipped_file_names.length > 0}
              : {result.skipped_file_names.slice(0, 4).join(", ")}{#if result.skipped_file_names.length > 4} (+{result.skipped_file_names.length - 4} more){/if}
            {/if}
          {:else}
            Diff exceeded the active model context budget; tail lines were omitted.
          {/if}
        </div>
      </div>
    {:else}
      <div
        class="shrink-0 bg-background/70 px-3 py-1.5 font-mono text-micro text-textMuted"
        data-testid="pre-review-scan-summary"
      >
        Scanned {used} of {total} · {result.skipped_files} skipped
      </div>
    {/if}

    {#if result.parse_warning || result.generation.warnings.length > 0}
      <div
        class="mx-2 mt-1.5 shrink-0 rounded-lg border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-textPrimary space-y-1"
        role="status"
        data-testid="pre-review-warnings"
      >
        {#each result.generation.warnings as warn, idx (idx)}
          <div class="flex items-start gap-1.5">
            <AlertTriangle size={11} class="mt-0.5 shrink-0 text-warn" />
            <span class="break-words">{warn}</span>
          </div>
        {/each}
      </div>
    {/if}
  {/if}

  <!-- Body -->
  <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-1.5" data-testid="pre-review-findings-list">
    {#if loading}
      <div class="rounded-lg border border-edge bg-background px-3 py-4 text-center text-meta text-textMuted" role="status">
        Scanning diff for bugs and regressions…
      </div>
    {:else if error}
      <div class="gp-notice space-y-2" data-tone="danger" role="alert">
        <p class="text-micro break-words">{error}</p>
        {#if onRetry}
          <button type="button" class="gp-btn" data-size="sm" onclick={onRetry}>
            Try again
          </button>
        {/if}
      </div>
    {:else if !result}
      <div class="rounded-lg border border-edge bg-background px-3 py-4 text-center text-meta text-textMuted">
        Run pre-review to scan this diff for bugs, regressions, and risky changes.
      </div>
    {:else if filteredFindings.length === 0}
      <div class="rounded-lg border border-edge bg-background px-3 py-4 text-center text-meta text-textMuted">
        {#if activeFindings.length === 0}
          No issues found in the scanned diff.
        {:else}
          No {severityFilter} findings in this diff.
        {/if}
      </div>
    {:else}
      {#each filteredFindings as finding (finding.id)}
        {@const selected = selectedFindingId === finding.id}
        {@const promoted = promotedIds.has(finding.id)}
        <div
          class="rounded-lg border transition-colors {selected
            ? 'border-accent/65 bg-surfaceHover/80'
            : 'border-edge bg-background hover:bg-surfaceHover/40'}"
          data-testid="pre-review-rail-item"
          data-severity={finding.severity}
        >
          <button
            type="button"
            class="w-full p-2.5 text-left"
            onclick={() => onSelectFinding?.(finding)}
          >
            <div class="flex items-center justify-between gap-2 mb-1">
              <div class="flex items-center gap-1.5 min-w-0 font-mono text-micro">
                <span class="truncate text-textMuted" title={finding.file_path}>
                  {findingBasename(finding.file_path)}
                </span>
                <span class="shrink-0 text-textMuted/80">
                  {findingLocationLabel(finding)}
                </span>
              </div>
              <span class="gp-chip shrink-0" data-tone={severityTone(finding.severity)}>
                {severityLabel(finding.severity)}
              </span>
            </div>
            <p class="text-meta font-medium text-textPrimary {selected ? 'break-words' : 'truncate'}">
              {finding.title}
            </p>
          </button>

          {#if selected}
            <div class="px-2.5 pb-2.5 pt-1 space-y-2">
              <p class="text-micro text-textMuted whitespace-pre-wrap break-words leading-relaxed">
                {finding.body}
              </p>
              {#if finding.suggestion}
                <pre class="max-h-24 overflow-auto rounded border border-edge bg-surface px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.suggestion}</pre>
              {/if}
              <div class="flex flex-wrap items-center gap-1.5">
                {#if onPromoteFinding}
                  <button
                    type="button"
                    class="gp-btn {promoted ? 'border-ok/35 bg-ok/15 text-ok' : ''}"
                    data-variant={promoted ? undefined : "primary"}
                    data-size="sm"
                    disabled={promoted}
                    onclick={() => onPromoteFinding?.(finding)}
                  >
                    {#if promoted}
                      <Check size={11} />
                      <span>Added to queue</span>
                    {:else}
                      <Plus size={11} />
                      <span>Add to review queue</span>
                    {/if}
                  </button>
                {/if}
                {#if onDismissFinding}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    onclick={() => onDismissFinding?.(finding.id)}
                  >
                    <X size={11} />
                    <span>Dismiss</span>
                  </button>
                {/if}
              </div>
            </div>
          {/if}
        </div>
      {/each}
    {/if}
  </div>
</aside>
