<script lang="ts">
  /**
   * Opt-in toggle for `turn_checkpoints.enabled` in `tools.json`.
   *
   * Off by default so Waylode never hashes worktree files without explicit
   * opt-in. Backed by `turnCheckpointsStore` so toggling here immediately
   * updates the inline capture switch in `TurnCheckpointsPanel.svelte`.
   */
  import { onMount } from "svelte";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointsEnabled,
    turnCheckpointsStore,
  } from "../stores/turnCheckpointsStore";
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

  const enabled = $derived($turnCheckpointsStore.enabled);

  function load() {
    if (loaded) return;
    loaded = true;
    void loadTurnCheckpointSettings();
  }

  onMount(() => {
    if (active) load();
  });

  $effect(() => {
    if (active) load();
  });

  async function choose(next: boolean) {
    if (next === enabled || busy) return;
    busy = true;
    error = "";
    try {
      await setTurnCheckpointsEnabled(next);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Turn checkpoints"
    ariaLabel="Capture agent turn checkpoints"
    description="Off by default. When enabled, agent hooks record worktree snapshots under refs/gitpulse/turns/ at turn boundaries so you can inspect turn diffs and restore tracked files from the Turns tab."
    disabled={busy}
    checked={enabled}
    onchange={(next) => void choose(next)}
  />
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert" data-testid="turn-checkpoints-error">{error}</p>
  {/if}
</div>
