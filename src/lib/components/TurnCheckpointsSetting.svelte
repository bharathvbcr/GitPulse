<script lang="ts">
  /**
   * Opt-in macOS toggle controlling whether agent turn hooks record working-tree
   * checkpoints (`turn_checkpoints.enabled` in `tools.json`).
   *
   * Off by default: capturing a checkpoint hashes the worktree's files, so the
   * person must explicitly turn it on here or from the Diff viewer's Turns tab.
   */
  import { onMount } from "svelte";
  import {
    loadTurnCheckpointSettings,
    turnCheckpointSettingsStore,
    updateTurnCheckpointSettings,
  } from "../diff/turnCheckpoints";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let busy = $state(false);
  let error = $state("");
  let loaded = false;

  const settings = $derived($turnCheckpointSettingsStore);

  function load() {
    if (loaded) return;
    loaded = true;
    void loadTurnCheckpointSettings().catch((err: unknown) => {
      error = formatError(err);
    });
  }

  onMount(() => {
    if (active) load();
  });

  $effect(() => {
    if (active) load();
  });

  async function choose(next: boolean) {
    if (next === settings.enabled) return;
    busy = true;
    error = "";
    try {
      await updateTurnCheckpointSettings(next);
    } catch (err: unknown) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Turn checkpoints"
    ariaLabel="Turn checkpoints"
    disabled={busy}
    checked={settings.enabled}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-note">
    Off by default (macOS only): captures a working-tree snapshot at agent turn boundaries so you can inspect turn
    diffs and restore earlier states from the Diff viewer's Turns tab.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert" data-testid="turn-checkpoints-error">{error}</p>
  {/if}
</div>
