<script lang="ts">
  /**
   * Shared approval card primitive used by both managed task runs
   * (`AgentDecisions.svelte`) and Mavi threads (`MaviApproval.svelte`).
   *
   * Answers are buttons or guarded modifier chords (`Cmd/Ctrl+Enter` and
   * `Cmd/Ctrl+Backspace`) only — never single-key shortcuts, so a reader who
   * lands on the card and starts typing cannot approve a command by accident.
   */
  import { onDestroy, tick, type Snippet } from "svelte";
  import { Check, Copy, LoaderCircle, ShieldQuestion, X } from "@lucide/svelte";
  import { createCopyFlash } from "../desktop/clipboard";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";

  let {
    title,
    ariaLabel,
    tone = "warn",
    statusLabel = null,
    statusTone = "warn",
    subtitle = null,
    copyText = null,
    copyLabel = "Copy command",
    actionable = true,
    busy = false,
    pendingDecision = null,
    allowLabel = "Allow",
    denyLabel = "Deny",
    allowDisabled = false,
    denyDisabled = false,
    showAllow = true,
    allowDenyNote = false,
    denyNotePlaceholder = "Not that file; edit the test instead",
    denying = $bindable(false),
    denyNote = $bindable(""),
    error = null,
    dataRequest = undefined,
    onAllow,
    onDeny,
    badges,
    children,
    extraActions,
    belowActions,
    details,
  }: {
    title: string;
    ariaLabel?: string;
    tone?: "warn" | "neutral";
    statusLabel?: string | null;
    statusTone?: "warn" | "ok" | "danger" | "neutral" | "info";
    subtitle?: string | null;
    copyText?: string | null;
    copyLabel?: string;
    actionable?: boolean;
    busy?: boolean;
    pendingDecision?: "allow" | "deny" | null;
    allowLabel?: string;
    denyLabel?: string;
    allowDisabled?: boolean;
    denyDisabled?: boolean;
    showAllow?: boolean;
    allowDenyNote?: boolean;
    denyNotePlaceholder?: string;
    denying?: boolean;
    denyNote?: string;
    error?: string | null;
    dataRequest?: string;
    onAllow?: () => void | Promise<void>;
    onDeny?: (note?: string) => void | Promise<void>;
    badges?: Snippet;
    children?: Snippet;
    extraActions?: Snippet;
    belowActions?: Snippet;
    details?: Snippet;
  } = $props();

  let copied = $state(false);
  let denyNoteEl: HTMLTextAreaElement | undefined = $state();
  const payloadCopy = createCopyFlash((value) => (copied = value), 1600);

  onDestroy(payloadCopy.dispose);

  async function copyPayload() {
    if (!copyText) return;
    await payloadCopy.copy(copyText);
  }

  export function focusDenyNote() {
    void tick().then(() => denyNoteEl?.focus());
  }

  function triggerAllow() {
    if (!actionable || busy || allowDisabled || !showAllow || !onAllow) return;
    void onAllow();
  }

  function triggerDeny() {
    if (!actionable || busy || denyDisabled || !onDeny) return;
    if (allowDenyNote && !denying) {
      denying = true;
      focusDenyNote();
      return;
    }
    void onDeny(allowDenyNote ? denyNote : undefined);
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || busy || !actionable) return;
    if (event.key === "Escape" && denying) {
      event.preventDefault();
      event.stopPropagation();
      denying = false;
      return;
    }
    const mod = event.metaKey || event.ctrlKey;
    if (!mod || event.altKey || event.shiftKey) return;
    if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      if (denying) {
        triggerDeny();
      } else {
        triggerAllow();
      }
      return;
    }
    if (event.key === "Backspace" || event.key === "Delete") {
      event.preventDefault();
      event.stopPropagation();
      triggerDeny();
    }
  }
</script>

