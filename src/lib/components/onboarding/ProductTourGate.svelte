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
  import LazyView from "../LazyView.svelte";
  import { loadProductTour } from "../lazyLoaders";

  /** Everything ProductTour takes, passed through as it is, plus optional auto-open gating. */
  let {
    autoOpenReady = true,
    ...tourProps
  }: ComponentProps<typeof ProductTour> & { autoOpenReady?: boolean } = $props();
  // The store the tour reads: the app's, unless a host (the harness) hands one.
  // Justified: read once on purpose; a tour does not change stores while it is
  // mounted, and `$tour` needs a plain store binding, not a reactive one.
  // svelte-ignore state_referenced_locally
  const tour = tourProps.tour ?? productTour;
  // The saved progress decides whether the tour opens at launch (first run, or
  // left mid-way). ProductTour used to read it on its own mount, but it now
  // mounts only once the tour is open, so the gate reads it once boot has
  // checked for an external open intent. It is idempotent, so ProductTour's own
  // call stays harmless. Reading it here also means Settings' replay resumes
  // from the saved step rather than from step 0.
  $effect(() => {
    if (autoOpenReady) {
      tour.initialize();
    }
  });

  // Help → Guided Walkthrough…, the Command Palette, and external repository
  // opens trigger custom window events so App.svelte never statically imports
  // `productTour` or `ProductTour.svelte` into the entry chunk.
  onMount(() => {
    const openWalkthrough = () => tour.open();
    const deferWalkthrough = () => tour.deferForExternalOpen();
    window.addEventListener("waylode:open-walkthrough", openWalkthrough);
    window.addEventListener("waylode:defer-walkthrough", deferWalkthrough);
    return () => {
      window.removeEventListener("waylode:open-walkthrough", openWalkthrough);
      window.removeEventListener("waylode:defer-walkthrough", deferWalkthrough);
    };
  });
</script>

{#if $tour.open}
  <LazyView load={loadProductTour} name="the product tour" props={tourProps} />
{/if}
