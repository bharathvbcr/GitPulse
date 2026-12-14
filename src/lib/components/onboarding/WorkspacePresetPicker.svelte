<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { get } from "svelte/store";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";
  import { onboardingStore } from "../../tools/onboardingStore";
  import { progressiveDisclosure } from "../../tools/progressiveDisclosure";

  let error = $state<string | null>(null);

  function matchesDisabledSet(current: readonly string[], target: readonly string[]): boolean {
    if (current.length !== target.length) return false;
    const set = new Set(current);
    return target.every((id) => set.has(id));
  }

  const effectiveActiveId = $derived.by(() => {
    if ($interfaceStore.activeProfileId) return $interfaceStore.activeProfileId;
    const match = WORKSPACE_PRESETS.find((p) =>
      matchesDisabledSet($featureStore.disabled, p.disabledFeatures),
    );
    return match?.id ?? null;
  });

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    // What is turned off is Rust's to store; when it is refused the preset is
    // not applied half way.
    if (!(await featureStore.save(preset.disabledFeatures))) {
      error = $featureStore.error ?? "Feature settings could not be saved.";
      return;
    }
    interfaceStore.applySettingsPatch(preset.prefsPatch);
    const enablesAgents =
      !preset.disabledFeatures.includes("surface:agents") ||
      !preset.disabledFeatures.includes("view:mavi");
    if (enablesAgents) {
      const status = get(onboardingStore.status);
      if (status && (!status.devmap.installed || !status.manvi.installed)) {
        progressiveDisclosure.triggerMilestone("tools-setup");
      }
    }
  }
</script>

<div class="w-full pt-3 space-y-2 text-left" data-testid="workspace-preset-picker">
  <div class="flex items-center justify-between gap-2">
    <span class="gp-label">Workspace preset</span>
    <span class="text-micro text-textMuted">Switch anytime in Settings</span>
  </div>
  <div class="flex flex-wrap gap-1.5">
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = effectiveActiveId === preset.id}
      <button
        type="button"
        data-testid={`workspace-preset-${preset.id}`}
        aria-pressed={active}
        class="gp-btn text-micro px-2.5 py-1 flex items-center gap-1 {active ? 'border-accent text-accent' : ''}"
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
