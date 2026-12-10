<script lang="ts">
  /**
   * Coordinates first-run onboarding and keeps both the 3-step Quick Start
   * drawer and the 9-step ProductTour out of the entry chunk (vite.config.ts
   * 640 KB budget).
   *
   * On first launch in production, this gate opens the non-blocking 3-step
   * QuickStartDrawer via `onboardingCoordinator` instead of auto-opening the
   * 9-step modal. Opening `ProductTour` or `SetupWizard` through the
   * coordinator hides `QuickStartDrawer` so surfaces never stack.
   */
  import { onMount, type ComponentProps } from "svelte";
  import type ProductTour from "./ProductTour.svelte";
  import { productTour } from "../../tools/productTour";
  import { onboardingCoordinator } from "../../tools/onboardingCoordinator";
  import LazyView from "../LazyView.svelte";
  import { loadProductTour } from "../lazyLoaders";
  import { loadQuickStartDrawer } from "../lazyLoaders";

  type GateProps = ComponentProps<typeof ProductTour> & {
    onCloneRepository?: () => void;
    onConnectAgent?: () => void;
  };

  /** Everything ProductTour takes, plus optional quick-start callbacks. */
  let { onCloneRepository, onConnectAgent, ...tourProps }: GateProps = $props();
  // The store the tour reads: the app's, unless a host (the harness) hands one.
  // Justified: read once on purpose; a tour does not change stores while it is
  // mounted, and `$tour` needs a plain store binding, not a reactive one.
  // svelte-ignore state_referenced_locally
  const explicitTour = tourProps.tour !== undefined;
  // svelte-ignore state_referenced_locally
  const tour = tourProps.tour ?? productTour;
  const activeSurface = onboardingCoordinator.activeSurface;

  onMount(() => {
    if (explicitTour) {
      // Standalone tour harness passes its own tour store to exercise the
      // 9-step walkthrough directly.
      tour.initialize();
      return;
    }
    // Production first-run: load saved tour step without auto-opening the
    // 9-step modal, and let the coordinator decide whether Quick Start opens.
    tour.initialize({ autoOpen: false });
    onboardingCoordinator.initialize();
  });

  // Help → Guided Walkthrough…, the Welcome card, and the Command Palette
  // trigger this custom window event so App.svelte never statically imports
  // `productTour` or `ProductTour.svelte` into the entry chunk.
  onMount(() => {
    const openWalkthrough = () => {
      if (explicitTour) tour.open();
      else onboardingCoordinator.openProductTour();
    };
    window.addEventListener("waylode:open-walkthrough", openWalkthrough);
    return () => window.removeEventListener("waylode:open-walkthrough", openWalkthrough);
  });

  const quickStartProps = $derived({
    onOpenRepository: tourProps.onOpenRepository,
    onCloneRepository,
    onPalette: tourProps.onPalette,
    onTools: tourProps.onTools,
    onConnectAgent,
    onSettings: tourProps.onSettings,
    onOpenWalkthrough: () => onboardingCoordinator.openProductTour(),
    repositoryPath: tourProps.repositoryPath,
  });
</script>

{#if !explicitTour && $activeSurface === "quick-start"}
  <LazyView load={loadQuickStartDrawer} name="Quick Start" props={quickStartProps} />
{/if}

{#if $tour.open}
  <LazyView load={loadProductTour} name="the product tour" props={tourProps} />
{/if}
