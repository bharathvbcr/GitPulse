<script lang="ts">
  import type { Snippet } from "svelte";
  import { featureStore } from "./featureStore";
  import { isFeatureAvailable } from "./clamp";

  let {
    feature,
    children,
    fallback,
  }: {
    /** Feature id from `FEATURE_CATALOG` (e.g. `surface:tasks`, `view:mavi`, `hide:terminal`, `section:code:map`). */
    feature: string;
    children?: Snippet;
    fallback?: Snippet;
  } = $props();

  let enabled = $derived(isFeatureAvailable(feature, $featureStore.disabled));
</script>

{#if enabled}
  {@render children?.()}
{:else if fallback}
  {@render fallback()}
{/if}
