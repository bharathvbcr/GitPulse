<script lang="ts">
  import { onMount } from "svelte";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointSettings,
  } from "../../settings/turnCheckpoints";
  import { formatError } from "../../ui/formatError";
  import SettingToggle from "../SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let enabled = $state(false);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state("");
  let loaded = false;

  async function load() {
    if (loaded) return;
    loaded = true;
    loading = true;
    error = "";
    try {
      const settings = await getTurnCheckpointSettings();
      enabled = settings.enabled;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    if (active) void load();
  });

  $effect(() => {
    if (active) void load();
  });

  async function handleChange(next: boolean) {
    if (next === enabled || saving) return;
    saving = true;
    error = "";
    try {
      const saved = await saveTurnCheckpointSettings({ enabled: next });
      enabled = saved.enabled;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex flex-col gap-1.5" data-testid="turn-checkpoint-setting">
  <SettingToggle
    label="Turn Checkpoints"
    description="Auto-snapshot working tree before agent edits so each turn boundary can be diffed or restored."
    ariaLabel="Enable Turn Checkpoints"
    checked={enabled}
    disabled={loading || saving}
    onchange={(next) => void handleChange(next)}
  />
  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
</div>
