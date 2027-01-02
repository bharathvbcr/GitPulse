<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One message's Copy button in the conversation. Copies the message's raw
   * text (a reply's Markdown source, a prompt's own words) through the shared
   * clipboard seam, and shows a check for a moment once it worked.
   */
  import { onDestroy } from "svelte";
  import Check from "@lucide/svelte/icons/check";
  import Copy from "@lucide/svelte/icons/copy";
  import { createCopyFlash } from "../../desktop/clipboard";

  let { text, what }: { text: string; what: "message" | "reply" } = $props();

  let copied = $state(false);
  const flash = createCopyFlash((value) => (copied = value), 1600);
  onDestroy(flash.dispose);
</script>

<button
  type="button"
  class="gp-icon-btn mavi-copy"
  class:mavi-copy-done={copied}
  data-size="sm"
  data-testid="mavi-copy-{what}"
  aria-label={copied ? `Copied ${what}` : `Copy ${what}`}
  title={copied ? "Copied" : `Copy ${what}`}
  onclick={() => void flash.copy(text)}
>
  {#if copied}
    <Check size={12} class="text-ok" aria-hidden="true" />
  {:else}
    <Copy size={12} aria-hidden="true" />
  {/if}
</button>
