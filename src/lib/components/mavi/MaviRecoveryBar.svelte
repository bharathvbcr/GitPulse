<script lang="ts">
  /**
   * Workspace-level recovery bar mounted above Mavi's conversation panes.
   * Consolidates host startup, transcript replay, message send, queue flush,
   * and on-demand file diff errors into one dismissible, retryable strip.
   */
  import { ChevronDown, ChevronUp, TriangleAlert } from "@lucide/svelte";
  import {
    maviRecovery,
    type MaviRecoveryIssue,
    type MaviRecoveryScope,
  } from "../../mavi/recovery.svelte";

  let {
    expanded = $bindable(false),
  }: {
    expanded?: boolean;
  } = $props();

  let now = $state(Date.now());

  let issues = $derived(maviRecovery.list);
  let count = $derived(issues.length);
  let nextRetryAt = $derived(maviRecovery.nextRetryAt);
  let retrying = $derived(maviRecovery.retrying);
  let hasRetryable = $derived(maviRecovery.hasRetryable);

  $effect(() => {
    if (count === 0) {
      expanded = false;
      return;
    }
    if (nextRetryAt === null) return;
    now = Date.now();
    const timer = setInterval(() => {
      now = Date.now();
    }, 250);
    return () => clearInterval(timer);
  });

  const SCOPE_LABEL: Record<MaviRecoveryScope, string> = {
    host: "Host",
    replay: "Replay",
    send: "Send",
    queue: "Queue",
    diff: "Diff",
  };

  function secondsRemaining(targetMs: number | null): number | null {
    if (targetMs === null) return null;
    return Math.max(1, Math.ceil((targetMs - now) / 1000));
  }

  function summaryHeadline(list: readonly MaviRecoveryIssue[]): string {
    if (list.length === 0) return "";
    if (list.length === 1) {
      const only = list[0]!;
      if (only.scope === "host") return `Mavi couldn't reach its host: ${only.message}`;
      return `${only.label}: ${only.message}`;
    }
    const hostIssue = list.find((i) => i.scope === "host");
    if (hostIssue) {
      const others = list.length - 1;
      return `Mavi host unreachable · ${others} more ${others === 1 ? "issue" : "issues"}`;
    }
    return `${list.length} Mavi surfaces need recovery`;
  }

  function itemStatus(issue: MaviRecoveryIssue): string | null {
    if (issue.retrying) return "Trying again…";
    const secs = secondsRemaining(issue.nextRetryAt);
    if (secs !== null) {
      const nextAttempt = issue.attempts + 1;
      return `Attempt ${nextAttempt}/${issue.maxAttempts} · next try in ${secs}s`;
    }
    if (issue.maxAttempts > 0 && issue.attempts >= issue.maxAttempts) {
      return `Automatic recovery paused after ${issue.maxAttempts} attempts`;
    }
    return null;
  }

  let headline = $derived(summaryHeadline(issues));
  let nextSeconds = $derived(secondsRemaining(nextRetryAt));
</script>

{#if count > 0}
  <section
    class="mavi-recovery-wrap px-3 pt-2 pb-1 shrink-0"
    aria-label="Mavi recovery"
    data-testid="mavi-recovery-bar"
  >
    <div class="gp-notice mavi-recovery-card flex-col gap-2" data-tone="danger">
      <div class="flex flex-wrap items-center gap-2 w-full">
        <TriangleAlert
          size={14}
          class="shrink-0"
          style="color: var(--gp-notice-ink)"
          aria-hidden="true"
        />
        <div class="min-w-0 flex-1 flex flex-wrap items-center gap-x-2 gap-y-0.5" role="alert">
          <span class="text-xs font-medium text-textPrimary truncate" data-testid="mavi-recovery-summary">
            {headline}
          </span>
          {#if count > 1}
            <span class="gp-chip shrink-0" data-kind="count" data-tone="danger" data-testid="mavi-recovery-count">
              {count}
            </span>
          {/if}
        </div>
        {#if retrying}
          <span class="text-micro text-textMuted tabular-nums shrink-0" data-testid="mavi-recovery-timer">
            Trying again…
          </span>
        {:else if nextSeconds !== null}
          <span class="text-micro text-textMuted tabular-nums shrink-0" data-testid="mavi-recovery-timer">
            Next try in {nextSeconds}s
          </span>
        {/if}
        <div class="flex items-center gap-1.5 shrink-0">
          {#if hasRetryable}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={retrying}
              data-testid="mavi-recovery-retry-all"
              onclick={() => void maviRecovery.retryAll()}
            >
              Try all again
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            aria-expanded={expanded}
            data-testid="mavi-recovery-toggle"
            onclick={() => (expanded = !expanded)}
          >
            {#if expanded}
              <ChevronUp size={12} aria-hidden="true" /> Hide details
            {:else}
              <ChevronDown size={12} aria-hidden="true" /> Details
            {/if}
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            data-testid="mavi-recovery-dismiss-all"
            onclick={() => maviRecovery.dismissAll()}
          >
            Dismiss all
          </button>
        </div>
      </div>

      {#if expanded}
        <ul class="mavi-recovery-list w-full flex flex-col gap-1.5 pt-2" data-testid="mavi-recovery-tray">
          {#each issues as issue (issue.id)}
            {@const status = itemStatus(issue)}
            <li
              class="mavi-recovery-item flex flex-wrap items-center gap-2 text-meta"
              data-testid="mavi-recovery-item"
              data-recovery-id={issue.id}
            >
              <span class="gp-chip shrink-0" data-tone="neutral">{SCOPE_LABEL[issue.scope]}</span>
              <div class="min-w-0 flex-1 flex flex-col gap-0.5">
                <div class="flex flex-wrap items-baseline gap-x-2 min-w-0">
                  <span class="font-medium text-textPrimary truncate">{issue.label}</span>
                  <span class="text-textMuted break-words">{issue.message}</span>
                </div>
                {#if status}
                  <span class="text-micro text-textMuted tabular-nums">{status}</span>
                {/if}
              </div>
              <div class="flex items-center gap-1 shrink-0">
                {#if maviRecovery.canRetry(issue.id)}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={issue.retrying}
                    data-testid="mavi-recovery-retry-item"
                    onclick={() => void maviRecovery.retry(issue.id)}
                  >
                    Try again
                  </button>
                {/if}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  data-testid="mavi-recovery-dismiss-item"
                  onclick={() => maviRecovery.dismiss(issue.id)}
                >
                  Dismiss
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>
{/if}

<style>
  .mavi-recovery-card {
    align-items: stretch;
  }
  .mavi-recovery-list {
    border-top: 1px solid var(--gp-edge-soft);
  }
  .mavi-recovery-item + .mavi-recovery-item {
    padding-top: 6px;
    border-top: 1px solid var(--gp-edge-soft);
  }
</style>
