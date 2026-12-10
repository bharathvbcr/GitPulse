<script lang="ts">
  /**
   * Inline danger notice for transient Mavi errors (host startup, replay,
   * send/queue, and file diffs) with optional recovery and dismiss controls.
   * Follows the `gp-notice` honesty-surface contract (`data-tone="danger"`).
   */
  import { LoaderCircle, TriangleAlert, X } from "@lucide/svelte";

  let {
    message,
    title,
    onRetry,
    busy = false,
    retryLabel = "Try again",
    busyLabel = "Trying…",
    onDismiss,
    dismissLabel = "Dismiss",
    class: className = "",
    testId,
  }: {
    message: string;
    title?: string;
    onRetry?: () => void | Promise<void>;
    busy?: boolean;
    retryLabel?: string;
    busyLabel?: string;
    onDismiss?: () => void;
    dismissLabel?: string;
    class?: string;
    testId?: string;
  } = $props();
</script>

<div
  class={`gp-notice ${title ? "" : "items-center"} ${className}`.trim()}
  data-tone="danger"
  role="alert"
  data-testid={testId}
>
  <TriangleAlert
    size={14}
    class={title ? "shrink-0 mt-0.5" : "shrink-0"}
    style="color: var(--gp-notice-ink)"
    aria-hidden="true"
  />
  <div class="min-w-0 flex-1 text-meta">
    {#if title}
      <p class="font-medium text-textPrimary">{title}</p>
      <p class="text-textMuted break-words">{message}</p>
    {:else}
      <p class="break-words">{message}</p>
    {/if}
  </div>
  {#if onRetry || onDismiss}
    <div class="flex items-center gap-1 shrink-0">
      {#if onRetry}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={busy}
          data-testid={testId ? `${testId}-retry` : undefined}
          onclick={() => void onRetry()}
        >
          {#if busy}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            <span>{busyLabel}</span>
          {:else}
            <span>{retryLabel}</span>
          {/if}
        </button>
      {/if}
      {#if onDismiss}
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label={dismissLabel}
          title={dismissLabel}
          data-testid={testId ? `${testId}-dismiss` : undefined}
          onclick={onDismiss}
        >
          <X size={12} aria-hidden="true" />
        </button>
      {/if}
    </div>
  {/if}
</div>
