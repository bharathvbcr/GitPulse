<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What Mavi may do on ssh hosts besides running Claude Code there
   * (`mavi_remote_agents` and `mavi_remote_files` in `tools.json`). Each is off
   * unless the file says otherwise; the host checks both.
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

  async function choose(change: { mavi_remote_agents?: boolean; mavi_remote_files?: boolean }) {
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
      label="Run Codex and custom agents on SSH hosts"
      disabled={busy || !view}
      checked={view?.config?.mavi_remote_agents === true}
      onchange={(next) => void choose({ mavi_remote_agents: next })}
    />
    <p class="text-textMuted text-micro leading-snug mt-1">
      Off by default. The agent must be installed on the host, and it runs there as the user you sign in as. In Plan only,
      Codex only reads and asks nothing. In Ask first it asks before it changes files, and in Edit files before each edit
      and each command it does not already trust. Codex's own rules on the host can allow more commands. A custom agent
      decides itself what it asks you, whatever the mode. If the connection drops, the thread ends.
    </p>
  </div>
  <div>
    <SettingToggle
      label="Read files from SSH hosts in chats"
      disabled={busy || !view}
      checked={view?.config?.mavi_remote_files === true}
      onchange={(next) => void choose({ mavi_remote_files: next })}
    />
    <p class="text-textMuted text-micro leading-snug mt-1">
      Off by default. Lets <code>@</code> list the files of a chat's folder on its host, and lets you open one here. What
      looks like a secret is hidden, but hiding is never complete.
    </p>
  </div>
  {#if error}
    <p class="text-danger text-micro" role="alert">{error}</p>
  {/if}
</div>
