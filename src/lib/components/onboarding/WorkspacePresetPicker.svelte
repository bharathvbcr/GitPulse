<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";

  const WELCOME_ORDER = ["pure-git", "full-agentic", "minimal"] as const;
  const orderedPresets: readonly WorkspacePresetSpec[] = [
    ...WELCOME_ORDER.map((id) => WORKSPACE_PRESETS.find((preset) => preset.id === id)).filter(
      (preset): preset is WorkspacePresetSpec => preset !== undefined,
    ),
    ...WORKSPACE_PRESETS.filter((preset) => !(WELCOME_ORDER as readonly string[]).includes(preset.id)),
  ];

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
  }
</script>

<div class="w-full text-left" data-testid="workspace-preset-picker">
  <div class="text-xs font-medium text-textMuted mb-2.5 px-0.5">Workspace mode</div>
  <div class="grid grid-cols-1 sm:grid-cols-3 gap-3" role="radiogroup" aria-label="Workspace mode">
    {#each orderedPresets as preset (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      <button
        type="button"
        role="radio"
        aria-checked={active}
        data-mode={preset.id}
        class="text-left p-3.5 rounded-xl border transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {active
          ? 'border-accent bg-accent/10'
          : 'border-edge bg-background/50 hover:border-border'}"
        onclick={() => void choose(preset)}
      >
        <div class="flex items-center justify-between gap-2 mb-1.5">
          <span class="text-sm font-semibold text-textPrimary">{preset.name}</span>
          {#if active}
            <span class="w-4 h-4 rounded-full bg-accent/15 text-accent flex items-center justify-center shrink-0">
              <Check size={11} />
            </span>
          {/if}
        </div>
        <p class="text-xs text-textMuted leading-relaxed">{preset.summary}</p>
      </button>
    {/each}
  </div>
  {#if error}
    <div class="text-micro text-danger mt-2" role="alert">{error}</div>
  {/if}
</div>
