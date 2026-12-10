<script lang="ts">
  /**
   * Opt-in toggle for recording agent turn checkpoints (`turn_checkpoints.enabled`
   * in `tools.json`).
   *
   * Off by default because capturing a turn checkpoint hashes files in the
   * working tree. Reloads whenever the Agents settings panel becomes active so
   * enabling checkpoints from the Turns panel stays in sync with Settings.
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

  async function load() {
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    loading = true;
    error = "";
    try {
      const settings = await getTurnCheckpointSettings();
      if (guard.isLive()) {
        enabled = Boolean(settings?.enabled);
      }
    } catch (err) {
      if (guard.isLive()) {
        error = formatError(err);
      }
    } finally {
      if (guard.isLive()) {
        loading = false;
      }
    }
  }

  onMount(() => {
    if (active) void load();
    return () => {
      loadGuard?.cancel();
    };
  });

  $effect(() => {
    if (active) {
      void load();
    }
  });

  async function choose(next: boolean) {
    if (busy || next === enabled) return;
    loadGuard?.cancel();
    busy = true;
    error = "";
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: next });
      enabled = Boolean(saved?.enabled);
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
    description="Capture a worktree snapshot after each agent turn so you can inspect diffs and restore earlier states."
    ariaLabel="Record agent turn checkpoints"
    disabled={busy || loading}
    checked={enabled}
    onchange={(next) => void choose(next)}
  />
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert" data-testid="turn-checkpoints-error">
      {error}
    </p>
  {/if}
</div>
