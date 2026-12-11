<script lang="ts" module>
  export type NoticeTone = "ok" | "warn" | "danger" | "info" | "unknown";
</script>

<script lang="ts" generics="T = string">
  /**
   * Accessible live-region wrapper around a semantic unordered list of status
   * notices.
   *
   * Keeps `<div role="status" aria-live="polite">` mounted in the DOM even when
   * empty so screen readers (VoiceOver, NVDA) register the live region before
   * items arrive (WCAG 2.2 SC 4.1.3 / Technique ARIA22). Leaves `<ul>` and
   * `<li>` free of explicit `role` overrides so browsers expose native `list`
   * and `listitem` semantics (WCAG 2.2 SC 1.3.1 / Technique G115). Never uses
   * `display: contents` on the wrapper because WebKit strips `display: contents`
   * nodes from the accessibility tree.
   */
  import type { Snippet } from "svelte";

  interface Props {
    /** Notice items to render as `<li>` children. Omit when using `children`. */
    items?: readonly T[];
    /** Controls whether the `<ul>` is rendered when using `children` instead of `items`. */
    hasItems?: boolean;
    /** Optional key extractor for keyed `{#each}` rendering of `items`. */
    key?: (entry: T, index: number) => unknown;
    /** Optional accessible name applied to the rendered `<ul>`. */
    ariaLabel?: string;
    /**
     * Controls `aria-atomic` on the live region. Defaults to `true` for short
     * replaced notice lists; pass `false` when items append independently.
     */
    ariaAtomic?: boolean;
    /** Optional `gp-notice` honesty-surface tone (`data-tone`) applied to the `<ul>`. */
    tone?: NoticeTone;
    /** Optional `data-testid` applied to the rendered `<ul>`. */
    testId?: string;
    /** Optional `data-testid` applied to the persistent `<div role="status">` wrapper. */
    regionTestId?: string;
    /** Additional classes applied to the `<div role="status">` wrapper when non-empty. */
    class?: string;
    /** Additional classes applied to the rendered `<ul>`. */
    listClass?: string;
    /** Additional classes applied to each `<li>` when rendering `items`. */
    itemClass?: string;
    /** Optional HTML attributes (for example `data-*`) for each `<li>` when rendering `items`. */
    itemAttrs?: (entry: T, index: number) => Record<string, string | number | boolean | undefined>;
    /** Custom item content snippet when rendering `items`. */
    item?: Snippet<[T, number]>;
    /** Custom `<li>` children when items have heterogeneous structure or test hooks. */
    children?: Snippet;
  }

  let {
    items = [],
    hasItems,
    key,
    ariaLabel,
    ariaAtomic = true,
    tone,
    testId,
    regionTestId,
    class: className = "",
    listClass = "",
    itemClass = "",
    itemAttrs,
    item,
    children,
  }: Props = $props();

  const visible = $derived(hasItems ?? items.length > 0);
  const ulClass = $derived(
    [tone ? "gp-notice" : "", "status-notice-list", listClass].filter(Boolean).join(" "),
  );
</script>

<div
  role="status"
  aria-live="polite"
  aria-atomic={ariaAtomic ? "true" : "false"}
  class={visible ? className || undefined : "status-notice-region-empty"}
  data-testid={regionTestId}
>
  {#if visible}
    <ul
      class={ulClass}
      aria-label={ariaLabel}
      data-tone={tone}
      data-testid={testId}
    >
      {#if children}
        {@render children()}
      {:else}
        {#each items as entry, index (key ? key(entry, index) : index)}
          <li class={itemClass || undefined} {...itemAttrs?.(entry, index)}>
            {#if item}
              {@render item(entry, index)}
            {:else}
              {entry}
            {/if}
          </li>
        {/each}
      {/if}
    </ul>
  {/if}
</div>

<style>
  /*
   * Keep the empty live-region container mounted and exposed to assistive
   * technology without affecting flex/block layout or colliding with
   * `[role="status"][aria-live="polite"].sr-only` announcement regions.
   */
  .status-notice-region-empty {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
    pointer-events: none;
  }

  .status-notice-list {
    list-style: none;
  }
</style>
