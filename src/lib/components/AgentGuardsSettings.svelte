<script lang="ts">
  import { onMount, untrack } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    Plus,
    RefreshCw,
    Shield,
    ShieldAlert,
    ShieldCheck,
    Trash2,
  } from "@lucide/svelte";
  import { formatError } from "../ui/formatError";
  import {
    EMPTY_GUARD_RULES,
    readAgentGuardsStatus,
    saveAgentGuardRules,
    validateGuardPattern,
    type AgentGuardsStatusView,
    type GuardRule,
    type GuardRuleBucket,
    type GuardRuleScope,
    type GuardRulesConfig,
    type VendorEnforcementTier,
  } from "../desktop/agentGuards";

  let {
    active = false,
    initialStatus = null,
  }: {
    active?: boolean;
    initialStatus?: AgentGuardsStatusView | null;
  } = $props();

  let status = $state<AgentGuardsStatusView | null>(untrack(() => initialStatus));
  let draftRules = $state<GuardRulesConfig>(
    untrack(() => ({
      always_deny: (initialStatus?.rules?.always_deny ?? []).map((r) => ({ ...r })),
      always_ask: (initialStatus?.rules?.always_ask ?? []).map((r) => ({ ...r })),
      always_allow: (initialStatus?.rules?.always_allow ?? []).map((r) => ({ ...r })),
    })),
  );
  let loading = $state(false);
  let saving = $state(false);
  let dirty = $state(false);
  let loadError = $state<string | null>(null);
  let saveError = $state<string | null>(null);
  let saveNotice = $state<string | null>(null);

  let newBucket = $state<GuardRuleBucket>("always_deny");
  let newPattern = $state("");
  let newScope = $state<GuardRuleScope>("command");
  let newNote = $state("");
  let patternError = $state<string | null>(null);

  let disposed = false;

  const BUCKET_META: ReadonlyArray<{
    readonly id: GuardRuleBucket;
    readonly title: string;
    readonly description: string;
    readonly badgeClass: string;
  }> = [
    {
      id: "always_deny",
      title: "Always Deny",
      description: "Hard block across every hooked and PATH-shimmed vendor. Always overrides Always Allow.",
      badgeClass: "border-danger/35 bg-danger/15 text-danger",
    },
    {
      id: "always_ask",
      title: "Always Ask",
      description: "Escalates matching commands or file writes to human confirmation before running.",
      badgeClass: "border-warn/35 bg-warn/15 text-warn",
    },
    {
      id: "always_allow",
      title: "Always Allow",
      description:
        "Suppresses non-deny escalations for known-safe patterns. Never bypasses Signal Guard, ref_guard, or Always Deny.",
      badgeClass: "border-ok/35 bg-ok/15 text-ok",
    },
  ];

  function cloneRules(rules: GuardRulesConfig | undefined): GuardRulesConfig {
    const src = rules ?? EMPTY_GUARD_RULES;
    return {
      always_deny: src.always_deny.map((r) => ({ ...r })),
      always_ask: src.always_ask.map((r) => ({ ...r })),
      always_allow: src.always_allow.map((r) => ({ ...r })),
    };
  }

  function tierBadgeClass(tier: VendorEnforcementTier): string {
    switch (tier) {
      case "native_hook":
        return "border-ok/35 bg-ok/15 text-ok";
      case "path_shim":
        return "border-warn/35 bg-warn/15 text-warn";
      default:
        return "border-danger/35 bg-danger/15 text-danger";
    }
  }

  function applySnapshot(next: AgentGuardsStatusView): void {
    status = next;
    if (!dirty) {
      draftRules = cloneRules(next.rules);
    }
  }

  async function refreshStatus(): Promise<void> {
    if (loading) return;
    loading = true;
    loadError = null;
    try {
      const next = await readAgentGuardsStatus();
      if (disposed) return;
      applySnapshot(next);
    } catch (error) {
      if (disposed) return;
      loadError = formatError(error);
    } finally {
      if (!disposed) loading = false;
    }
  }

  function onPatternInput(value: string): void {
    newPattern = value;
    patternError = value.trim() ? validateGuardPattern(value) : null;
  }

  function addRule(): void {
    const err = validateGuardPattern(newPattern);
    if (err) {
      patternError = err;
      return;
    }
    const rule: GuardRule = {
      pattern: newPattern.trim(),
      scope: newScope,
      ...(newNote.trim() ? { note: newNote.trim() } : {}),
    };
    draftRules = {
      ...draftRules,
      [newBucket]: [...draftRules[newBucket], rule],
    };
    newPattern = "";
    newNote = "";
    patternError = null;
    saveNotice = null;
    saveError = null;
    dirty = true;
  }

  function removeRule(bucket: GuardRuleBucket, index: number): void {
    draftRules = {
      ...draftRules,
      [bucket]: draftRules[bucket].filter((_, idx) => idx !== index),
    };
    saveNotice = null;
    saveError = null;
    dirty = true;
  }

  async function saveRules(): Promise<void> {
    if (saving) return;
    saveError = null;
    saveNotice = null;

    // Validate all rules before IPC roundtrip so feedback is instant.
    for (const bucket of BUCKET_META) {
      for (const rule of draftRules[bucket.id]) {
        const err = validateGuardPattern(rule.pattern);
        if (err) {
          saveError = `${bucket.title} (${rule.pattern}): ${err}`;
          return;
        }
      }
    }

    saving = true;
    try {
      const saved = await saveAgentGuardRules(draftRules);
      if (disposed) return;
      draftRules = cloneRules(saved);
      dirty = false;
      saveNotice = "Guard rules validated and saved.";
      if (status) {
        status = { ...status, rules: saved };
      }
    } catch (error) {
      if (disposed) return;
      saveError = formatError(error);
    } finally {
      if (!disposed) saving = false;
    }
  }

  onMount(() => {
    if (initialStatus) {
      applySnapshot(initialStatus);
    }
    return () => {
      disposed = true;
    };
  });

  $effect(() => {
    if (initialStatus) {
      untrack(() => applySnapshot(initialStatus));
      return;
    }
    if (!active) return;
    untrack(() => {
      void refreshStatus();
    });
  });

  const vendors = $derived(status?.vendors ?? []);
  const canary = $derived(status?.antigravity_canary ?? null);
