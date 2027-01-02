<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether races, campaigns, Codex, ACP, and SSH threads are checked against
   * other agents' work (`launch_guard` in `tools.json`). On by default; only an
   * explicit `false` turns it off.
   */
  import { getToolConfig, saveToolConfig, type ToolConfigView } from "../tools/externalTools";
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

  async function choose(next: boolean) {
    if (!view) return;
    const base = view.config;
    busy = true;
    error = "";
    try {
      view = await saveToolConfig({ ...base, launch_guard: next }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Check races, campaigns, Codex, ACP and SSH threads against other agents' work"
    disabled={busy || !view}
    checked={view ? view.config.launch_guard !== false : false}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    On by default. When enabled, a race or campaign agent doesn't start while someone else's work holds the files its prompt
    names, and its edits to files held elsewhere are refused, as nobody is there to answer. Codex and ACP agents are checked
    before file edits and pushes, and SSH launches run a local-first pre-launch check. Agents of the same race or
    campaign don't count against each other. Applies to agents started afterwards.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
