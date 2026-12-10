<script lang="ts">
  /**
   * Opt-in toggle controlling whether agent hooks record a turn checkpoint
   * under `refs/gitpulse/turns/` at each agent turn boundary
   * (`turn_checkpoints.enabled` in `tools.json`).
   *
   * Off by default: capturing a checkpoint hashes the worktree's files, so
   * recording stays explicit opt-in and takes effect on the next agent turn
   * without restarting Waylode.
   */
  import { onMount } from "svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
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
  let loading = $state(false);
  let busy = $state(false);
  let error = $state("");
  let loadGuard: AsyncGuard | null = null;
  let wasActive = false;

  async function load() {
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    loading = true;
    error = "";
    try {
      const stored = await getTurnCheckpointSettings();
      if (guard.isLive()) enabled = stored.enabled;
    } catch (err) {
      if (guard.isLive()) error = formatError(err);
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  onMount(() => {
    if (active) {
      wasActive = true;
      void load();
    }
    return () => loadGuard?.cancel();
  });

  $effect(() => {
    if (active && !wasActive) {
      wasActive = true;
      void load();
    } else if (!active) {
      wasActive = false;
    }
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
    disabled={busy || loading}
    checked={enabled}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-note">
    Off by default: snapshots are saved under <code>refs/gitpulse/turns/</code> on each agent turn boundary so
    you can review and rewind individual turns. Changes take effect on the next agent turn without restarting.
  </p>
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert" data-testid="turn-checkpoints-error">{error}</p>
  {/if}
</div>
