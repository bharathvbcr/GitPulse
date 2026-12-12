<script lang="ts">
  import { ExternalLink, Search } from "@lucide/svelte";
  import { openExternal } from "../../desktop/openExternal";
  import {
    formatDuration,
    outcomeStatusLabel,
    outcomeTone,
  } from "../../github/runInspector";
  import type { PullRequestCheck } from "../../github/types";

  let {
    checks,
    onInspectCheck,
  }: {
    checks: PullRequestCheck[];
    onInspectCheck: (check: PullRequestCheck) => void;
  } = $props();

  const failedCount = $derived(checks.filter((c) => c.outcome === "failed").length);
  const inFlightCount = $derived(checks.filter((c) => c.outcome === "in_flight").length);
  const passedCount = $derived(checks.filter((c) => c.outcome === "passed").length);
  const firstFailedActionsCheck = $derived(
    checks.find((c) => c.outcome === "failed" && c.run_id !== null) ?? null,
  );
</script>

<div class="space-y-2" data-testid="pr-checks-panel">
  {#if checks.length === 0}
    <div class="text-textMuted italic">No CI checks reported for this pull request.</div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
      <div class="flex flex-wrap items-center gap-1.5 font-mono">
        {#if failedCount > 0}<span class="gp-chip" data-tone="danger">{failedCount} failed</span>{/if}
        {#if inFlightCount > 0}<span class="gp-chip" data-tone="warn">{inFlightCount} running</span>{/if}
        {#if passedCount > 0}<span class="gp-chip" data-tone="ok">{passedCount} passed</span>{/if}
      </div>
      {#if firstFailedActionsCheck}
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          data-testid="pr-inspect-first-failed-check"
          onclick={() => onInspectCheck(firstFailedActionsCheck)}
        >
          <Search size={11} />
          <span>Inspect failed job</span>
        </button>
      {/if}
    </div>
    <div class="space-y-1.5">
      {#each checks as check, idx (`${idx}:${check.name}:${check.workflow_name}:${check.job_id ?? ""}`)}
        {@const duration = formatDuration(check.started_at, check.completed_at)}
        <div class="flex flex-wrap items-center justify-between gap-2 rounded border border-border bg-background px-2.5 py-1.5 text-micro">
          <div class="flex items-center gap-2 min-w-0 flex-1">
            <span class="gp-chip shrink-0" data-tone={outcomeTone(check.outcome)}>
              {outcomeStatusLabel(check.outcome, check.status, check.conclusion)}
            </span>
            <span class="font-medium text-textPrimary truncate">{check.name}</span>
            {#if check.workflow_name}
              <span class="text-textMuted font-mono truncate">{check.workflow_name}</span>
            {/if}
          </div>
          <div class="flex items-center gap-2 shrink-0 font-mono text-textMuted">
            {#if duration}<span>{duration}</span>{/if}
            {#if check.run_id !== null}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="pr-check-inspect-btn"
                onclick={() => onInspectCheck(check)}
              >
                <Search size={11} />
                <span>Logs</span>
              </button>
            {/if}
            {#if check.url}
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                title="Open check on GitHub"
                aria-label={`Open ${check.name} on GitHub`}
                onclick={() => void openExternal(check.url)}
              >
                <ExternalLink size={11} />
              </button>
            {/if}
          </div>
        </div>
      {/each}
    </div>
  {/if}
</div>
