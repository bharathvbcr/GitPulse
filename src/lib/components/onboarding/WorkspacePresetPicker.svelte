<script lang="ts">
  import { Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";

  const QUICKSTART_ORDER = ["pure-git", "full-agentic", "minimal"] as const;

  const QUICKSTART_COPY: Readonly<Record<string, string>> = {
    "pure-git": "Commits, diffs, worktrees, and insights with zero AI chrome.",
    "full-agentic": "All five views, shared task board, and optional code map and agent checks.",
    minimal: "Focused file explorer and commit history with a quiet status bar.",
  };

  const orderedPresets: readonly WorkspacePresetSpec[] = [
    ...QUICKSTART_ORDER.map((id) => WORKSPACE_PRESETS.find((preset) => preset.id === id)).filter(
      (preset): preset is WorkspacePresetSpec => preset !== undefined,
    ),
    ...WORKSPACE_PRESETS.filter(
      (preset) => !QUICKSTART_ORDER.includes(preset.id as (typeof QUICKSTART_ORDER)[number]),
    ),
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

<div class="space-y-2.5" role="radiogroup" aria-label="Workspace mode">
  {#each orderedPresets as preset (preset.id)}
    {@const active = $interfaceStore.activeProfileId === preset.id}
    <button
      type="button"
      role="radio"
      aria-checked={active}
      data-mode={preset.id}
      class="w-full text-left rounded-xl p-3.5 border flex items-center justify-between gap-4 transition-colors cursor-pointer {active
        ? 'border-accent bg-accent/10'
        : 'border-border bg-surfaceHover/40 hover:border-textMuted/35'}"
      onclick={() => void choose(preset)}
    >
      <div class="flex flex-col gap-0.5 min-w-0">
        <span class="text-sm font-semibold text-textPrimary">{preset.name}</span>
        <span class="text-xs leading-relaxed {active ? 'text-textPrimary/85' : 'text-textMuted'}">
          {QUICKSTART_COPY[preset.id] ?? preset.summary}
        </span>
      </div>
      {#if active}
        <span
          class="w-5 h-5 rounded-full bg-accent/20 text-accent flex items-center justify-center shrink-0"
          aria-hidden="true"
        >
          <Check size={13} />
        </span>
      {/if}
    </button>
  {/each}
  {#if error}
    <div class="text-micro text-danger" role="alert">{error}</div>
  {/if}
</div>
