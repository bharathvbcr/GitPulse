<script lang="ts">
  /**
   * Compact, non-blocking environment readiness strip for the Welcome screen.
   *
   * Runs only read-only companion status checks (`ensureToolsStatus`) on mount
   * so it never triggers filesystem scans or macOS folder permission prompts.
   * Exposes direct `Setup tools`, `Connect agent`, expandable
   * `DoctorSummaryCard`, shared `Dismiss` deduplication, and opt-in
   * `Take guided tour` controls before any repository is opened.
   */
  import {
    Check,
    ChevronDown,
    ChevronUp,
    Compass,
    Plug,
    Wrench,
  } from "@lucide/svelte";
  import { onMount } from "svelte";
  import {
    dismissFirstRun,
    ensureToolsStatus,
    onboardingStore,
    openSetupWizard,
    refreshSuiteStatus,
  } from "../../tools/onboardingStore";
  import DoctorSummaryCard from "./DoctorSummaryCard.svelte";

  let {
    onTakeTour,
  }: {
    onTakeTour: () => void;
  } = $props();

  const status = onboardingStore.status;
  const suite = onboardingStore.suite;
  const showFirstRunCard = onboardingStore.showFirstRunCard;

  let expanded = $state(false);
  let dismissing = $state(false);

  const readyCount = $derived(
    ($status?.devmap?.installed ? 1 : 0) + ($status?.manvi?.installed ? 1 : 0),
  );

  const readinessTone = $derived<"ok" | "neutral">(
    $status && readyCount === 2 ? "ok" : "neutral",
  );

  const readinessLabel = $derived.by(() => {
    if (!$status) return "Checking tools…";
    if (readyCount === 2) return "2/2 tools ready";
    if (readyCount === 1) return "1/2 tools ready";
    return "Optional tools not installed";
  });

  onMount(() => {
    void ensureToolsStatus();
  });

  function toggleDetails() {
    expanded = !expanded;
    if (expanded && !$suite) {
      void refreshSuiteStatus(null);
    }
  }

  async function handleDismiss() {
    if (dismissing) return;
    dismissing = true;
    try {
      await dismissFirstRun();
    } finally {
      dismissing = false;
    }
  }
</script>

<section
  class="w-full rounded-2xl bg-surface/75 p-3.5 text-left space-y-3"
  aria-label="Environment readiness"
  data-testid="environment-readiness-strip"
>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex items-center gap-2 min-w-0">
      <span
        class="gp-chip text-micro inline-flex items-center gap-1"
        data-tone={readinessTone}
        data-kind="label"
        data-testid="readiness-status-chip"
      >
        {#if $status && readyCount === 2}
          <Check size={10} />
        {/if}
        {readinessLabel}
      </span>
    </div>

    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        aria-expanded={expanded}
        onclick={toggleDetails}
        data-testid="readiness-toggle-doctor"
      >
        <span>Health</span>
        {#if expanded}
          <ChevronUp size={11} />
        {:else}
          <ChevronDown size={11} />
        {/if}
      </button>
      {#if $showFirstRunCard}
        <button
          type="button"
          class="text-micro text-textMuted hover:text-textPrimary px-1.5 py-0.5 transition-colors"
          disabled={dismissing}
          onclick={() => void handleDismiss()}
          data-testid="readiness-dismiss"
        >
          Dismiss
        </button>
      {/if}
    </div>
  </div>

  <p class="text-micro text-textMuted leading-relaxed">
    Set up DevCouncil and Manvi or connect your coding agent now — core Git works without either.
  </p>

  <div class="flex flex-wrap items-center gap-2">
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1.5"
      data-size="sm"
      onclick={() => openSetupWizard("devmap", "explain")}
      data-testid="welcome-setup-tools"
    >
      <Wrench size={12} />
      <span>Setup tools</span>
    </button>
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1.5"
      data-size="sm"
      onclick={() => openSetupWizard("devmap", "connect")}
      data-testid="welcome-connect-agent"
    >
      <Plug size={12} />
      <span>Connect agent</span>
    </button>
    <button
      type="button"
      class="ml-auto inline-flex items-center gap-1 text-micro text-textMuted hover:text-textPrimary transition-colors cursor-pointer"
      onclick={onTakeTour}
      data-testid="welcome-take-tour"
    >
      <Compass size={12} />
      <span>Take guided tour</span>
    </button>
  </div>

  {#if expanded}
    <DoctorSummaryCard compact />
  {/if}
</section>
