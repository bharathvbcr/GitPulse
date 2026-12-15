<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";

  let {
    onOpenDialog,
  }: {
    onOpenDialog?: () => void;
  } = $props();

  let error = $state<string | null>(null);

  let activePresetId = $derived(
    $interfaceStore.activeProfileId ??
      ($featureStore.disabled.length === 0 ? "full-agentic" : null),
  );
  let activePresetName = $derived(
    WORKSPACE_PRESETS.find((p) => p.id === activePresetId)?.name ?? "Custom",
  );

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

<div class="w-full space-y-3 text-left" data-testid="workspace-preset-picker">
  <div class="flex items-center justify-between gap-3">
    <div class="flex items-center gap-2 min-w-0">
      <span class="w-2 h-2 rounded-full bg-accent shrink-0" aria-hidden="true"></span>
      <span class="text-xs font-medium text-textPrimary truncate">
        Workspace: {activePresetName}
      </span>
    </div>
    {#if onOpenDialog}
      <button
        type="button"
        class="gp-btn text-meta px-2.5 py-1 shrink-0"
        onclick={onOpenDialog}
      >
        Choose your workspace…
      </button>
    {/if}
  </div>
  <div class="flex flex-wrap items-center gap-2" role="radiogroup" aria-label="Workspace presets">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = activePresetId === preset.id}
      <button
        type="button"
        role="radio"
        aria-checked={active}
        class="px-3 py-1 rounded-full border text-meta font-medium transition-colors flex items-center gap-1 cursor-pointer {active
          ? 'border-accent/60 bg-accent/15 text-accent'
          : 'border-edge bg-surface/60 text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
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
