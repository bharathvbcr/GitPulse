<script lang="ts">
  /**
   * Host-wide opt-in toggle controlling whether Waylode's Claude Code and
   * Antigravity hooks record automatic turn checkpoints under
   * `refs/gitpulse/turns/` (`turn_checkpoints.enabled` in `tools.json`).
   *
   * Bound to `turnCheckpointSettingsStore` so changes stay synchronized with
   * the Diff rail Turns tab.
   */
  import { onMount } from "svelte";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointCaptureEnabled,
    turnCheckpointSettingsStore,
  } from "../stores/turnCheckpointSettingsStore";
  import { formatError } from "../ui/formatError";
  import { turnCheckpointCaptureUnsupportedSummary } from "../ui/platformCopy";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let localError = $state("");
  let requested = false;

  const view = $derived($turnCheckpointSettingsStore);
  const disabled = $derived(view.saving || (!view.captureSupported && !view.enabled));

  function ensureLoaded() {
    if (requested) return;
    requested = true;
    void loadTurnCheckpointSettings();
  }

  onMount(() => {
    if (active) ensureLoaded();
  });

  $effect(() => {
    if (active) ensureLoaded();
  });

  async function choose(next: boolean) {
    if (next === view.enabled || disabled) return;
    localError = "";
    try {
      await setTurnCheckpointCaptureEnabled(next);
    } catch (err) {
      localError = formatError(err);
    }
  }
</script>

<div data-testid="turn-checkpoints-setting">
  <SettingToggle
    label="Turn checkpoints"
    ariaLabel="Turn checkpoints"
    {disabled}
    checked={view.enabled}
    onchange={(next) => void choose(next)}
  />
  <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-note">
    Off by default: when enabled, Claude Code and Antigravity hooks snapshot your worktree under
    <code>refs/gitpulse/turns/</code> at turn boundaries so you can inspect diffs and roll back from
    the Diff rail.
    {#if view.loaded && !view.captureSupported}
      {turnCheckpointCaptureUnsupportedSummary()}
    {/if}
  </p>
  {#if localError || view.error}
    <p class="text-danger text-micro mt-1" role="alert">{localError || view.error}</p>
  {/if}
</div>
