<script lang="ts">
  import { ExternalLink } from "@lucide/svelte";
  import { openExternal } from "../../desktop/openExternal";
  import type { PullRequestCheck } from "../../github/types";

  let {
    checks,
  }: {
    checks: PullRequestCheck[];
  } = $props();

  function checkTone(outcome: PullRequestCheck["outcome"]): "ok" | "danger" | "warn" | "neutral" {
    if (outcome === "passed") return "ok";
    if (outcome === "failed") return "danger";
    if (outcome === "in_flight") return "warn";
    return "neutral";
  }
</script>

<div class="space-y-1.5" data-testid="pr-checks-panel">
  {#if checks.length === 0}
    <div class="text-textMuted italic">No CI checks reported for this pull request.</div>
  {:else}
    {#each checks as check, idx (`${idx}:${check.name}:${check.workflow_name}`)}
      <div class="flex flex-wrap items-center justify-between gap-2 rounded border border-border bg-background px-2.5 py-1.5 text-micro">
        <div class="flex items-center gap-2 min-w-0 flex-1">
          <span class="gp-chip shrink-0" data-tone={checkTone(check.outcome)}>{check.outcome.replace(/_/g, " ")}</span>
          <span class="font-medium text-textPrimary truncate">{check.name}</span>
          {#if check.workflow_name}
            <span class="text-textMuted font-mono truncate">{check.workflow_name}</span>
          {/if}
        </div>
        <div class="flex items-center gap-2 shrink-0 font-mono text-textMuted">
          {#if check.conclusion}<span>{check.conclusion.toLowerCase().replace(/_/g, " ")}</span>{/if}
          {#if check.url}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => void openExternal(check.url)}
            >
              <ExternalLink size={11} />
              <span>Details</span>
            </button>
          {/if}
        </div>
      </div>
    {/each}
  {/if}
</div>
