<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import {
    WORKSPACE_PRESETS,
    formatLayoutSummary,
    type WorkspacePresetSpec,
  } from "../../settings/profiles";
  import { applyWorkspacePreset } from "../../settings/applyWorkspacePreset";
  import { markChecklistItem } from "../../tools/gettingStartedStore";

  const WELCOME_ORDER = ["pure-git", "full-agentic", "minimal"] as const;
  const orderedPresets: readonly WorkspacePresetSpec[] = [
    ...WELCOME_ORDER.map((id) => WORKSPACE_PRESETS.find((preset) => preset.id === id)).filter(
      (preset): preset is WorkspacePresetSpec => preset !== undefined,
    ),
    ...WORKSPACE_PRESETS.filter((preset) => !(WELCOME_ORDER as readonly string[]).includes(preset.id)),
  ];

  // Compact: the pill row the sidebar's Getting started checklist mounts.
  // Otherwise: the Welcome screen's labelled mode tiles.
  let { compact = false }: { compact?: boolean } = $props();
  let error = $state<string | null>(null);

  async function choose(preset: WorkspacePresetSpec) {
    error = null;
    const res = await applyWorkspacePreset(preset);
    if (!res.ok) {
      error = res.error ?? "Feature settings couldn't be saved.";
      return;
    }
    markChecklistItem("chooseMode");
  }
</script>

<div class={compact ? "space-y-1" : "w-full text-left"} data-testid="workspace-preset-picker">
  {#if !compact}
    <div class="text-xs font-medium text-textMuted mb-2.5 px-0.5">Workspace mode</div>
  {/if}
  <div class={compact ? "flex flex-wrap gap-1.5" : "grid grid-cols-1 sm:grid-cols-3 gap-3"} role="radiogroup" aria-label="Workspace mode">
    {#each orderedPresets as preset (preset.id)}
      {@const active = $interfaceStore.activeProfileId === preset.id}
      {@const ergonomics = formatLayoutSummary(preset.prefsPatch)}
      {#if compact}
        <button
          type="button"
          role="radio"
          aria-checked={active}
          data-mode={preset.id}
          data-testid="onboarding-preset-{preset.id}"
          class="px-2 py-0.5 rounded-md text-micro font-medium border transition-colors inline-flex items-center gap-1 {active
            ? 'bg-accent/15 text-accent border-accent/35'
            : 'bg-surface text-textSecondary border-edge hover:border-accent/65 hover:text-textPrimary'}"
          title={ergonomics ? `${preset.summary} · ${ergonomics}` : preset.summary}
          onclick={() => void choose(preset)}
        >
          {#if active}<Check size={10} />{/if}
          <span>{preset.name}</span>
        </button>
      {:else}
        <button
          type="button"
          role="radio"
          aria-checked={active}
          data-mode={preset.id}
          data-testid="onboarding-preset-{preset.id}"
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
          {#if ergonomics}
            <p class="text-micro text-textMuted mt-1 leading-tight">{ergonomics}</p>
          {/if}
        </button>
      {/if}
    {/each}
  </div>
  {#if error}
    <div class="text-micro text-danger {compact ? '' : 'mt-2'}" role="alert">{error}</div>
  {/if}
</div>
