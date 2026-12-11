<script lang="ts">
  import { onMount } from "svelte";
  import { AlertTriangle } from "@lucide/svelte";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointSettings,
  } from "../diff/turnCheckpoints";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  let { active = true }: { active?: boolean } = $props();

  let enabled = $state(false);
  let busy = $state(false);
  let error = $state("");
  let loaded = false;

  function load() {
    if (loaded) return;
    loaded = true;
    error = "";
    getTurnCheckpointSettings()
      .then((settings) => {
        enabled = settings.enabled;
      })
      .catch((err: unknown) => {
        error = formatError(err);
      });
  }

  onMount(() => {
    if (active) load();
  });

  $effect(() => {
    if (active) load();
  });

  async function toggle(next: boolean) {
    if (next === enabled || busy) return;
    busy = true;
    error = "";
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: next });
      enabled = saved.enabled;
    } catch (err: unknown) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div>
  <SettingToggle
    label="Capture agent turn checkpoints"
    description="Off by default: snapshots local Mavi and CLI worktrees at turn boundaries under refs/gitpulse/turns/ so you can inspect diffs and restore earlier turns. Bounded by file and byte caps, with secret scanning on untracked files."
    ariaLabel="Capture agent turn checkpoints"
    disabled={busy}
    checked={enabled}
    onchange={(next) => void toggle(next)}
  />
  {#if error}
    <div class="flex items-start gap-1.5 text-warn text-micro mt-1.5">
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span data-testid="turn-checkpoints-setting-error">{error}</span>
    </div>
  {/if}
</div>
