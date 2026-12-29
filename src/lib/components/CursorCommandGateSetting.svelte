<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether Waylode's Cursor plugin judges shell commands
   * (`cursor_command_gate` in `tools.json`). Off unless the file says
   * otherwise. The plugin itself is written from "Connect your agent"; `onsaved`
   * lets that panel look again.
   */
  import { getToolConfig, saveToolConfig, type ToolConfigView } from "../tools/externalTools";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
    onsaved,
  }: {
    active?: boolean;
    onsaved?: () => void;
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
      view = await saveToolConfig({ ...base, cursor_command_gate: next }, base);
      onsaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Check Cursor's shell commands"
    disabled={busy || !view}
    checked={view?.config?.cursor_command_gate === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. On, Waylode's Cursor plugin judges each shell command and can refuse it or ask you, as it does for
    Claude Code. Needs the Waylode plugin in Cursor, updated from Connect your agent on this page after you change this.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
