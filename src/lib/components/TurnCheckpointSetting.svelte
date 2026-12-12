<script lang="ts">
  /**
   * Single Turn Checkpoints toggle card mounted inside Settings → Agents.
   *
   * Off by default so workspaces without agent turn snapshots incur zero
   * background hashing overhead; turning it off leaves existing refs under
   * `refs/gitpulse/turns/` intact.
   */
  import SettingToggle from "./SettingToggle.svelte";
  import { explainError } from "../workbench/client";
  import { loadOnce } from "../settings/loadOnce";
  import {
    loadTurnCheckpointSettings,
    turnCheckpointSettings,
    updateTurnCheckpointSettings,
  } from "../diff/turnCheckpoints";

  let { active = true }: { active?: boolean } = $props();

  let busy = $state(false);
  let error = $state("");

  async function load() {
    busy = true;
    error = "";
    try {
      await loadTurnCheckpointSettings(true);
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function toggle(next: boolean) {
    if (busy || next === $turnCheckpointSettings.enabled) return;
    busy = true;
    error = "";
    try {
      await updateTurnCheckpointSettings(next);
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

<div class="space-y-1.5 text-meta" data-testid="turn-checkpoint-settings">
  <h3 class="gp-label mb-1">Turn checkpoints</h3>
  <SettingToggle
    label="Capture worktree snapshots at agent turn boundaries"
    description="Hashes worktree files at each agent turn boundary under refs/gitpulse/turns/ so you can inspect diffs and restore earlier states. Off by default; turning this off keeps existing checkpoints intact."
    checked={$turnCheckpointSettings.enabled}
    disabled={busy}
    ariaLabel="Turn checkpoints"
    onchange={(next) => void toggle(next)}
  />
  {#if error}
    <p class="text-warn text-micro" data-testid="turn-checkpoint-settings-error">{error}</p>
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
