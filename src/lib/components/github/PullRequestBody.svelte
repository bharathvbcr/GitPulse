<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Markdown somebody wrote on a pull request: its description, a comment, a
   * review. Long ones start collapsed behind Show more rather than in a box
   * with its own scrollbar, and a body the backend cut says so.
   */
  import type { MarkdownCheckboxToggleEvent } from "../../files/markdownLinks";
  import MarkdownBody from "../MarkdownBody.svelte";

  let {
    source,
    repoPath,
    truncated = false,
    what,
    onToggleCheckbox = undefined,
  }: {
    source: string;
    /** The checkout its `#12` references belong to. */
    repoPath: string;
    truncated?: boolean;
    /** What the text is, for the line that says it was cut. */
    what: string;
    /** Lets the reader tick its task boxes; omitted, they stay read-only. */
    onToggleCheckbox?: (event: MarkdownCheckboxToggleEvent) => void;
  } = $props();

  /** `max-h-72`, and the least extra worth a button. */
  const COLLAPSED_PX = 288;
  const SLACK_PX = 48;

  let expanded = $state(false);
  let height = $state(0);
  // Measured, not guessed from the text: a table or a picture is tall however short its source is.
  const long = $derived(height > COLLAPSED_PX + SLACK_PX);
</script>

<div class="space-y-1">
  <div class={long && !expanded ? "max-h-72 overflow-hidden" : ""}>
    <div bind:clientHeight={height} class="gp-prose [overflow-wrap:anywhere]">
      <MarkdownBody {source} {repoPath} githubText class="text-xs text-textPrimary select-text" {onToggleCheckbox} />
    </div>
  </div>
  {#if long}
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      data-size="sm"
      aria-expanded={expanded}
      onclick={() => (expanded = !expanded)}
    >{expanded ? "Show less" : "Show more"}</button>
  {/if}
  {#if truncated}
    <div class="text-meta text-warn">The {what} is longer than shown here; open it on GitHub for the rest.</div>
  {/if}
</div>
