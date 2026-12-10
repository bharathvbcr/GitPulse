<script lang="ts">
  import { onMount } from "svelte";
  import { Pause, Play, ListOrdered } from "@lucide/svelte";
  import LazyMount from "./LazyMount.svelte";
  import {
    formatClockTime,
    formatCountdown,
    providerDisplayName,
    rateGovernorStore,
  } from "../stores/rateGovernorStore.svelte";

  const loadRateGovernorDrawer = () => import("./RateGovernorDrawer.svelte");
  let drawerMounted = $state(false);
  $effect(() => {
    if (rateGovernorStore.drawerOpen) drawerMounted = true;
  });

  onMount(() => rateGovernorStore.start());

  let visible = $derived(rateGovernorStore.hasActiveCooldownOrQueue);
  let primary = $derived(rateGovernorStore.primaryProvider);
  let remainingMs = $derived(primary ? rateGovernorStore.remainingCooldownMs(primary) : 0);

  let counts = $derived.by(() => {
    let mavi = 0;
    let terminal = 0;
    for (const p of rateGovernorStore.providers) {
      for (const item of p.queued) {
        if (item.kind === "mavi") mavi += 1;
        else terminal += 1;
      }
    }
    return { mavi, terminal, total: mavi + terminal };
  });

  let extraProviderCount = $derived(Math.max(0, rateGovernorStore.providers.length - 1));
</script>

{#if visible && primary}
  <div
    class="rg-bar shrink-0 flex items-center gap-3 px-3 py-1.5 border-b border-warn/30 bg-warn/10 text-xs select-none"
    role="status"
    aria-live="polite"
    data-testid="rate-governor-bar"
  >
    <div class="flex items-center gap-2 min-w-0 flex-1">
      <span
        class="h-2 w-2 rounded-full shrink-0 {primary.autoResumeEnabled
          ? 'bg-warn animate-pulse'
          : 'bg-textMuted'}"
        aria-hidden="true"
      ></span>

      <span class="font-medium text-textPrimary whitespace-nowrap">
        {providerDisplayName(primary.provider)} quota cooldown
      </span>

      {#if extraProviderCount > 0}
        <span class="gp-chip shrink-0" data-tone="warn">+{extraProviderCount} more</span>
      {/if}

      {#if remainingMs > 0}
        <span class="text-textMuted whitespace-nowrap font-mono tabular-nums">
          · Resets in <strong class="text-warn font-semibold">{formatCountdown(remainingMs)}</strong>
          {#if primary.resetAtMs}
            <span class="opacity-80"> ({formatClockTime(primary.resetAtMs)})</span>
          {/if}
        </span>
      {:else if !primary.autoResumeEnabled}
        <span class="text-textMuted whitespace-nowrap">· Auto-resume paused</span>
      {:else}
        <span class="text-textMuted whitespace-nowrap">· Releasing queued sessions</span>
      {/if}

      {#if counts.total > 0}
        <span class="text-textMuted truncate hidden sm:inline">
          · {counts.total} {counts.total === 1 ? "session" : "sessions"} queued
          ({counts.mavi} Mavi, {counts.terminal} Terminal)
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="rate-governor-pause-all"
        title={primary.autoResumeEnabled
          ? `Pause staggered auto-resume for ${providerDisplayName(primary.provider)}`
          : `Resume staggered auto-resume for ${providerDisplayName(primary.provider)}`}
        onclick={() =>
          void rateGovernorStore.setProviderAutoResume(
            primary.provider,
            !primary.autoResumeEnabled,
          )}
      >
        {#if primary.autoResumeEnabled}
          <Pause size={11} aria-hidden="true" />
          <span>Pause all</span>
        {:else}
          <Play size={11} aria-hidden="true" />
          <span>Resume all</span>
        {/if}
      </button>

      <button
        type="button"
        class="gp-btn"
        data-variant={rateGovernorStore.drawerOpen ? "primary" : "default"}
        data-size="sm"
        data-testid="rate-governor-open-queue"
        aria-expanded={rateGovernorStore.drawerOpen}
        onclick={() => rateGovernorStore.toggleDrawer()}
      >
        <ListOrdered size={12} aria-hidden="true" />
        <span>Recovery Queue</span>
        {#if counts.total > 0}
          <span class="font-mono tabular-nums opacity-90">{counts.total}</span>
        {/if}
      </button>
    </div>
  </div>
{/if}

{#if drawerMounted}
  <LazyMount
    load={loadRateGovernorDrawer}
    name="Recovery Queue"
    props={{
      isOpen: rateGovernorStore.drawerOpen,
      onClose: () => rateGovernorStore.closeDrawer(),
    }}
  />
{/if}
