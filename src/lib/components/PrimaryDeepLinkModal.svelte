<script lang="ts">
  /**
   * Offline-only modal for incoming `waylode://labs-grant` and
   * `waylode://referral` deep links in Waylode Primary.
   *
   * Security & offline invariants:
   * - Waylode Primary is 100% local-first and offline: this component NEVER
   *   makes any network requests.
   * - For `labs_grant`, explains that cohort grants require Waylode Labs,
   *   offers a "Copy Token" action via the resilient clipboard seam, and links
   *   to the Labs download page via `openExternal` only when clicked.
   * - For `referral`, displays the validated code and requires explicit user
   *   confirmation before recording a local-only acknowledgement.
   * - Never logs or writes grant tokens to disk or persistent browser storage.
   */
  import { Check, CheckCircle2, Copy, ExternalLink, Gift, Sparkles, X } from "@lucide/svelte";
  import { copyText } from "../desktop/clipboard";
  import {
    clearPendingPrimaryDeepLink,
    pendingPrimaryDeepLink,
    recordLocalReferralAcknowledgement,
  } from "../desktop/deepLinkPending";
  import { openExternal } from "../desktop/openExternal";
  import { LAYERS } from "../ui/layers";

  const LABS_DOWNLOAD_URL = "https://waylode.vbcr.dev/labs";

  let copiedToken = $state(false);
  let copyFailed = $state(false);
  let referralSaved = $state<string | null>(null);

  const pending = $derived($pendingPrimaryDeepLink);

  $effect(() => {
    if (!pending) {
      copiedToken = false;
      copyFailed = false;
      referralSaved = null;
    }
  });

  function handleDismiss() {
    copiedToken = false;
    copyFailed = false;
    referralSaved = null;
    clearPendingPrimaryDeepLink();
  }

  async function handleCopyGrantToken() {
    if (!pending || pending.kind !== "labs_grant") return;
    const ok = await copyText(pending.token);
    copiedToken = ok;
    copyFailed = !ok;
  }

  function handleOpenLabsDownload() {
    void openExternal(LABS_DOWNLOAD_URL).catch(() => {
      // Non-blocking: user can still visit waylode.vbcr.dev/labs manually.
    });
  }

  function handleConfirmReferral() {
    if (!pending || pending.kind !== "referral") return;
    recordLocalReferralAcknowledgement(pending.code);
    referralSaved = pending.code;
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      handleDismiss();
    }
  }
</script>

{#if pending?.kind === "labs_grant"}
  <!-- Justified: modal backdrop listens for Escape dismissal; controls inside handle actions. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="gp-scrim fixed inset-0 flex items-center justify-center bg-black/60 p-4"
    style="z-index: {LAYERS.MODAL}"
    role="dialog"
    aria-modal="true"
    aria-labelledby="primary-labs-grant-title"
    data-testid="primary-labs-grant-modal"
    tabindex="-1"
    onkeydown={handleKeydown}
  >
    <div class="gp-card w-full max-w-md p-5 flex flex-col gap-4 shadow-xl">
      <div class="flex items-start justify-between gap-3">
        <div class="flex items-center gap-2">
          <Sparkles size={18} class="text-accent shrink-0" />
          <h2 id="primary-labs-grant-title" class="text-sm font-semibold text-textPrimary">
            Cohort Grants Require Waylode Labs
          </h2>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close Labs upgrade guide"
          onclick={handleDismiss}
          data-testid="primary-labs-grant-close"
        >
          <X size={14} />
        </button>
      </div>

      <p class="text-xs text-textSecondary leading-relaxed">
        You opened a signed cohort grant link in <strong>Waylode Primary</strong>, which is
        100% local-first and offline. To activate scoped AWS Bedrock and Agent VM credits,
        install <strong>Waylode Labs</strong> and open this grant link there (or copy the token
        below).
      </p>

      {#if copyFailed}
        <div class="gp-notice" data-tone="warn" role="alert">
          <span>Could not access the clipboard. Try copying again from the Labs web portal.</span>
        </div>
      {/if}

      <div class="flex flex-wrap items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          onclick={handleCopyGrantToken}
          data-testid="primary-labs-grant-copy-btn"
        >
          {#if copiedToken}
            <Check size={14} />
            <span>Token Copied</span>
          {:else}
            <Copy size={14} />
            <span>Copy Grant Token</span>
          {/if}
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          onclick={handleOpenLabsDownload}
          data-testid="primary-labs-grant-download-btn"
        >
          <ExternalLink size={14} />
          <span>Get Waylode Labs</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          onclick={handleDismiss}
          data-testid="primary-labs-grant-dismiss-btn"
        >
          Dismiss
        </button>
      </div>
    </div>
  </div>
{:else if pending?.kind === "referral"}
  <!-- Justified: modal backdrop listens for Escape dismissal; controls inside handle actions. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="gp-scrim fixed inset-0 flex items-center justify-center bg-black/60 p-4"
    style="z-index: {LAYERS.MODAL}"
    role="dialog"
    aria-modal="true"
    aria-labelledby="primary-referral-title"
    data-testid="primary-referral-modal"
    tabindex="-1"
    onkeydown={handleKeydown}
  >
    <div class="gp-card w-full max-w-md p-5 flex flex-col gap-4 shadow-xl">
      <div class="flex items-start justify-between gap-3">
        <div class="flex items-center gap-2">
          {#if referralSaved}
            <CheckCircle2 size={18} class="text-success shrink-0" />
          {:else}
            <Gift size={18} class="text-accent shrink-0" />
          {/if}
          <h2 id="primary-referral-title" class="text-sm font-semibold text-textPrimary">
            {#if referralSaved}
              Referral Code Saved Locally
            {:else}
              Confirm Referral Code?
            {/if}
          </h2>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close referral dialog"
          onclick={handleDismiss}
          data-testid="primary-referral-close"
        >
          <X size={14} />
        </button>
      </div>

      {#if referralSaved}
        <div class="flex flex-col gap-3" data-testid="primary-referral-saved">
          <div class="gp-notice" data-tone="info" role="status">
            <CheckCircle2 size={14} class="shrink-0" />
            <span>
              Referral code <code data-testid="primary-referral-saved-code">{referralSaved}</code> was acknowledged locally in Waylode Primary (no network request was made).
            </span>
          </div>
          <div class="flex justify-end">
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              onclick={handleDismiss}
              data-testid="primary-referral-done-btn"
            >
              Done
            </button>
          </div>
        </div>
      {:else}
        <p class="text-xs text-textSecondary leading-relaxed">
          Waylode Primary received a referral link from <code>{pending.scheme}://referral</code>.
          Waylode Primary stays 100% offline, so confirming records this referral locally without
          making any network calls.
        </p>
        <div class="p-3 rounded border border-border bg-surface/60 text-center">
          <span class="text-xs text-textMuted block mb-1">Referral Code</span>
          <code class="text-sm font-semibold text-textPrimary tracking-wide" data-testid="primary-referral-code-display">
            {pending.code}
          </code>
        </div>
        <div class="flex justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            onclick={handleDismiss}
            data-testid="primary-referral-cancel-btn"
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            onclick={handleConfirmReferral}
            data-testid="primary-referral-confirm-btn"
          >
            Confirm Locally
          </button>
        </div>
      {/if}
    </div>
  </div>
{/if}
