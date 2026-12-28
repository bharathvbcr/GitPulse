<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What an agent may start on its own, by a kickoff or in a child terminal
   * (`agent_starts` in `tools.json`). Holding agents to the one that starts them
   * is on unless the file says otherwise; the limits are off.
   */
  import { agentStarts, getToolConfig, saveToolConfig, type ToolConfigView } from "../tools/externalTools";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let view = $state<ToolConfigView | null>(null);
  let busy = $state(false);
  let error = $state("");

  const starts = $derived(agentStarts(view?.config));

  // Read again each time the section is opened: the file can be edited by hand.
  $effect(() => {
    if (!active) return;
    let current = true;
    getToolConfig().then(
      (read) => {
        if (current) view = read;
      },
      (err) => {
        if (current) error = formatError(err);
      },
    );
    return () => {
      current = false;
    };
  });

  async function choose(change: { hold_to_caller: boolean } | { limits: boolean }) {
    if (!view) return;
    const base = view.config;
    busy = true;
    error = "";
    try {
      view = await saveToolConfig({ ...base, agent_starts: { ...starts.block, ...change } }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Hold agents that agents start to the same permissions"
    disabled={busy || !view}
    checked={starts.holdToCaller}
    onchange={(next) => void choose({ hold_to_caller: next })}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    On by default. An agent can't start another agent, by kickoff or in a terminal, that may do more than it can. An agent
    Waylode can't identify counts as Ask every time. Off, Waylode only tells you.
  </p>
  <SettingToggle
    label="Limit how many agents agents can start"
    disabled={busy || !view}
    checked={starts.limited}
    onchange={(next) => void choose({ limits: next })}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. On: at most {starts.numbers.per_minute} a minute, {starts.numbers.per_task} for one task, {starts.numbers.depth}
    {starts.numbers.depth === 1 ? "level" : "levels"} deep, and {starts.numbers.checks_per_card} automatic
    {starts.numbers.checks_per_card === 1 ? "check" : "checks"} for one card, counted since Waylode opened. Agents in child
    terminals have their own limits. Change the numbers in <code>tools.json</code>.
  </p>
  {#if starts.unreadable}
    <p class="text-warn text-micro leading-snug mt-1">
      Waylode couldn't read this part of <code>tools.json</code>, so everything in it counts as on. Changing a setting here
      replaces it.
    </p>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
