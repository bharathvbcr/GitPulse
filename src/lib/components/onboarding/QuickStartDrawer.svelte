<script lang="ts">
  /**
   * Non-blocking 3-step first-run drawer docked along the right edge of the shell.
   *
   * Replaces the auto-opening 9-step modal, bottom-left tool card, and pulsing
   * bottom-right coach mark with one compact surface positioned cleanly above
   * the bottom-right ToastContainer safe zone.
   */
  import { Check, X } from "@lucide/svelte";
  import { fade, fly } from "svelte/transition";
  import { LAYERS } from "../../ui/layers";
  import { motionExitMs, motionMs } from "../../motion/tokens";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { onboardingStore } from "../../tools/onboardingStore";
  import {
    onboardingCoordinator,
    type OnboardingCoordinator,
  } from "../../tools/onboardingCoordinator";

  let {
    coordinator = onboardingCoordinator,
    onOpenRepository,
    onCloneRepository,
    onPalette,
    onTools,
    onConnectAgent,
    onSettings,
    onOpenWalkthrough,
    repositoryPath = null,
  }: {
    coordinator?: OnboardingCoordinator;
    onOpenRepository: () => void | Promise<unknown>;
    onCloneRepository?: () => void;
    onPalette?: () => void;
    onTools: () => void;
    onConnectAgent?: () => void;
    onSettings: () => void;
    onOpenWalkthrough: () => void;
    repositoryPath?: string | null;
  } = $props();

  // svelte-ignore state_referenced_locally
  const quickStart = coordinator.quickStart;
  const toolStatus = onboardingStore.status;

  const paletteShortcut = $derived(shortcutTextLabel("⌘K", $hostPlatform.os));
  const repoDone = $derived(
    Boolean(repositoryPath) || $quickStart.completedSteps.includes("repository"),
  );
  const paletteDone = $derived($quickStart.completedSteps.includes("palette"));
  const toolsDone = $derived(
    Boolean($toolStatus?.devmap?.installed && $toolStatus?.manvi?.installed) ||
      $quickStart.completedSteps.includes("tools"),
  );

  const toolSummary = $derived.by(() => {
    if (!$toolStatus) return "Optional: DevCouncil & Manvi";
    const devmapReady = Boolean($toolStatus.devmap?.installed);
    const manviReady = Boolean($toolStatus.manvi?.installed);
    if (devmapReady && manviReady) return "DevCouncil & Manvi ready";
    if (devmapReady) return "DevCouncil ready · Manvi optional";
    if (manviReady) return "Manvi ready · DevCouncil optional";
    return "DevCouncil & Manvi not installed";
  });

  function handleOpenRepository() {
    coordinator.completeQuickStartStep("repository");
    void onOpenRepository();
  }

  function handleCloneRepository() {
    coordinator.completeQuickStartStep("repository");
    onCloneRepository?.();
  }

  function handleTryPalette() {
    coordinator.completeQuickStartStep("palette");
    onPalette?.();
  }

  function handleOpenTools() {
    coordinator.completeQuickStartStep("tools");
    onTools();
  }

  function handleConnectAgent() {
    coordinator.completeQuickStartStep("tools");
    onConnectAgent?.();
  }

  function handleOpenSettings() {
    coordinator.completeQuickStartStep("tools");
    onSettings();
  }
</script>

<aside
  id="quick-start-drawer"
  data-testid="quick-start-drawer"
  aria-label="Quick Start"
  style="z-index: {LAYERS.TOUR};"
  in:fly={{ x: 16, duration: motionMs("fast") }}
  out:fade={{ duration: motionExitMs("fast") }}
  class="fixed top-16 right-4 w-[340px] max-w-[calc(100vw-2rem)] max-h-[calc(100vh-260px)] overflow-y-auto gp-card rounded-2xl border border-edge bg-surface shadow-float flex flex-col select-none"
