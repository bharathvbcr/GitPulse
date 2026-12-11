<script lang="ts">
  /**
   * Shared item wrapper for `ClosableTabBar`.
   *
   * Renders a labeled `role="group"` containing one primary native `<button>`
   * trigger (`data-closable-tab-trigger`) with `aria-current="page"` (or
   * `aria-pressed`) and sibling slots (`before` and `actions`) for drop
   * indicators, inline rename inputs, close buttons, split actions, preview
   * indicators, and switchers — never nesting interactive controls inside the
   * primary button.
   */
  import type { Snippet } from "svelte";
  import type { HTMLAttributes, HTMLButtonAttributes } from "svelte/elements";

  let {
    label,
    labelledby,
    "aria-label": triggerAriaLabel,
    active = false,
    activeSemantic = "current",
    tabindex,
    class: className = "",
    triggerClass = "",
    triggerProps,
    onclick,
    ondblclick,
    onTriggerKeydown,
    before,
    children,
    actions,
    ...rest
  }: Omit<HTMLAttributes<HTMLDivElement>, "role" | "aria-label" | "aria-labelledby" | "class" | "onclick" | "ondblclick"> & {
    label?: string;
    labelledby?: string;
    "aria-label"?: string;
    active?: boolean;
    activeSemantic?: "current" | "pressed";
    tabindex?: number;
    class?: string;
    triggerClass?: string;
    triggerProps?: Omit<
      HTMLButtonAttributes,
      "type" | "class" | "tabindex" | "aria-label" | "aria-current" | "aria-pressed" | "onclick" | "ondblclick" | "onkeydown"
    >;
    onclick?: HTMLButtonAttributes["onclick"];
    ondblclick?: HTMLButtonAttributes["ondblclick"];
    onTriggerKeydown?: HTMLButtonAttributes["onkeydown"];
    before?: Snippet;
    children?: Snippet;
    actions?: Snippet;
  } = $props();

  const resolvedTabindex = $derived(tabindex ?? (active ? 0 : -1));
  const ariaCurrent = $derived(active && activeSemantic === "current" ? ("page" as const) : undefined);
  const ariaPressed = $derived(activeSemantic === "pressed" ? active : undefined);
</script>

<div
  role="group"
  aria-label={labelledby ? undefined : label}
  aria-labelledby={labelledby}
  class={className}
  {...rest}
>
  {@render before?.()}
  <button
    type="button"
    data-closable-tab-trigger
    tabindex={resolvedTabindex}
    aria-label={triggerAriaLabel}
    aria-current={ariaCurrent}
    aria-pressed={ariaPressed}
    class={triggerClass}
    {onclick}
    {ondblclick}
    onkeydown={onTriggerKeydown}
    {...triggerProps}
  >
    {@render children?.()}
  </button>
  {@render actions?.()}
</div>
