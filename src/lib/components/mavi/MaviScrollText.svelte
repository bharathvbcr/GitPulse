<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Text of a request in a box of limited height: a command, or words. The box
   * takes focus so that the keyboard can scroll it, and says how many lines it
   * holds when there are more than fit. `text` comes ready to draw.
   */
  import { scrollNote } from "../../workbench/decisionPresentation";

  let {
    text,
    label,
    kind = "text",
    cut = false,
    class: className = "",
  }: {
    text: string;
    /** What the box holds, for a screen reader. */
    label: string;
    kind?: "command" | "text";
    /** `text` is only the start of what it was taken from. */
    cut?: boolean;
    class?: string;
  } = $props();

  let note = $derived(scrollNote(text, cut));
</script>

<div class={className}>
  <!-- Justified: a scrollable region must be focusable so the keyboard can scroll it. -->
  {#if kind === "command"}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="mavi-command font-mono text-meta select-text" tabindex="0" role="group" aria-label={label}>{text}</pre>
  {:else}
    <!-- Justified: as above. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="mavi-text select-text" tabindex="0" role="group" aria-label={label}>{text}</div>
  {/if}
  {#if note}<p class="m-0 mt-1 font-sans text-meta text-warn" data-scroll-note>{note}</p>{/if}
</div>

<style>
  .mavi-command,
  .mavi-text {
    margin: 0;
    white-space: pre-wrap;
    overflow: auto;
  }
  .mavi-command {
    /* The owner sets the end inset where a button lies over the box. */
    padding: 8px var(--mavi-command-end, 10px) 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
    word-break: break-all;
    max-height: 14rem;
  }
  .mavi-text {
    overflow-wrap: anywhere;
    /* Ten lines fit; more get a note. */
    max-height: 10rem;
  }
  .mavi-command:focus-visible,
  .mavi-text:focus-visible {
    /* Transparent, so that forced colours still draw an outline. */
    outline: 2px solid transparent;
    box-shadow: var(--ring-focus);
  }
</style>