>
  <header class="px-5 py-4 flex items-center justify-between gap-2">
    <div>
      <h2 class="text-sm font-semibold text-textPrimary leading-tight">Quick Start</h2>
      <p class="text-meta text-textMuted mt-0.5">3 steps</p>
    </div>
    <button
      type="button"
      aria-label="Close Quick Start"
      onclick={() => coordinator.dismissQuickStart()}
      class="p-1 rounded-md text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
    >
      <X size={15} />
    </button>
  </header>

  <div class="gp-separator"></div>

  <ol class="p-5 space-y-4">
    <li class="flex items-start gap-3">
      <div
        class="w-6 h-6 rounded-full text-xs font-semibold flex items-center justify-center shrink-0 mt-0.5 {repoDone
          ? 'bg-ok/15 text-ok'
          : 'bg-accent text-onAccent shadow-xs'}"
        aria-hidden="true"
      >
        {#if repoDone}
          <Check size={13} />
        {:else}
          1
        {/if}
      </div>
      <div class="flex-1 min-w-0">
        <h3 class="text-xs font-semibold text-textPrimary">Open or clone a repository</h3>
        <p class="text-xs text-textMuted mt-1 leading-relaxed">
          Start Git work immediately without extra setup.
        </p>
        <div class="mt-2 flex flex-wrap items-center gap-2">
          <button
            type="button"
            onclick={handleOpenRepository}
            class="text-meta font-medium text-accent hover:underline transition-colors"
          >
            {repositoryPath ? "Open another" : "Open repository"}
          </button>
          {#if onCloneRepository}
            <span class="text-meta text-textMuted" aria-hidden="true">·</span>
            <button
              type="button"
              onclick={handleCloneRepository}
              class="text-meta font-medium text-textMuted hover:text-textPrimary transition-colors"
            >
              Clone
            </button>
          {/if}
        </div>
      </div>
    </li>

    <li class="flex items-start gap-3">
      <div
        class="w-6 h-6 rounded-full text-xs font-semibold flex items-center justify-center shrink-0 mt-0.5 {paletteDone
          ? 'bg-ok/15 text-ok'
          : 'bg-surfaceHover border border-edge text-textMuted'}"
        aria-hidden="true"
      >
        {#if paletteDone}
          <Check size={13} />
        {:else}
          2
        {/if}
      </div>
      <div class="flex-1 min-w-0">
        <div class="flex items-center justify-between gap-2">
          <h3 class="text-xs font-semibold text-textPrimary">Jump anywhere with Command Palette</h3>
          <kbd class="gp-keycap text-micro shrink-0">{paletteShortcut}</kbd>
        </div>
        <p class="text-xs text-textMuted mt-1 leading-relaxed">
          Search files, branches, and commands.
        </p>
        {#if onPalette}
          <div class="mt-2">
            <button
              type="button"
              onclick={handleTryPalette}
              class="text-meta font-medium text-accent hover:underline transition-colors"
            >
              Open Command Palette
            </button>
          </div>
        {/if}
      </div>
    </li>

    <li class="flex items-start gap-3">
      <div
        class="w-6 h-6 rounded-full text-xs font-semibold flex items-center justify-center shrink-0 mt-0.5 {toolsDone
          ? 'bg-ok/15 text-ok'
          : 'bg-surfaceHover border border-edge text-textMuted'}"
        aria-hidden="true"
      >
        {#if toolsDone}
          <Check size={13} />
        {:else}
          3
        {/if}
      </div>
      <div class="flex-1 min-w-0">
        <h3 class="text-xs font-semibold text-textPrimary">Optional tools when ready</h3>
        <p class="text-xs text-textMuted mt-1 leading-relaxed">
          Install DevCouncil or connect coding agents later from Settings.
        </p>
        <p class="text-meta text-textMuted mt-1.5" data-testid="quick-start-tool-status">
          {toolSummary}
        </p>
        <div class="mt-1.5 flex flex-wrap items-center gap-2">
          <button
            type="button"
            onclick={handleOpenTools}
            class="text-meta font-medium text-accent hover:underline transition-colors"
          >
            Set up tools
          </button>
          {#if onConnectAgent}
            <span class="text-meta text-textMuted" aria-hidden="true">·</span>
            <button
              type="button"
              onclick={handleConnectAgent}
              class="text-meta font-medium text-textMuted hover:text-textPrimary transition-colors"
            >
              Connect agent
            </button>
          {/if}
          <span class="text-meta text-textMuted" aria-hidden="true">·</span>
          <button
            type="button"
            onclick={handleOpenSettings}
            class="text-meta font-medium text-textMuted hover:text-textPrimary transition-colors"
          >
            Settings
          </button>
        </div>
      </div>
    </li>
  </ol>

  <div class="gp-separator"></div>

  <footer class="px-5 py-3.5 bg-surfaceHover/40 rounded-b-2xl flex items-center justify-between gap-2">
    <button
      type="button"
      onclick={onOpenWalkthrough}
      class="text-xs font-medium text-accent hover:underline transition-colors"
    >
      Open full 9-step walkthrough
    </button>
    <button
      type="button"
      onclick={() => coordinator.dismissQuickStart()}
      class="px-2.5 py-1 rounded-md text-xs font-medium text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
    >
      Dismiss
    </button>
  </footer>
</aside>
