<script lang="ts">
  /**
   * Opt-in toggle controlling automatic turn checkpoint capture under
   * `refs/gitpulse/turns/` (`turn_checkpoints.enabled` in `tools.json`).
   *
   * Off by default on every platform. On non-macOS builds, automatic hook-driven
   * capture is not yet supported, so the switch stays disabled with an
   * explanatory note rather than silently failing or disappearing.
   */
  import SettingToggle from "./SettingToggle.svelte";
  import { explainError } from "../workbench/client";
  import { loadOnce } from "../settings/loadOnce";
  import { hostPlatform } from "../stores/platformStore";
  import { turnCheckpointCaptureAvailability } from "../ui/platformCopy";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointSettings,
    type TurnCheckpointSettingsView,
  } from "../diff/turnCheckpoints";

  let { active = true }: { active?: boolean } = $props();

  let settings = $state<TurnCheckpointSettingsView>({ enabled: false, supported: true });
  let busy = $state(false);
  let error = $state("");

  async function load() {
    busy = true;
    error = "";
    try {
      settings = await getTurnCheckpointSettings();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function toggle(next: boolean) {
    if (busy || !settings.supported || next === settings.enabled) return;
    busy = true;
    error = "";
    try {
      settings = await saveTurnCheckpointSettings(next);
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  const loader = loadOnce(load);
  $effect(() => {
    if (active) loader.request();
  });
</script>

<div class="space-y-1 text-meta" data-testid="turn-checkpoints-setting">
  <SettingToggle
    label="Capture agent turn checkpoints"
    ariaLabel="Capture agent turn checkpoints"
    description="Off by default: snapshots the working tree under refs/gitpulse/turns/ at agent turn boundaries so you can inspect per-turn diffs or restore an earlier snapshot."
    checked={settings.enabled}
    disabled={busy || !settings.supported}
    onchange={(next) => void toggle(next)}
  />
  {#if !settings.supported}
    <p class="text-textMuted text-micro leading-snug" data-testid="turn-checkpoints-platform-note">
      {turnCheckpointCaptureAvailability($hostPlatform.os)} Existing checkpoints in a repository can still be browsed and restored from the Diff toolbar.
    </p>
  {/if}
  {#if error}
    <p class="text-warn text-micro" role="alert" data-testid="turn-checkpoints-error">{error}</p>
    <button
      type="button"
      class="gp-btn text-meta px-2 py-0.5"
      disabled={busy}
      onclick={() => loader.retry()}
    >
      Try again
    </button>
  {/if}
</div>
