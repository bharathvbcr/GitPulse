<script lang="ts">
  /**
   * The product tour draws nothing until it is open, so its component loads
   * then. Imported eagerly it put ~19 KB in the entry chunk of every launch,
   * one of the modules that took `main` over the 640 KB production limit
   * (vite.config.ts). The loader is the shared one (lazyLoaders.ts), so the
   * after-first-paint warm-up and this mount fetch the same chunk.
   */
  import { onMount, type ComponentProps } from "svelte";
  import type ProductTour from "./ProductTour.svelte";
  import { productTour } from "../../tools/productTour";
  import { onboardingCoordinator } from "../../tools/onboardingCoordinator";
  import LazyView from "../LazyView.svelte";
  import { loadProductTour } from "../lazyLoaders";

  /** Everything ProductTour takes, passed through as it is, plus opt-in launch auto-open for standalone harnesses. */
  let {
    autoOpenOnLaunch = false,
    ...props
  }: ComponentProps<typeof ProductTour> & { autoOpenOnLaunch?: boolean } = $props();
  // The store the tour reads: the app's, unless a host (the harness) hands one.
  // Justified: read once on purpose; a tour does not change stores while it is
  // mounted, and `$tour` needs a plain store binding, not a reactive one.
  // svelte-ignore state_referenced_locally
  const tour = props.tour ?? productTour;
  // Read saved progress at launch without auto-opening over `gp-welcome` on a
  // brand-new profile; an explicitly started tour left mid-way still resumes.
  // svelte-ignore state_referenced_locally
  onMount(() => tour.initialize({ autoOpenOnFirstLaunch: autoOpenOnLaunch }));

  // Help → Guided Walkthrough… and the Command Palette trigger this custom
  // window event so App.svelte never statically imports `productTour` or
  // `ProductTour.svelte` into the entry chunk.
  onMount(() => {
    const openWalkthrough = () => tour.open();
    window.addEventListener("waylode:open-walkthrough", openWalkthrough);
    return () => window.removeEventListener("waylode:open-walkthrough", openWalkthrough);
  });
</script>

{#if $tour.open && !$onboardingCoordinator.setupWizardOpen}
  <LazyView load={loadProductTour} name="the product tour" {props} />
{/if}
