<script lang="ts">
  import { ExternalLink } from "@lucide/svelte";
  import Dialog from "../Dialog.svelte";
  import Skeleton from "../Skeleton.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import { formatByteCount } from "../../github/prOverview";
  import type { WorkflowRunLog } from "../../github/types";

  let {
    open = $bindable(false),
    repoPath,
    runId,
    title,
    url = "",
    onclose,
  }: {
    open?: boolean;
    repoPath: string;
    runId: number | null;
    title: string;
    url?: string;
    onclose?: () => void;
  } = $props();

  let loading = $state(false);
  let error = $state<string | null>(null);
  let result = $state<WorkflowRunLog | null>(null);
  let guard: AsyncGuard | null = null;

  async function loadLog() {
    if (!open || runId === null || !repoPath) return;
    guard?.cancel();
    const nextGuard = createAsyncGuard();
    guard = nextGuard;
    loading = true;
    error = null;
    result = null;
    try {
      const data = await invoke<WorkflowRunLog>("cmd_github_run_failed_log", {
        repoPath,
        runId,
      });
      if (nextGuard.isLive()) result = data;
    } catch (cause) {
      if (nextGuard.isLive()) {
        const copy = describeFailure({ verb: "load", object: `failed log for run #${runId}` }, cause);
        error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
    } finally {
      if (nextGuard.isLive()) loading = false;
    }
  }

  $effect(() => {
    if (open && runId !== null && repoPath) {
      void loadLog();
    } else {
      guard?.cancel();
      loading = false;
    }
    return () => {
      guard?.cancel();
    };
  });

  function handleClose() {
    open = false;
    onclose?.();
  }
</script>

<Dialog
  bind:open
  size="lg"
  title={title ? `Failed log: ${title}` : runId ? `Failed log: Run #${runId}` : "Failed log"}
  onclose={onclose}
>
  <div class="space-y-2.5" data-testid="run-log-modal">
    {#if runId !== null}
      <div class="text-meta text-textMuted font-mono">
        Actions run #{runId}
      </div>
    {/if}

    {#if loading}
      <div class="space-y-2 py-2" data-testid="run-log-loading" role="status">
        <div class="text-meta text-textMuted">Loading failed step logs…</div>
        <Skeleton variant="text" count={5} />
      </div>
    {:else if error}
      <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert" data-testid="run-log-error">
        <span class="min-w-0 flex-1">{error}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadLog()}>
          Try again
        </button>
      </div>
    {:else if result}
      {#if result.truncated}
        <div class="gp-notice" data-tone="warn" role="status" data-testid="run-log-truncated">
          <span>
            Showing the last {formatByteCount(result.log.length)} of {formatByteCount(result.total_bytes)}.
            {#if url}Open on GitHub for the complete log.{/if}
          </span>
        </div>
      {/if}
      {#if result.log.trim().length === 0}
        <div class="text-meta text-textMuted italic py-2" data-testid="run-log-empty">
          No failed step output was returned for this run.
        </div>
      {:else}
        <pre
          class="max-h-[55vh] overflow-auto rounded-lg border border-edge bg-background p-3 font-mono text-micro leading-relaxed text-textPrimary whitespace-pre-wrap break-words"
          data-testid="run-log-content"
        >{result.log}</pre>
      {/if}
    {/if}
  </div>

  {#snippet footer()}
    {#if url}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => void openExternalUrl(url)}
      >
        <ExternalLink size={13} />
        <span>Open on GitHub</span>
      </button>
    {/if}
    <button type="button" class="gp-btn" data-size="sm" onclick={handleClose}>
      Close
    </button>
  {/snippet}
</Dialog>
