<script lang="ts">
  import { onMount } from "svelte";
  import { Check, AlertTriangle } from "@lucide/svelte";
  import { referralStore } from "../../referral/referralStore";
  import {
    buildReferralPayloadPreview,
    validateReferralCodeInput,
  } from "../../referral/client";

  let manualCode = $state("");
  let validationError = $state<string | null>(null);

  onMount(() => {
    void referralStore.refreshStatus();
  });

  const previewCode = $derived(manualCode.trim() || "WLD-9K4M-72QX");
  const previewJson = $derived(
    buildReferralPayloadPreview(previewCode, $referralStore.status),
  );

  function openConfirmation() {
    const err = validateReferralCodeInput(manualCode);
    if (err) {
      validationError = err;
      return;
    }
    validationError = null;
    referralStore.openDialog(manualCode.trim(), "manual");
  }

  async function togglePermanentDismiss(checked: boolean) {
    if (checked) {
      await referralStore.dismiss(null, true);
    }
  }
</script>

<div class="space-y-4">
  <section
    class="rounded-xl border border-edge bg-surfaceHover/20 p-4 space-y-3"
    data-setting-id="referral-claim"
  >
    <div class="space-y-1">
      <h3 class="text-xs font-semibold text-textPrimary">Claim a referral code</h3>
      <p class="text-meta text-textMuted leading-relaxed">
        If you installed Waylode from a referral link or have an opaque referral code, you can submit a one-time Ed25519-signed installation proof. Nothing leaves your device until you explicitly confirm.
      </p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <input
        type="text"
        bind:value={manualCode}
        oninput={() => {
          if (validationError) validationError = null;
        }}
        placeholder="e.g. WLD-9K4M-72QX"
        aria-label="Referral code"
        class="flex-1 min-w-48 rounded-lg border border-edge bg-background px-3 py-1.5 font-mono text-xs text-textPrimary placeholder:text-textMuted focus:border-(--field-focus-edge) focus:outline-hidden"
        data-testid="settings-referral-input"
      />
      <button
        type="button"
        class="gp-btn gp-btn-primary"
        data-size="sm"
        onclick={openConfirmation}
        data-testid="settings-referral-review-btn"
      >
        Review &amp; confirm
      </button>
    </div>

    {#if validationError}
      <p class="flex items-center gap-1.5 text-micro text-danger" role="alert">
        <AlertTriangle size={12} class="shrink-0" />
        <span>{validationError}</span>
      </p>
    {/if}

    <div class="space-y-1">
      <span class="text-micro font-medium text-textSecondary">Exact data sent upon confirmation</span>
      <pre class="bg-background border border-edge rounded-lg p-3 font-mono text-micro text-textPrimary overflow-x-auto leading-relaxed"><code>{previewJson}</code></pre>
      <p class="text-micro text-textMuted">
        Random installation key stored locally in your OS keychain and zeroized after signing. No personal data, email, repository paths, or hardware IDs are included.
      </p>
    </div>

    {#if $referralStore.status && $referralStore.status.claimed.length > 0}
      <div class="pt-2 space-y-1.5">
        <div class="text-micro font-medium text-textSecondary">Claimed codes on this installation</div>
        <ul class="space-y-1">
          {#each $referralStore.status.claimed as item (item.code)}
            <li class="flex items-center justify-between gap-2 rounded-lg border border-edge bg-background/60 px-2.5 py-1.5 text-micro">
              <span class="flex items-center gap-1.5 font-mono text-textPrimary">
                <Check size={12} class="text-accent shrink-0" />
                <span>{item.code}</span>
              </span>
              <span class="font-mono text-textMuted">{item.claimed_at}</span>
            </li>
          {/each}
        </ul>
      </div>
    {/if}
  </section>

  <section
    class="rounded-xl border border-edge bg-surfaceHover/20 p-4 space-y-2"
    data-setting-id="referral-dismiss"
  >
    <div class="flex items-center justify-between gap-3">
      <div class="space-y-0.5">
        <h3 class="text-xs font-semibold text-textPrimary">Referral link prompts</h3>
        <p class="text-meta text-textMuted">
          {#if $referralStore.status?.dismissed_permanently}
            Referral deep-link prompts are permanently dismissed on this installation.
          {:else}
            Incoming <span class="font-mono">waylode://referral</span> links open a confirmation dialog before sending anything.
          {/if}
        </p>
      </div>
      {#if !$referralStore.status?.dismissed_permanently}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          onclick={() => void togglePermanentDismiss(true)}
          data-testid="settings-referral-dismiss-permanently"
        >
          Dismiss permanently
        </button>
      {:else}
        <span class="gp-chip text-micro" data-tone="neutral" data-kind="label">Dismissed</span>
      {/if}
    </div>
  </section>
</div>
