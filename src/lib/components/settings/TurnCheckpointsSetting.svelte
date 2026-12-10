<script lang="ts">
  import { onMount } from "svelte";
  import { AlertTriangle } from "@lucide/svelte";
  import SettingToggle from "../SettingToggle.svelte";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointSettings,
  } from "../../settings/agentHub";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  let enabled = $state(false);
  let loaded = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function load() {
    if (busy) return;
    busy = true;
    error = null;
    try {
      const settings = await getTurnCheckpointSettings();
      enabled = settings.enabled;
      loaded = true;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    if (active && !loaded) void load();
  });

  $effect(() => {
    if (active && !loaded) void load();
  });

  async function toggle(next: boolean) {
    const prev = enabled;
    enabled = next;
    busy = true;
    error = null;
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: next });
      enabled = saved.enabled;
    } catch (err) {
      enabled = prev;
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-1.5" data-testid="turn-checkpoints-setting">
  <SettingToggle
    label="Record turn checkpoints"
    description="Off by default. When on, Waylode hooks snapshot worktree files at each agent turn boundary so you can diff or restore individual turns. Stored in tools.json."
    ariaLabel="Record turn checkpoints at each agent turn boundary"
    checked={enabled}
    disabled={busy}
    onchange={(next) => void toggle(next)}
  />
  {#if error}
    <div class="flex items-start gap-1.5 text-warn text-micro" role="alert">
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span data-testid="turn-checkpoints-error">{error}</span>
    </div>
  {/if}
</div>
