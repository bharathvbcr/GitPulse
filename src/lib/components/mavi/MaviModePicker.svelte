<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Permission mode pill and anchored popover shared by the new-thread hero,
   * active thread composer, and ended/moved resume cards.
   *
   * When `requireBypassAck` is true, choosing Bypass switches the open popover
   * into an inline danger confirmation step with an explicit acknowledgement
   * checkbox so mid-chat escalation never clutters the composer toolbar.
   */
  import { tick } from "svelte";
  import Check from "@lucide/svelte/icons/check";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import Eye from "@lucide/svelte/icons/eye";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import Pencil from "@lucide/svelte/icons/pencil";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import ShieldQuestion from "@lucide/svelte/icons/shield-question";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import { MAVI_MODES, MAVI_SSH_MODE_NOTE, maviModeHint, maviModesFor, type MaviModeId } from "../../mavi/client";
  import type { MaviBackend } from "../../mavi/types";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import Checkbox from "../Checkbox.svelte";

  const MODE_ICONS: Record<MaviModeId, typeof Eye> = {
    inspect: Eye,
    ask: ShieldQuestion,
    edit: Pencil,
    auto_review: Sparkles,
    preapproved: ShieldCheck,
    bypass: ShieldAlert,
  };

  let {
    mode,
    disabled = false,
    busy = false,
    place = "below",
    requireBypassAck = false,
    remote: onHost = false,
    backend = "claude",
    limitNote,
    testId,
    onSelect,
  }: {
    mode: MaviModeId;
    disabled?: boolean;
    busy?: boolean;
    place?: "above" | "below";
    requireBypassAck?: boolean;
    /** The thread runs over ssh: only the modes a remote thread may use are offered. */
    remote?: boolean;
    /** The thread's agent: over ssh, Codex keeps the modes in its own way. */
    backend?: MaviBackend | "agy";
    /** Offers those same modes for another reason, which this says. */
    limitNote?: string;
    testId?: string;
    onSelect: (mode: MaviModeId, acknowledged: boolean) => void | Promise<void>;
  } = $props();

  const uid = $props.id();

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();
  let panelEl: HTMLDivElement | undefined = $state();
  let confirmingBypass = $state(false);
  let bypassAck = $state(false);
  let submitting = $state(false);
  let localError = $state<string | null>(null);

  let modeInfo = $derived(MAVI_MODES.find((m) => m.id === mode) ?? MAVI_MODES[1]);
  let remote = $derived(onHost || !!limitNote);
  let modes = $derived(maviModesFor(remote));
  let ModeIcon = $derived(MODE_ICONS[modeInfo.id]);
  let isBusy = $derived(busy || submitting);

  let popoverOptions: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, place, align: "start" },
    inset: 8,
    revision: `${confirmingBypass}:${localError ?? ""}`,
    dismiss: {
      inside: `[data-mavi-mode-pop="${uid}"]`,
      escape: "capture",
      resize: true,
    },
    dialogKeyboard: { initialFocus: (panel) => panel.querySelector<HTMLElement>(`[data-mode="${modeInfo.id}"]`) },
    onDismiss: (reason) => {
      if (isBusy) return;
      close();
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  $effect(() => {
    if (disabled && open) close();
  });

  function close() {
    open = false;
    confirmingBypass = false;
    bypassAck = false;
    localError = null;
  }

  function toggle() {
    if (disabled || isBusy) return;
    if (open) {
      close();
    } else {
      confirmingBypass = false;
      bypassAck = false;
      localError = null;
      open = true;
    }
  }

  /** The panel's own step changed under focus: put focus on what the new step starts with. */
  async function focusInPanel(selector: string) {
    await tick();
    panelEl?.querySelector<HTMLElement>(selector)?.focus();
  }

  /** The trigger is disabled while the change is sent, so it takes focus after, unless focus went elsewhere. */
  function returnFocus() {
    const at = document.activeElement;
    if (!at || at === document.body || at.closest(`[data-mavi-mode-pop="${uid}"]`)) restoreFocusTo(triggerEl);
  }

  async function pick(next: MaviModeId) {
    if (disabled || isBusy) return;
    if (next === mode) {
      close();
      restoreFocusTo(triggerEl);
      return;
    }
    if (next === "bypass" && requireBypassAck) {
      confirmingBypass = true;
      bypassAck = false;
      localError = null;
      void focusInPanel('input[type="checkbox"]');
      return;
    }
    close();
    submitting = true;
    try {
      await onSelect(next, false);
    } catch {
      /* caller handles display when closed */
    } finally {
      submitting = false;
      returnFocus();
    }
  }

  async function confirmBypass() {
    if (!bypassAck || isBusy) return;
    submitting = true;
    localError = null;
    try {
      await onSelect("bypass", true);
      close();
      restoreFocusTo(triggerEl);
    } catch (e) {
      localError = e instanceof Error ? e.message : String(e);
    } finally {
      submitting = false;
    }
  }
</script>

<div class="relative shrink-0" data-mavi-mode-pop={uid}>
  <button
    type="button"
    bind:this={triggerEl}
    class="gp-chip px-2.5 py-1 text-xs gap-1.5"
    class:cursor-pointer={!disabled && !isBusy}
    data-tone={modeInfo.id === "bypass" ? "danger" : "neutral"}
    disabled={disabled || isBusy}
    aria-expanded={open}
    aria-haspopup="dialog"
    title={maviModeHint(modeInfo, backend, onHost)}
    data-testid={testId}
    onclick={toggle}
  >
    {#if isBusy}
      <LoaderCircle size={12} class="animate-spin text-textMuted" aria-hidden="true" />
    {:else}
      <ModeIcon size={12} class={modeInfo.id === "bypass" ? "text-danger" : "text-textMuted"} aria-hidden="true" />
    {/if}
    <span class={modeInfo.id === "bypass" ? "text-danger font-medium" : "text-textPrimary"}>{modeInfo.label}</span>
    <ChevronDown size={11} class="text-textMuted" aria-hidden="true" />
  </button>

  {#if open}
    <div
      bind:this={panelEl}
      use:portal={"body"}
      use:popover={popoverOptions}
      in:popupEnter
      out:popoverExit
      data-mavi-mode-pop={uid}
      class="mavi-mode-popover fixed gp-menu w-80"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Permission mode"
    >
      {#if confirmingBypass}
        <div class="p-2.5 flex flex-col gap-2.5">
          <div role="alert" class="gp-notice mx-0 flex flex-col gap-2" data-tone="danger">
            <div class="flex items-center gap-1.5 text-xs font-medium text-danger">
              <ShieldAlert size={13} class="shrink-0" aria-hidden="true" />
              <span>Switch to Bypass</span>
            </div>
            <Checkbox
              label="I understand the agent will run any command and edit any file without asking."
              checked={bypassAck}
              disabled={isBusy}
              onchange={(next) => (bypassAck = next)}
            />
          </div>
          {#if localError}
            <p class="text-meta text-danger" role="alert">{localError}</p>
          {/if}
          <div class="flex items-center justify-end gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              disabled={isBusy}
              onclick={() => {
                confirmingBypass = false;
                bypassAck = false;
                localError = null;
                void focusInPanel('[data-mode="bypass"]');
              }}
            >
              Cancel
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="danger"
              data-size="sm"
              disabled={!bypassAck || isBusy}
              data-testid="mavi-mode-confirm-bypass"
              onclick={() => void confirmBypass()}
            >
              {#if isBusy}<LoaderCircle size={11} class="animate-spin" aria-hidden="true" />{/if}
              <span>Switch to Bypass</span>
            </button>
          </div>
        </div>
      {:else}
        <div class="p-1.5 flex flex-col gap-0.5">
          {#each modes as m (m.id)}
            {@const Icon = MODE_ICONS[m.id]}
            <button
              type="button"
              class="gp-menu-item items-start py-2"
              class:bg-surfaceHover={modeInfo.id === m.id}
              data-mode={m.id}
              onclick={() => void pick(m.id)}
            >
              <Icon
                size={13}
                class="mt-0.5 shrink-0 {m.id === 'bypass' ? 'text-danger' : modeInfo.id === m.id ? 'text-accent' : 'text-textMuted'}"
                aria-hidden="true"
              />
              <span class="min-w-0 flex-1 flex flex-col gap-0.5">
                <span class="text-xs font-medium {m.id === 'bypass' ? 'text-danger' : 'text-textPrimary'}">{m.label}</span>
                <span class="text-micro text-textMuted leading-snug">{maviModeHint(m, backend, onHost)}</span>
              </span>
              {#if modeInfo.id === m.id}
                <Check size={12} class="mt-0.5 text-accent shrink-0" aria-hidden="true" />
              {/if}
            </button>
          {/each}
          {#if remote}
            <p class="px-2 pt-1 pb-0.5 text-micro text-textMuted leading-snug" data-testid="mavi-mode-remote-note">{limitNote ?? MAVI_SSH_MODE_NOTE}</p>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .mavi-mode-popover {
    max-height: min(72vh, 26rem);
    overflow-y: auto;
  }
</style>
