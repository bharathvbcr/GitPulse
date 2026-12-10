<script lang="ts">
  /**
   * Expanded two-row warm-amber rate-limit recovery card rendered above the
   * Mavi composer when a thread hits a usage limit or reloads with a persisted
   * pending resume job.
   */
  import { AlertTriangle, RefreshCw } from "@lucide/svelte";
  import { onMount } from "svelte";
  import { formatCooldownCountdown, type ActiveRateLimitView } from "../../mavi/providerQuotas";
  import type { FallbackTarget, MaviBackend } from "../../mavi/types";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let {
    rateLimit,
    targets,
    busy = false,
    onToggleAutoResume,
    onRetryNow,
    onSwitchFallback,
  }: {
    rateLimit: ActiveRateLimitView;
    targets: readonly FallbackTarget[];
    busy?: boolean;
    onToggleAutoResume: (enabled: boolean) => void | Promise<void>;
    onRetryNow: () => void | Promise<void>;
    onSwitchFallback: (backend: MaviBackend, model: string | null) => void | Promise<void>;
  } = $props();

  let nowMs = $state(Date.now());
  let selectedIndex = $state(0);

  onMount(() =>
    createAdaptiveTimer(() => {
      nowMs = Date.now();
    }, 1000),
  );

  const effectiveIndex = $derived(selectedIndex < targets.length ? selectedIndex : 0);
  const remainingMs = $derived(
    rateLimit.resetAtMs !== null ? Math.max(0, rateLimit.resetAtMs - nowMs) : 0,
  );
  const countdownText = $derived(
    rateLimit.resetAtMs !== null ? formatCooldownCountdown(remainingMs) : "soon",
  );
  const chosenTarget = $derived(targets[effectiveIndex] ?? null);
</script>

<section
  class="mavi-rate-card rounded-xl overflow-hidden"
  data-testid="mavi-rate-limit-card"
  aria-label="Provider usage limit recovery"
>
  <!-- Top row: warning + countdown, auto-resume switch, Retry now -->
  <div class="mavi-rate-row flex items-center justify-between gap-3 px-3 py-2.5 flex-wrap">
    <div class="flex items-center gap-2 min-w-0">
      <span class="mavi-rate-icon flex shrink-0">
        <AlertTriangle size={16} aria-hidden="true" />
      </span>
      <span class="text-xs font-medium text-textPrimary tabular-nums truncate">
        {rateLimit.providerLabel} hit a usage limit
        {#if rateLimit.exhausted}
          · Retry limit reached ({rateLimit.attempt}/{rateLimit.maxAttempts})
        {:else}
          · Resets in <span class="mavi-rate-countdown font-mono" data-testid="mavi-rate-countdown">{countdownText}</span>
        {/if}
      </span>
    </div>

    <div class="flex items-center gap-3 shrink-0">
      <label class="flex items-center gap-2 cursor-pointer select-none">
        <span class="text-micro font-medium text-textMuted">Auto-resume</span>
        <button
          type="button"
          role="switch"
          aria-checked={rateLimit.autoResume}
          aria-label="Auto-resume when quota resets"
          disabled={busy || rateLimit.exhausted}
          data-testid="mavi-rate-auto-resume-toggle"
          class="mavi-rate-switch flex items-center rounded-full p-0.5 transition-colors"
          class:is-on={rateLimit.autoResume}
          onclick={() => onToggleAutoResume(!rateLimit.autoResume)}
        >
          <span class="mavi-rate-thumb rounded-full block"></span>
        </button>
      </label>

      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-size="sm"
        disabled={busy}
        data-testid="mavi-rate-retry-now"
        onclick={() => onRetryNow()}
      >
        <RefreshCw size={11} aria-hidden="true" />
        <span>Retry now</span>
      </button>
    </div>
  </div>

  <!-- Horizontal divider -->
  <div class="mavi-rate-divider"></div>

  <!-- Bottom row: cross-provider fallback selector + Switch and continue -->
  <div class="mavi-rate-fallback flex items-center justify-between gap-3 px-3 py-2.5 flex-wrap">
    <span class="text-xs text-textMuted">Keep working on another provider</span>
    <div class="flex items-center gap-2 shrink-0">
      {#if targets.length > 0}
        <select
          aria-label="Fallback provider"
          data-testid="mavi-rate-fallback-select"
          class="gp-select mavi-rate-select font-mono text-micro text-textPrimary"
          disabled={busy}
          value={effectiveIndex}
          onchange={(event) => {
            selectedIndex = Number(event.currentTarget.value);
          }}
        >
          {#each targets as target, idx (`${target.backend}:${target.model ?? ""}`)}
            <option value={idx}>{target.label}</option>
          {/each}
        </select>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={busy || !chosenTarget}
          data-testid="mavi-rate-switch-continue"
          onclick={() => {
            if (chosenTarget) void onSwitchFallback(chosenTarget.backend, chosenTarget.model);
          }}
        >
          <span>{busy ? "Switching…" : "Switch and continue"}</span>
        </button>
      {:else}
        <span class="text-micro text-textMuted">No fallback providers configured for this target.</span>
      {/if}
    </div>
  </div>
</section>

<style>
  .mavi-rate-card {
    background: color-mix(in srgb, var(--color-warn) 11%, var(--color-surface));
    border: 1px solid color-mix(in srgb, var(--color-warn) 36%, transparent);
  }
  .mavi-rate-icon,
  .mavi-rate-countdown {
    color: var(--color-warn);
  }
  .mavi-rate-divider {
    height: 1px;
    width: 100%;
    background: color-mix(in srgb, var(--color-warn) 24%, transparent);
  }
  .mavi-rate-fallback {
    background: color-mix(in srgb, var(--color-background) 45%, transparent);
  }
  .mavi-rate-switch {
    width: 32px;
    height: 18px;
    background: var(--color-border);
    justify-content: flex-start;
    cursor: pointer;
    border: none;
  }
  .mavi-rate-switch.is-on {
    background: var(--color-accent);
    justify-content: flex-end;
  }
  .mavi-rate-switch:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .mavi-rate-thumb {
    width: 14px;
    height: 14px;
    background: var(--color-onAccent);
  }
  .mavi-rate-select {
    font-size: var(--text-micro);
  }
</style>
