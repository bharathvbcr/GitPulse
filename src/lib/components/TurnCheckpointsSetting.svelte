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
      Off by default: when enabled, Waylode automatically snapshots your working tree at agent turn boundaries on
      macOS so you can inspect diffs and restore earlier turns from the Diff view Turns rail.
    </p>
  {:else}
    <div
      class="gp-notice mt-1.5"
      data-tone="info"
      role="status"
      data-testid="turn-checkpoints-setting-macos-notice"
    >
      <div class="min-w-0 flex-1">
        Automatic turn checkpoint capture is available only on macOS. Existing checkpoints recorded on macOS remain
        readable in the Turns rail.
      </div>
    </div>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert">{error}</p>
  {/if}
</div>
