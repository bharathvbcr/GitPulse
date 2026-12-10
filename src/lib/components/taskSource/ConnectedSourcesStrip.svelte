<script lang="ts">
  import { Check, CloudDownload, RefreshCw, Settings2, X } from "@lucide/svelte";
  import type {
    ExternalTrackerKind,
    TaskSourceKind,
    TaskSourceStatus,
  } from "../../taskSource/client";

  export interface PendingOutboundStatusPrompt {
    taskId: string;
    taskTitle: string;
    sourceKind: ExternalTrackerKind;
    externalId: string;
    repoSlug?: string | null;
    targetState: string;
  }

  let {
    sources = [],
    totalPendingOutbox = 0,
    syncingKind = null,
    syncNotice = null,
    syncError = null,
    pendingOutboundPrompt = null,
    outboundBusy = false,
    onOpenDrawer,
    onSyncNow,
    onConfirmOutbound,
    onDismissOutbound,
  }: {
    sources?: TaskSourceStatus[];
    totalPendingOutbox?: number;
    syncingKind?: TaskSourceKind | null;
    syncNotice?: string | null;
    syncError?: string | null;
    pendingOutboundPrompt?: PendingOutboundStatusPrompt | null;
    outboundBusy?: boolean;
    onOpenDrawer?: (kind?: ExternalTrackerKind) => void;
    onSyncNow?: (kind?: ExternalTrackerKind) => void;
    onConfirmOutbound?: (prompt: PendingOutboundStatusPrompt) => void;
    onDismissOutbound?: () => void;
  } = $props();

  const connectedSources = $derived(
    sources.filter((s) => s.availability === "ready" && s.enabled),
  );

  function formatLastSync(epochSec: number | null | undefined): string {
    if (!epochSec) return "Never synced";
    const diffSec = Math.max(0, Math.floor(Date.now() / 1000) - epochSec);
    if (diffSec < 60) return "Just now";
    if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
    if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
    return `${Math.floor(diffSec / 86400)}d ago`;
  }

  function asExternalKind(kind: TaskSourceKind): ExternalTrackerKind {
    if (kind === "jira" || kind === "linear" || kind === "trello") return kind;
    return "github";
  }
</script>

<section
  class="sources-strip"
  aria-label="Connected external task sources"
  data-testid="connected-sources-strip"
>
  <div class="strip-row">
    <div class="strip-left">
      <span class="gp-label">Sources</span>
      {#if connectedSources.length === 0}
        <span class="text-micro text-textMuted">
          Connect GitHub Issues, Jira, Linear, or Trello for incremental sync
        </span>
      {:else}
        <div class="source-chips" role="list">
          {#each connectedSources as src (src.kind)}
            <button
              type="button"
              class="gp-chip inline-flex items-center gap-1.5 cursor-pointer"
              data-tone="ok"
              data-testid={`source-chip-${src.kind}`}
              title={`${src.label} · ${formatLastSync(src.last_sync_at)}`}
              onclick={() => onOpenDrawer?.(asExternalKind(src.kind))}
            >
              <span>{src.label}</span>
              <span class="chip-meta">{formatLastSync(src.last_sync_at)}</span>
              {#if src.pending_outbox_count > 0}
                <span class="chip-badge" title="Pending confirmed outbound writes">
                  {src.pending_outbox_count}
                </span>
              {/if}
            </button>
          {/each}
        </div>
      {/if}
    </div>

    <div class="strip-actions">
      {#if totalPendingOutbox > 0}
        <span
          class="gp-chip"
          data-tone="warn"
          data-testid="pending-outbox-badge"
          title="Confirmed outbound status updates queued for delivery"
        >
          Outbox: {totalPendingOutbox} pending
        </span>
      {/if}
      {#if connectedSources.length > 0}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={syncingKind !== null}
          data-testid="sources-sync-now-btn"
          onclick={() => onSyncNow?.()}
        >
          <RefreshCw size={11} class={syncingKind !== null ? "animate-spin" : ""} />
          <span>{syncingKind ? `Syncing ${syncingKind}…` : "Sync now"}</span>
        </button>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="sources-manage-btn"
        onclick={() => onOpenDrawer?.()}
      >
        {#if connectedSources.length === 0}
          <CloudDownload size={11} />
          <span>Connect sources</span>
        {:else}
          <Settings2 size={11} />
          <span>Sources</span>
        {/if}
      </button>
    </div>
  </div>

  {#if syncError}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="sources-sync-error">
      {syncError}
    </div>
  {:else if syncNotice}
    <div class="gp-notice text-meta" data-tone="ok" role="status" data-testid="sources-sync-notice">
      {syncNotice}
    </div>
  {/if}

  {#if pendingOutboundPrompt}
    <div
      class="outbound-confirm-bar gp-notice"
      data-tone="warn"
      role="region"
      aria-label="Confirm outbound tracker status update"
      data-testid="outbound-confirm-bar"
    >
      <span class="text-meta">
        Sync status change (<strong>{pendingOutboundPrompt.targetState}</strong>) for
        <strong>{pendingOutboundPrompt.externalId}</strong> to
        <strong>{pendingOutboundPrompt.sourceKind}</strong>?
      </span>
      <div class="outbound-actions">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={outboundBusy}
          data-testid="outbound-confirm-btn"
          onclick={() => onConfirmOutbound?.(pendingOutboundPrompt)}
        >
          <Check size={11} />
          <span>{outboundBusy ? "Queueing…" : "Confirm & sync"}</span>
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Dismiss outbound status sync"
          disabled={outboundBusy}
          onclick={() => onDismissOutbound?.()}
        >
          <X size={12} />
        </button>
      </div>
    </div>
  {/if}
</section>

<style>
  .sources-strip {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 6px 14px;
    border-bottom: 1px solid rgb(var(--c-border) / 0.65);
    background: rgb(var(--c-surface) / 0.55);
  }
  .strip-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .strip-left {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
  }
  .source-chips {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .chip-meta {
    opacity: 0.78;
    font-weight: 400;
  }
  .chip-badge {
    font-family: var(--font-mono);
    font-weight: 600;
    padding: 0 4px;
    border-radius: var(--gp-r-xs);
    background: rgb(var(--c-accent) / 0.2);
  }
  .strip-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .outbound-confirm-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }
  .outbound-actions {
    display: flex;
    align-items: center;
    gap: 6px;
  }
</style>
