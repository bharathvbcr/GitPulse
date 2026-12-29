<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Which of Claude Code's settings files an agent GitPulse starts in a
   * terminal loads — a task terminal and a plain Claude tab alike.
   *
   * All three is the CLI's own default and is stored as absence, so a reader
   * who never chose passes nothing. Leaving out `project` and `local` stops a
   * repository's `.claude/settings*.json` from widening an agent's
   * permissions, at the cost of everything else those sources bring: its
   * rules for permissions, hooks, CLAUDE.md, skills and MCP servers. That
   * trade is the reader's, which is why this is a choice and not a default.
   * The managed lane always loads `user` only — Manvi's rule, not this one.
   *
   * Its own control and catalog row, for the same reason as the live-run
   * limit: the modal hides each entry's wrapper by search. A save carries the
   * other agent defaults through unchanged.
   */
  import { onMount } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import { agentDefaultsStore, loadAgentDefaults, saveAgentDefaults } from "../stores/agentDefaultsStore";
  import {
    CLAUDE_SETTING_SOURCES,
    canonicalSettingSources,
    settingSources,
    type ClaudeSettingSource,
  } from "../terminal/agentDefaults";
  import { formatError } from "../ui/formatError";
  import Checkbox from "./Checkbox.svelte";

  let { active = true }: { active?: boolean } = $props();

  let busy = $state(false);
  let error = $state("");
  let loaded = false;

  const view = $derived($agentDefaultsStore);
  const chosen = $derived(settingSources(view.defaults));

  const DESCRIPTIONS: Record<ClaudeSettingSource, string> = {
    user: "Your own ~/.claude/settings.json",
    project: "The repository's shared .claude/settings.json",
    local: "The repository's .claude/settings.local.json",
  };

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

  /** The boxes are controlled, so a refused or failed change leaves each one as it was. */
  async function toggle(source: ClaudeSettingSource, picked: boolean) {
    const next = picked ? [...chosen, source] : chosen.filter((s) => s !== source);
    const canonical = canonicalSettingSources(next);
    if (canonical === null) {
      error = "Claude Code needs at least one settings source.";
      return;
    }
    error = "";
    const rest = { ...view.defaults };
    delete rest.claude_setting_sources;
    busy = true;
    try {
      await saveAgentDefaults(canonical === undefined ? rest : { ...rest, claude_setting_sources: canonical });
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<fieldset>
  <legend class="text-textPrimary text-meta">Claude Code settings files</legend>
  <div class="mt-1.5 flex flex-col gap-1" data-testid="agent-setting-sources">
    {#each CLAUDE_SETTING_SOURCES as source (source)}
      <Checkbox
        label={source}
        description={DESCRIPTIONS[source]}
        testId={`agent-setting-source-${source}`}
        disabled={busy}
        checked={chosen.includes(source)}
        onchange={(picked) => void toggle(source, picked)}
      />
    {/each}
  </div>
  <p class="text-textMuted text-micro leading-snug mt-1" data-testid="agent-setting-sources-note">
    Which settings files Claude Code loads when Waylode starts it in a terminal, for task runs and new Claude tabs alike.
    Turning off the repository and local sources stops a repository's own settings from widening an agent's permissions.
    It also drops that repository's allow, deny and ask rules, hooks, CLAUDE.md, rules, skills, subagents, commands and MCP servers.
    Claude Code threads in Manvi and sessions on a remote runner always load the repository's files.
    Managed task runs always load your user settings only.
  </p>
  {#if error}
    <div role="alert" class="flex items-start gap-1.5 text-warn text-micro mt-1.5">
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span data-testid="agent-setting-sources-error">{error}</span>
    </div>
  {/if}
</fieldset>
