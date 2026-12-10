<script lang="ts">
  import { AlertCircle, Loader2, X } from "@lucide/svelte";
  import { openDiagnostics, type RecoverableStatus } from "../ui/recoverableAction.svelte";

  /**
   * Unified recovery banner for transient retry status and persistent panel
   * failures. Renders a live `role="status"` bar while bounded retries are in
   * flight, then switches to a `role="alert"` banner with Retry now, Open
   * Diagnostics, and Dismiss actions if retries exhaust or a failure persists.
   */
  let {
    title,
    message = null,
    status = "error",
    retryingLabel = "Reconnecting…",
    retryLabel = "Retry now",
    retriesDone = 0,
    maxRetries = 0,
    compact = false,
    onRetry,
    onOpenDiagnostics = openDiagnostics,
    onDismiss,
    testId,
  }: {
    title: string;
    message?: string | null;
    status?: RecoverableStatus;
    retryingLabel?: string;
    retryLabel?: string;
    retriesDone?: number;
    maxRetries?: number;
    compact?: boolean;
    onRetry?: () => void;
    onOpenDiagnostics?: () => void;
    onDismiss?: () => void;
    testId?: string;
  } = $props();

  let exhausted = $derived(status === "error" && maxRetries > 0 && retriesDone >= maxRetries);
  let heading = $derived(
    compact && exhausted
      ? `${title} after ${retriesDone} ${retriesDone === 1 ? "retry" : "retries"}`
      : title,
  );
  let attemptsLabel = $derived(
    !compact && exhausted
      ? `Auto-retry paused after ${retriesDone} ${retriesDone === 1 ? "attempt" : "attempts"}`
      : null,
  );
</script>

{#if status === "retrying"}
  <div
    class="gp-notice items-center justify-between"
    class:recovery-banner-compact={compact}
    data-tone="info"
    role="status"
    aria-live="polite"
    data-testid={testId ? `${testId}-retrying` : undefined}
  >
    <div class="flex items-center gap-2 min-w-0">
      <Loader2 size={14} class="shrink-0 animate-spin" style="color: var(--gp-notice-ink)" aria-hidden="true" />
      <span class="text-xs font-medium text-textPrimary truncate">{retryingLabel}</span>
    </div>
    {#if maxRetries > 0}
      <span class="text-micro text-textMuted tabular-nums shrink-0">Retry {retriesDone}/{maxRetries}</span>
    {/if}
  </div>
{:else if status === "error" && message}
  <div
    class="gp-notice flex-col items-stretch"
    class:recovery-banner-compact={compact}
    class:gap-2={compact}
    class:gap-1.5={!compact}
    data-tone="danger"
    role="alert"
    data-testid={testId}
  >
    <div class="flex items-start justify-between gap-2 min-w-0">
      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
        <AlertCircle size={compact ? 14 : 15} class="shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
        <span class="text-xs font-semibold text-textPrimary leading-snug">{heading}</span>
        {#if attemptsLabel}
          <span class="text-micro text-textMuted">{attemptsLabel}</span>
        {/if}
      </div>
      {#if compact && onDismiss}
        <button type="button" class="gp-icon-btn shrink-0" data-size="sm" aria-label="Dismiss" title="Dismiss" onclick={onDismiss}>
          <X size={13} aria-hidden="true" />
        </button>
      {/if}
    </div>
    <div
      class:recovery-banner-body={!compact}
      class="flex gap-2"
      class:flex-col={compact}
      class:items-stretch={compact}
      class:flex-wrap={!compact}
      class:items-center={!compact}
      class:justify-between={!compact}
    >
      <p class="text-textMuted break-words min-w-0 flex-1 m-0" class:text-micro={compact} class:text-meta={!compact}>{message}</p>
      <div class="flex flex-wrap items-center gap-1.5 shrink-0">
        {#if onRetry}
          <button type="button" class="gp-btn" data-variant="primary" data-size="sm" onclick={onRetry}>{retryLabel}</button>
        {/if}
        <button type="button" class="gp-btn" data-size="sm" onclick={onOpenDiagnostics}>Open Diagnostics</button>
        {#if !compact && onDismiss}
          <button type="button" class="gp-icon-btn shrink-0" data-size="sm" aria-label="Dismiss" title="Dismiss" onclick={onDismiss}>
            <X size={13} aria-hidden="true" />
          </button>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .recovery-banner-body {
    padding-left: 23px;
  }
  .recovery-banner-compact {
    padding: 8px 10px;
  }
</style>
