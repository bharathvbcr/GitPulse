<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What an agent CLI starts with when it is launched from a terminal tab.
   *
   * Separate from `SessionAlertSettings` above it, which governs whether a
   * session may interrupt you. This one governs how much authority it begins
   * with — a different question with different stakes, and one that becomes
   * argv rather than a notification decision.
   *
   * The chooser offers only launchers the backend says have a policy, and only
   * modes it says it can expand. A mode shown here that the backend could not
   * apply would be a setting that fails at spawn, which is the one thing a
   * defaults panel must not produce.
   */
  import { onMount } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import {
    agentDefaultsStore,
    loadAgentDefaults,
    saveAgentDefaults,
  } from "../stores/agentDefaultsStore";
  import {
    BYPASS_MODE,
    PERMISSION_LABELS,
    isPermissionMode,
    withCommandDenyRules,
    type PermissionMode,
  } from "../terminal/agentDefaults";
  import {
    PROVIDER_GUARD_COVERAGE,
    guardCoverageTooltip,
    type GuardStatus,
  } from "../terminal/dockAgents";
  import { launcherLabel, type LauncherKind } from "../terminal/tabs";
  import { formatError } from "../ui/formatError";

  let { active = true }: { active?: boolean } = $props();

  let busy = $state(false);
  let error = $state("");
  let loaded = false;
  let newDenyRule = $state("");

  const view = $derived($agentDefaultsStore);

  /**
   * "Whatever the CLI does on its own" is a real choice and the shipped one,
   * so it is an option rather than an empty select. Its value is the empty
   * string because absence is what the backend stores for it.
   */
  const INHERIT = "";

  onMount(() => {
    if (active && !loaded) {
      loaded = true;
      void loadAgentDefaults();
    }
  });

  $effect(() => {
    if (active && !loaded) {
      loaded = true;
      void loadAgentDefaults();
    }
  });

  async function choose(launcher: LauncherKind, raw: string) {
    const next = { ...view.defaults.permission };
    if (raw === INHERIT) delete next[launcher];
    else if (isPermissionMode(raw)) next[launcher] = raw;
    else return;
    busy = true;
    error = "";
    try {
      await saveAgentDefaults({ ...view.defaults, permission: next });
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  const chosen = (launcher: LauncherKind): PermissionMode | "" =>
    view.defaults.permission[launcher] ?? INHERIT;

  /**
   * Launchers whose stored default turns permission checks off. Listed rather
   * than counted: a reader who set one months ago should be able to see which
   * one without opening each select.
   */
  const bypassing = $derived(
    view.launchers.filter((launcher) => view.defaults.permission[launcher] === BYPASS_MODE),
  );

  const denyRules = $derived(view.defaults.command_deny_rules ?? []);

  async function addDenyRule() {
    const trimmed = newDenyRule.trim();
    if (!trimmed) return;
    const next = [...denyRules, trimmed];
    busy = true;
    error = "";
    try {
      await saveAgentDefaults(withCommandDenyRules(view.defaults, next));
      newDenyRule = "";
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function removeDenyRule(rule: string) {
    const next = denyRules.filter((item) => item !== rule);
    busy = true;
    error = "";
    try {
      await saveAgentDefaults(withCommandDenyRules(view.defaults, next));
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  function guardTone(status: GuardStatus): "ok" | "warn" | "neutral" {
    if (status === "active") return "ok";
    if (status === "fallback") return "warn";
    return "neutral";
  }

  function guardShortLabel(status: GuardStatus, fallbackLabel = "Fallback"): string {
    if (status === "active") return "Active";
    if (status === "fallback") return fallbackLabel;
    return "None";
  }
</script>

<div data-setting="agent-defaults">
  <h3 class="gp-label mb-1.5">Agent launch defaults</h3>
  <p class="text-textMuted text-micro leading-snug mb-2">
    How much a coding agent may do when you start it from a terminal tab. Applies to new
    sessions; a task handed to an agent keeps the permission mode chosen for that task.
  </p>

  {#if error}
    <div role="alert" class="flex items-start gap-1.5 text-warn text-micro mb-2">
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span data-testid="agent-defaults-error">{error}</span>
    </div>
  {/if}

  <div class="space-y-1.5">
    {#each view.launchers as launcher (launcher)}
      <div class="flex items-center gap-2">
        <label class="text-textPrimary text-meta w-24 shrink-0" for="gp-agent-default-{launcher}">
          {launcherLabel(launcher)}
        </label>
        <select
          id="gp-agent-default-{launcher}"
          class="gp-select text-meta flex-1 min-w-0" data-size="sm"
          data-testid="agent-default-{launcher}"
          disabled={busy}
          value={chosen(launcher)}
          onchange={(event) => void choose(launcher, event.currentTarget.value)}
        >
          <option value={INHERIT}>Use {launcherLabel(launcher)}'s own default</option>
          {#each view.modes as mode (mode)}
            <option value={mode}>{PERMISSION_LABELS[mode].label}</option>
          {/each}
        </select>
      </div>
      {#if chosen(launcher) !== INHERIT}
        <p class="text-textMuted text-micro leading-snug pl-26">
          {PERMISSION_LABELS[chosen(launcher) as PermissionMode].detail}
        </p>
      {/if}
    {/each}
  </div>

  {#if bypassing.length}
    <!-- Named rather than counted, and phrased as what will happen rather than
         as a warning about what was chosen: the reader chose it deliberately,
         and what they need is the reminder that it is still in force. -->
    <div
      class="flex items-start gap-1.5 text-warn text-micro mt-2.5"
      data-testid="agent-defaults-bypass-note"
    >
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span>
        {bypassing.map(launcherLabel).join(" and ")}
        {bypassing.length > 1 ? "start" : "starts"} with no permission checks and no sandbox.
        Waylode asks you to confirm each of those sessions before it opens.
      </span>
    </div>
  {/if}

  <div class="mt-4" data-testid="command-deny-rules">
    <h4 class="gp-label mb-1">Command deny rules</h4>
    <p class="text-textMuted text-micro leading-snug mb-2">
      Commands matching these rules are blocked across Claude Code, Mavi Claude, Cursor, and Codex
      in every mode, even when no task scope is bound. Supports exact prefixes or <code>*</code>
      wildcards.
    </p>
    <div class="flex items-center gap-1.5 mb-2">
      <input
        type="text"
        class="gp-field text-meta flex-1 min-w-0 font-mono"
        data-size="sm"
        data-testid="command-deny-rule-input"
        aria-label="Command deny rule"
        placeholder="e.g. rm -rf * or git push --force"
        disabled={busy}
        bind:value={newDenyRule}
        onkeydown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            void addDenyRule();
          }
        }}
      />
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        data-testid="command-deny-rule-add"
        disabled={busy || !newDenyRule.trim()}
        onclick={() => void addDenyRule()}
      >
        Add rule
      </button>
    </div>
    {#if denyRules.length > 0}
      <ul class="space-y-1" data-testid="command-deny-rule-list">
        {#each denyRules as rule (rule)}
          <li class="flex items-center justify-between gap-2 rounded bg-surface/60 px-2 py-1 text-micro">
            <code class="font-mono text-textPrimary truncate">{rule}</code>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              data-testid="command-deny-rule-remove"
              disabled={busy}
              onclick={() => void removeDenyRule(rule)}
            >
              Remove
            </button>
          </li>
        {/each}
      </ul>
    {:else}
      <p class="text-textMuted text-micro" data-testid="command-deny-rule-empty">
        No custom command deny rules configured.
      </p>
    {/if}
  </div>

  <div class="mt-4" data-testid="agent-guard-coverage">
    <h4 class="gp-label mb-1">Per-agent guard status</h4>
    <p class="text-textMuted text-micro leading-snug mb-2">
      Shows which safety guards are active for each agent provider.
    </p>
    <div class="space-y-1">
      {#each PROVIDER_GUARD_COVERAGE as item (item.provider)}
        <div
          class="flex flex-wrap items-center justify-between gap-2 rounded bg-surface/50 px-2 py-1 text-micro"
          data-testid="agent-guard-row-{item.provider}"
          title={guardCoverageTooltip(item)}
        >
          <span class="font-medium text-textPrimary">{item.label}</span>
          <span class="flex flex-wrap items-center gap-1">
            <span class="gp-chip" data-tone={guardTone(item.loadAdmission)} data-kind="label">
              Load: {guardShortLabel(item.loadAdmission)}
            </span>
            <span class="gp-chip" data-tone={guardTone(item.commandGate)} data-kind="label">
              Gate: {guardShortLabel(item.commandGate)}
            </span>
            <span class="gp-chip" data-tone={guardTone(item.preEditCollision)} data-kind="label">
              Collision: {guardShortLabel(item.preEditCollision, "Tab + Pre-push")}
            </span>
          </span>
        </div>
      {/each}
    </div>
  </div>
</div>
