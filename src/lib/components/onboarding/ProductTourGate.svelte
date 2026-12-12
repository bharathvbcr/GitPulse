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

  /** Everything ProductTour takes, passed through as it is. */
  let {
    autoOpenWithoutRepo = false,
    ...props
  }: ComponentProps<typeof ProductTour> & {
    /** Test-harness opt-in to auto-open on mount even with no repository open. */
    autoOpenWithoutRepo?: boolean;
  } = $props();
  // The store the tour reads: the app's, unless a host (the harness) hands one.
  // Justified: read once on purpose; a tour does not change stores while it is
  // mounted, and `$tour` needs a plain store binding, not a reactive one.
  // svelte-ignore state_referenced_locally
  const tour = props.tour ?? productTour;
  // Do not auto-open the walkthrough over the welcome screen before a
  // repository is open. Once a repository is open (or when explicitly opened
  // via the welcome button, Help menu, or Settings), read saved progress.
  // `initialize()` is idempotent so subsequent repo switches are no-ops.
  $effect(() => {
    if (props.repositoryPath || autoOpenWithoutRepo) {
      tour.initialize();
    }
  });

  // Help → Guided Walkthrough… and the Command Palette trigger this custom
  // window event so App.svelte never statically imports `productTour` or
  // `ProductTour.svelte` into the entry chunk.
  onMount(() => {
    const openWalkthrough = () => tour.open();
    window.addEventListener("waylode:open-walkthrough", openWalkthrough);
    return () => window.removeEventListener("waylode:open-walkthrough", openWalkthrough);
  });
</script>

{#if $tour.open}
  <LazyView load={loadProductTour} name="the product tour" {props} />
{/if}
