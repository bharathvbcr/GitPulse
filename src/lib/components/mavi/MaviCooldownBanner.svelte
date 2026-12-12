<script lang="ts" module>
  /** Formats a remaining cooldown duration as `M:SS` or `Hh MMm`. */
  export function formatCooldownRemaining(remainingMs: number): string {
    const totalSec = Math.max(0, Math.ceil(remainingMs / 1000));
    if (totalSec >= 3600) {
      const hours = Math.floor(totalSec / 3600);
      const mins = Math.floor((totalSec % 3600) / 60);
      return `${hours}h ${String(mins).padStart(2, "0")}m`;
    }
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    return `${mins}:${String(secs).padStart(2, "0")}`;
  }

  /** Formats a Unix-ms reset timestamp as a local clock time (e.g. `4:45 PM`). */
  export function formatCooldownClock(resetAtMs: number): string {
    try {
      return new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" }).format(new Date(resetAtMs));
    } catch {
      return new Date(resetAtMs).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    }
  }
</script>

<script lang="ts">
  import { Hourglass } from "@lucide/svelte";
  import type { MaviBackend, ThreadCooldown } from "../../mavi/types";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let {
    cooldown,
    backend = "claude",
    busy = false,
    onResumeNow,
    onCancel,
  }: {
    cooldown: ThreadCooldown;
    backend?: MaviBackend;
    busy?: boolean;
    onResumeNow: () => void;
    onCancel: () => void;
  } = $props();

  let now = $state(Date.now());
  $effect(() => {
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  let remainingMs = $derived(cooldown.resetAtMs !== null ? Math.max(0, cooldown.resetAtMs - now) : 0);
  let clockText = $derived(cooldown.resetAtMs !== null ? formatCooldownClock(cooldown.resetAtMs) : null);
  let countdownText = $derived(formatCooldownRemaining(remainingMs));
  let agentName = $derived(backend === "codex" ? "Codex" : backend === "claude" ? "Claude Code" : "Agent");
</script>

<div class="mavi-cooldown-wrap" data-testid="mavi-cooldown-banner">
  <div class="mavi-cooldown-lane">
    <div class="mavi-cooldown-card gp-card flex flex-wrap items-center justify-between gap-3" role="status" aria-live="polite">
      <div class="flex items-start gap-2.5 min-w-0 flex-1">
        <Hourglass size={16} class="text-warn shrink-0 mt-0.5" aria-hidden="true" />
        <div class="min-w-0 flex-1">
          <div class="text-xs font-semibold text-textPrimary">
            {agentName} usage limit reached
          </div>
          <div class="mt-0.5 text-meta font-mono tabular-nums text-textMuted leading-relaxed">
            {#if cooldown.exhausted}
              Auto-resume paused after {cooldown.attempt} of {cooldown.maxAttempts} runs · Resume manually when ready
            {:else if cooldown.autoResume}
              {#if clockText}
                Resuming automatically at {clockText}
              {:else}
                Resuming automatically soon
              {/if}
              {#if cooldown.resetAtMs !== null}
                <span> · </span>
                {#if remainingMs > 0}
                  <span class="text-warn font-medium" data-testid="mavi-cooldown-countdown">{countdownText}</span> remaining
                {:else}
                  <span class="text-warn font-medium" data-testid="mavi-cooldown-countdown">resuming…</span>
                {/if}
              {/if}
              <span> · Run {cooldown.attempt} of {cooldown.maxAttempts}</span>
            {:else}
              Auto-resume is off
              {#if clockText}
                <span> · Limit resets at {clockText}</span>
                {#if remainingMs > 0}
                  <span> (<span class="text-warn font-medium" data-testid="mavi-cooldown-countdown">{countdownText}</span> remaining)</span>
                {/if}
              {/if}
            {/if}
          </div>
        </div>
      </div>

      <div class="flex items-center gap-2 shrink-0 flex-wrap">
        {#if !cooldown.exhausted && cooldown.autoResume}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            data-testid="mavi-cooldown-cancel"
            disabled={busy}
            onclick={onCancel}
          >
            Cancel auto-resume
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          data-testid="mavi-cooldown-resume-now"
          disabled={busy}
          onclick={onResumeNow}
        >
          Resume now
        </button>
      </div>
    </div>
  </div>
</div>

<style>
  .mavi-cooldown-wrap {
    padding: 0 0 8px;
  }
  .mavi-cooldown-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
  .mavi-cooldown-card {
    padding: 12px 16px;
    border-left: 2.5px solid rgb(var(--c-warn));
    background: rgb(var(--c-surface) / 0.92);
  }
</style>
