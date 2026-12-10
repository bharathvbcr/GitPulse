<script lang="ts">
  /**
   * Opt-in toggle controlling automatic worktree snapshots at agent turn
   * boundaries (`turn_checkpoints.enabled` in `tools.json`, macOS only).
   *
   * Off by default because snapshotting hashes worktree files. On non-macOS
   * hosts, renders a clear macOS-only availability note and disables the
   * toggle rather than allowing capture to be enabled.
   */
  import { onMount } from "svelte";
  import { hostPlatform } from "../stores/platformStore";
  import {
    loadTurnCheckpointSettings,
    setTurnCheckpointEnabled,
    turnCheckpointSettingsStore,
  } from "../diff/turnCheckpoints";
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

  const isMac = $derived($hostPlatform.os === "macos");
  const settings = $derived($turnCheckpointSettingsStore);
  const chosen = $derived(isMac && settings.enabled);

  function load() {
    if (loaded || !isMac) return;
    loaded = true;
    void loadTurnCheckpointSettings().catch((err) => {
      error = formatError(err);
    });
  }

  onMount(() => {
    if (active) load();
  });

  $effect(() => {
    if (active && isMac) load();
  });

  async function choose(next: boolean) {
    if (!isMac || busy || next === chosen) return;
    busy = true;
    error = "";
    try {
      await setTurnCheckpointEnabled(next);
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
    ariaLabel="Turn checkpoints"
    disabled={!isMac || busy}
    checked={chosen}
    onchange={(next) => void choose(next)}
  />
  {#if isMac}
    <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-note">
      Off by default: saves automatic worktree snapshots at agent turn boundaries on macOS (Claude Code at turn start
      and end, Antigravity at turn end) so you can inspect diffs and restore earlier states from Agents → Checkpoints.
      Snapshotting hashes worktree files.
    </p>
    {#if chosen}
      <p class="text-ok text-micro leading-snug mt-1" data-testid="turn-checkpoints-active-note">
        macOS turn capture is active.
      </p>
    {/if}
  {:else}
    <p class="text-textMuted text-micro leading-snug mt-1" data-testid="turn-checkpoints-macos-note">
      Turn checkpoint capture is available on macOS only.
    </p>
  {/if}
  {#if error}
    <p class="text-danger text-micro mt-1" role="alert" data-testid="turn-checkpoints-error">{error}</p>
  {/if}
</div>
