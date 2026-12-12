<script lang="ts">
  /**
   * Docked recovery banner shown above the composer while a Mavi session is
   * paused on a provider usage/rate limit. Displays a live tabular-nums
   * countdown to the host-scheduled auto-resume, attempt budget, auto-resume
   * switch, and manual "Resume now" / "Cancel" controls.
   */
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { Clock, Play } from "@lucide/svelte";
  import type { MaviRateLimit } from "../../mavi/types";
  import { formatRateLimitCountdown, formatResetClock } from "../../mavi/rateLimit";
  import Toggle from "../Toggle.svelte";

  let {
    rateLimit,
    onResumeNow,
    onCancel,
    onToggleAutoResume,
  }: {
    rateLimit: MaviRateLimit;
    onResumeNow: () => Promise<void>;
    onCancel: () => Promise<void>;
    onToggleAutoResume: (enabled: boolean) => Promise<void>;
  } = $props();

  let now = $state(Date.now());
  let busy = $state<"resume" | "cancel" | "toggle" | null>(null);
  let actionError = $state<string | null>(null);

  $effect(() => {
    now = Date.now();
    if (!rateLimit.auto_resume || !rateLimit.resume_at_ms) return;
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  let remainingMs = $derived(rateLimit.resume_at_ms ? Math.max(0, rateLimit.resume_at_ms - now) : 0);
  let countdown = $derived(formatRateLimitCountdown(remainingMs));
  let resetClock = $derived(
    rateLimit.reset_at_ms
      ? formatResetClock(rateLimit.reset_at_ms)
      : rateLimit.resume_at_ms
        ? formatResetClock(rateLimit.resume_at_ms)
        : "",
  );
  let nextAttempt = $derived(
    rateLimit.max_attempts > 0 ? Math.min(rateLimit.attempt + 1, rateLimit.max_attempts) : rateLimit.attempt + 1,
  );
  let subtitle = $derived.by(() => {
    const parts: string[] = [];
    if (resetClock) parts.push(`Resets at ${resetClock}`);
    if (rateLimit.max_attempts > 0) parts.push(`Attempt ${nextAttempt} of ${rateLimit.max_attempts}`);
    if (parts.length === 0 && rateLimit.message) parts.push(rateLimit.message);
    return parts.join(" · ");
  });

  async function run(kind: "resume" | "cancel" | "toggle", fn: () => Promise<void>) {
    if (busy) return;
    busy = kind;
    actionError = null;
    try {
      await fn();
    } catch (error) {
      actionError = error instanceof Error ? error.message : String(error);
    } finally {
      busy = null;
    }
  }
</script>

<div class="mavi-lane w-full" data-testid="mavi-rate-limit-bar">
  <div class="mavi-rl-card rounded-xl flex flex-wrap items-center justify-between gap-3" role="status" aria-live="polite">
    <div class="flex items-center gap-2.5 min-w-0">
      <span class="mavi-rl-icon flex items-center justify-center rounded-lg shrink-0" aria-hidden="true">
        <Clock size={14} class="text-warn" />
      </span>
      <div class="min-w-0">
        <div class="text-xs font-semibold text-textPrimary tabular-nums truncate">
          {#if rateLimit.auto_resume && rateLimit.resume_at_ms}
            Auto-resuming in {countdown}
          {:else}
            Rate limited · Auto-resume paused
          {/if}
        </div>
        {#if subtitle}
          <div class="text-micro text-textMuted tabular-nums truncate" title={rateLimit.message ?? subtitle}>
            {subtitle}
          </div>
        {/if}
      </div>
    </div>

    <div class="flex items-center gap-2 shrink-0">
      <div class="flex items-center gap-1.5 text-micro text-textMuted" data-testid="mavi-rate-limit-auto-resume">
        <span aria-hidden="true">Auto-resume</span>
        <Toggle
          ariaLabel="Auto-resume when limit resets"
          checked={rateLimit.auto_resume}
          disabled={busy !== null}
          onchange={(next) => void run("toggle", () => onToggleAutoResume(next))}
        />
      </div>

      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="primary"
        data-size="sm"
        disabled={busy !== null}
        data-testid="mavi-rate-limit-resume-now"
        onclick={() => void run("resume", onResumeNow)}
      >
        <Play size={11} aria-hidden="true" />
        {busy === "resume" ? "Resuming…" : "Resume now"}
      </button>

      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="ghost"
        data-size="sm"
        disabled={busy !== null}
        data-testid="mavi-rate-limit-cancel"
        onclick={() => void run("cancel", onCancel)}
      >
        Cancel
      </button>
    </div>

    {#if actionError}
      <p class="w-full text-micro text-danger" role="alert">{actionError}</p>
    {/if}
  </div>
</div>

<style>
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 4px 20px 0;
  }
  .mavi-rl-card {
    padding: 9px 12px;
    border: 1px solid rgb(var(--c-warn) / 0.35);
    background: rgb(var(--c-warn) / 0.08);
  }
  .mavi-rl-icon {
    width: 28px;
    height: 28px;
    background: rgb(var(--c-warn) / 0.16);
  }
</style>
