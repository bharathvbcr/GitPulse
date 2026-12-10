<script lang="ts">
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";

  let error = $state<string | null>(null);
  let savingId = $state<string | null>(null);

  const activeId = $derived($interfaceStore.activeProfileId ?? WORKSPACE_PRESETS[0]?.id ?? null);

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    savingId = preset.id;
    try {
      // What is turned off is Rust's to store; when it is refused the preset is
      // not applied half way.
      if (!(await featureStore.save(preset.disabledFeatures))) {
        error = $featureStore.error ?? "Feature settings could not be saved.";
        return;
      }
      interfaceStore.applySettingsPatch(preset.prefsPatch);
    } finally {
      savingId = null;
    }
  }
</script>

<section
  aria-labelledby="workspace-preset-heading"
  class="bg-surface/80 border border-edge rounded-2xl p-6 flex flex-col text-left"
  data-testid="workspace-preset-picker"
>
  <h2 class="text-base font-semibold text-textPrimary" id="workspace-preset-heading">
    Choose what you use
  </h2>
  <p class="mt-1 text-xs text-textMuted">
    Show only the views you need. Change anytime in Settings.
  </p>

  <div
    role="radiogroup"
    aria-label="Workspace mode"
    class="mt-5 space-y-2.5"
  >
    {#each WORKSPACE_PRESETS as preset (preset.id)}
      {@const active = activeId === preset.id}
      <button
        type="button"
        role="radio"
        aria-checked={active}
        disabled={savingId !== null}
        data-preset-id={preset.id}
        class="w-full text-left p-3.5 rounded-xl border transition-colors flex items-start gap-3 cursor-pointer {active
          ? 'border-accent/65 bg-accent/8'
          : 'border-edge bg-background/55 hover:bg-surfaceHover hover:border-edgeStrong'}"
        onclick={() => void choose(preset)}
      >
        <span
          aria-hidden="true"
          class="mt-0.5 w-4 h-4 rounded-full border-2 flex items-center justify-center shrink-0 transition-colors {active
            ? 'border-accent'
            : 'border-edge'}"
        >
          <span
            class="w-2 h-2 rounded-full transition-colors {active
              ? 'bg-accent'
              : 'bg-transparent'}"
          ></span>
        </span>
        <div class="min-w-0">
          <div class="text-sm font-medium {active ? 'text-textPrimary' : 'text-textSecondary'}">
            {preset.name}
          </div>
          <p class="mt-0.5 text-xs text-textMuted leading-snug">
            {preset.summary}
          </p>
        </div>
      </button>
    {/each}
  </div>

  {#if error}
    <div class="mt-3 text-micro text-danger" role="alert">{error}</div>
  {/if}

  <p class="mt-5 text-micro text-textMuted leading-relaxed">
    Optional DevCouncil &amp; Manvi tools can be installed inside Code or Agents when needed.
  </p>
</section>
