<script lang="ts">
  /**
   * Opt-in toggle for automatic agent turn checkpoints (`turn_checkpoints.enabled`
   * in `tools.json`). Off by default; automatic capture is macOS-only while
   * existing checkpoints remain readable on every platform.
   */
  import { onMount } from "svelte";
  import { hostPlatform } from "../stores/platformStore";
  import {
    loadTurnCheckpointSettings,
    saveTurnCheckpointEnabled,
    turnCheckpointStore,
  } from "../stores/turnCheckpointStore";
  import { formatError } from "../ui/formatError";
  import { TURN_CHECKPOINTS_COPY } from "../ui/platformCopy";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  const isMac = $derived($hostPlatform.os === "macos");
  const enabled = $derived($turnCheckpointStore.enabled);

  let busy = $state(false);
  let error = $state("");

  function ensureLoaded() {
    void loadTurnCheckpointSettings().catch((err) => {
      error = formatError(err);
    });
  }

  onMount(() => {
    if (active) ensureLoaded();
  });

  $effect(() => {
    if (active) ensureLoaded();
  });

  async function toggle(next: boolean) {
    if (!isMac || busy || next === enabled) return;
    busy = true;
    error = "";
    try {
      await saveTurnCheckpointEnabled(next);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div data-testid="turn-checkpoints-setting">
  <SettingToggle
    label="Turn checkpoints"
    ariaLabel="Turn checkpoints"
    disabled={!isMac || busy}
    checked={isMac && enabled}
    onchange={(next) => void toggle(next)}
  />
  {#if isMac}
    <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-setting-note">
      {TURN_CHECKPOINTS_COPY.settingNote}
    </p>
  {:else}
    <div
      class="gp-notice mt-1.5"
      data-tone="info"
      role="status"
      data-testid="turn-checkpoints-setting-macos-notice"
    >
      <div class="min-w-0 flex-1">
        {TURN_CHECKPOINTS_COPY.settingUnsupportedNote}
      </div>
    </div>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
