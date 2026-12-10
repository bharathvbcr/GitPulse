<script lang="ts">
  import { tick } from "svelte";
  import { dismissFirstRun, onboardingStore, openSetupWizard } from "../../tools/onboardingStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { popover, popoverExit, restoreFocusTo } from "../../ui/popover";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { formatError } from "../../ui/formatError";
  import LazyMount from "../LazyMount.svelte";
  import { loadWorkspacePresetPicker } from "../lazyLoaders";

  const showFirstRunCard = onboardingStore.showFirstRunCard;

  let open = $state(false);
  let dismissing = $state(false);
  let dismissError = $state<string | null>(null);
  let triggerEl = $state<HTMLButtonElement | null>(null);
  let drawerEl = $state<HTMLElement | null>(null);

  /**
   * Anchored above the status-bar trigger on the left edge so the checklist
   * drawer opens upward without crowding the workspace or stacking corner cards.
   */
  const drawerPopover = $derived({
    anchor: {
      kind: "element" as const,
      element: triggerEl,
      gap: 8,
      place: "above" as const,
      align: "start" as const,
    },
    dismiss: {
      inside: "[data-getting-started-drawer], [data-getting-started-trigger]",
      escape: "capture" as const,
      resize: true,
    },
    onDismiss: (reason: string) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  function toggleDrawer() {
    open = !open;
    dismissError = null;
    if (open) {
      void tick().then(() => drawerEl?.querySelector<HTMLElement>("button")?.focus());
    }
  }

  function handleOpenPalette() {
    open = false;
    window.dispatchEvent(new CustomEvent("gitpulse:palette"));
  }

  function handleOpenSetupWizard() {
    open = false;
    openSetupWizard("devmap", "explain");
  }

  function handleConnectAgent() {
    open = false;
    openSetupWizard("devmap", "connect");
  }

  async function handleDismiss() {
    if (dismissing) return;
    dismissing = true;
    dismissError = null;
    try {
      await dismissFirstRun();
      open = false;
    } catch (error) {
      dismissError = `Couldn't dismiss checklist: ${formatError(error)}`;
    } finally {
      dismissing = false;
    }
  }
</script>

{#if $showFirstRunCard}
  <button
    bind:this={triggerEl}
    type="button"
    data-getting-started-trigger
    data-testid="getting-started-trigger"
    data-waylode-protected="true"
    aria-controls="getting-started-drawer"
    aria-expanded={open}
    onclick={toggleDrawer}
    class="gp-chip group shrink-0 cursor-pointer gap-1.5 text-micro"
    title="Open Getting started checklist"
  >
    <span class="h-1.5 w-1.5 shrink-0 rounded-full bg-accent" aria-hidden="true"></span>
    <span class="text-textMuted group-hover:text-textPrimary transition-colors">Getting started</span>
  </button>

  {#if open}
    <aside
      bind:this={drawerEl}
      id="getting-started-drawer"
      use:portal={"body"}
      use:popover={drawerPopover}
      out:popoverExit
      data-getting-started-drawer
      data-testid="getting-started-drawer"
      aria-label="Getting started checklist"
      style:z-index={LAYERS.MENU}
      class="fixed gp-card gp-pop w-80 rounded-xl border border-edge bg-surface p-4 shadow-float text-left"
    >
      <div class="flex items-center justify-between pb-3">
        <h2 class="gp-label text-textPrimary">
          Getting started
        </h2>
        <button
          type="button"
          data-testid="getting-started-dismiss"
          disabled={dismissing}
          onclick={() => void handleDismiss()}
          class="text-xs text-textMuted hover:text-textPrimary transition-colors cursor-pointer disabled:opacity-50"
        >
          {dismissing ? "Dismissing…" : "Dismiss"}
        </button>
      </div>

      <ul class="space-y-3.5 text-xs">
        <li>
          <button
            type="button"
            data-testid="getting-started-palette"
            onclick={handleOpenPalette}
            class="w-full flex items-center justify-between gap-2 text-left group cursor-pointer"
          >
            <span class="font-medium text-textPrimary group-hover:text-accent transition-colors">
              Open Command Palette
            </span>
            <kbd class="gp-keycap">{shortcutTextLabel("⌘K", $hostPlatform.os)}</kbd>
          </button>
        </li>

        <li>
          <div class="font-medium text-textPrimary">Choose workspace preset</div>
          <LazyMount load={loadWorkspacePresetPicker} name="the workspace preset picker" props={{ showHeading: false }} />
        </li>

        <li class="space-y-1.5 pt-0.5">
          <div class="flex items-center justify-between gap-2">
            <span class="font-medium text-textPrimary">Install optional tools</span>
            <button
              type="button"
              data-testid="getting-started-setup-tools"
              onclick={handleOpenSetupWizard}
              class="text-meta font-medium text-accent hover:brightness-110 transition-colors cursor-pointer"
            >
              Set up DevCouncil &amp; Manvi
            </button>
          </div>
          <div class="flex items-center justify-between gap-2">
            <span class="text-meta text-textMuted">Connect coding agents (MCP)</span>
            <button
              type="button"
              data-testid="getting-started-connect-agent"
              onclick={handleConnectAgent}
              class="text-meta font-medium text-textMuted hover:text-textPrimary transition-colors cursor-pointer"
            >
              Connect agent
            </button>
          </div>
        </li>
      </ul>

      {#if dismissError}
        <p role="alert" class="mt-3 text-micro text-danger">{dismissError}</p>
      {/if}
    </aside>
  {/if}
{/if}
