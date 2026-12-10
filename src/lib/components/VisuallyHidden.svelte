<script lang="ts">
  import type { Snippet } from "svelte";

  /**
   * Renders screen-reader-only text using Tailwind's `sr-only` utility
   * (`position: absolute`), keeping it out of normal flex/grid flow so it
   * never introduces extra gap spacing inside buttons or toolbars.
   */
  let { id, children }: { id?: string; children: Snippet } = $props();
</script>

<span {id} class="sr-only">{@render children()}</span>
