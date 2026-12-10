<script lang="ts">
  /**
   * Compact 36px provider quota status strip in the Mavi workspace header.
   * Shows live cooldown timers, queued resume counts, and active/cap lanes per
   * provider across split panes, plus a per-provider popover and global pause.
   */
  import { CheckCircle2, Clock, Minus, Pause, Play, Plus } from "@lucide/svelte";
  import { onMount } from "svelte";
  import { maviStore } from "../../mavi/store.svelte";
  import { formatCooldownCountdown, providerRemainingMs } from "../../mavi/providerQuotas";
  import type { ProviderQuotaSnapshot, ProviderQuotasSnapshot } from "../../mavi/types";
  import { toastStore } from "../../stores/toastStore";
  import { LAYERS } from "../../ui/layers";
  import Toggle from "../Toggle.svelte";

  let {
    snapshot = null,
    onPauseAll,
    onPauseProvider,
    onSetCap,
    onSetAutoFallback,
  }: {
    /** Optional override for harnesses/tests; defaults to `maviStore.providerQuotas`. */
    snapshot?: ProviderQuotasSnapshot | null;
    onPauseAll?: (paused: boolean) => void | Promise<void>;
    onPauseProvider?: (provider: string, paused: boolean) => void | Promise<void>;
    onSetCap?: (provider: string, cap: number) => void | Promise<void>;
    onSetAutoFallback?: (provider: string, enabled: boolean) => void | Promise<void>;
  } = $props();

  let nowMs = $state(Date.now());
  let openProvider = $state<string | null>(null);
  let busy = $state(false);

  onMount(() => {
    const timer = setInterval(() => {
      nowMs = Date.now();
    }, 1000);
    return () => clearInterval(timer);
  });

  const effective = $derived(snapshot ?? maviStore.providerQuotas);
  const providers = $derived(effective?.providers ?? []);
  const globalPaused = $derived(effective?.globalPaused ?? false);
  const activePopoverProvider = $derived(providers.find((p) => p.provider === openProvider) ?? null);

  async function togglePauseAll() {
    if (busy) return;
    busy = true;
    try {
      const next = !globalPaused;
      if (onPauseAll) await onPauseAll(next);
      else await maviStore.pauseAllAutoResume(next);
    } catch (e) {
      toastStore.warning(`Couldn't update auto-resume: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      busy = false;
    }
  }

  async function updateCap(p: ProviderQuotaSnapshot, delta: number) {
    const nextCap = Math.min(16, Math.max(1, p.maxConcurrent + delta));
    if (nextCap === p.maxConcurrent) return;
    try {
      if (onSetCap) await onSetCap(p.provider, nextCap);
      else await maviStore.setProviderCap(p.provider, nextCap);
    } catch (e) {
      toastStore.warning(`Couldn't update concurrency cap: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function toggleProviderPause(p: ProviderQuotaSnapshot, paused: boolean) {
    try {
      if (onPauseProvider) await onPauseProvider(p.provider, paused);
      else await maviStore.pauseProviderAutoResume(p.provider, paused);
    } catch (e) {
      toastStore.warning(`Couldn't update provider pause: ${e instanceof Error ? e.message : String(e)}`);
    }
  }

  async function toggleProviderAutoFallback(p: ProviderQuotaSnapshot, enabled: boolean) {
    try {
      if (onSetAutoFallback) await onSetAutoFallback(p.provider, enabled);
      else await maviStore.setProviderAutoFallback(p.provider, enabled);
    } catch (e) {
      toastStore.warning(`Couldn't update automatic fallback: ${e instanceof Error ? e.message : String(e)}`);
    }
  }
</script>

{#if providers.length > 0}
  <div
    class="mavi-quota-strip relative flex items-center justify-between gap-3 px-4 shrink-0"
    data-testid="mavi-quota-strip"
    role="region"
    aria-label="Provider quotas"
  >
    <div class="flex items-center gap-3 min-w-0 overflow-x-auto">
      <span class="gp-label shrink-0">
        Provider quotas
      </span>
      <div class="flex items-center gap-2 shrink-0">
        {#each providers as p (p.provider)}
          {@const remainingMs = providerRemainingMs(p, nowMs)}
          {@const cooling = remainingMs > 0}
          <button
            type="button"
            class="gp-chip mavi-quota-status flex items-center gap-1.5 font-mono tabular-nums"
            class:is-cooling={cooling}
            aria-expanded={openProvider === p.provider}
            aria-haspopup="dialog"
            data-testid={`mavi-quota-pill-${p.provider}`}
            onclick={() => {
              openProvider = openProvider === p.provider ? null : p.provider;
            }}
          >
            {#if cooling}
              <Clock size={12} class="shrink-0" aria-hidden="true" />
              <span>
                {p.label} · Cooling down {formatCooldownCountdown(remainingMs)}{#if p.queuedCount > 0} · {p.queuedCount} queued{/if}
              </span>
            {:else}
              <CheckCircle2 size={12} class="shrink-0 text-accent" aria-hidden="true" />
              <span>
                {p.label} · {p.paused ? "Paused" : "Ready"} · {p.inFlight}/{p.maxConcurrent} active
              </span>
            {/if}
          </button>
        {/each}
      </div>
    </div>

    <div class="flex items-center gap-2 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        disabled={busy}
        data-testid="mavi-quota-pause-all"
        onclick={togglePauseAll}
      >
        {#if globalPaused}
          <Play size={11} aria-hidden="true" />
          <span>Resume all auto-resume</span>
        {:else}
          <Pause size={11} aria-hidden="true" />
          <span>Pause all auto-resume</span>
        {/if}
      </button>
    </div>

    {#if activePopoverProvider}
      <div
        class="mavi-quota-popover gp-menu absolute left-4 top-full mt-1 w-72 p-3 flex flex-col gap-2.5"
        style:z-index={LAYERS.MENU}
        role="dialog"
        aria-label={`${activePopoverProvider.label} quota controls`}
        data-testid="mavi-quota-popover"
      >
        <div class="flex items-center justify-between gap-2">
          <span class="text-xs font-semibold text-textPrimary">{activePopoverProvider.label}</span>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={() => (openProvider = null)}
          >
            Done
          </button>
        </div>

        <div class="flex items-center justify-between gap-2">
          <span class="text-meta text-textMuted">Concurrency cap</span>
          <div class="flex items-center gap-1.5 font-mono tabular-nums">
            <button
              type="button"
              class="gp-icon-btn"
              aria-label="Decrease concurrency cap"
              disabled={activePopoverProvider.maxConcurrent <= 1}
              onclick={() => updateCap(activePopoverProvider, -1)}
            >
              <Minus size={12} aria-hidden="true" />
            </button>
            <span class="text-xs font-medium text-textPrimary w-6 text-center">
              {activePopoverProvider.maxConcurrent}
            </span>
            <button
              type="button"
              class="gp-icon-btn"
              aria-label="Increase concurrency cap"
              disabled={activePopoverProvider.maxConcurrent >= 16}
              onclick={() => updateCap(activePopoverProvider, 1)}
            >
              <Plus size={12} aria-hidden="true" />
            </button>
          </div>
        </div>

        <Toggle
          label="Pause auto-resume for this provider"
          checked={activePopoverProvider.paused}
          onchange={(next) => toggleProviderPause(activePopoverProvider, next)}
        />

        <Toggle
          label="Auto-fallback when rate limited"
          checked={activePopoverProvider.autoFallbackEnabled}
          onchange={(next) => toggleProviderAutoFallback(activePopoverProvider, next)}
        />
        <p class="text-micro text-textMuted leading-snug">
          Opt-in only: automatic cross-provider fallback switches billing and privacy boundaries and never escalates permissions into Bypass mode.
        </p>
      </div>
    {/if}
  </div>
{/if}

<style>
  .mavi-quota-strip {
    height: 36px;
    background: var(--color-background);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-quota-status {
    font-size: var(--text-micro);
    cursor: pointer;
  }
  .mavi-quota-status.is-cooling {
    background: color-mix(in srgb, var(--color-warn) 14%, transparent);
    border-color: color-mix(in srgb, var(--color-warn) 42%, transparent);
    color: var(--color-warn);
  }
  .mavi-quota-status.is-cooling:hover {
    background: color-mix(in srgb, var(--color-warn) 20%, transparent);
  }
</style>
