<script lang="ts">
  import type { Snippet } from "svelte";
  import { ChevronRight } from "@lucide/svelte";

  /**
   * Reusable progressive-disclosure drawer for low-frequency power settings.
   *
   * Collapsed by default so everyday controls stay calm and scannable, while
   * `forceOpen` automatically expands the drawer when search or Modified mode
   * matches a setting inside it.
   */
  let {
    id,
    title,
    count,
    forceOpen = false,
    modified = false,
    hidden = false,
    testid,
    children,
  }: {
    /** Stable disclosure identifier, used for aria-controls and test hooks. */
    id: string;
    /** Visible drawer label, e.g. "Advanced · Host load thresholds & watch scope". */
    title: string;
    /** Optional item count displayed in parentheses, e.g. "(9 settings)". */
    count?: number;
    /** When true (e.g. active search hit or deep-link), expands the drawer automatically. */
    forceOpen?: boolean;
    /** Shows a subtle accent indicator dot when any child setting is modified. */
    modified?: boolean;
    /** Hides the entire disclosure when search filters out every child setting. */
    hidden?: boolean;
    testid?: string;
    children: Snippet;
  } = $props();

  let userOpen = $state(false);
  const expanded = $derived(forceOpen || userOpen);
  const panelId = $derived(`settings-disclosure-${id}`);
  const countText = $derived(
    count !== undefined ? ` (${count} ${count === 1 ? "setting" : "settings"})` : "",
  );

  function toggle() {
    userOpen = !expanded;
  }
</script>

<div class="flex flex-col gap-3" data-disclosure={id} data-testid={testid} {hidden}>
  <button
    type="button"
    aria-expanded={expanded}
    aria-controls={panelId}
    onclick={toggle}
    class="w-full rounded-xl border border-edge bg-surfaceHover/40 px-4 py-3 flex items-center justify-between gap-3 text-left text-xs font-medium text-textPrimary hover:bg-surfaceHover/70 transition-colors cursor-pointer"
  >
    <span class="flex items-center gap-2 min-w-0">
      <span class="truncate">{title}{countText}</span>
      {#if modified}
        <span
          class="w-1.5 h-1.5 rounded-full bg-accent shrink-0"
          title="Contains modified settings"
        ></span>
      {/if}
    </span>
    <ChevronRight
      size={14}
      class="text-textMuted shrink-0 transition-transform {expanded ? 'rotate-90' : ''}"
    />
  </button>

  <div id={panelId} hidden={!expanded} class="flex flex-col gap-3">
    {@render children()}
  </div>
</div>
