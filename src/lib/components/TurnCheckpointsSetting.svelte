<script lang="ts">
  /**
   * Opt-in toggle for `turn_checkpoints.enabled` in `tools.json`.
   * Off by default: capturing a checkpoint hashes the worktree's files at
   * each agent turn boundary.
   */
  import { onMount } from "svelte";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointSettings,
  } from "../diff/turnCheckpoints";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let enabled = $state(false);
  let busy = $state(false);
  let error = $state("");
  let loaded = false;

  async function load() {
    if (loaded) return;
    loaded = true;
    try {
      const settings = await getTurnCheckpointSettings();
      enabled = Boolean(settings?.enabled);
    } catch (err) {
      error = formatError(err);
    }
  }

  onMount(() => {
    if (active) void load();
  });

  $effect(() => {
    if (active) void load();
  });

  async function choose(next: boolean) {
    if (next === enabled) return;
    const previous = enabled;
    enabled = next;
    busy = true;
    error = "";
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: next });
      enabled = Boolean(saved?.enabled);
    } catch (err) {
      enabled = previous;
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Capture turn checkpoints"
    description="Off by default: save a worktree snapshot under refs/gitpulse/turns/ when an agent turn ends so you can inspect diffs and restore earlier turns."
    ariaLabel="Capture turn checkpoints"
    disabled={busy}
    checked={enabled}
    onchange={(next) => void choose(next)}
  />
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
