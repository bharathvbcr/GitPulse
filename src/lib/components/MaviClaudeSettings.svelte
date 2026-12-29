<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What Mavi may do with Claude Code's MCP servers, plugins and personal
   * commands (`mavi_mcp_actions` and `mavi_user_commands` in `tools.json`).
   * Each is off unless the file says otherwise.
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

  async function choose(change: { mavi_mcp_actions?: boolean; mavi_user_commands?: boolean }) {
    if (!view) return;
    const base = view.config;
    busy = true;
    error = "";
    try {
      view = await saveToolConfig({ ...base, ...change }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-4">
  <div>
    <SettingToggle
      label="Reconnect MCP servers from Manvi"
      disabled={busy || !view}
      checked={view?.config?.mavi_mcp_actions === true}
      onchange={(next) => void choose({ mavi_mcp_actions: next })}
    />
    <p class="text-textMuted text-micro leading-snug mt-1">
      Off by default. Lets a thread's MCP panel reconnect one of its servers or reload its plugins, which starts their
      programs in the running agent. Nothing happens until you press the button there.
    </p>
  </div>
  <div>
    <SettingToggle
      label="List your own commands and skills in Manvi"
      disabled={busy || !view}
      checked={view?.config?.mavi_user_commands === true}
      onchange={(next) => void choose({ mavi_user_commands: next })}
    />
    <p class="text-textMuted text-micro leading-snug mt-1">
      Off by default. Adds the names and descriptions kept in your home folder's <code>.claude</code> to the
      <code>/</code> menu, beside the repository's. They stay on this computer.
    </p>
  </div>
  {#if error}
    <p class="text-danger text-micro" role="alert">{error}</p>
  {/if}
</div>
