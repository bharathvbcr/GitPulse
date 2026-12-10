<script lang="ts">
  /**
   * Opt-in toggle controlling whether agent hooks record working-tree snapshots
   * under `refs/gitpulse/turns/` at turn boundaries (`turn_checkpoints.enabled`
   * in `tools.json`).
   *
   * Off by default: capturing a checkpoint hashes the worktree's files, so
   * repositories incur zero extra overhead until the user opts in.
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
    error = "";
    try {
      const current = await getTurnCheckpointSettings();
      enabled = current.enabled;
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
    if (busy || next === enabled) return;
    busy = true;
    error = "";
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: next });
      enabled = saved.enabled;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Record agent turn checkpoints"
    ariaLabel="Record agent turn checkpoints"
    disabled={busy}
    checked={enabled}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-note">
    Off by default: when enabled, Waylode captures working-tree snapshots under
    <code>refs/gitpulse/turns/</code> at agent turn boundaries so you can inspect turn diffs and
    restore earlier states. Capturing a checkpoint hashes the worktree on each turn.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
