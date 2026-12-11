<script module lang="ts">
  export interface SelectOption {
    value: string;
    label: string;
    disabled?: boolean;
  }
</script>

<script lang="ts" generics="T extends string | number | null | undefined = string">
  import type { Snippet } from "svelte";
  import type { HTMLSelectAttributes } from "svelte/elements";
  import FieldFrame from "./FieldFrame.svelte";

  /**
   * The typed native `<select>` primitive.
   *
   * Renders a native `<select>` wearing `gp-select` (unless `unstyled` is set)
   * so keyboard navigation, screen-reader role, and the platform popup stay
   * native.
   *
   * Every select requires an accessible name at compile time: pass a visible
   * `label` (bound via `<label for>` per WCAG 2.2 Technique H44) or a required
   * `ariaLabel` (Technique ARIA14) for compact toolbars.
   */

  type Named = {
    /** Visible `<label>` text associated via `for`/`id`. */
    label: string;
    /** Optional helper description linked via `aria-describedby`. */
    description?: string;
    /** Optional override when the visible label needs extra screen-reader context. */
    ariaLabel?: string;
    /** Optional header indicator shown opposite the label ("Required" or "Optional"). */
    requirement?: "required" | "optional";
  };

  type Anonymous = {
    label?: undefined;
    /** Optional helper description linked via `aria-describedby`. */
    description?: string;
    /** Required when there is no visible label. */
    ariaLabel: string;
    requirement?: undefined;
  };

  type NativeAttrs = Omit<
    HTMLSelectAttributes,
    "aria-label" | "aria-describedby" | "aria-invalid" | "class" | "id" | "size" | "value"
  >;

  type Props = NativeAttrs &
    (Named | Anonymous) & {
      value?: T;
      /** Reference to the underlying native `<select>` for focus management. */
      select?: HTMLSelectElement | null;
      /** Custom DOM id; defaults to a collision-free `$props.id()` value. */
      id?: string;
      /** Compact size variant (`data-size="sm"`). */
      size?: "sm";
      /** Sets `data-testid` on the native `<select>`. */
      testId?: string;
      /** Inline validation error message; sets `aria-invalid="true"` and links via `aria-describedby`. */
      error?: string;
      /** Marks the field invalid even when no inline `error` text is rendered. */
      invalid?: boolean;
      /** Additional `aria-describedby` id(s) to merge with description and error ids. */
      ariaDescribedBy?: string;
      /** Extra classes applied to the native `<select>` (merged after `gp-select` unless `unstyled`). */
      class?: string;
      /** Classes applied to the outer wrapper when a label, description, or error is rendered. */
      wrapperClass?: string;
      /** Omit the default `gp-select` class for custom-chrome selects. */
      unstyled?: boolean;
      /** Declarative option list when `children` snippet is not provided. */
      options?: ReadonlyArray<SelectOption>;
      /** Custom `<option>` / `<optgroup>` markup. */
      children?: Snippet;
    };

  let {
    label,
    description = "",
    ariaLabel = "",
    requirement,
    value = $bindable(),
    select = $bindable(),
    id,
    size,
    testId,
    error = "",
    invalid = false,
    ariaDescribedBy = "",
    class: selectClass = "",
    wrapperClass = "",
    unstyled = false,
    disabled = false,
    options,
    children,
    ...rest
  }: Props = $props();

  const uid = $props.id();
  const fieldId = $derived(id ?? `select-field-${uid}`);
  const isInvalid = $derived(Boolean(error) || invalid);
  const describedBy = $derived(
    [description ? `${fieldId}-description` : "", error ? `${fieldId}-error` : "", ariaDescribedBy]
      .filter(Boolean)
      .join(" ") || undefined,
  );
</script>

<FieldFrame {fieldId} {label} {description} {error} {requirement} {disabled} {wrapperClass}>
  <select
    {...rest}
    bind:this={select}
    bind:value
    id={fieldId}
    {disabled}
    data-size={size}
    data-testid={testId}
    class={unstyled ? (selectClass || undefined) : selectClass ? `gp-select ${selectClass}` : "gp-select"}
    aria-label={ariaLabel || undefined}
    aria-describedby={describedBy}
    aria-invalid={isInvalid ? "true" : undefined}
  >
    {#if children}
      {@render children()}
    {:else if options}
      {#each options as option (option.value)}
        <option value={option.value} disabled={option.disabled}>{option.label}</option>
      {/each}
    {/if}
  </select>
</FieldFrame>
