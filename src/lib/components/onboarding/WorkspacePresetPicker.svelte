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
  let optionButtons: Array<HTMLButtonElement | null> = [];

  const activeIndex = $derived(
    orderedPresets.findIndex((preset) => $interfaceStore.activeProfileId === preset.id),
  );

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    if (!$featureStore.loaded) {
      await featureStore.load();
    }
    // What is turned off is Rust's to store; when it is refused the preset is
    // not applied half way.
    if (!(await featureStore.save(preset.disabledFeatures))) {
      error = $featureStore.error ?? "Feature settings couldn't be saved.";
      return;
    }
    interfaceStore.applySettingsPatch(preset.prefsPatch);
  }

  function handleKeydown(event: KeyboardEvent, index: number) {
    let delta = 0;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") {
      delta = 1;
    } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
      delta = -1;
    } else {
      return;
    }
    event.preventDefault();
    const nextIndex = (index + delta + orderedPresets.length) % orderedPresets.length;
    optionButtons[nextIndex]?.focus();
    const nextPreset = orderedPresets[nextIndex];
    if (nextPreset) void choose(nextPreset);
  }
</script>

<div class="w-full text-left">
  <div class="text-xs font-medium text-textMuted mb-2.5 px-0.5">Workspace mode</div>
  <div class="grid grid-cols-1 sm:grid-cols-3 gap-3" role="radiogroup" aria-label="Workspace mode">
    {#each orderedPresets as preset, index (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      {@const isTabStop = activeIndex === -1 ? index === 0 : index === activeIndex}
      <button
        bind:this={optionButtons[index]}
        type="button"
        role="radio"
        aria-checked={active}
        tabindex={isTabStop ? 0 : -1}
        data-mode={preset.id}
        class="text-left p-3.5 rounded-xl border transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {active
          ? 'border-accent bg-accent/10'
          : 'border-edge bg-background/50 hover:border-border'}"
        onclick={() => void choose(preset)}
        onkeydown={(event) => handleKeydown(event, index)}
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
