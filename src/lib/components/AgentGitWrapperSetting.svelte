<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Whether a commit in an agent terminal gets a local note naming its session
   * (`agent_git_wrapper` in `tools.json`). Off unless the file says otherwise.
   * The host reads the file itself, at each terminal start and each commit.
   */
  import { getToolConfig, saveToolConfig, type ToolConfigView } from "../tools/externalTools";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let { active = true }: { active?: boolean } = $props();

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
      view = await saveToolConfig({ ...base, agent_git_wrapper: next }, base);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Record the session on commits from agent terminals"
    disabled={busy || !view}
    checked={view?.config?.agent_git_wrapper === true}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1">
    Off by default. On, agent terminals you open run git through Waylode, and each new commit gets a local git note
    naming the session. The commit and its message stay as they are, and turning this off stops the notes at once.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
