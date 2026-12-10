<script lang="ts">
  /**
   * Shared danger notice built on `.gp-notice` (`data-tone="danger"`,
   * `role="alert"`). Used for recoverable and dismissible errors across Mavi,
   * Settings, and Worktrees so failures announce to screen readers and never
   * trap the user in a dead end.
   */
  import { RefreshCw, TriangleAlert, X } from "@lucide/svelte";

  let {
    message,
    onRetry,
    retrying = false,
    retryLabel = "Retry",
    onDismiss,
    dismissLabel = "Dismiss",
    compact = false,
    title,
    testId,
    retryTestId,
  }: {
    message: string;
    onRetry?: () => void;
    retrying?: boolean;
    retryLabel?: string;
    onDismiss?: () => void;
    dismissLabel?: string;
    compact?: boolean;
    title?: string;
    testId?: string;
    /** Optional `data-testid` for the retry button. */
    retryTestId?: string;
  } = $props();
</script>

<div
  class="gp-notice {compact ? 'px-2.5 py-1.5 text-micro' : 'text-meta'}"
  data-tone="danger"
  role="alert"
  title={title ?? message}
  data-testid={testId}
>
  {#if !compact}
    <TriangleAlert
      size={14}
      class="mt-0.5 shrink-0"
      style="color: var(--gp-notice-ink)"
      aria-hidden="true"
    />
  {/if}
  <div class="min-w-0 flex-1 wrap-break-word self-center">{message}</div>
  {#if onRetry || onDismiss}
    <div class="flex items-center gap-1.5 shrink-0 self-center">
      {#if onRetry}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={retrying}
          aria-busy={retrying ? "true" : undefined}
          data-testid={retryTestId}
          onclick={onRetry}
        >
          {#if !compact || retrying}
            <RefreshCw size={11} class={retrying ? "animate-spin" : ""} aria-hidden="true" />
          {/if}
          <span>{retryLabel}</span>
        </button>
      {/if}
      {#if onDismiss}
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label={dismissLabel}
          title={dismissLabel}
          onclick={onDismiss}
        >
          <X size={12} aria-hidden="true" />
        </button>
      {/if}
    </div>
  {/if}
</div>
