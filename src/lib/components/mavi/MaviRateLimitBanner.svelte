<script lang="ts" module>
  export function formatRateLimitProvider(provider: string): string {
    const normalized = provider.trim().toLowerCase();
    if (normalized === "claude" || normalized === "anthropic") return "Claude Code";
    if (normalized === "codex" || normalized === "openai") return "Codex";
    if (!normalized) return "Agent";
    return normalized.charAt(0).toUpperCase() + normalized.slice(1);
  }

  export function formatCountdown(remainingMs: number): string {
    const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000));
    const hours = Math.floor(totalSeconds / 3600);
    const minutes = Math.floor((totalSeconds % 3600) / 60);
    const seconds = totalSeconds % 60;
    const mm = String(minutes).padStart(2, "0");
    const ss = String(seconds).padStart(2, "0");
    if (hours > 0) return `${hours}:${mm}:${ss}`;
    return `${mm}:${ss}`;
  }
</script>

<script lang="ts">
  import { TriangleAlert } from "@lucide/svelte";
  import type { ThreadRateLimitState } from "../../mavi/types";
  import Toggle from "../Toggle.svelte";

  let {
    rateLimit,
    busy = false,
    onToggleAutoResume,
    onRetryNow,
    onCancel,
  }: {
    rateLimit: ThreadRateLimitState;
    busy?: boolean;
    onToggleAutoResume: (enabled: boolean) => void;
    onRetryNow: () => void;
    onCancel: () => void;
  } = $props();

  let nowMs = $state(Date.now());

  $effect(() => {
    const target = rateLimit.resetsAtMs;
    nowMs = Date.now();
    if (target === null) return;
    const timer = setInterval(() => {
      nowMs = Date.now();
    }, 1000);
    return () => clearInterval(timer);
  });

  const uid = $props.id();
  const switchId = `mavi-auto-resume-${uid}`;

  let providerLabel = $derived(formatRateLimitProvider(rateLimit.provider));
  let remainingMs = $derived(rateLimit.resetsAtMs !== null ? Math.max(0, rateLimit.resetsAtMs - nowMs) : null);
  let statusCopy = $derived.by(() => {
    const base = `${providerLabel} hit a usage limit`;
    const timing =
      remainingMs === null
        ? "Resets soon"
        : remainingMs > 0
          ? `Resets in ${formatCountdown(remainingMs)}`
          : rateLimit.autoResume
            ? "Resuming…"
            : "Ready to resume";
    const retryNote =
      rateLimit.attempts > 0 ? ` · Attempt ${rateLimit.attempts}/${rateLimit.maxAttempts}` : "";
    return `${base} · ${timing}${retryNote}`;
  });
</script>

<div class="mavi-rl-wrap">
  <div class="mavi-lane">
    <div
      class="flex flex-wrap items-center justify-between gap-2.5 rounded-xl border border-warn/35 bg-warn/10 px-3.5 py-2"
      role="status"
      aria-live="polite"
      data-testid="mavi-rate-limit-banner"
    >
      <div class="flex min-w-0 items-center gap-2">
        <TriangleAlert size={14} class="shrink-0 text-warn" aria-hidden="true" />
        <span class="truncate font-mono text-meta tabular-nums text-warn" title={rateLimit.message ?? statusCopy}>
          {statusCopy}
        </span>
      </div>
      <div class="flex shrink-0 items-center gap-2.5">
        <div class="flex items-center gap-2">
          <label for={switchId} class="cursor-pointer select-none text-meta text-textMuted">
            Auto-resume
          </label>
          <Toggle
            id={switchId}
            ariaLabel="Auto-resume on rate limit"
            checked={rateLimit.autoResume}
            disabled={busy}
            onchange={onToggleAutoResume}
          />
        </div>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy}
            data-testid="mavi-rate-limit-retry"
            onclick={onRetryNow}
          >
            Try again
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={busy}
            data-testid="mavi-rate-limit-cancel"
            onclick={onCancel}
          >
            Cancel
          </button>
        </div>
      </div>
    </div>
  </div>
</div>

<style>
  .mavi-rl-wrap {
    padding: 4px 0 6px;
  }
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
</style>
