<script lang="ts">
  /**
   * Shared accessible list-row button primitive.
   *
   * Enforces WCAG 2.2 SC 2.5.8 (Target Size Minimum) with a 24px minimum
   * height floor in both fluid CSS-density mode (`min-height: max(24px, var(--gp-row-h))`
   * from `@utility gp-row`) and fixed-height virtualized mode (`Math.max(24, height)`).
   *
   * Renders a single native `<button type="button">` with no extra wrapper DOM
   * nodes or `$effect` hooks so it stays lightweight inside `VirtualList` loops.
   */
  import type { Snippet } from "svelte";
  import type { HTMLButtonAttributes } from "svelte/elements";

  const MIN_TARGET_HEIGHT = 24;

  interface Props
    extends Omit<HTMLButtonAttributes, "type" | "children" | "onclick" | "title" | "class"> {
    /** Marks the row as the active/current item (`aria-current="true"`, `data-selected="true"`). */
    active?: boolean;
    /** When defined, emits `aria-expanded` for collapsible rows; omitted on non-expandable rows. */
    expanded?: boolean;
    /** Optional fixed pixel height for virtualized callers, clamped to at least 24px. */
    height?: number;
    /** Optional left indentation in CSS pixels, overriding `gp-row`'s default start padding. */
    indentPx?: number;
    /** Native tooltip / title attribute. */
    title?: string;
    /** Click handler. */
    onclick?: (event: MouseEvent) => void;
    /** Additional utility classes merged onto the button. */
    class?: string;
    /** Row contents rendered inside the button. */
    children?: Snippet;
  }

  let {
    active = false,
    expanded = undefined,
    height = undefined,
    indentPx = undefined,
    title = undefined,
    onclick = undefined,
    class: className = "",
    children,
    ...rest
  }: Props = $props();

  const clampedHeight = $derived(
    height === undefined
      ? undefined
      : Number.isFinite(height)
        ? Math.max(MIN_TARGET_HEIGHT, height)
        : MIN_TARGET_HEIGHT,
  );

  const clampedIndent = $derived(
    indentPx === undefined
      ? undefined
      : Number.isFinite(indentPx)
        ? Math.max(0, indentPx)
        : 0,
  );
</script>

<button
  type="button"
  class="gp-row w-full text-left {className}"
  aria-current={active ? "true" : undefined}
  aria-expanded={expanded}
  data-selected={active ? "true" : undefined}
  {title}
  style:height={clampedHeight !== undefined ? `${clampedHeight}px` : undefined}
  style:min-height={clampedHeight !== undefined ? `${clampedHeight}px` : undefined}
  style:padding-left={clampedIndent !== undefined ? `${clampedIndent}px` : undefined}
  {onclick}
  {...rest}
>
  {@render children?.()}
</button>
