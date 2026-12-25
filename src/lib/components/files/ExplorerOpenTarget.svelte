<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Where a click on a file in the Explorer sends it. One control for every
   * host (the sidebar's Explorer and the dock's), because the choice itself is
   * one app-wide setting (`sidebarNavStore.openTarget`); each host still
   * resolves the click with its own `resolveFileOpen` call.
   *
   * Laid out to its own row: every segment is a real `gp-seg-btn` that shares
   * the row equally. A wide row shows icon and word; a sidebar-width row drops
   * the icons so the words fit whole; only a row too narrow for words falls
   * back to icons (the word stays as the accessible name). No label is ever
   * clipped against its neighbour.
   */
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import FileCode from "@lucide/svelte/icons/file-code";
  import FileText from "@lucide/svelte/icons/file-text";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import { sidebarNavStore, type SidebarFileOpenTarget } from "../../sidebar/layoutStore";

  let {
    testidPrefix,
    targets,
    titles = {},
  }: {
    /** Keeps each host's testids: `{prefix}-target-{auto|code|tab|split}`. */
    testidPrefix: string;
    targets: readonly SidebarFileOpenTarget[];
    titles?: Partial<Record<SidebarFileOpenTarget, string>>;
  } = $props();

  const LABELS: Record<SidebarFileOpenTarget, string> = {
    auto: "Auto",
    code: "Code",
    tab: "Tab",
    split: "Split",
  };
  const ICONS = { auto: Sparkles, code: FileCode, tab: FileText, split: Columns2 } as const;

  const current = $derived($sidebarNavStore.openTarget);
</script>

<div class="@container flex items-center gap-1.5 min-w-0" data-explorer-open-target>
  <span class="text-micro text-textMuted shrink-0 @max-[17rem]:hidden" aria-hidden="true">Open in</span>
  <div class="gp-segmented flex flex-1 min-w-0" data-size="sm" role="group" aria-label="Open clicked files in">
    {#each targets as target (target)}
      {@const Icon = ICONS[target]}
      <button
        type="button"
        data-testid="{testidPrefix}-target-{target}"
        aria-pressed={current === target}
        data-active={current === target ? "true" : "false"}
        class="gp-seg-btn flex-1 min-w-0 justify-center inline-flex items-center gap-1"
        title={titles[target] ?? LABELS[target]}
        onclick={() => sidebarNavStore.setOpenTarget(target)}
      >
        <Icon size={11} class="shrink-0 @min-[12rem]:@max-[19rem]:hidden" aria-hidden="true" />
        <span class="truncate @max-[12rem]:sr-only">{LABELS[target]}</span>
      </button>
    {/each}
  </div>
</div>
