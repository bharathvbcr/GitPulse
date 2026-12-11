<script lang="ts">
  /**
   * Shared accessible action button primitive wrapping Waylode's `.gp-btn` and
   * `.gp-icon-btn` CSS utilities while enforcing WCAG 2.2 SC 2.5.3 (Label in Name)
   * at compile time.
   *
   * - When visible `label` (or `tally`) is present, `ariaLabel` is disallowed by
   *   TypeScript so native DOM text owns the accessible name (preventing F96).
   * - Optional `srContext` is rendered inside a trailing `<span class="sr-only">`
   *   so the accessible name always starts with the visible text (Technique G208).
   * - `hideLabelBelow="sm"` uses `sr-only sm:not-sr-only` rather than `hidden`,
   *   keeping the label in the accessibility tree on narrow screens (preventing F111).
   * - Icon-only buttons with no visible text or tally require `ariaLabel`.
   */
  import type { Snippet } from "svelte";

  type VisibleLabelProps = {
    /** Visible button text rendered as native DOM content. */
    label: string;
    /** Optional screen-reader-only suffix appended after visible text. */
    srContext?: string;
    /** Optional numeric count or metric displayed alongside the label. */
    tally?: string | number;
    /** Visually hide the label below a breakpoint while keeping it in the accessibility tree. */
    hideLabelBelow?: "sm" | "always";
    /** Disallowed when `label` or `tally` is provided (SC 2.5.3). */
    ariaLabel?: never;
  };

  type IconOnlyProps = {
    label?: undefined;
    srContext?: undefined;
    /** Disallowed with `ariaLabel`: pair any visible tally with `label` instead. */
    tally?: undefined;
    hideLabelBelow?: undefined;
    /** Required accessible name for icon-only buttons with no visible text or tally. */
    ariaLabel: string;
  };

  type BaseButtonProps = {
    /** Visual style family: `gp-btn` variants, `icon` (`gp-icon-btn`), or `unstyled`. */
    variant?: "default" | "primary" | "danger" | "success" | "ghost" | "icon" | "unstyled";
    /** Maps to `data-size` on `.gp-btn` / `.gp-icon-btn`. */
    size?: "sm" | "md" | "inline";
    /** Maps to `data-tone` on `.gp-icon-btn`. */
    tone?: "danger";
    /** Additional CSS classes merged onto the native `<button>`. */
    class?: string;
    /** Optional CSS class on the label `<span>`; when set, wraps `icon` and `label` together. */
    labelClass?: string;
    /** Optional CSS class on the tally element. */
    tallyClass?: string;
    /** Element tag used for the tally (`span` by default, `strong` for display numerals). */
    tallyTag?: "span" | "strong";
    /** Sets `data-testid` on the native `<button>`. */
    testId?: string;
    /** Native `<button>` attributes (intentionally excludes `aria-label`). */
    type?: "button" | "submit" | "reset";
    id?: string;
    title?: string;
    disabled?: boolean;
    tabindex?: number;
    "aria-pressed"?: boolean | "mixed";
    "aria-expanded"?: boolean;
    "aria-controls"?: string;
    "aria-describedby"?: string;
    "aria-haspopup"?: boolean | "menu" | "listbox" | "tree" | "grid" | "dialog";
    "aria-current"?: boolean | "page" | "step" | "location" | "date" | "time";
    "aria-busy"?: boolean;
    onclick?: (event: MouseEvent & { currentTarget: HTMLButtonElement }) => void;
    onkeydown?: (event: KeyboardEvent & { currentTarget: HTMLButtonElement }) => void;
    onfocus?: (event: FocusEvent & { currentTarget: HTMLButtonElement }) => void;
    onblur?: (event: FocusEvent & { currentTarget: HTMLButtonElement }) => void;
    /** Optional leading icon snippet. */
    icon?: Snippet;
    /** Optional trailing content snippet (e.g. a disclosure chevron). */
    trailing?: Snippet;
    /** Allow custom `data-*` attributes to pass through to `<button>`. */
    [key: `data-${string}`]: string | number | boolean | undefined;
  };

  type Props = (VisibleLabelProps | IconOnlyProps) & BaseButtonProps;

  let {
    label,
    srContext,
    tally,
    hideLabelBelow,
    ariaLabel,
    variant = "default",
    size,
    tone,
    class: extraClass = "",
    labelClass = "",
    tallyClass = "",
    tallyTag = "span",
    testId,
    type = "button",
    icon,
    trailing,
    ...rest
  }: Props = $props();

  const baseClass = $derived(
    variant === "icon" ? "gp-icon-btn" : variant === "unstyled" ? "" : "gp-btn",
  );
  const buttonClass = $derived([baseClass, extraClass].filter(Boolean).join(" ") || undefined);
  const dataVariant = $derived(
    variant === "primary" || variant === "danger" || variant === "success" || variant === "ghost"
      ? variant
      : undefined,
  );
  const visibilityClass = $derived(
    hideLabelBelow === "sm"
      ? "sr-only sm:not-sr-only"
      : hideLabelBelow === "always"
        ? "sr-only"
        : "",
  );
  const resolvedLabelClass = $derived(
    [labelClass, visibilityClass].filter(Boolean).join(" ") || undefined,
  );
  const hasTally = $derived(tally !== undefined && tally !== null);
  const iconInsideLabel = $derived(Boolean(labelClass && label !== undefined));
</script>

<button
  {type}
  class={buttonClass}
  data-variant={dataVariant}
  data-size={size}
  data-tone={tone}
  data-testid={testId}
  aria-label={ariaLabel}
  {...rest}
>
  {#if icon && !iconInsideLabel}{@render icon()}{/if}
  {#if label !== undefined}
    {#if iconInsideLabel}
      <span class={resolvedLabelClass}>{@render icon?.()}{label}</span>
    {:else if resolvedLabelClass}
      <span class={resolvedLabelClass}>{label}{#if hideLabelBelow === "always" && hasTally}{" "}{/if}</span>
    {:else}
      <span>{label}</span>
    {/if}
  {/if}
  {#if hasTally}
    {#if tallyTag === "strong"}
      {" "}<strong class={tallyClass || undefined}>{tally}</strong>
    {:else}
      <span class={tallyClass || undefined}>{tally}</span>
    {/if}
  {/if}
  {#if srContext}<span class="sr-only">{" "}{srContext}</span>{/if}
  {#if trailing}{@render trailing()}{/if}
</button>
