<script lang="ts">
  /**
   * Opt-in toggle for capturing worktree turn checkpoints at agent turn
   * boundaries (`turn_checkpoints.enabled` in `tools.json`).
   *
   * Off by default so worktree hashing remains explicitly opt-in.
   */
  import { onMount } from "svelte";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointEnabled,
    turnCheckpointSettingsStore,
  } from "../stores/turnCheckpointSettingsStore";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let localError = $state("");
  let loaded = false;

  const settings = $derived($turnCheckpointSettingsStore);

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
    if (next === settings.enabled || settings.saving) return;
    localError = "";
    try {
      await setTurnCheckpointEnabled(next);
    } catch (err) {
      localError = formatError(err);
    }
  }
</script>

<div>
  <SettingToggle
    label="Turn checkpoints"
    ariaLabel="Capture agent turn checkpoints"
    description="Capture a snapshot of your working tree at each agent turn boundary so you can diff or restore earlier turns."
    disabled={settings.saving || (settings.loading && !settings.loaded)}
    checked={settings.enabled}
    onchange={(next) => void choose(next)}
  />
  <p
    class="text-micro leading-snug mt-1 {settings.enabled ? 'text-ok' : 'text-textMuted'}"
    data-testid="turn-checkpoints-setting-status"
  >
    {#if settings.enabled}
      Turn checkpoints are enabled — future agent turns will be captured under <code>refs/gitpulse/turns/</code>.
    {:else}
      Off by default: enable to opt into worktree hashing at agent turn boundaries.
    {/if}
  </p>
  {#if localError || settings.error}
    <p class="text-danger text-micro mt-1" role="alert" data-testid="turn-checkpoints-setting-error">
      {localError || settings.error}
    </p>
  {/if}
</div>
