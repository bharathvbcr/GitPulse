<script lang="ts">
  /**
   * Shared error card for Mavi surfaces (host startup, thread replay/errors,
   * and on-demand file diffs). Uses Waylode's `gp-notice` (`data-tone="danger"`)
   * and `gp-btn` tokens so every Mavi failure offers a consistent headline,
   * muted one-line detail, optional `Try again` with in-flight spinner,
   * `Open Diagnostics` for runtime faults, and `Dismiss` when dismissible.
   */
  import { CircleAlert, LoaderCircle, RotateCw, X } from "@lucide/svelte";
  import { openMaviDiagnostics, type MaviError } from "../../mavi/errors";

  let {
    error,
    statusNote = null,
    retrying = false,
    onRetry,
    onDismiss,
    onOpenDiagnostics = openMaviDiagnostics,
    testId = "mavi-error-notice",
  }: {
    error: MaviError;
    /** Optional secondary status line (e.g. automatic retry progress). */
    statusNote?: string | null;
    /** External in-flight retry flag (combined with internal async retry state). */
    retrying?: boolean;
    onRetry?: () => void | Promise<void>;
    onDismiss?: () => void;
    onOpenDiagnostics?: () => void;
    testId?: string;
  } = $props();

  let pending = $state(false);
  let busy = $derived(retrying || pending);
  let canRetry = $derived(error.retryable && typeof onRetry === "function");

  async function handleRetry() {
    if (!onRetry || busy) return;
    pending = true;
    try {
      await onRetry();
    } finally {
      pending = false;
    }
  }
</script>

<div
  class="gp-notice mavi-error-notice items-start gap-2.5"
  data-tone="danger"
  data-scope={error.scope}
  data-testid={testId}
  role="alert"
>
  <CircleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" aria-hidden="true" />
  <div class="min-w-0 flex-1 flex flex-col gap-0.5">
    <p class="m-0 text-xs font-semibold text-textPrimary leading-snug">{error.headline}</p>
    {#if error.detail}
      <p class="m-0 text-meta text-textMuted truncate" title={error.detail}>{error.detail}</p>
    {/if}
    {#if statusNote}
      <p class="m-0 text-micro text-textMuted" role="status">{statusNote}</p>
    {/if}
  </div>
  <div class="flex items-center gap-1.5 shrink-0">
    {#if canRetry}
      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-size="sm"
        data-testid="{testId}-retry"
        disabled={busy}
        onclick={() => void handleRetry()}
      >
        {#if busy}
          <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
        {:else}
          <RotateCw size={12} aria-hidden="true" />
        {/if}
        <span>Try again</span>
      </button>
    {/if}
    {#if error.isInternalFault}
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="{testId}-diagnostics"
        onclick={onOpenDiagnostics}
      >
        Open Diagnostics
      </button>
    {/if}
    {#if onDismiss}
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="{testId}-dismiss"
        aria-label="Dismiss"
        title="Dismiss"
        onclick={onDismiss}
      >
        <X size={12} aria-hidden="true" />
      </button>
    {/if}
  </div>
</div>
