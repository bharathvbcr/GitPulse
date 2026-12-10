<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";

  let { showHeading = true }: { showHeading?: boolean } = $props();
  let error = $state<string | null>(null);

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    // What is turned off is Rust's to store; when it is refused the preset is
    // not applied half way.
    if (!(await featureStore.save(preset.disabledFeatures))) {
      error = $featureStore.error ?? "Feature settings could not be saved.";
      return;
    }
    interfaceStore.applySettingsPatch(preset.prefsPatch);
  }
</script>

<div class="{showHeading ? 'mt-2 pt-2' : 'mt-1.5'} space-y-1.5">
  {#if showHeading}
    <div class="text-micro font-medium text-textPrimary">Choose what you use:</div>
  {/if}
  <div class="flex flex-wrap gap-1.5">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      <button
        type="button"
        class="gp-btn text-micro px-2 py-0.5 flex items-center gap-1 {active ? 'border-accent text-accent' : ''}"
        title={preset.summary}
        onclick={() => void choose(preset)}
      >
        {#if active}<Check size={10} />{/if}
        <span>{preset.name}</span>
      </button>
    {/each}
  </div>
  {#if error}
    <div class="text-micro text-danger" role="alert">{error}</div>
  {/if}
</div>
