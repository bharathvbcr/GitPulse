<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import {
    WORKSPACE_PRESETS,
    formatLayoutSummary,
    type WorkspacePresetSpec,
  } from "../../settings/profiles";
  import { applyWorkspacePreset } from "../../settings/applyWorkspacePreset";

  let error = $state<string | null>(null);

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    const res = await applyWorkspacePreset(preset);
    if (!res.ok) {
      error = res.error ?? "Feature settings could not be saved.";
    }
  }
</script>

<div class="mt-2 pt-2 space-y-1.5">
  <div class="text-micro font-medium text-textPrimary">Choose what you use:</div>
  <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      {@const ergonomics = formatLayoutSummary(preset.prefsPatch)}
      <button
        type="button"
        data-testid="onboarding-preset-{preset.id}"
        class="text-left rounded-lg border px-2.5 py-1.5 transition-colors cursor-pointer {active
          ? 'border-accent bg-accent/10 text-textPrimary'
          : 'border-edge bg-background/40 hover:border-border text-textPrimary'}"
        title={preset.summary}
        onclick={() => void choose(preset)}
      >
        <div class="flex items-center justify-between gap-1 text-micro font-semibold">
          <span>{preset.name}</span>
          {#if active}<Check size={10} class="text-accent shrink-0" />{/if}
        </div>
        {#if ergonomics}
          <div class="text-micro text-textMuted mt-0.5 leading-tight">{ergonomics}</div>
        {/if}
      </button>
    {/each}
  </div>
  {#if error}
    <div class="text-micro text-danger" role="alert">{error}</div>
  {/if}
</div>
