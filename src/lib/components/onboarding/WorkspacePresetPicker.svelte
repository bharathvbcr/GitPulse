<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";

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

<div class="w-full flex flex-col items-center gap-2.5" data-testid="workspace-preset-picker">
  <span class="gp-label">Workspace preset</span>
  <div role="radiogroup" aria-label="Workspace preset" class="flex flex-wrap items-center justify-center gap-2">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      <button
        type="button"
        role="radio"
        aria-checked={active}
        class="px-3 py-1 rounded-full text-xs font-medium inline-flex items-center gap-1 border transition-colors cursor-pointer {active
          ? 'text-accent bg-accent/10 border-accent/65'
          : 'text-textMuted bg-surface/50 border-edge hover:text-textPrimary hover:bg-surface'}"
        title={preset.summary}
        onclick={() => void choose(preset)}
      >
        {#if active}<Check size={11} />{/if}
        <span>{preset.name}</span>
      </button>
    {/each}
  </div>
  {#if error}
    <div class="text-micro text-danger" role="alert">{error}</div>
  {/if}
</div>
