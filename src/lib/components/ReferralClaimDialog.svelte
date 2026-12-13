<script lang="ts">
  import { Check, AlertTriangle } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { referralStore } from "../referral/referralStore";
  import { buildReferralPayloadPreview } from "../referral/client";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { isImeComposition } from "../keyboard/imeGuard";
  import Checkbox from "./Checkbox.svelte";

  let permanentDismiss = $state(false);

  const previewJson = $derived(
    $referralStore.lastResult
      ? JSON.stringify($referralStore.lastResult.proof, null, 2)
      : buildReferralPayloadPreview($referralStore.code, $referralStore.status),
  );

  function handleDismiss() {
    const permanent = permanentDismiss;
    permanentDismiss = false;
    void referralStore.dismiss($referralStore.code, permanent);
  }

  function handleConfirm() {
    void referralStore.confirmClaim($referralStore.code);
  }

  function handleDone() {
    permanentDismiss = false;
    referralStore.closeDialog();
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape" || isImeComposition(event)) return;
    event.preventDefault();
    event.stopPropagation();
    if ($referralStore.lastResult) {
      handleDone();
    } else {
      handleDismiss();
    }
  }
</script>

{#if $referralStore.open}
  <div
    class="gp-scrim fixed inset-0 flex items-center justify-center bg-black/60 p-6"
    style="z-index: {LAYERS.PROMPT}"
    role="presentation"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      class="gp-card w-full max-w-[500px] rounded-xl border border-edge bg-surface shadow-float overflow-hidden"
      role="dialog"
      aria-modal="true"
      aria-labelledby="referral-claim-title"
      tabindex="-1"
      onkeydown={onKeydown}
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="referral-claim-dialog"
    >
      <div class="p-6 flex flex-col gap-4">
        <div class="flex flex-col gap-2">
          <h1
            id="referral-claim-title"
            class="text-base font-semibold tracking-tight text-textPrimary"
          >
            Confirm referral installation
          </h1>
          <p class="text-meta leading-5 text-textSecondary">
            {#if $referralStore.source === "deep-link"}
              Waylode opened from a referral link. Confirming sends a one-time signed proof with no personal data, no repository paths, and no background telemetry.
            {:else}
              Confirming sends a one-time signed proof for this referral code with no personal data, no repository paths, and no background telemetry.
            {/if}
          </p>
        </div>

        <div class="flex items-center justify-between px-3 py-2 bg-surfaceHover/60 border border-edge rounded-lg">
          <span class="text-xs font-medium text-textSecondary">Referral code</span>
          <span
            class="font-mono text-micro bg-surfaceHover border border-edge text-accent px-2 py-0.5 rounded-md"
            data-testid="referral-code-badge"
          >
            {$referralStore.code}
          </span>
        </div>

        <div class="flex flex-col gap-1.5">
          <span class="text-micro font-medium text-textSecondary">Exact data that will be sent</span>
          <pre
            class="bg-background border border-edge rounded-lg p-3 font-mono text-xs text-textPrimary overflow-x-auto leading-relaxed"
            data-testid="referral-payload-preview"
          ><code>{previewJson}</code></pre>
        </div>

        {#if $referralStore.lastResult}
          <div class="gp-notice" data-tone="ok" role="status" data-testid="referral-claim-success">
            <Check size={14} class="mt-0.5 shrink-0" />
            <span class="text-meta">
              {#if $referralStore.lastResult.already_claimed}
                This installation already submitted a claim for {$referralStore.lastResult.record.code}. No duplicate request was sent.
              {:else}
                Installation confirmed for {$referralStore.lastResult.record.code}. No further requests will be sent.
              {/if}
            </span>
          </div>
        {:else if $referralStore.error}
          <div class="gp-notice" data-tone="danger" role="alert" data-testid="referral-claim-error">
            <AlertTriangle size={14} class="mt-0.5 shrink-0" />
            <span class="text-meta">{$referralStore.error}</span>
          </div>
        {/if}

        <p class="text-xs leading-[18px] text-textMuted">
          Key stored locally in your OS keychain. You can dismiss this prompt and nothing is sent.
        </p>

        {#if !$referralStore.lastResult}
          <Checkbox
            checked={permanentDismiss}
            label="Don't ask again for referral links"
            onchange={(next) => {
              permanentDismiss = next;
            }}
          />
        {/if}
      </div>

      <div class="px-6 py-3 bg-surfaceHover/40 flex items-center justify-end gap-2">
        {#if $referralStore.lastResult}
          <button
            type="button"
            class="gp-btn gp-btn-primary"
            data-size="sm"
            onclick={handleDone}
          >
            Done
          </button>
        {:else}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={$referralStore.submitting}
            onclick={handleDismiss}
            data-testid="referral-dismiss-btn"
          >
            Dismiss
          </button>
          <button
            type="button"
            class="gp-btn gp-btn-primary"
            data-size="sm"
            disabled={$referralStore.submitting}
            onclick={handleConfirm}
            data-testid="referral-confirm-btn"
          >
            {$referralStore.submitting ? "Confirming…" : "Confirm installation"}
          </button>
        {/if}
      </div>
    </div>
  </div>
{/if}
