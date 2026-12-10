<script lang="ts">
  /**
   * Shared Mavi failure & recovery surface.
   *
   * Two layouts:
   * - `centered`: workspace-lane recovery card for host startup failures, with
   *   retry countdown, immediate `Try again`, and `Open Diagnostics`.
   * - `compact`: inline notice for thread replay/send failures, diff row errors,
   *   and session summary failures, with `Try again`, `Dismiss`, and `Open Diagnostics`.
   *
   * Copy always comes from `MaviFailureState.copy` (`UI_RULES §3` via `describeFailure`),
   * and `Open Diagnostics` links to Waylode's existing Diagnostics modal.
   */
  import { Bug, LoaderCircle, RotateCcw, ServerOff, TriangleAlert, X } from "@lucide/svelte";
  import { openMaviDiagnostics, type MaviFailureState } from "../../mavi/errors";

  let {
    failure,
    variant = "compact",
    retrying = false,
    countdownSeconds = null,
    onRetry,
    onDismiss,
    onOpenDiagnostics = openMaviDiagnostics,
    showDiagnostics = true,
    testId = "mavi-failure-card",
  }: {
    failure: MaviFailureState;
    variant?: "compact" | "centered";
    retrying?: boolean;
    /** Seconds remaining until the next automatic retry, when scheduled. */
    countdownSeconds?: number | null;
    onRetry?: () => void;
    onDismiss?: () => void;
    onOpenDiagnostics?: () => void;
    showDiagnostics?: boolean;
    testId?: string;
  } = $props();

  let retryNote = $derived.by(() => {
    if (retrying) return "Retrying now…";
    if (countdownSeconds !== null && countdownSeconds > 0) {
      const attempt = failure.attempts + 1;
      const cap = failure.maxAttempts ? ` (${attempt}/${failure.maxAttempts})` : "";
      return `Retrying automatically in ${countdownSeconds}s${cap}…`;
    }
    if (failure.maxAttempts && failure.attempts >= failure.maxAttempts) {
      return `Automatic retries paused after ${failure.maxAttempts} attempts.`;
    }
    return null;
  });
</script>

{#if variant === "centered"}
  <section
    class="mavi-failure-centered gp-card flex flex-col items-center text-center"
    role="alert"
    data-testid={testId}
    data-variant="centered"
    data-error-kind={failure.kind}
  >
    <div class="mavi-failure-icon flex items-center justify-center rounded-2xl text-danger mb-3">
      {#if failure.kind === "host_unavailable"}
        <ServerOff size={20} aria-hidden="true" />
      {:else}
        <TriangleAlert size={20} aria-hidden="true" />
      {/if}
    </div>
    <h2 class="text-sm font-semibold text-textPrimary">{failure.copy.headline}</h2>
    {#if failure.copy.detail}
      <p class="text-xs text-textMuted mt-1.5 leading-relaxed max-w-md select-text">{failure.copy.detail}</p>
    {/if}
    {#if retryNote}
      <p class="text-meta text-textMuted mt-2.5 flex items-center gap-1.5 tabular-nums" data-testid="mavi-failure-countdown">
        {#if retrying}
          <LoaderCircle size={12} class="animate-spin text-accent shrink-0" aria-hidden="true" />
        {/if}
        <span>{retryNote}</span>
      </p>
    {/if}
    <div class="flex flex-wrap items-center justify-center gap-2 mt-4">
      {#if onRetry}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          disabled={retrying}
          data-testid="mavi-failure-retry"
          onclick={onRetry}
        >
          {#if retrying}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <RotateCcw size={12} aria-hidden="true" />
          {/if}
          <span>{failure.copy.retryLabel}</span>
        </button>
      {/if}
      {#if showDiagnostics}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-testid="mavi-failure-diagnostics"
          onclick={onOpenDiagnostics}
        >
          <Bug size={12} aria-hidden="true" />
          <span>Open Diagnostics</span>
        </button>
      {/if}
      {#if onDismiss}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-testid="mavi-failure-dismiss"
          onclick={onDismiss}
        >
          <span>Dismiss</span>
        </button>
      {/if}
    </div>
  </section>
{:else}
  <div
    class="mavi-failure-compact gp-notice flex flex-col gap-2"
    data-tone="danger"
    role="alert"
    data-testid={testId}
    data-variant="compact"
    data-error-kind={failure.kind}
  >
    <div class="flex items-start gap-2 min-w-0 w-full">
      <TriangleAlert size={13} class="text-danger shrink-0 mt-0.5" aria-hidden="true" />
      <div class="min-w-0 flex-1">
        <p class="text-xs font-medium text-textPrimary">{failure.copy.headline}</p>
        {#if failure.copy.detail}
          <p class="text-meta text-textMuted mt-0.5 select-text">{failure.copy.detail}</p>
        {/if}
        {#if retryNote}
          <p class="text-micro text-textMuted mt-1 tabular-nums" data-testid="mavi-failure-countdown">{retryNote}</p>
        {/if}
      </div>
      {#if onDismiss}
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label="Dismiss"
          title="Dismiss"
          data-testid="mavi-failure-dismiss"
          onclick={onDismiss}
        >
          <X size={12} aria-hidden="true" />
        </button>
      {/if}
    </div>
    {#if onRetry || showDiagnostics}
      <div class="flex flex-wrap items-center gap-1.5 pl-5">
        {#if onRetry}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={retrying}
            data-testid="mavi-failure-retry"
            onclick={onRetry}
          >
            {#if retrying}
              <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
            {:else}
              <RotateCcw size={11} aria-hidden="true" />
            {/if}
            <span>{failure.copy.retryLabel}</span>
          </button>
        {/if}
        {#if showDiagnostics}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            data-testid="mavi-failure-diagnostics"
            onclick={onOpenDiagnostics}
          >
            <Bug size={11} aria-hidden="true" />
            <span>Open Diagnostics</span>
          </button>
        {/if}
      </div>
    {/if}
  </div>
{/if}

<style>
  .mavi-failure-centered {
    width: 100%;
    max-width: 28rem;
    padding: 28px 24px;
    border-color: rgb(var(--c-danger) / 0.35);
  }
  .mavi-failure-icon {
    width: 44px;
    height: 44px;
    background: rgb(var(--c-danger) / 0.1);
    border: 1px solid rgb(var(--c-danger) / 0.35);
  }
  .mavi-failure-compact {
    padding: 10px 12px;
  }
</style>
