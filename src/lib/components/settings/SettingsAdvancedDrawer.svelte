<script lang="ts">
  import type { Snippet } from "svelte";
  import { ChevronRight } from "@lucide/svelte";

  /**
   * Per-domain collapsible Advanced disclosure drawer for Settings.
   *
   * Keeps its children mounted in the DOM behind `hidden={!effectiveOpen}` so
   * catalog search and SSR contract checks see every row while the default
   * Essential view stays concise. Automatically opens whenever an active
   * Settings search matches a setting inside, or when a deep link targets a
   * card inside the drawer.
   */
  let {
    id,
    title,
    summary,
    count = 0,
    visible = true,
    filtering = false,
    forcedOpen = false,
    children,
  }: {
    id: string;
    title: string;
    summary: string;
    count?: number;
    visible?: boolean;
    filtering?: boolean;
    forcedOpen?: boolean;
    children: Snippet;
  } = $props();

  let userExpanded = $state(false);
  const effectiveOpen = $derived(userExpanded || forcedOpen || (filtering && visible));
</script>

<div
  class="pt-1"
  data-advanced-drawer={id}
  data-expanded={effectiveOpen ? "true" : "false"}
  hidden={!visible}
>
  <button
    type="button"
    aria-expanded={effectiveOpen}
    aria-controls="settings-advanced-{id}"
    data-testid="advanced-drawer-toggle-{id}"
    onclick={() => (userExpanded = !effectiveOpen)}
    class="w-full flex items-center justify-between gap-2.5 px-4 py-3 rounded-xl border border-edge bg-surfaceHover/40 hover:bg-surfaceHover/70 text-left transition-colors cursor-pointer group"
  >
    <div class="flex items-center gap-2.5 min-w-0">
      <ChevronRight
        size={14}
        class="text-textMuted group-hover:text-textPrimary shrink-0 transition-transform {effectiveOpen ? 'rotate-90' : ''}"
        aria-hidden="true"
      />
      <span class="text-xs text-textMuted truncate">
        <strong class="font-medium text-textPrimary">
          {title}{#if count > 0}{" "}({count} {count === 1 ? "setting" : "settings"}){/if}
        </strong>
        {#if summary}
          <span class="text-textMuted"> — {summary}</span>
        {/if}
      </span>
    </div>
  </button>

  <div
    id="settings-advanced-{id}"
    class="mt-3 flex flex-col gap-4"
    hidden={!effectiveOpen}
  >
    {@render children()}
  </div>
</div>
