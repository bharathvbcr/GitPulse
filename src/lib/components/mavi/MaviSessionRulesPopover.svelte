<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Compact active session-rules chip and popover in the Mavi thread header.
   * Lists every live host-side session allowlist rule with one-click revoke
   * and clear-all actions.
   */
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import X from "@lucide/svelte/icons/x";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import type { SessionRule } from "../../mavi/types";

  const uid = $props.id();

  let {
    rules,
    onRevoke,
    onClearAll,
    open = $bindable(false),
  }: {
    rules: readonly SessionRule[];
    onRevoke: (ruleId: string) => Promise<void>;
    onClearAll: () => Promise<void>;
    open?: boolean;
  } = $props();

  let triggerEl: HTMLButtonElement | undefined = $state();
  let busyId = $state<string | null>(null);
  let clearing = $state(false);
  let error = $state<string | null>(null);

  const dismissal: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, align: "end" },
    inset: 8,
    dismiss: {
      inside: `[data-mavi-session-rules="${uid}"]`,
      escape: "capture",
      resize: true,
    },
    dialogKeyboard: true,
    onDismiss: (reason) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  async function revoke(ruleId: string) {
    if (busyId || clearing) return;
    busyId = ruleId;
    error = null;
    try {
      await onRevoke(ruleId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busyId = null;
    }
  }

  async function clearAll() {
    if (busyId || clearing) return;
    clearing = true;
    error = null;
    try {
      await onClearAll();
      open = false;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      clearing = false;
    }
  }
</script>

<div class="relative" data-mavi-session-rules={uid}>
  <button
    type="button"
    class="gp-btn"
    data-variant="ghost"
    data-size="sm"
    bind:this={triggerEl}
    aria-expanded={open}
    aria-haspopup="dialog"
    aria-label={`Active session rules (${rules.length})`}
    title="Inspect or revoke active session allowlist rules"
    data-testid="mavi-session-rules-btn"
    onclick={() => {
      open = !open;
    }}
  >
    <ShieldCheck size={13} class="text-ok shrink-0" aria-hidden="true" />
    <span class="mavi-head-label">Rules</span>
    <span class="gp-chip" data-kind="count" data-tone="ok">{rules.length}</span>
  </button>

  {#if open}
    <div
      use:portal={"body"}
      use:popover={dismissal}
      in:popupEnter
      out:popoverExit
      data-mavi-session-rules={uid}
      data-testid="mavi-session-rules-popover"
      class="fixed gp-menu w-80"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Active session rules"
    >
      <div class="p-2.5 flex flex-col gap-2.5">
        <div class="flex items-center justify-between gap-2">
          <span class="text-xs font-semibold text-textPrimary">Session rules ({rules.length})</span>
          {#if rules.length > 0}
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              disabled={clearing || busyId !== null}
              data-testid="mavi-clear-rules-btn"
              onclick={clearAll}
            >
              <Trash2 size={11} aria-hidden="true" />
              Clear all
            </button>
          {/if}
        </div>

        {#if rules.length === 0}
          <p class="text-meta text-textMuted">No active session rules.</p>
        {:else}
          <ul class="flex flex-col gap-1.5 max-h-60 overflow-auto">
            {#each rules as rule (rule.id)}
              <li class="mavi-rule-row flex items-start justify-between gap-2" data-rule-id={rule.id}>
                <div class="min-w-0 flex flex-col gap-0.5">
                  <span class="text-meta text-textPrimary">{rule.label}</span>
                  <code class="font-mono text-micro text-textMuted truncate">{rule.tool}: {rule.pattern}</code>
                </div>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-variant="ghost"
                  data-size="sm"
                  disabled={clearing || busyId === rule.id}
                  aria-label={`Revoke rule: ${rule.label}`}
                  data-revoke-rule={rule.id}
                  onclick={() => revoke(rule.id)}
                >
                  <X size={11} aria-hidden="true" />
                  Revoke
                </button>
              </li>
            {/each}
          </ul>
        {/if}

        {#if error}
          <p class="text-meta text-danger" role="alert">{error}</p>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .mavi-rule-row {
    padding: 6px 8px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.45);
    border: 1px solid var(--gp-edge);
  }
</style>
