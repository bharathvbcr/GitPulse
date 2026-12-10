<script lang="ts">
  /**
   * The product tour draws nothing until it is open, so its component loads
   * then. Imported eagerly it put ~19 KB in the entry chunk of every launch,
   * one of the modules that took `main` over the 640 KB production limit
   * (vite.config.ts). The loader is the shared one (lazyLoaders.ts), so the
   * after-first-paint warm-up and this mount fetch the same chunk.
   */
  import { onDestroy, onMount, type ComponentProps } from "svelte";
  import type ProductTour from "./ProductTour.svelte";
  import { productTour } from "../../tools/productTour";
  import { onboardingCoordinator } from "../../tools/onboardingCoordinator";
  import LazyView from "../LazyView.svelte";
  import { loadProductTour } from "../lazyLoaders";

  /** Everything ProductTour takes, passed through as it is. */
  let props: ComponentProps<typeof ProductTour> = $props();
  // The store the tour reads: the app's, unless a host (the harness) hands one.
  // Justified: read once on purpose; a tour does not change stores while it is
  // mounted, and `$tour` needs a plain store binding, not a reactive one.
  // svelte-ignore state_referenced_locally
  const tour = props.tour ?? productTour;
  // The saved progress decides whether the tour opens at launch (only if left
  // mid-way; fresh profiles start deferred). ProductTour used to read it on its
  // own mount, but it now mounts only once the tour is open, so the gate reads
  // it, at launch. It is idempotent, so ProductTour's own call stays harmless.
  // Reading it here also means Settings' replay resumes from the saved step
  // rather than from step 0.
  // `autoOpen` keeps that mid-way resume: the store itself never opens on
  // initialize unless asked, so a fresh (deferred) profile stays closed.
  onMount(() => tour.initialize({ autoOpen: true }));

  // Help → Guided Walkthrough…, the Welcome link, and the Command Palette
  // trigger this custom window event so App.svelte never statically imports
  // `productTour` or `ProductTour.svelte` into the entry chunk.
  onMount(() => {
    const openWalkthrough = () => tour.open();
    window.addEventListener("waylode:open-walkthrough", openWalkthrough);
    return () => window.removeEventListener("waylode:open-walkthrough", openWalkthrough);
  });

  $effect(() => {
    if ($tour.open) {
      onboardingCoordinator.claim("tour");
    } else {
      onboardingCoordinator.release("tour");
    }
  });

  onDestroy(() => {
    onboardingCoordinator.release("tour");
  });
</script>

{#if $tour.open}
  <LazyView load={loadProductTour} name="the product tour" {props} />
{/if}
