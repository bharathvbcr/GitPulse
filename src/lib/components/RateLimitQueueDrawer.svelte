<script lang="ts">
  import {
    AlertTriangle,
    ArrowUpToLine,
    Clock,
    GripVertical,
    Pause,
    Play,
    X,
  } from "@lucide/svelte";
  import {
    formatCountdown,
    rateLimitQueueStore,
  } from "../stores/rateLimitQueue.svelte";
  import {
    cancelRateLimitLane,
    confirmStaleRateLimitLanes,
    groupRateLimitEntries,
    promoteRateLimitLane,
    providerDisplayName,
    reorderRateLimitLanes,
    resumeRateLimitLaneNow,
    setRateLimitQueuePaused,
    updateRateLimitPolicy,
    type ProjectedQueueLane,
  } from "../stores/rateLimitQueueHelpers";
  import { LAYERS } from "../ui/layers";
  import Toggle from "./Toggle.svelte";

  let draggingSessionId = $state<string | null>(null);
  let draggingProvider = $state<string | null>(null);
  let dragOverSessionId = $state<string | null>(null);

  let totalCount = $derived(rateLimitQueueStore.totalCount);
  let staleCount = $derived(rateLimitQueueStore.staleCount);
  let paused = $derived(rateLimitQueueStore.paused);
  let groups = $derived(
    groupRateLimitEntries(rateLimitQueueStore.snapshot, rateLimitQueueStore.nowMs),
  );
  let activePolicy = $derived(rateLimitQueueStore.activePolicy);
  let policies = $derived(rateLimitQueueStore.snapshot.policies);

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && rateLimitQueueStore.drawerOpen) {
      event.preventDefault();
      rateLimitQueueStore.closeDrawer();
    }
  }

  function handleDragStart(event: DragEvent, provider: string, sessionId: string) {
    draggingProvider = provider;
    draggingSessionId = sessionId;
    if (event.dataTransfer) {
      event.dataTransfer.effectAllowed = "move";
      event.dataTransfer.setData("text/plain", sessionId);
    }
  }

  function handleDragOver(event: DragEvent, provider: string, targetSessionId: string) {
    if (!draggingSessionId || draggingProvider !== provider) return;
    event.preventDefault();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = "move";
    }
    dragOverSessionId = targetSessionId;
  }

  function handleDragEnd() {
    draggingSessionId = null;
    draggingProvider = null;
    dragOverSessionId = null;
  }

  async function handleDrop(
    event: DragEvent,
    provider: string,
    lanes: ProjectedQueueLane[],
    targetSessionId: string,
  ) {
    event.preventDefault();
    const sourceId = draggingSessionId;
    const sourceProvider = draggingProvider;
    handleDragEnd();
    if (!sourceId || sourceProvider !== provider || sourceId === targetSessionId) return;

    const ordered = lanes.map((l) => l.entry.session_id);
    const fromIdx = ordered.indexOf(sourceId);
    const toIdx = ordered.indexOf(targetSessionId);
    if (fromIdx === -1 || toIdx === -1) return;
    ordered.splice(fromIdx, 1);
    ordered.splice(toIdx, 0, sourceId);
    await reorderRateLimitLanes(provider, ordered);
  }

  async function togglePauseAll() {
    await setRateLimitQueuePaused(!paused);
  }

  async function toggleAutoResume(next: boolean) {
    await updateRateLimitPolicy({
      ...activePolicy,
      auto_resume_enabled: next,
    });
  }

  async function updateMaxAttempts(event: Event) {
    const raw = Number.parseInt((event.currentTarget as HTMLInputElement).value, 10);
    if (!Number.isFinite(raw)) return;
    const clamped = Math.max(1, Math.min(20, raw));
    await updateRateLimitPolicy({
      ...activePolicy,
      max_attempts: clamped,
    });
  }

  async function updateStaggerSeconds(event: Event) {
    const raw = Number.parseInt((event.currentTarget as HTMLInputElement).value, 10);
    if (!Number.isFinite(raw)) return;
    const clamped = Math.max(1, Math.min(120, raw));
    await updateRateLimitPolicy({
      ...activePolicy,
      stagger_interval_ms: clamped * 1000,
    });
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if rateLimitQueueStore.drawerOpen}
  <button
    type="button"
    aria-label="Close Rate-Limit Queue"
    class="fixed inset-0 bg-black/25 transition-opacity border-0 p-0 cursor-default"
    style:z-index={LAYERS.OVERLAY}
    onclick={() => rateLimitQueueStore.closeDrawer()}
  ></button>

  <div
    role="dialog"
    aria-modal="false"
    aria-label="Rate-Limit Queue"
    data-testid="rate-limit-queue-drawer"
    style:z-index={LAYERS.MODAL}
    class="fixed top-0 right-0 bottom-0 w-[380px] max-w-[92vw] bg-surface border-l border-edge flex flex-col shadow-2xl text-textPrimary"
  >
    <!-- Drawer Header -->
    <div class="px-4 py-3 border-b border-edge flex items-start justify-between gap-2 shrink-0 bg-background/70">
      <div class="min-w-0">
        <h2 class="text-sm font-semibold text-textPrimary leading-tight">Rate-Limit Queue</h2>
        <p class="text-xs text-textMuted mt-0.5 tabular-nums">
          {#if totalCount === 0}
            No sessions paused · Persisted across restarts
          {:else}
            {totalCount} {totalCount === 1 ? "session" : "sessions"} paused · {paused ? "Dispatch paused" : "Persisted across restarts"}
          {/if}
        </p>
      </div>
      <div class="flex items-center gap-1.5 shrink-0">
        <button
          type="button"
          data-testid="rate-limit-pause-all-btn"
          onclick={() => void togglePauseAll()}
          class="inline-flex items-center gap-1 px-2.5 py-1 rounded-md text-meta font-medium border border-edge bg-surfaceHover text-textPrimary hover:bg-background transition-colors cursor-pointer"
        >
          {#if paused}
            <Play size={12} />
            <span>Resume all</span>
          {:else}
            <Pause size={12} />
            <span>Pause all</span>
          {/if}
        </button>
        <button
          type="button"
          aria-label="Close Rate-Limit Queue drawer"
          title="Close drawer"
          onclick={() => rateLimitQueueStore.closeDrawer()}
          class="p-1 rounded-md text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-colors cursor-pointer"
        >
          <X size={15} />
        </button>
      </div>
    </div>

    {#if rateLimitQueueStore.error}
      <div class="mx-3 mt-3 px-3 py-2 rounded-lg bg-danger/10 border border-danger text-xs text-danger" role="alert">
        {rateLimitQueueStore.error}
      </div>
    {/if}

    {#if staleCount > 0}
      <div
        data-testid="rate-limit-stale-banner"
        class="mx-3 mt-3 p-3 rounded-lg bg-warn/10 border border-warn/35 text-xs space-y-2 shrink-0"
        role="status"
      >
        <div class="flex items-start gap-2">
          <AlertTriangle size={14} class="text-warn shrink-0 mt-0.5" />
          <div class="min-w-0">
            <p class="font-medium text-textPrimary">
              {staleCount} stale {staleCount === 1 ? "session" : "sessions"} waiting for confirmation
            </p>
            <p class="text-textMuted mt-0.5">
              More than 2 hours elapsed since scheduled reset. Confirm before dispatching.
            </p>
          </div>
        </div>
        <div class="flex items-center gap-1.5 pl-5">
          <button
            type="button"
            data-testid="rate-limit-confirm-stale-btn"
            onclick={() => void confirmStaleRateLimitLanes(true)}
            class="px-2.5 py-1 rounded-md bg-accent text-onAccent text-meta font-medium hover:brightness-110 transition-colors cursor-pointer"
          >
            Resume stale
          </button>
          <button
            type="button"
            data-testid="rate-limit-dismiss-stale-btn"
            onclick={() => void confirmStaleRateLimitLanes(false)}
            class="px-2.5 py-1 rounded-md bg-surface border border-edge text-textMuted text-meta font-medium hover:bg-surfaceHover hover:text-textPrimary transition-colors cursor-pointer"
          >
            Dismiss stale
          </button>
        </div>
      </div>
    {/if}

    <!-- Scrollable Body -->
    <div class="flex-1 overflow-y-auto p-3 space-y-4 min-h-0">
      {#if groups.length === 0}
        <div class="py-12 px-4 text-center space-y-2">
          <div class="w-9 h-9 rounded-lg bg-surfaceHover border border-edgeSoft flex items-center justify-center mx-auto text-textMuted">
            <Clock size={16} />
          </div>
          <p class="text-xs font-medium text-textPrimary">No rate-limited sessions queued</p>
          <p class="text-meta text-textMuted leading-relaxed">
            When Claude Code or Codex sessions hit a usage limit in Mavi or terminals, they queue here automatically and survive sleep or restarts.
          </p>
        </div>
      {:else}
        {#each groups as group (group.provider)}
          <section class="space-y-2" data-testid="rate-limit-provider-{group.provider}">
            <div class="flex items-center justify-between px-1">
              <div class="flex items-center gap-2 min-w-0">
                <span class="w-2 h-2 rounded-full bg-warn shrink-0"></span>
                <span class="text-xs font-semibold text-textPrimary truncate">{group.displayName}</span>
                {#if !group.policy.auto_resume_enabled}
                  <span class="px-1.5 py-0.5 rounded bg-surfaceHover text-faint text-micro font-medium">
                    Manual
                  </span>
                {/if}
              </div>
              <span class="font-mono text-meta text-warn tabular-nums shrink-0">
                {#if paused}
                  Paused
                {:else if group.nextResetAtMs === null}
                  Confirm required
                {:else if group.nextResetRemainingMs <= 0}
                  Ready
                {:else}
                  Resets in {formatCountdown(group.nextResetRemainingMs)}
                {/if}
              </span>
            </div>

            <div class="space-y-2" role="list">
              {#each group.lanes as lane (lane.entry.session_id)}
                {@const isBusy = rateLimitQueueStore.busySessionId === lane.entry.session_id}
                {@const isDropTarget = dragOverSessionId === lane.entry.session_id && draggingSessionId !== lane.entry.session_id}
                <div
                  role="listitem"
                  draggable="true"
                  ondragstart={(e) => handleDragStart(e, group.provider, lane.entry.session_id)}
                  ondragover={(e) => handleDragOver(e, group.provider, lane.entry.session_id)}
                  ondragend={handleDragEnd}
                  ondrop={(e) => void handleDrop(e, group.provider, group.lanes, lane.entry.session_id)}
                  data-testid="rate-limit-lane-{lane.entry.session_id}"
                  class="group rounded-lg bg-background border p-2.5 transition-colors {isDropTarget ? 'border-accent ring-1 ring-accent/40' : 'border-edge hover:border-edgeStrong'}"
                >
                  <div class="flex items-start gap-2">
                    <span
                      class="text-faint group-hover:text-textMuted cursor-grab mt-0.5 shrink-0"
                      title="Drag to reorder priority"
                    >
                      <GripVertical size={14} />
                    </span>
                    <div class="flex-1 min-w-0">
                      <div class="flex items-center justify-between gap-1.5">
                        <span class="text-xs font-medium text-textPrimary truncate">
                          #{lane.rank} {lane.displayTitle}
                        </span>
                        {#if lane.rank > 1}
                          <button
                            type="button"
                            title="Promote to front (#1)"
                            aria-label="Promote {lane.displayTitle} to front"
                            disabled={isBusy}
                            onclick={() => void promoteRateLimitLane(lane.entry.session_id)}
                            class="p-0.5 rounded text-faint hover:text-textPrimary hover:bg-surfaceHover transition-colors cursor-pointer shrink-0"
                          >
                            <ArrowUpToLine size={12} />
                          </button>
                        {/if}
                      </div>

                      <div class="flex items-center flex-wrap gap-x-1.5 gap-y-0.5 mt-1 font-mono text-meta text-textMuted">
                        <span>{lane.entry.target_kind === "mavi" ? "Mavi" : "Terminal"}</span>
                        <span class="text-faint">·</span>
                        <span class="truncate max-w-[140px]" title={lane.entry.repo_path ?? lane.repoLabel}>
                          {lane.repoLabel}
                        </span>
                        <span class="text-faint">·</span>
                        {#if lane.entry.stale_requires_confirm}
                          <span class="text-warn">Stale · confirm</span>
                        {:else if lane.rank === 1}
                          <span class="text-warn tabular-nums">
                            Next at {formatCountdown(lane.remainingMs)}
                          </span>
                        {:else}
                          <span class="tabular-nums">
                            Staggered +{lane.staggerOffsetSec}s ({formatCountdown(lane.remainingMs)})
                          </span>
                        {/if}
                      </div>

                      {#if lane.entry.last_error}
                        <p class="mt-1 text-micro text-textMuted truncate" title={lane.entry.last_error}>
                          {lane.entry.last_error}
                        </p>
                      {/if}

                      <div class="flex items-center gap-1.5 mt-2">
                        <button
                          type="button"
                          disabled={isBusy}
                          data-testid="rate-limit-resume-{lane.entry.session_id}"
                          onclick={() => void resumeRateLimitLaneNow(lane.entry.session_id)}
                          class="px-2.5 py-1 rounded-md bg-accent text-onAccent text-meta font-medium hover:brightness-110 transition-colors disabled:opacity-50 cursor-pointer"
                        >
                          Resume now
                        </button>
                        <button
                          type="button"
                          disabled={isBusy}
                          data-testid="rate-limit-cancel-{lane.entry.session_id}"
                          onclick={() => void cancelRateLimitLane(lane.entry.session_id)}
                          class="px-2.5 py-1 rounded-md bg-surface border border-edge text-textMuted text-meta font-medium hover:bg-surfaceHover hover:text-textPrimary transition-colors disabled:opacity-50 cursor-pointer"
                        >
                          Cancel
                        </button>
                      </div>
                    </div>
                  </div>
                </div>
              {/each}
            </div>
          </section>
        {/each}
      {/if}
    </div>

    <!-- Drawer Footer: Per-Provider Policy Controls -->
    <div class="px-3 py-2.5 border-t border-edge bg-background/80 shrink-0 space-y-2">
      <div class="flex items-center justify-between gap-2">
        <span class="gp-label text-meta text-textMuted">Policy</span>
        <div class="flex items-center gap-1">
          {#each policies as p (p.provider)}
            <button
              type="button"
              onclick={() => rateLimitQueueStore.setSelectedPolicyProvider(p.provider)}
              class="px-2 py-0.5 rounded text-micro font-medium transition-colors cursor-pointer {activePolicy.provider === p.provider ? 'bg-accent/15 text-accent border border-accent/35' : 'text-textMuted hover:text-textPrimary hover:bg-surfaceHover border border-transparent'}"
            >
              {providerDisplayName(p.provider)}
            </button>
          {/each}
        </div>
      </div>

      <div class="flex items-center justify-between gap-2">
        <div class="min-w-0">
          <Toggle
            checked={activePolicy.auto_resume_enabled}
            label="Auto-resume enabled"
            onchange={(next) => void toggleAutoResume(next)}
          />
        </div>

        <div class="flex items-center gap-1.5 font-mono text-micro text-textMuted shrink-0">
          <label class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-surface border border-edge">
            <span>Max:</span>
            <input
              type="number"
              min="1"
              max="20"
              value={activePolicy.max_attempts}
              onchange={(e) => void updateMaxAttempts(e)}
              aria-label="Max retries"
              data-testid="rate-limit-policy-max-attempts"
              class="w-7 bg-transparent text-textPrimary text-right focus:outline-none tabular-nums"
            />
          </label>
          <label class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-surface border border-edge">
            <span>Stagger:</span>
            <input
              type="number"
              min="1"
              max="120"
              value={Math.round(activePolicy.stagger_interval_ms / 1000)}
              onchange={(e) => void updateStaggerSeconds(e)}
              aria-label="Stagger interval in seconds"
              data-testid="rate-limit-policy-stagger"
              class="w-7 bg-transparent text-textPrimary text-right focus:outline-none tabular-nums"
            />
            <span>s</span>
          </label>
        </div>
      </div>
    </div>
  </div>
{/if}
