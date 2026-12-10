<script lang="ts">
  /**
   * The pane header's active session rules popover: displays host-owned
   * in-memory session approval rules for the running thread and lets the user
   * revoke any rule immediately.
   */
  import { ShieldCheck, Trash2, LoaderCircle } from "@lucide/svelte";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import { maviStore } from "../../mavi/store.svelte";
  import type { MaviSessionRule, SessionRuleScope } from "../../mavi/types";

  const uid = $props.id();

  let {
    threadKey,
    rulesCount = 0,
    disabled = false,
  }: {
    threadKey: string;
    rulesCount?: number;
    disabled?: boolean;
  } = $props();

  let open = $state(false);
  let loading = $state(false);
  let revokingId = $state<string | null>(null);
  let error = $state<string | null>(null);
  let triggerEl: HTMLButtonElement | undefined = $state();

  const dismissal: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, align: "end" },
    inset: 8,
    dismiss: {
      inside: `[data-mavi-rules="${uid}"]`,
      escape: "capture",
      resize: true,
    },
    onDismiss: (reason) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  let rules = $derived<MaviSessionRule[]>(maviStore.sessionRules[threadKey] ?? []);
  let badgeCount = $derived(Math.max(rulesCount, rules.length));

  function scopeLabel(scope: SessionRuleScope): string {
    switch (scope) {
      case "domain_host":
        return "Host";
      case "file_prefix":
        return "Path prefix";
      case "exact_command":
        return "Exact command";
      case "read_only_command":
        return "Read-only command";
      case "exact_tool":
        return "Tool";
    }
  }

  async function refreshRules() {
    if (disabled) return;
    loading = true;
    error = null;
    try {
      await maviStore.listSessionRules(threadKey);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  function toggleOpen() {
    if (disabled) return;
    open = !open;
    if (open) {
      void refreshRules();
    }
  }

  async function revoke(ruleId: string) {
    if (revokingId) return;
    revokingId = ruleId;
    error = null;
    try {
      await maviStore.revokeSessionRule(threadKey, ruleId);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      revokingId = null;
    }
  }
</script>

<div class="relative" data-mavi-rules={uid}>
  <button
    type="button"
    class={badgeCount > 0 ? "gp-btn" : "gp-icon-btn"}
    data-variant={badgeCount > 0 ? "ghost" : undefined}
    data-size={badgeCount > 0 ? "sm" : undefined}
    bind:this={triggerEl}
    aria-expanded={open}
    aria-haspopup="dialog"
    aria-label={badgeCount > 0 ? `Session rules (${badgeCount} active)` : "Session rules"}
    title={disabled ? "Resume this thread to inspect session rules" : badgeCount > 0 ? `${badgeCount} active session ${badgeCount === 1 ? "rule" : "rules"}` : "Active session rules"}
    {disabled}
    data-testid="mavi-session-rules-btn"
    onclick={toggleOpen}
  >
    <ShieldCheck size={14} aria-hidden="true" />
    {#if badgeCount > 0}
      <span class="gp-chip" data-kind="count" data-tone="accent" data-testid="mavi-session-rules-count">{badgeCount}</span>
    {/if}
  </button>

  {#if open}
    <div
      use:portal={"body"}
      use:popover={dismissal}
      in:popupEnter
      out:popoverExit
      data-mavi-rules={uid}
      data-testid="mavi-session-rules-menu"
      class="fixed gp-menu w-80"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Active session rules"
    >
      <div class="p-2.5 flex flex-col gap-2">
        <div class="flex flex-col gap-0.5">
          <span class="text-xs font-semibold text-textPrimary">Session rules</span>
          <span class="text-meta text-textMuted">
            Held in memory for this session only. Cleared when the session ends or you tighten the thread mode. Local hard policy blocks always override rules.
          </span>
        </div>

        {#if error}
          <p class="text-meta text-danger" role="alert">{error}</p>
        {/if}

        {#if loading && rules.length === 0}
          <div class="flex items-center gap-1.5 text-meta text-textMuted py-2">
            <LoaderCircle size={12} class="animate-spin shrink-0" aria-hidden="true" />
            <span>Loading session rules…</span>
          </div>
        {:else if rules.length === 0}
          <p class="text-meta text-textMuted py-2" data-testid="mavi-session-rules-empty">
            No active session rules. Choose “Remember for session” on an approval card to add one.
          </p>
        {:else}
          <ul class="flex flex-col gap-1.5 max-h-80 overflow-y-auto" data-testid="mavi-session-rules-list">
            {#each rules as rule (rule.id)}
              <li class="mavi-rule-row rounded-lg flex items-start justify-between gap-2" data-rule-id={rule.id}>
                <div class="min-w-0 flex-1 flex flex-col gap-0.5">
                  <div class="flex items-center gap-1.5 min-w-0">
                    <span class="text-xs font-medium text-textPrimary truncate" title={rule.label}>{rule.label}</span>
                    <span class="gp-chip shrink-0" data-tone="neutral">{scopeLabel(rule.scope)}</span>
                  </div>
                  <span class="text-micro font-mono text-textMuted truncate" title={rule.pattern}>{rule.pattern}</span>
                  {#if rule.hitCount > 0}
                    <span class="text-micro text-textMuted">Auto-allowed {rule.hitCount} {rule.hitCount === 1 ? "time" : "times"}</span>
                  {/if}
                </div>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-variant="ghost"
                  data-size="sm"
                  disabled={revokingId !== null}
                  aria-label={`Revoke rule ${rule.label}`}
                  data-testid={`mavi-revoke-rule-${rule.id}`}
                  onclick={() => void revoke(rule.id)}
                >
                  {#if revokingId === rule.id}
                    <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
                  {:else}
                    <Trash2 size={11} aria-hidden="true" />
                  {/if}
                  Revoke
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .mavi-rule-row {
    padding: 8px 10px;
    border: 1px solid var(--gp-edge-soft);
  }
</style>
