<script lang="ts">
  import { ChevronDown, ChevronRight, History, RotateCcw } from "@lucide/svelte";
  import type { CoverageVerificationHistory, CoverageVerificationRun } from "../coverage/types";
  import {
    formatSignedLineDelta,
    formatSignedPercentDelta,
    formatVerificationTrigger,
  } from "../coverage/verification";
  import { formatCoveragePercent } from "../coverage/format";

  let {
    history,
    open = $bindable(false),
    onRetry,
    onSelectFile,
    retryDisabled = false,
  }: {
    history: CoverageVerificationHistory | null;
    open?: boolean;
    onRetry: () => void;
    onSelectFile: (path: string) => void;
    retryDisabled?: boolean;
  } = $props();

  const runs = $derived(history?.runs ?? []);
  const latestRun = $derived(runs[0] ?? null);
  let selectedRunId = $state<string | null>(null);

  const activeRunId = $derived(
    selectedRunId && runs.some((r) => r.id === selectedRunId)
      ? selectedRunId
      : (latestRun?.id ?? null),
  );

  function deltaTone(delta: number): "success" | "danger" | "neutral" {
    if (delta > 0) return "success";
    if (delta < 0) return "danger";
    return "neutral";
  }

  function fileTone(status: string): "success" | "danger" | "neutral" {
    if (status === "improved" || status === "added") return "success";
    if (status === "regressed" || status === "removed") return "danger";
    return "neutral";
  }

  function formatTimestamp(ms: number): string {
    if (!Number.isFinite(ms) || ms <= 0) return "";
    try {
      return new Date(ms).toLocaleTimeString([], {
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
      });
    } catch {
      return "";
    }
  }

  function toggleRun(run: CoverageVerificationRun) {
    selectedRunId = activeRunId === run.id ? null : run.id;
  }
</script>

{#if runs.length > 0}
  <section
    aria-label="Coverage verification history"
    data-coverage-verification-drawer
    class="shrink-0 bg-surface/30 px-4 py-1.5 font-sans"
  >
    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        aria-expanded={open}
        aria-label={open ? "Collapse verification history" : "Expand verification history"}
        onclick={() => {
          open = !open;
        }}
      >
        {#if open}<ChevronDown size={12} />{:else}<ChevronRight size={12} />{/if}
        <History size={12} />
        <span>Verification history</span>
      </button>

      <span class="gp-chip text-micro" data-tone="neutral">
        {runs.length} {runs.length === 1 ? "run" : "runs"}
      </span>

      {#if latestRun}
        <span class="text-meta text-textMuted tabular-nums">
          {formatCoveragePercent(latestRun.overall.percentage)}
        </span>
        {#if latestRun.delta}
          <span
            class="gp-chip text-micro tabular-nums"
            data-tone={deltaTone(latestRun.delta.overall_percentage_delta)}
          >
            {formatSignedPercentDelta(latestRun.delta.overall_percentage_delta)}
            ({formatSignedLineDelta(latestRun.delta.overall_lines_hit_delta)})
          </span>
          {#if latestRun.delta.total_changed_files > 0}
            <span class="text-micro text-textMuted">
              {latestRun.delta.total_changed_files}
              {latestRun.delta.total_changed_files === 1 ? "file changed" : "files changed"}
            </span>
          {/if}
        {:else}
          <span class="text-micro text-textMuted">Baseline</span>
        {/if}
      {/if}

      <button
        type="button"
        class="gp-btn ml-auto"
        data-size="sm"
        disabled={retryDisabled}
        title="Open the agent prompt preloaded with runner failures, hints, and the latest verification delta"
        onclick={onRetry}
      >
        <RotateCcw size={11} />
        Try again with agent
      </button>
    </div>

    {#if open}
      <div class="mt-2 max-h-56 overflow-y-auto space-y-1.5 pr-1">
        {#each runs as run (run.id)}
          {@const isSelected = activeRunId === run.id}
          <div class="rounded border border-border/35 bg-surface/50 px-2.5 py-1.5">
            <div class="flex flex-wrap items-center gap-2 text-meta">
              <button
                type="button"
                class="flex items-center gap-1.5 text-left font-medium text-textPrimary hover:text-accent"
                aria-expanded={isSelected}
                onclick={() => toggleRun(run)}
              >
                {#if isSelected}<ChevronDown size={11} />{:else}<ChevronRight size={11} />{/if}
                <span>{formatVerificationTrigger(run.trigger)}</span>
              </button>

              {#if formatTimestamp(run.recorded_at_ms)}
                <span class="text-micro text-textMuted tabular-nums">
                  {formatTimestamp(run.recorded_at_ms)}
                </span>
              {/if}

              <span class="tabular-nums text-textPrimary">
                {formatCoveragePercent(run.overall.percentage)}
                <span class="text-micro text-textMuted">
                  ({run.overall.lines_hit}/{run.overall.lines_found})
                </span>
              </span>

              {#if run.delta}
                <span
                  class="gp-chip text-micro tabular-nums"
                  data-tone={deltaTone(run.delta.overall_percentage_delta)}
                >
                  {formatSignedPercentDelta(run.delta.overall_percentage_delta)}
                  · {formatSignedLineDelta(run.delta.overall_lines_hit_delta)}
                </span>
              {:else}
                <span class="gp-chip text-micro" data-tone="neutral">Baseline</span>
              {/if}

              {#if run.session_id}
                <span class="gp-chip text-micro" data-tone="neutral" title={`Terminal session ${run.session_id}`}>
                  {run.session_launcher ?? "agent"}{run.session_status ? ` · ${run.session_status}` : ""}
                </span>
              {/if}
            </div>

            {#if isSelected && run.delta}
              {#if run.delta.languages.length > 0}
                <div class="mt-1.5 flex flex-wrap items-center gap-1.5 text-micro">
                  <span class="text-textMuted">Languages:</span>
                  {#each run.delta.languages as lang (lang.language)}
                    <span
                      class="gp-chip tabular-nums"
                      data-tone={deltaTone(lang.percentage_delta)}
                    >
                      {lang.language} {formatSignedPercentDelta(lang.percentage_delta)}
                    </span>
                  {/each}
                </div>
              {/if}

              {#if run.delta.files.length > 0}
                <div class="mt-1.5 space-y-1">
                  <div class="text-micro text-textMuted">
                    Changed files ({run.delta.total_changed_files}):
                  </div>
                  <ul class="space-y-0.5">
                    {#each run.delta.files.slice(0, 20) as file (file.path)}
                      <li class="flex items-center justify-between gap-2 text-micro">
                        <button
                          type="button"
                          class="min-w-0 truncate font-mono text-left text-textPrimary hover:text-accent hover:underline"
                          title={file.path}
                          onclick={() => onSelectFile(file.path)}
                        >
                          {file.path}
                        </button>
                        <span class="flex shrink-0 items-center gap-1.5 tabular-nums">
                          <span class="text-textMuted">
                            {formatCoveragePercent(file.previous_percentage)} → {formatCoveragePercent(file.current_percentage)}
                          </span>
                          <span class="gp-chip" data-tone={fileTone(file.status)}>
                            {formatSignedPercentDelta(file.percentage_delta)}
                          </span>
                        </span>
                      </li>
                    {/each}
                  </ul>
                  {#if run.delta.total_changed_files > 20}
                    <p class="text-micro text-textMuted">
                      Showing top 20 of {run.delta.total_changed_files} changed files.
                    </p>
                  {/if}
                </div>
              {:else}
                <p class="mt-1 text-micro text-textMuted">No file-level coverage changes since the previous run.</p>
              {/if}
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </section>
{/if}
