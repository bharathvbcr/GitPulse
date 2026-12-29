<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Which agent runs a thread, as a glyph. A custom launcher has no mark of
   * its own, and the dock's fallback glyph means "shell", so it gets a plug; Manvi has none either.
   * With `label` the glyph is named; without it the name is in text beside it.
   */
  import Bot from "@lucide/svelte/icons/bot";
  import Plug from "@lucide/svelte/icons/plug";
  import type { MaviAgentKind } from "../../mavi/composerTriggers";
  import LauncherIcon from "../LauncherIcon.svelte";

  let { backend, size = 12, label }: { backend: MaviAgentKind; size?: number; label?: string } = $props();
</script>

<span class="inline-flex shrink-0 items-center" title={label} data-provider={backend}>
  {#if backend === "acp"}
    <Plug {size} class="text-textMuted" aria-hidden="true" />
  {:else if backend === "manvi"}
    <Bot {size} class="text-textMuted" aria-hidden="true" />
  {:else}
    <LauncherIcon kind={backend} {size} />
  {/if}
  {#if label}<span class="sr-only">{label}</span>{/if}
</span>
