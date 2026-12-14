<script lang="ts">
  import { Sparkles, X } from "@lucide/svelte";
  import { fade, scale } from "svelte/transition";
  import { LAYERS } from "../../ui/layers";
  import { backdropFadeOut, cardScale } from "../../ui/transitions";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS } from "../../settings/profiles";
  import { dismissFirstRun, onboardingStore, openSetupWizard } from "../../tools/onboardingStore";
  import { productTour } from "../../tools/productTour";
  import { progressiveDisclosure } from "../../tools/progressiveDisclosure";

  const tip = $derived($progressiveDisclosure.activeTip);
  const wizard = onboardingStore.wizard;
  const shownShortcut = $derived(
    tip?.shortcut ? shortcutTextLabel(tip.shortcut, $hostPlatform.os) : undefined,
  );
  const shownDescription = $derived(
    tip ? shortcutTextLabel(tip.description, $hostPlatform.os) : "",
  );

  let actionError = $state<string | null>(null);

  function dismissCurrent() {
    actionError = null;
    if (tip?.id === "tools-setup") {
      void dismissFirstRun().catch(() => {});
    }
    progressiveDisclosure.dismiss();
  }

  async function enableFleet() {
    actionError = null;
    if (!(await featureStore.setFeature("surface:fleet", true))) {
      actionError = $featureStore.error ?? "Could not enable Fleet.";
      return;
    }
    progressiveDisclosure.dismiss("multi-repo-fleet");
    interfaceStore.setFleetOpen(true);
  }

  async function enableAgents() {
    actionError = null;
    if (!(await featureStore.setFeature("surface:agents", true))) {
      actionError = $featureStore.error ?? "Could not enable Agents.";
      return;
    }
    progressiveDisclosure.dismiss("terminal-agents");
  }

  async function enableFullAgentic() {
    actionError = null;
    const preset = WORKSPACE_PRESETS.find((p) => p.id === "full-agentic");
    if (!preset) return;
    if (!(await featureStore.save(preset.disabledFeatures))) {
      actionError = $featureStore.error ?? "Could not switch to Full Agentic.";
      return;
    }
    interfaceStore.applySettingsPatch(preset.prefsPatch);
    progressiveDisclosure.dismiss("terminal-agents");
  }
</script>

{#if tip && !$wizard.open && !$productTour.open}
  <div
    class="gp-pop gp-card fixed bottom-10 right-6 rounded-2xl p-3 border border-accent/35 bg-surface shadow-float max-w-sm select-none"
    style:z-index={LAYERS.TOUR}
    in:scale={cardScale()}
    out:fade={backdropFadeOut()}
    role="status"
    aria-label={tip.title}
    data-testid={`contextual-tip-${tip.id}`}
  >
    <div class="flex items-start gap-2.5">
      <div class="p-1.5 rounded-full bg-accent/15 text-accent shrink-0 mt-0.5">
        <Sparkles size={13} />
      </div>

      <div class="flex-1 min-w-0">
        <div class="flex items-center justify-between gap-1 mb-1">
          <h4 class="text-xs font-semibold text-textPrimary leading-tight">{tip.title}</h4>
          <button
            type="button"
            onclick={dismissCurrent}
            aria-label="Dismiss tip"
            class="p-0.5 text-textMuted hover:text-textPrimary rounded-full transition-colors"
          >
            <X size={12} />
          </button>
        </div>

        <p class="text-meta text-textMuted leading-relaxed">
          {shownDescription}
        </p>

        {#if actionError}
          <p class="text-micro text-danger mt-1.5" role="alert">{actionError}</p>
        {/if}

        <div class="mt-2.5 flex flex-wrap items-center justify-between gap-2">
          {#if tip.id === "multi-repo-fleet"}
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="gp-btn-primary px-2.5! text-micro! font-semibold!"
                data-size="sm"
                onclick={() => void enableFleet()}
              >
                Enable Fleet
              </button>
              <button
                type="button"
                class="text-meta text-textMuted hover:text-textPrimary px-1.5"
                onclick={dismissCurrent}
              >
                Not now
              </button>
            </div>
          {:else if tip.id === "terminal-agents"}
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="gp-btn-primary px-2.5! text-micro! font-semibold!"
                data-size="sm"
                onclick={() => void enableFullAgentic()}
              >
                Full Agentic
              </button>
              <button
                type="button"
                class="gp-btn text-micro px-2 py-0.5"
                onclick={() => void enableAgents()}
              >
                Enable Agents
              </button>
              <button
                type="button"
                class="text-meta text-textMuted hover:text-textPrimary px-1"
                onclick={dismissCurrent}
              >
                Dismiss
              </button>
            </div>
          {:else if tip.id === "tools-setup"}
            <div class="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                class="gp-btn-primary px-2.5! text-micro! font-semibold!"
                data-size="sm"
                onclick={() => {
                  progressiveDisclosure.clearActive();
                  openSetupWizard("devmap", "explain");
                }}
              >
                Install DevCouncil &amp; Manvi
              </button>
              <button
                type="button"
                class="gp-btn text-micro px-2 py-0.5"
                onclick={() => {
                  progressiveDisclosure.clearActive();
                  openSetupWizard("devmap", "connect");
                }}
              >
                Connect agent
              </button>
              <button
                type="button"
                class="text-meta text-textMuted hover:text-textPrimary px-1"
                onclick={dismissCurrent}
              >
                Dismiss
              </button>
            </div>
          {:else}
            {#if shownShortcut}
              <kbd class="gp-keycap text-micro">{shownShortcut}</kbd>
            {:else}
              <span></span>
            {/if}
            <button
              type="button"
              onclick={dismissCurrent}
              class="gp-btn-primary px-2.5! text-micro! font-semibold!"
              data-size="sm"
            >
              Got it
            </button>
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}