<!-- Justified: Cmd/Ctrl+Enter, Cmd/Ctrl+Backspace and Escape on the card are
     shortcuts for its Allow / Deny buttons, which stay the keyboard route; the
     card takes focus only programmatically (tabindex -1). -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  class="approval-card gp-card overflow-hidden"
  class:approval-card-warn={tone === "warn"}
  aria-label={ariaLabel ?? title}
  data-request={dataRequest}
  data-testid="approval-request-card"
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header class="approval-card-head flex items-center gap-2 text-xs" class:approval-card-head-warn={tone === "warn"}>
    <ShieldQuestion size={14} class={tone === "warn" ? "text-warn shrink-0" : "text-textMuted shrink-0"} aria-hidden="true" />
    <span class="font-medium text-textPrimary truncate">{title}</span>
    {#if statusLabel}
      <span class="gp-chip shrink-0" data-tone={statusTone}>{statusLabel}</span>
    {/if}
    {#if badges}
      {@render badges()}
    {/if}
    {#if subtitle}
      <span class="text-meta text-textMuted truncate ml-auto">{subtitle}</span>
    {/if}
    {#if copyText}
      <button
        type="button"
        class="gp-icon-btn shrink-0 {subtitle ? '' : 'ml-auto'}"
        data-size="sm"
        aria-label={copied ? "Copied" : copyLabel}
        title={copied ? "Copied" : copyLabel}
        onclick={copyPayload}
      >
        {#if copied}
          <Check size={12} class="text-ok" aria-hidden="true" />
        {:else}
          <Copy size={12} aria-hidden="true" />
        {/if}
      </button>
    {/if}
  </header>

  <div class="approval-card-body">
    {#if children}
      {@render children()}
    {/if}

    {#if allowDenyNote && denying && actionable}
      <label class="block mt-3">
        <span class="gp-label">Tell the agent why (optional)</span>
        <textarea
          bind:this={denyNoteEl}
          class="gp-field gp-field-multi w-full mt-1.5"
          rows="2"
          bind:value={denyNote}
          placeholder={denyNotePlaceholder}
        ></textarea>
      </label>
    {/if}

    {#if actionable && (onAllow || onDeny || extraActions)}
      <footer class="flex flex-wrap items-center gap-2 mt-3.5">
        {#if allowDenyNote && denying}
          <button
            type="button"
            class="gp-btn"
            data-variant="danger"
            disabled={busy || denyDisabled}
            onclick={triggerDeny}
            title="Confirm deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})"
          >
            {#if busy && pendingDecision === "deny"}
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            {:else}
              <X size={12} aria-hidden="true" />
            {/if}
            {denyLabel}
            <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            disabled={busy}
            onclick={() => (denying = false)}
          >
            Back
          </button>
        {:else}
          {#if showAllow && onAllow}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              disabled={busy || allowDisabled}
              onclick={triggerAllow}
              title="{allowLabel} ({shortcutTextLabel('⌘↵', $hostPlatform.os)})"
            >
              {#if busy && pendingDecision === "allow"}
                <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
              {:else}
                <Check size={12} aria-hidden="true" />
              {/if}
              {allowLabel}
              <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘↵", $hostPlatform.os)}</span>
            </button>
          {/if}
          {#if extraActions}
            {@render extraActions()}
          {/if}
          {#if onDeny}
            <button
              type="button"
              class="gp-btn"
              data-variant="danger"
              disabled={busy || denyDisabled}
              onclick={triggerDeny}
              title="{denyLabel} ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})"
            >
              {#if busy && pendingDecision === "deny"}
                <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
              {:else}
                <X size={12} aria-hidden="true" />
              {/if}
              {denyLabel}
              <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
            </button>
          {/if}
        {/if}
      </footer>
    {/if}

    {#if belowActions}
      {@render belowActions()}
    {/if}

    {#if error}
      <div class="gp-notice mt-2.5" data-tone="danger" role="alert">{error}</div>
    {/if}

    {#if details}
      <details class="approval-card-details mt-3 text-meta text-textMuted">
        <summary class="cursor-pointer select-none">Request details</summary>
        <div class="approval-card-details-body mt-2">
          {@render details()}
        </div>
      </details>
    {/if}
  </div>
</section>

<style>
  .approval-card-warn {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .approval-card:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .approval-card-head {
    padding: 10px 16px;
    border-bottom: 1px solid var(--gp-edge);
  }
  .approval-card-head-warn {
    background: rgb(var(--c-warn) / 0.1);
    border-bottom-color: rgb(var(--c-warn) / 0.35);
  }
  .approval-card-body {
    padding: 14px 16px;
  }
  .approval-card-details-body {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
</style>
