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
  import { onboardingStore } from "../../tools/onboardingStore";
  import { onboardingCoordinator } from "../../tools/onboardingCoordinator";
  import LazyView from "../LazyView.svelte";
  import { loadProductTour } from "../lazyLoaders";

  /** Everything ProductTour takes, passed through as it is. */
  let props: ComponentProps<typeof ProductTour> = $props();
  // The store the tour reads: the app's, unless a host (the harness) hands one.
  // Justified: read once on purpose; a tour does not change stores while it is
  // mounted, and `$tour` needs a plain store binding, not a reactive one.
  // svelte-ignore state_referenced_locally
  const customTour = props.tour !== undefined;
  // svelte-ignore state_referenced_locally
  const tour = props.tour ?? productTour;
  const wizard = onboardingStore.wizard;
  const tourVisible = $derived(
    customTour
      ? $tour.open && !$wizard.open
      : $onboardingCoordinator.activeSlot === "productTour",
  );
  // The saved progress decides whether the tour opens at launch (first run, or
  // left mid-way). ProductTour used to read it on its own mount, but it now
  // mounts only once the tour is open, so the gate reads it, at launch. It is
  // idempotent, so ProductTour's own call stays harmless. Reading it here also
  // means Settings' replay resumes from the saved step rather than from step 0.
  onMount(() => tour.initialize());

  // Help → Guided Walkthrough… and the Command Palette trigger this custom
  // window event so App.svelte never statically imports `productTour` or
  // `ProductTour.svelte` into the entry chunk.
  onMount(() => {
    const openWalkthrough = () => tour.open("full");
    window.addEventListener("waylode:open-walkthrough", openWalkthrough);
    return () => window.removeEventListener("waylode:open-walkthrough", openWalkthrough);
  });
</script>

{#if tourVisible}
  <LazyView load={loadProductTour} name="the product tour" {props} />
{/if}
