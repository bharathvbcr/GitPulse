<script lang="ts">
  import {
    ArrowUp,
    CheckCircle2,
    Clock,
    MessagesSquare,
    Pause,
    Play,
    SquareTerminal,
    X,
  } from "@lucide/svelte";
  import { LAYERS } from "../ui/layers";
  import {
    formatClockTime,
    formatCountdown,
    formatJitter,
    providerDisplayName,
    rateGovernorStore,
    type ProviderRecoverySnapshot,
    type QueuedRecovery,
  } from "../stores/rateGovernorStore.svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose: () => void;
  } = $props();

  let selectedProvider = $state<string>("all");

  let providers = $derived(rateGovernorStore.providers);

  let activeProviders = $derived.by(() => {
    if (selectedProvider === "all") return providers;
    const match = providers.filter((p) => p.provider === selectedProvider);
    return match.length > 0 ? match : providers;
  });

  let maxConcurrentLabel = $derived.by(() => {
    const first = activeProviders[0];
    return first ? `max ${first.maxConcurrent} concurrent` : "staggered concurrency";
  });

  let totalQueued = $derived(rateGovernorStore.totalQueued);

  function handleKeydown(event: KeyboardEvent) {
    if (isOpen && event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }

  function statusTone(item: QueuedRecovery): "warn" | "accent" | "danger" | "neutral" {
    if (item.status === "resuming") return "accent";
    if (item.status === "failed") return "danger";
    if (item.status === "paused") return "neutral";
    return "warn";
  }

  function statusLabel(item: QueuedRecovery): string {
    if (item.status === "resuming") return "Resuming";
    if (item.status === "failed") return "Failed";
    if (item.status === "paused") return "Paused";
    return "Queued";
  }

  function providerPauseButtonLabel(provider: ProviderRecoverySnapshot): string {
    return provider.autoResumeEnabled ? "Pause all" : "Resume all";
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <div
    class="fixed inset-0 bg-black/25"
    style:z-index={LAYERS.MODAL - 1}
    aria-hidden="true"
    onclick={onClose}
  ></div>

  <div
    class="rg-drawer fixed top-0 right-0 bottom-0 w-80 max-w-[calc(100vw-20px)] flex flex-col bg-surface border-l border-edge shadow-float text-textPrimary"
    style:z-index={LAYERS.MODAL}
    role="dialog"
    aria-modal="true"
    aria-label="Recovery Queue"
    data-testid="rate-governor-drawer"
  >
    <header class="flex items-start justify-between gap-2 px-3.5 py-3 border-b border-edge">
      <div class="min-w-0">
        <div class="flex items-center gap-2">
          <h2 class="text-xs font-semibold text-textPrimary">Recovery Queue</h2>
          {#if totalQueued > 0}
            <span class="gp-chip" data-tone="warn">{totalQueued}</span>
          {/if}
        </div>
        <p class="text-micro text-textMuted mt-0.5">
          Staggered release · {maxConcurrentLabel}
        </p>
      </div>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        data-size="sm"
        aria-label="Close Recovery Queue"
        onclick={onClose}
      >
        <X size={14} aria-hidden="true" />
      </button>
    </header>

    {#if providers.length > 0}
      <div class="flex items-center gap-1.5 px-3.5 py-2 border-b border-edge/70 overflow-x-auto">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={selectedProvider === "all" ? "primary" : "ghost"}
          onclick={() => (selectedProvider = "all")}
        >
          All ({totalQueued})
        </button>
        {#each providers as prov (prov.provider)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant={selectedProvider === prov.provider ? "primary" : "ghost"}
            onclick={() => (selectedProvider = prov.provider)}
          >
            {providerDisplayName(prov.provider)} ({prov.queued.length})
          </button>
        {/each}
      </div>
    {/if}

    <div class="flex-1 min-h-0 overflow-y-auto p-3 space-y-3">
      {#if activeProviders.length === 0 || totalQueued === 0}
        <div
          class="flex flex-col items-center justify-center text-center py-10 px-4 gap-2"
          data-testid="rate-governor-empty"
        >
          <CheckCircle2 size={20} class="text-ok" aria-hidden="true" />
          <p class="text-xs font-medium text-textPrimary">All providers healthy</p>
          <p class="text-micro text-textMuted">
            No Mavi threads or terminal sessions are waiting on a usage-limit reset.
          </p>
        </div>
      {:else}
        {#each activeProviders as prov (prov.provider)}
          {@const provRemaining = rateGovernorStore.remainingCooldownMs(prov)}
          <section class="space-y-2" aria-label="{providerDisplayName(prov.provider)} queue">
            <div class="flex items-center justify-between gap-2">
              <div class="min-w-0">
                <div class="flex items-center gap-1.5 text-micro font-medium text-textPrimary">
                  <span>{providerDisplayName(prov.provider)}</span>
                  {#if provRemaining > 0}
                    <span class="font-mono tabular-nums text-warn">
                      {formatCountdown(provRemaining)}
                    </span>
                  {/if}
                  {#if prov.resetAtMs}
                    <span class="text-textMuted">({formatClockTime(prov.resetAtMs)})</span>
                  {/if}
                </div>
                {#if prov.lastReason}
                  <p class="text-micro text-textMuted truncate" title={prov.lastReason}>
                    {prov.lastReason}
                  </p>
                {/if}
              </div>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="ghost"
                data-size="sm"
                onclick={() =>
                  void rateGovernorStore.setProviderAutoResume(
                    prov.provider,
                    !prov.autoResumeEnabled,
                  )}
              >
                {#if prov.autoResumeEnabled}
                  <Pause size={10} aria-hidden="true" />
                {:else}
                  <Play size={10} aria-hidden="true" />
                {/if}
                <span>{providerPauseButtonLabel(prov)}</span>
              </button>
            </div>

            {#each prov.queued as item, index (item.sessionId)}
              {@const itemRemaining = rateGovernorStore.remainingForItemMs(item)}
              {@const busy = rateGovernorStore.busySessions.has(item.sessionId)}
              <article
                class="gp-card p-2.5 space-y-2 border border-edge bg-background/70 rounded-lg"
                data-testid="rate-governor-item"
                data-session-id={item.sessionId}
              >
                <div class="flex items-start justify-between gap-2">
                  <div class="flex items-start gap-2 min-w-0">
                    <span
                      class="text-micro font-mono tabular-nums px-1.5 py-0.5 rounded bg-surface border border-edge text-textMuted shrink-0"
                    >
                      #{index + 1}
                    </span>
                    <div class="min-w-0">
                      <div class="flex items-center gap-1.5 min-w-0">
                        {#if item.kind === "mavi"}
                          <MessagesSquare size={11} class="text-accent shrink-0" aria-hidden="true" />
                        {:else}
                          <SquareTerminal size={11} class="text-textMuted shrink-0" aria-hidden="true" />
                        {/if}
                        <span class="text-xs font-medium text-textPrimary truncate" title={item.label}>
                          {item.label}
                        </span>
                      </div>
                      {#if item.subtitle}
                        <p class="text-micro text-textMuted font-mono truncate mt-0.5" title={item.subtitle}>
                          {item.subtitle}
                        </p>
                      {/if}
                    </div>
                  </div>
                  <span class="gp-chip shrink-0" data-tone={statusTone(item)}>
                    {statusLabel(item)}
                  </span>
                </div>

                <div class="flex flex-wrap items-center gap-x-2 gap-y-1 text-micro text-textMuted">
                  <span class="inline-flex items-center gap-1 font-mono tabular-nums">
                    <Clock size={10} aria-hidden="true" />
                    {#if item.status === "resuming"}
                      Resuming now…
                    {:else if item.status === "paused"}
                      Paused
                    {:else if itemRemaining > 0}
                      in {formatCountdown(itemRemaining)}
                    {:else}
                      Ready
                    {/if}
                  </span>
                  {#if item.jitterMs > 0}
                    <span class="font-mono tabular-nums opacity-85">{formatJitter(item.jitterMs)}</span>
                  {/if}
                  {#if item.kind === "terminal"}
                    <span class={item.promptIdle ? "text-ok" : "text-warn"}>
                      {item.promptIdle ? "Prompt idle" : "Prompt busy"}
                    </span>
                  {/if}
                </div>

                {#if item.lastError}
                  <p class="text-micro text-danger leading-snug break-words">
                    {item.lastError}
                  </p>
                {/if}

                <div class="flex items-center gap-1.5 pt-0.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || item.status === "resuming"}
                    onclick={() => void rateGovernorStore.resumeNow(item.sessionId)}
                  >
                    <Play size={10} aria-hidden="true" />
                    <span>Resume now</span>
                  </button>

                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={busy}
                    title={item.autoResume ? "Pause auto-resume for this session" : "Enable auto-resume for this session"}
                    onclick={() =>
                      void rateGovernorStore.setSessionAutoResume(
                        item.sessionId,
                        !item.autoResume,
                      )}
                  >
                    {item.autoResume ? "Pause" : "Auto"}
                  </button>

                  {#if index > 0}
                    <button
                      type="button"
                      class="gp-icon-btn"
                      data-size="sm"
                      disabled={busy}
                      aria-label="Move {item.label} up in recovery queue"
                      title="Move earlier in queue"
                      onclick={() =>
                        void rateGovernorStore.reorderSession(item.sessionId, index - 1)}
                    >
                      <ArrowUp size={11} aria-hidden="true" />
                    </button>
                  {/if}

                  <button
                    type="button"
                    class="gp-btn ml-auto"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={busy}
                    onclick={() => void rateGovernorStore.skipSession(item.sessionId)}
                  >
                    Skip
                  </button>
                </div>
              </article>
            {/each}
          </section>
        {/each}
      {/if}
    </div>
  </div>
{/if}