</script>

<div class="flex flex-col gap-4" data-testid="agent-guards-settings">
  <!-- Header -->
  <div class="flex items-start justify-between gap-3">
    <div class="min-w-0">
      <h3 class="gp-label flex items-center gap-1.5">
        <ShieldCheck size={14} class="text-ok shrink-0" />
        Agent Guards
      </h3>
      <p class="text-textMuted text-micro mt-1">
        Cross-vendor command-gate, collision-guard, Signal Guard, and shared regex policy across Claude Code, Codex, Cursor, Antigravity, and Grok.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1.5 shrink-0"
      data-size="sm"
      disabled={loading}
      onclick={() => void refreshStatus()}
    >
      <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
      Refresh
    </button>
  </div>

  {#if loadError}
    <div role="alert" class="rounded border border-danger/35 bg-danger/10 px-3 py-2 text-micro text-danger">
      {loadError}
    </div>
  {/if}

  <!-- Vendor Protection Matrix -->
  <div class="flex flex-col gap-2" data-testid="vendor-guard-matrix">
    <div class="text-micro font-medium text-text">Per-vendor enforcement</div>
    {#if vendors.length === 0 && loading}
      <p class="text-micro text-textMuted">Loading vendor guard status…</p>
    {:else}
      <div class="flex flex-col gap-2">
        {#each vendors as row (row.vendor)}
          <div
            class="rounded-md border border-edge bg-surface/60 px-3 py-2.5 flex flex-col gap-1.5"
            data-testid={`vendor-guard-row-${row.vendor}`}
          >
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-xs font-medium text-text">{row.display_name}</span>
                <span
                  class={`inline-flex items-center rounded border px-1.5 py-0.5 text-[11px] font-medium ${tierBadgeClass(row.tier)}`}
                  data-testid={`vendor-tier-${row.vendor}`}
                >
                  {row.tier_label}
                </span>
              </div>
              <div class="flex items-center gap-1.5 flex-wrap text-[11px]">
                <span
                  class={`rounded border px-1.5 py-0.5 ${row.command_gate ? "border-ok/30 bg-ok/10 text-ok" : "border-edge bg-surfaceHover text-textMuted"}`}
                >
                  command-gate
                </span>
                <span
                  class={`rounded border px-1.5 py-0.5 ${row.collision_guard ? "border-ok/30 bg-ok/10 text-ok" : "border-edge bg-surfaceHover text-textMuted"}`}
                >
                  collision-guard
                </span>
                <span
                  class={`rounded border px-1.5 py-0.5 ${row.signal_guard ? "border-ok/30 bg-ok/10 text-ok" : "border-edge bg-surfaceHover text-textMuted"}`}
                >
                  Signal Guard
                </span>
                <span
                  class={`rounded border px-1.5 py-0.5 ${row.approval_bridge ? "border-info/30 bg-info/10 text-info" : "border-edge bg-surfaceHover text-textMuted"}`}
                >
                  Approval UI
                </span>
              </div>
            </div>
            <p class="text-micro text-textMuted">{row.detail}</p>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  <!-- Antigravity Canary Diagnostics -->
  {#if canary}
    <div
      class="rounded-md border border-edge bg-surface/60 px-3 py-2.5 flex flex-col gap-1.5"
      data-testid="antigravity-canary-diagnostics"
    >
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div class="flex items-center gap-1.5 text-xs font-medium text-text">
          {#if canary.enabled}
            <CheckCircle2 size={13} class="text-ok shrink-0" />
          {:else}
            <AlertTriangle size={13} class="text-warn shrink-0" />
          {/if}
          Antigravity PreToolUse Canary Diagnostics
        </div>
        <span
          class={`inline-flex items-center rounded border px-1.5 py-0.5 text-[11px] font-medium ${canary.enabled ? "border-ok/35 bg-ok/15 text-ok" : "border-warn/35 bg-warn/15 text-warn"}`}
        >
          {canary.enabled ? "Native PreToolUse Unlocked" : "Locked Off (PATH Shim Fallback)"}
        </span>
      </div>
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-2 text-micro text-textMuted">
        <div>
          <span class="text-text font-medium">Detected version:</span>
          {canary.detected_version ?? "Not detected"}
        </div>
        <div>
          <span class="text-text font-medium">Surface:</span>
          {canary.version_surface}
        </div>
        <div>
          <span class="text-text font-medium">Passthrough probe:</span>
          {canary.passthrough_probe_passed ? "Passed" : "Not verified"}
        </div>
      </div>
      <p class="text-micro text-textMuted">{canary.unlock_gate}</p>
    </div>
  {/if}

  <!-- Shared Regex Rule Editor -->
  <div class="flex flex-col gap-3 border-t border-edge pt-3" data-testid="guard-rules-editor">
    <div class="flex items-start justify-between gap-3 flex-wrap">
      <div class="min-w-0">
        <div class="text-xs font-medium text-text flex items-center gap-1.5">
          <Shield size={13} class="text-info shrink-0" />
          Shared regex policy rules
        </div>
        <p class="text-micro text-textMuted mt-0.5">
          Evaluated by <code>command-gate</code>, <code>collision-guard</code>, and <code>guard-bin</code> using Rust's linear-time <code>regex</code> engine.
          <code>Always Deny</code> and built-in Signal Guard / <code>ref_guard</code> always override <code>Always Allow</code>.
        </p>
      </div>
      <button
        type="button"
        class="gp-btn gp-btn-primary shrink-0"
        data-size="sm"
        disabled={saving || !dirty}
        onclick={() => void saveRules()}
        data-testid="guard-rules-save"
      >
        {saving ? "Saving…" : "Save rules"}
      </button>
    </div>

    <!-- Add rule form -->
    <form
      class="rounded-md border border-edge bg-surface/60 p-3 flex flex-col gap-2"
      onsubmit={(event) => {
        event.preventDefault();
        addRule();
      }}
    >
      <div class="grid grid-cols-1 sm:grid-cols-12 gap-2 items-center">
        <select
          class="gp-select sm:col-span-3"
          aria-label="Rule bucket"
          bind:value={newBucket}
          data-testid="guard-rule-bucket"
        >
          <option value="always_deny">Always Deny</option>
          <option value="always_ask">Always Ask</option>
          <option value="always_allow">Always Allow</option>
        </select>
        <select
          class="gp-select sm:col-span-2"
          aria-label="Rule scope"
          bind:value={newScope}
          data-testid="guard-rule-scope"
        >
          <option value="command">Command</option>
          <option value="file">File path</option>
          <option value="both">Both</option>
        </select>
        <input
          type="text"
          class="gp-input font-mono text-xs sm:col-span-4"
          placeholder="Regex pattern (e.g. rm\\s+-rf\\s+/)"
          aria-label="Regex pattern"
          value={newPattern}
          oninput={(event) => onPatternInput((event.currentTarget as HTMLInputElement).value)}
          data-testid="guard-rule-pattern"
        />
        <input
          type="text"
          class="gp-input text-xs sm:col-span-2"
          placeholder="Note (optional)"
          aria-label="Rule note"
          bind:value={newNote}
          data-testid="guard-rule-note"
        />
        <button
          type="submit"
          class="gp-btn inline-flex items-center justify-center gap-1 sm:col-span-1"
          data-size="sm"
          disabled={Boolean(patternError) || !newPattern.trim()}
          data-testid="guard-rule-add"
        >
          <Plus size={12} />
          Add
        </button>
      </div>

      {#if patternError}
        <div
          role="alert"
          class="flex items-center gap-1.5 text-micro text-danger"
          data-testid="guard-rule-validation-error"
        >
          <ShieldAlert size={12} class="shrink-0" />
          <span>{patternError}</span>
        </div>
      {/if}
    </form>

    {#if saveError}
      <div
        role="alert"
        class="rounded border border-danger/35 bg-danger/10 px-3 py-2 text-micro text-danger"
        data-testid="guard-rules-save-error"
      >
        {saveError}
      </div>
    {/if}

    {#if saveNotice}
      <div
        role="status"
        class="rounded border border-ok/35 bg-ok/10 px-3 py-2 text-micro text-ok"
        data-testid="guard-rules-save-notice"
      >
        {saveNotice}
      </div>
    {/if}

    <!-- Buckets -->
    <div class="grid grid-cols-1 gap-2.5">
      {#each BUCKET_META as bucket (bucket.id)}
        <div
          class="rounded-md border border-edge bg-surface/40 p-3 flex flex-col gap-2"
          data-testid={`guard-bucket-${bucket.id}`}
        >
          <div class="flex items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <span class={`rounded border px-1.5 py-0.5 text-[11px] font-medium ${bucket.badgeClass}`}>
                {bucket.title}
              </span>
              <span class="text-micro text-textMuted">
                {draftRules[bucket.id].length} {draftRules[bucket.id].length === 1 ? "rule" : "rules"}
              </span>
            </div>
          </div>
          <p class="text-micro text-textMuted">{bucket.description}</p>

          {#if draftRules[bucket.id].length === 0}
            <p class="text-micro text-textMuted italic">No rules configured.</p>
          {:else}
            <ul class="flex flex-col gap-1.5">
              {#each draftRules[bucket.id] as rule, index (`${bucket.id}:${index}:${rule.pattern}`)}
                <li class="flex items-center justify-between gap-2 rounded border border-edge bg-surface px-2.5 py-1.5">
                  <div class="flex items-center gap-2 min-w-0 flex-wrap">
                    <code class="text-xs text-text break-all">{rule.pattern}</code>
                    <span class="rounded border border-edge bg-surfaceHover px-1.5 py-0.5 text-[10px] uppercase tracking-wide text-textMuted">
                      {rule.scope}
                    </span>
                    {#if rule.note}
                      <span class="text-micro text-textMuted">— {rule.note}</span>
                    {/if}
                  </div>
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                    aria-label={`Remove ${bucket.title} rule ${rule.pattern}`}
                    onclick={() => removeRule(bucket.id, index)}
                  >
                    <Trash2 size={13} />
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      {/each}
    </div>
  </div>
</div>
