<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";
  import { markChecklistItem } from "../../tools/gettingStartedStore";

  let { compact = false }: { compact?: boolean } = $props();
  let error = $state<string | null>(null);

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    // What is turned off is Rust's to store; when it is refused the preset is
    // not applied half way.
    if (!(await featureStore.save(preset.disabledFeatures))) {
      error = $featureStore.error ?? "Feature settings couldn't be saved.";
      return;
    }
    interfaceStore.applySettingsPatch(preset.prefsPatch);
    markChecklistItem("chooseMode");
  }
</script>

<div class={compact ? "space-y-1" : "mt-2 pt-2 space-y-1.5"}>
  {#if !compact}
    <div class="text-micro font-medium text-textPrimary">Choose what you use:</div>
  {/if}
  <div class="flex flex-wrap gap-1.5">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      <button
        type="button"
        class={compact
          ? `px-2 py-0.5 rounded-md text-micro font-medium border transition-colors inline-flex items-center gap-1 ${
              active
                ? "bg-accent/15 text-accent border-accent/35"
                : "bg-surface text-textSecondary border-edge hover:border-accent/65 hover:text-textPrimary"
            }`
          : `gp-btn text-micro px-2 py-0.5 flex items-center gap-1 ${active ? "border-accent text-accent" : ""}`}
        aria-pressed={active}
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
