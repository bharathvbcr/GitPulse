<script lang="ts">
  import { Check, ChevronRight, Copy, ExternalLink, AlertTriangle } from "@lucide/svelte";
  import {
    REFERRAL_CLAIM_PORTAL_URL,
    formatReceiptPayloadJson,
    generateReferralReceipt,
    getReferralReceiptStatus,
    validateReferralCodeInput,
    type GeneratedReferralReceipt,
    type ReferralReceiptStatus,
  } from "../../referral/referralReceipt";
  import { copyText } from "../../desktop/clipboard";
  import { openExternal } from "../../desktop/openExternal";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  let code = $state("");
  let status = $state<ReferralReceiptStatus | null>(null);
  let generated = $state<GeneratedReferralReceipt | null>(null);
  let generating = $state(false);
  let error = $state<string | null>(null);
  let previewExpanded = $state(false);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let portalError = $state<string | null>(null);

  $effect(() => {
    if (!active) return;
    let cancelled = false;
    void getReferralReceiptStatus()
      .then((next) => {
        if (!cancelled) status = next;
      })
      .catch(() => {
        // Read-only status probe; keep panel usable even in non-Tauri preview environments.
      });
    return () => {
      cancelled = true;
    };
  });

  $effect(() => {
    return () => {
      if (copyTimer) clearTimeout(copyTimer);
    };
  });

  const payloadPreview = $derived(
    generated ? formatReceiptPayloadJson(generated.payload) : null,
  );

  async function handleGenerate() {
    error = null;
    portalError = null;
    const validationError = validateReferralCodeInput(code);
    if (validationError) {
      error = validationError;
      return;
    }

    generating = true;
    try {
      const next = await generateReferralReceipt(code);
      generated = next;
      copied = false;
      status = {
        local_activation_verified: true,
        has_installation_key: true,
        app_version: next.payload.app_version,
      };
    } catch (e) {
      error = formatError(e);
    } finally {
      generating = false;
    }
  }

  async function handleCopy() {
    if (!generated) return;
    const ok = await copyText(generated.receipt);
    if (ok) {
      copied = true;
      if (copyTimer) clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copied = false;
      }, 1500);
    } else {
      error = "Could not copy to clipboard. Select the receipt text and copy it manually.";
    }
  }

  async function handleOpenPortal() {
    portalError = null;
    try {
      await openExternal(REFERRAL_CLAIM_PORTAL_URL);
    } catch (e) {
      portalError = `Could not open claim portal: ${formatError(e)}`;
    }
  }
</script>

<div class="flex flex-col gap-4">
  <!-- Card 1: Enter opaque referral code -->
  <section class="gp-card p-4 flex flex-col gap-3">
    <div class="flex items-center justify-between gap-2">
      <h3 class="text-sm font-semibold text-textPrimary">1. Enter opaque referral code</h3>
      {#if status}
        <span class="font-mono text-micro text-textMuted">
          {status.has_installation_key ? "Install key ready" : "No key created yet"}
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-2">
      <input
        id="referral-code-input"
        type="text"
        bind:value={code}
        spellcheck="false"
        autocomplete="off"
        placeholder="WLD-9K4M-72QX"
        aria-label="Opaque referral code"
        onkeydown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            void handleGenerate();
          }
        }}
        class="flex-1 min-w-0 h-8 rounded-lg border border-edge bg-background/70 px-3 font-mono text-xs text-textPrimary placeholder:text-textMuted focus:border-(--field-focus-edge) focus:outline-hidden"
      />
      <button
        type="button"
        id="referral-generate-btn"
        onclick={() => void handleGenerate()}
        disabled={generating || !code.trim()}
        class="gp-btn gp-btn-primary h-8 px-3.5 shrink-0"
      >
        {generating ? "Generating…" : "Generate receipt"}
      </button>
    </div>

    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert">
        <AlertTriangle size={13} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="text-meta">{error}</span>
      </div>
    {/if}
  </section>

  <!-- Card 2: Offline signed activation receipt -->
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="text-sm font-semibold text-textPrimary">2. Offline signed activation receipt</h3>

    {#if generated}
      <div class="rounded-lg border border-edge bg-background/80 px-3 py-2.5">
        <code
          id="referral-receipt-token"
          class="font-mono text-xs text-textPrimary break-all select-all"
        >
          {generated.receipt}
        </code>
      </div>

      <div class="rounded-lg border border-edge bg-surfaceHover/25">
        <button
          type="button"
          id="referral-disclosure-toggle"
          aria-expanded={previewExpanded}
          onclick={() => (previewExpanded = !previewExpanded)}
          class="w-full px-3 py-2 flex items-center justify-between text-xs font-medium text-textMuted hover:text-textPrimary transition-colors"
        >
          <span>Preview signed fields (no PII or repository paths)</span>
          <ChevronRight
            size={14}
            class="shrink-0 transition-transform {previewExpanded ? 'rotate-90' : ''}"
          />
        </button>
        {#if previewExpanded && payloadPreview}
          <div class="px-3 pb-3 pt-2 bg-background/40 rounded-b-lg">
            <pre
              id="referral-payload-preview"
              class="font-mono text-micro text-textPrimary overflow-x-auto select-text"
            >{payloadPreview}</pre>
          </div>
        {/if}
      </div>

      <div class="flex flex-wrap items-center gap-2 pt-0.5">
        <button
          type="button"
          id="referral-copy-btn"
          onclick={() => void handleCopy()}
          class="gp-btn gp-btn-primary h-8 px-3.5 inline-flex items-center gap-1.5"
        >
          {#if copied}
            <Check size={13} />
            <span>Copied</span>
          {:else}
            <Copy size={13} />
            <span>Copy receipt</span>
          {/if}
        </button>
        <button
          type="button"
          id="referral-portal-btn"
          onclick={() => void handleOpenPortal()}
          class="gp-btn h-8 px-3.5 inline-flex items-center gap-1.5"
        >
          <span>Open claim portal</span>
          <ExternalLink size={12} />
        </button>
      </div>
    {:else}
      <p class="text-meta text-textMuted leading-relaxed">
        Enter a referral code above and click <strong class="text-textPrimary">Generate receipt</strong> to create a local Ed25519-signed <span class="font-mono text-textSecondary">wlr1.</span> activation receipt. No key is created and no network request is made until you choose to proceed.
      </p>
    {/if}

    {#if portalError}
      <div class="text-micro text-danger" role="alert">
        {portalError}
      </div>
    {/if}
  </section>
</div>
