<script lang="ts">
  /**
   * Reusable on-demand panel that fetches and displays bounded failed-step
   * logs for a single GitHub Actions workflow run (`cmd_github_run_failed_log`).
   * Mounts only when the user explicitly expands a failed check or run row.
   */
  import { ExternalLink } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { openExternal } from "../../desktop/openExternal";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { formatByteSize } from "../../github/prDetailView";
  import type { RunFailedLog } from "../../github/types";
  import Skeleton from "../Skeleton.svelte";

  let {
    repoPath,
    runId,
    externalUrl = "",
    compact = false,
  }: {
    repoPath: string;
    runId: number;
    externalUrl?: string;
    compact?: boolean;
  } = $props();

  let result = $state<RunFailedLog | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;

  async function fetchLog() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    loadError = null;
    try {
      const next = await invoke<RunFailedLog>("cmd_github_run_failed_log", { repoPath, runId });
      if (guard.isLive()) result = next;
    } catch (error) {
      if (guard.isLive()) {
        const copy = describeFailure({ verb: "load", object: `failed log for run #${runId}` }, error);
        loadError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  $effect(() => {
    void `${repoPath}:${runId}`;
    result = null;
    void fetchLog();
    return () => inflight?.cancel();
  });

  async function handleOpenExternal() {
    if (!externalUrl) return;
    try {
      await openExternal(externalUrl);
    } catch {
      // Ignore opener failures in headless/test environments.
    }
  }
</script>

<div
  data-run-failed-log={runId}
  class="{compact ? 'mt-1.5 p-2' : 'mt-2 p-2.5'} rounded-lg border border-edge bg-background/80 space-y-2 text-xs"
>
  {#if loading && !result}
    <Skeleton variant="text" count={3} />
  {:else if loadError}
    <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{loadError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void fetchLog()}>
        Try again
      </button>
    </div>
  {:else if result}
    {#if result.truncated}
      <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="warn" role="status">
        <span class="min-w-0 flex-1">
          Showing first {formatByteSize(result.log.length)} of {formatByteSize(result.total_bytes)} failed log output.
        </span>
        {#if externalUrl}
          <button
            type="button"
            class="gp-btn shrink-0 inline-flex items-center gap-1"
            data-size="sm"
            onclick={() => void handleOpenExternal()}
          >
            <span>Open full log on GitHub</span>
            <ExternalLink size={12} />
          </button>
        {/if}
      </div>
    {/if}
    {#if result.log.trim()}
      <pre class="max-h-72 overflow-auto rounded-md border border-edge bg-surface/70 p-2 font-mono text-micro leading-relaxed text-textPrimary whitespace-pre-wrap break-words">{result.log}</pre>
    {:else}
      <div class="text-meta text-textMuted italic">No failed log output was returned for this run.</div>
    {/if}
  {/if}
</div>
