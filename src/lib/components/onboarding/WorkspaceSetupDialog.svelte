<script lang="ts">
  import { Check, SlidersHorizontal, X } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS, type WorkspacePresetSpec } from "../../settings/profiles";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../../ui/transitions";
  import { trapFocus } from "../../ui/focusTrap";
  import { LAYERS } from "../../ui/layers";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let error = $state<string | null>(null);
  let savingId = $state<string | null>(null);

  let activeId = $derived(
    $interfaceStore.activeProfileId ??
      ($featureStore.disabled.length === 0 ? "full-agentic" : null),
  );

  async function choose(preset: WorkspacePresetSpec) {
    if (savingId) return;
    error = null;
    savingId = preset.id;
    try {
      if (!(await featureStore.save(preset.disabledFeatures))) {
        error = $featureStore.error ?? "Feature settings could not be saved.";
        return;
      }
      interfaceStore.applySettingsPatch(preset.prefsPatch);
    } finally {
      savingId = null;
    }
  }

  function openProfileSettings() {
    onClose?.();
    window.dispatchEvent(
      new CustomEvent("waylode:open-settings", { detail: { section: "profiles" } }),
    );
  }
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="workspace-setup-dialog-title"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && onClose?.()}
    onkeydown={(e) => e.key === "Escape" && onClose?.()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="gp-card shadow-float rounded-2xl w-full max-w-lg overflow-hidden flex flex-col"
    >
      <header class="flex items-center justify-between gap-3 px-5 py-4 border-b border-edge/60">
        <div class="flex items-center gap-2.5">
          <SlidersHorizontal size={16} class="text-accent shrink-0" />
          <div>
            <h2 id="workspace-setup-dialog-title" class="text-sm font-semibold text-textPrimary">
              Choose your workspace
            </h2>
            <p class="text-meta text-textMuted">
              Pick a layout preset anytime — you can customize individual views and features later.
            </p>
          </div>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close workspace chooser"
          onclick={() => onClose?.()}
        >
          <X size={16} />
        </button>
      </header>

      <div class="p-5 space-y-2.5">
        {#each WORKSPACE_PRESETS as preset (preset.id)}
          {@const active = activeId === preset.id}
          {@const busy = savingId === preset.id}
          <button
            type="button"
            disabled={savingId !== null}
            aria-pressed={active}
            data-testid="workspace-preset-option-{preset.id}"
            onclick={() => void choose(preset)}
            class="w-full text-left rounded-xl border p-3.5 transition-colors cursor-pointer flex items-start justify-between gap-3 {active
              ? 'border-accent bg-accent/10'
              : 'border-edge bg-surface/60 hover:bg-surfaceHover/60 hover:border-edgeStrong'}"
          >
            <div class="min-w-0 space-y-1">
              <div class="flex items-center gap-2">
                <span class="text-xs font-semibold text-textPrimary">{preset.name}</span>
                {#if active}
                  <span class="gp-chip text-micro border-accent/50 text-accent">Active</span>
                {/if}
              </div>
              <p class="text-meta text-textMuted leading-relaxed">{preset.summary}</p>
            </div>
            <div class="shrink-0 mt-0.5">
              {#if active}
                <span class="inline-flex items-center justify-center w-5 h-5 rounded-full bg-accent/20 text-accent">
                  <Check size={12} />
                </span>
              {:else if busy}
                <span class="text-micro text-textMuted">Saving…</span>
              {/if}
            </div>
          </button>
        {/each}

        {#if error}
          <div class="text-xs text-danger pt-1" role="alert">{error}</div>
        {/if}
      </div>

      <footer class="flex items-center justify-between gap-3 px-5 py-3 border-t border-edge/60 bg-surface/40">
        <button
          type="button"
          class="text-meta text-textMuted hover:text-textPrimary transition-colors cursor-pointer"
          onclick={openProfileSettings}
        >
          Manage profiles in Settings…
        </button>
        <button
          type="button"
          class="gp-btn-primary text-xs px-3 py-1.5"
          onclick={() => onClose?.()}
        >
          Done
        </button>
      </footer>
    </div>
  </div>
{/if}
