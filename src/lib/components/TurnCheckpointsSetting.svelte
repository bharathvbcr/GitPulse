<script lang="ts">
  /**
   * Opt-in toggle controlling automatic turn checkpoint capture under
   * `refs/gitpulse/turns/` (`turn_checkpoints.enabled` in `tools.json`).
   *
   * Off by default on every platform. Where hook-driven capture is not built,
   * the switch stays disabled with an explanatory note rather than silently
   * failing or disappearing. Mavi threads are a second choice, also off.
   */
  import SettingToggle from "./SettingToggle.svelte";
  import { explainError } from "../workbench/client";
  import { loadOnce } from "../settings/loadOnce";
  import { TURN_CHECKPOINT_AVAILABILITY, TURN_CHECKPOINT_DIRECT_NOTE } from "../ui/platformCopy";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointMavi,
    saveTurnCheckpointSettings,
    type TurnCheckpointSettingsView,
  } from "../diff/turnCheckpoints";

  let {
    active = true,
    initial = { enabled: false, supported: true, direct: false, mavi: false },
  }: { active?: boolean; initial?: TurnCheckpointSettingsView } = $props();

  // Justified: `initial` only seeds the state until the saved setting is read.
  // svelte-ignore state_referenced_locally
  let settings = $state<TurnCheckpointSettingsView>(initial);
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

  async function save(store: () => Promise<TurnCheckpointSettingsView>) {
    if (busy || !settings.supported) return;
    busy = true;
    error = "";
    try {
      settings = await store();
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
    onchange={(next) => void save(() => saveTurnCheckpointSettings(next))}
  />
  {#if settings.supported && settings.direct}
    <p class="text-textMuted text-micro leading-snug" data-testid="turn-checkpoints-direct-note">
      {TURN_CHECKPOINT_DIRECT_NOTE}
    </p>
  {/if}
  <SettingToggle
    label="Also capture Manvi threads"
    description="Off by default. Saves your working files at the start and end of each local Manvi turn."
    checked={settings.enabled && settings.mavi}
    disabled={busy || !settings.supported || !settings.enabled}
    onchange={(next) => void save(() => saveTurnCheckpointMavi(next))}
  />
  {#if !settings.supported}
    <p class="text-textMuted text-micro leading-snug" data-testid="turn-checkpoints-platform-note">
      {TURN_CHECKPOINT_AVAILABILITY} Existing checkpoints in a repository can still be browsed and restored from the Diff toolbar.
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
