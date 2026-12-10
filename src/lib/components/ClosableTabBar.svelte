<script lang="ts">
  /**
   * Shared horizontal toolbar container for closable tab strips.
   *
   * Closable strips pair each primary tab button with sibling action controls
   * (close, split, preview, checkout switcher, inline rename). Placing those
   * controls inside `role="tablist"` violates ARIA required-children rules
   * (WCAG 2.2 SC 1.3.1 / 4.1.2). Rendering `role="toolbar"` with
   * `aria-orientation="horizontal"` keeps every inline action accessible
   * without nested interactive elements.
   */
  import type { Snippet } from "svelte";
  import type { HTMLAttributes } from "svelte/elements";

  let {
    element = $bindable<HTMLDivElement | undefined>(undefined),
    "aria-label": ariaLabel,
    orientation = "horizontal",
    class: className = "",
    children,
    ...rest
  }: Omit<HTMLAttributes<HTMLDivElement>, "role" | "aria-label" | "aria-orientation" | "class"> & {
    element?: HTMLDivElement | undefined;
    "aria-label": string;
    orientation?: "horizontal" | "vertical";
    class?: string;
    children?: Snippet;
  } = $props();
</script>

<div
  bind:this={element}
  role="toolbar"
  aria-label={ariaLabel}
  aria-orientation={orientation}
  class={className}
  {...rest}
>
  {@render children?.()}
</div>
