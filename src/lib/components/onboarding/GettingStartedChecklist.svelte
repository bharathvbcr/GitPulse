<script lang="ts">
  import { Check, ChevronDown, ChevronRight } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { openSetupWizard } from "../../tools/onboardingStore";
  import {
    dismissChecklist,
    gettingStartedStore,
    markChecklistItem,
    toggleChecklistCollapsed,
  } from "../../tools/gettingStartedStore";
  import LazyMount from "../LazyMount.svelte";
  import { loadWorkspacePresetPicker } from "../lazyLoaders";

  const paletteShortcut = $derived(shortcutTextLabel("⌘K", $hostPlatform.os));

  $effect(() => {
    if ($currentRepoPath) {
      markChecklistItem("openRepo");
    }
  });

  function openPalette() {
    window.dispatchEvent(new CustomEvent("waylode:open-palette"));
  }

  function openOptionalTools() {
    openSetupWizard("devmap", "explain");
  }
</script>

{#if $repoStore.currentPath && !$gettingStartedStore.dismissed}
  <div class="shrink-0 p-2 bg-surface" data-testid="getting-started-checklist">
    <section
      aria-label="Getting started checklist"
      class="rounded-xl bg-background/60 border border-edge overflow-hidden"
    >
      <div
        class="px-2.5 py-2 flex items-center justify-between gap-2 {$gettingStartedStore.collapsed
          ? ''
          : 'bg-surfaceHover/35'}"
      >
        <button
          type="button"
          class="flex items-center gap-1.5 min-w-0 text-left hover:text-textPrimary transition-colors"
          aria-expanded={!$gettingStartedStore.collapsed}
          aria-controls={!$gettingStartedStore.collapsed ? "getting-started-checklist-body" : undefined}
          onclick={() => toggleChecklistCollapsed()}
        >
          {#if $gettingStartedStore.collapsed}
            <ChevronRight size={12} class="text-textMuted shrink-0" />
          {:else}
            <ChevronDown size={12} class="text-textMuted shrink-0" />
          {/if}
          <span class="text-xs font-semibold text-textPrimary truncate">Getting started</span>
          <span class="text-micro text-textMuted font-medium shrink-0">
            {$gettingStartedStore.completedCount} of {$gettingStartedStore.totalCount}
          </span>
        </button>

        <button
          type="button"
          class="text-micro font-medium text-textMuted hover:text-textPrimary transition-colors shrink-0"
          onclick={() => toggleChecklistCollapsed()}
        >
          {$gettingStartedStore.collapsed ? "Show" : "Collapse"}
        </button>
      </div>

      {#if !$gettingStartedStore.collapsed}
        <div id="getting-started-checklist-body" class="p-2.5 space-y-2">
          <!-- Row 1: Open a repository -->
          <div class="flex items-center gap-2 px-1 py-0.5" data-checklist-item="openRepo">
            {#if $gettingStartedStore.completed.openRepo}
              <span
                class="w-4 h-4 rounded-full bg-accent/15 border border-accent flex items-center justify-center shrink-0 text-accent"
                aria-hidden="true"
              >
                <Check size={10} strokeWidth={3} />
              </span>
              <span class="text-xs text-textMuted line-through">Open a repository</span>
            {:else}
              <span class="w-4 h-4 rounded-full border border-edgeStrong shrink-0" aria-hidden="true"></span>
              <span class="text-xs text-textSecondary">Open a repository</span>
            {/if}
          </div>

          <!-- Row 2: Choose workspace mode -->
          <div class="flex flex-col gap-1.5 px-1 py-0.5" data-checklist-item="chooseMode">
            <div class="flex items-center gap-2">
              {#if $gettingStartedStore.completed.chooseMode}
                <span
                  class="w-4 h-4 rounded-full bg-accent/15 border border-accent flex items-center justify-center shrink-0 text-accent"
                  aria-hidden="true"
                >
                  <Check size={10} strokeWidth={3} />
                </span>
                <span class="text-xs text-textMuted line-through">Choose workspace mode</span>
              {:else}
                <span class="w-4 h-4 rounded-full border border-edgeStrong shrink-0" aria-hidden="true"></span>
                <span class="text-xs text-textSecondary">Choose workspace mode</span>
              {/if}
            </div>
            <div class="pl-6">
              <LazyMount
                load={loadWorkspacePresetPicker}
                name="the workspace preset picker"
                props={{ compact: true }}
              />
            </div>
          </div>

          <!-- Row 3: Try Command Palette -->
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 px-1 py-0.5 text-left group rounded-md hover:bg-surfaceHover/60 transition-colors"
            data-checklist-item="tryPalette"
            onclick={openPalette}
          >
            <span class="flex items-center gap-2 min-w-0">
              {#if $gettingStartedStore.completed.tryPalette}
                <span
                  class="w-4 h-4 rounded-full bg-accent/15 border border-accent flex items-center justify-center shrink-0 text-accent"
                  aria-hidden="true"
                >
                  <Check size={10} strokeWidth={3} />
                </span>
                <span class="text-xs text-textMuted line-through truncate">Try Command Palette</span>
              {:else}
                <span class="w-4 h-4 rounded-full border border-edgeStrong shrink-0" aria-hidden="true"></span>
                <span class="text-xs text-textSecondary group-hover:text-textPrimary truncate transition-colors">
                  Try Command Palette
                </span>
              {/if}
            </span>
            <kbd class="gp-keycap text-micro shrink-0">{paletteShortcut}</kbd>
          </button>

          <!-- Row 4: Optional: Code map & agents -->
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 px-1 py-0.5 text-left group rounded-md hover:bg-surfaceHover/60 transition-colors"
            data-checklist-item="optionalTools"
            onclick={openOptionalTools}
          >
            <span class="flex items-center gap-2 min-w-0">
              {#if $gettingStartedStore.completed.optionalTools}
                <span
                  class="w-4 h-4 rounded-full bg-accent/15 border border-accent flex items-center justify-center shrink-0 text-accent"
                  aria-hidden="true"
                >
                  <Check size={10} strokeWidth={3} />
                </span>
                <span class="text-xs text-textMuted line-through truncate">
                  Optional: Code map &amp; agents
                </span>
              {:else}
                <span class="w-4 h-4 rounded-full border border-edgeStrong shrink-0" aria-hidden="true"></span>
                <span class="text-xs text-textSecondary group-hover:text-textPrimary truncate transition-colors">
                  Optional: Code map &amp; agents
                </span>
              {/if}
            </span>
            <ChevronRight
              size={13}
              class="text-textMuted group-hover:text-textPrimary shrink-0 transition-colors"
            />
          </button>

          <div class="pt-1.5 flex items-center justify-between gap-2 px-1">
            <span class="text-micro {$gettingStartedStore.allCompleted ? 'text-ok font-medium' : 'text-textMuted'}">
              {$gettingStartedStore.allCompleted ? "All set" : "Self-paced setup"}
            </span>
            <button
              type="button"
              class="text-micro font-medium text-textMuted hover:text-textPrimary transition-colors"
              onclick={() => dismissChecklist()}
            >
              Hide checklist
            </button>
          </div>
        </div>
      {/if}
    </section>
  </div>
{/if}
