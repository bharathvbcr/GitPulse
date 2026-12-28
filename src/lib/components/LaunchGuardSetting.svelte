<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether races, campaigns and Codex threads are checked against other
   * agents' work (`launch_guard` in `tools.json`). Off unless the file says
   * otherwise.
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
    label="Check races, campaigns and Codex threads against other agents' work"
    disabled={busy || !view}
    checked={view?.config?.launch_guard === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. On, a race or campaign agent doesn't start while someone else's work holds the files its prompt
    names, and its edits to files held elsewhere are refused, as nobody is there to answer. Codex asks only about edits
    its sandbox doesn't allow by itself, and may not name their files: a thread in Manvi chat then tells you the edit wasn't
    checked, and a race or campaign refuses it. Codex's pushes are checked as in a terminal. Agents of the same race or
    campaign don't count against each other. Applies to agents started afterwards.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
