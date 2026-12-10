<script lang="ts" module>
  export interface ComputeAriaLabelInput {
    label?: string;
    ariaLabel?: string;
    badge?: string;
    badgeLabel?: string;
    accessibleContext?: string;
  }

  /**
   * Compute the `aria-label` attribute for an `ActionButton` in compliance with
   * WCAG 2.2 SC 2.5.3 (Label in Name):
   * - Labeled buttons with neither `badge` nor `accessibleContext` omit
   *   `aria-label` so the browser computes the name natively (Technique G211).
   * - Labeled buttons with `badge` or `accessibleContext` begin with the
   *   visible `label`, followed by `badge` and `accessibleContext` (Technique G208).
   * - Icon-only buttons begin with their required `ariaLabel`, followed by
   *   optional `badge` and `badgeLabel`.
   */
  export function computeAriaLabel(input: ComputeAriaLabelInput): string | undefined {
    const label = input.label?.trim();
    const badge = input.badge?.trim();

    if (label !== undefined && label !== "") {
      const context = input.accessibleContext?.trim();
      if (!badge && !context) return undefined;
      return [label, badge, context].filter(Boolean).join(" ");
    }

    const ariaLabel = input.ariaLabel?.trim();
    if (!ariaLabel) return undefined;
    const badgeLabel = input.badgeLabel?.trim();
    return [ariaLabel, badge, badgeLabel].filter(Boolean).join(" ");
  }
</script>

<script lang="ts">
  import type { Snippet } from "svelte";

  type ButtonVariant = "primary" | "secondary" | "ghost" | "danger" | "success";
  type ButtonSize = "sm" | "md";

  type LabeledProps = {
    /** Visible button text. Always leads the accessible name. */
    label: string;
    /** Additional screen-reader context appended after `label` (and `badge`). */
    accessibleContext?: string;
    /** Optional badge value rendered inside the button and included in `aria-label`. */
    badge?: string;
    /** Disallowed when visible `label` text is present; use `accessibleContext` instead. */
    ariaLabel?: never;
    badgeLabel?: never;
  };

  type IconOnlyProps = {
    label?: undefined;
    /** Required accessible name when the button has no visible label text. */
    ariaLabel: string;
    /** Optional badge value rendered on the button and included in `aria-label`. */
    badge?: string;
    /** Optional screen-reader unit/context for `badge` (e.g. "errors recorded"). */
    badgeLabel?: string;
    accessibleContext?: never;
  };

  type CommonProps = {
    type?: "button" | "submit" | "reset";
    variant?: ButtonVariant;
    size?: ButtonSize;
    /** Omit default `gp-btn` / `gp-icon-btn` utility class for bespoke surfaces. */
    unstyled?: boolean;
    id?: string;
    class?: string;
    labelClass?: string;
    labelGroupClass?: string;
    badgeClass?: string;
    badgeTitle?: string;
    title?: string;
    disabled?: boolean;
    tabindex?: number;
    onclick?: (event: MouseEvent & { currentTarget: EventTarget & HTMLButtonElement }) => void;
    onpointermove?: (event: PointerEvent & { currentTarget: EventTarget & HTMLButtonElement }) => void;
    "aria-pressed"?: boolean | "true" | "false" | "mixed";
    "aria-expanded"?: boolean | "true" | "false";
    "aria-controls"?: string;
    "aria-haspopup"?: boolean | "true" | "false" | "menu" | "listbox" | "tree" | "grid" | "dialog";
    "aria-disabled"?: boolean | "true" | "false";
    /** Disallowed: use `label` + `accessibleContext` or icon-only `ariaLabel`. */
    "aria-label"?: never;
    icon?: Snippet;
    trailingIcon?: Snippet;
    /** Bound reference to the underlying `<button>` element. */
    buttonEl?: HTMLButtonElement | null;
    [key: `data-${string}`]: string | number | boolean | undefined;
  };

  type Props = (LabeledProps | IconOnlyProps) & CommonProps;

  let {
    label,
    ariaLabel,
    accessibleContext,
    badge,
    badgeLabel,
    type = "button",
    variant,
    size,
    unstyled = false,
    class: className = "",
    labelClass,
    labelGroupClass,
    badgeClass,
    badgeTitle,
    icon,
    trailingIcon,
    buttonEl = $bindable<HTMLButtonElement | null>(null),
    ...rest
  }: Props = $props();

  const isIconOnly = $derived(label === undefined);
  const baseClass = $derived(unstyled ? "" : isIconOnly ? "gp-icon-btn" : "gp-btn");
  const computedClass = $derived([baseClass, className].filter(Boolean).join(" ") || undefined);
  const computedAriaLabel = $derived(
    computeAriaLabel({ label, ariaLabel, badge, badgeLabel, accessibleContext }),
  );
</script>

<button
  bind:this={buttonEl}
  {type}
  class={computedClass}
  data-variant={variant}
  data-size={size}
  aria-label={computedAriaLabel}
  {...rest}
>
  {#if labelGroupClass}
    <span class={labelGroupClass}>
      {#if icon}<span class="inline-flex shrink-0 items-center" aria-hidden="true">{@render icon()}</span>{/if}
      {#if label !== undefined}
        {#if labelClass}<span class={labelClass}>{label}</span>{:else}{label}{/if}
      {/if}
    </span>
  {:else}
    {#if icon}<span class="inline-flex shrink-0 items-center" aria-hidden="true">{@render icon()}</span>{/if}
    {#if label !== undefined}
      {#if labelClass}<span class={labelClass}>{label}</span>{:else}<span>{label}</span>{/if}
    {/if}
  {/if}
  {#if badge !== undefined && badge !== ""}
    <span class={badgeClass} title={badgeTitle}>{badge}</span>
  {/if}
  {#if trailingIcon}<span class="inline-flex shrink-0 items-center" aria-hidden="true">{@render trailingIcon()}</span>{/if}
</button>
