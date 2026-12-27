<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** Who wrote it and when, with the way to it on GitHub. */
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import type { Snippet } from "svelte";
  import { formatDate } from "../../format";
  import { parseTimestamp } from "../../github/prVelocity";
  import { openWebAddress, webAddress } from "../../github/webAddress";
  import { formatAge } from "../../storage/format";

  let {
    author,
    at,
    url,
    what,
    children,
  }: {
    author: string;
    /** RFC 3339, or empty when GitHub gave none. */
    at: string;
    url: string;
    /** What it is, for the link's label. */
    what: string;
    children?: Snippet;
  } = $props();

  const time = $derived(parseTimestamp(at));
</script>

<div class="flex flex-wrap items-center gap-x-1.5 gap-y-1 text-meta text-textMuted">
  <span class="font-medium text-textPrimary">{author || "Unknown author"}</span>
  {@render children?.()}
  {#if time !== null}<time datetime={at} title={formatDate(time / 1000)}>{formatAge(time)}</time>{/if}
  {#if webAddress(url)}
    <button
      type="button"
      class="gp-icon-btn"
      aria-label="Open this {what} on GitHub"
      title="Open this {what} on GitHub"
      onclick={() => void openWebAddress(url)}
    ><ExternalLink size={11} aria-hidden="true" /></button>
  {/if}
</div>
