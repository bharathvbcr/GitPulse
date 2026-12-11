<script lang="ts">
  import type { Attachment } from "svelte/attachments";
  import type { HTMLInputAttributes } from "svelte/elements";
  import FieldFrame from "./FieldFrame.svelte";

  /**
   * The typed single-line text input primitive.
   *
   * Wraps a native `<input>` styled with `gp-field` (unless `unstyled` is set)
   * so browser autofill, keyboard navigation, and form semantics stay native.
   *
   * Every field requires an accessible name at compile time: pass a visible
   * `label` (rendered as `<label for>` per WCAG 2.2 Technique H44, with
   * optional `requirement` badge and `description`) or, for compact toolbars,
   * a required `ariaLabel` (Technique ARIA14).
   */
  type TextInputType =
    | "text"
    | "search"
    | "password"
    | "email"
    | "url"
    | "tel"
    | "date"
    | "time"
    | "datetime-local"
    | "color";

  type Named = {
    /** Visible `<label>` text associated via `for`/`id`. Also the accessible name unless `ariaLabel` overrides it. */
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
    HTMLInputAttributes,
    "aria-label" | "aria-describedby" | "aria-invalid" | "class" | "id" | "size" | "type" | "value"
  >;

  type Props = NativeAttrs &
    (Named | Anonymous) & {
      value?: string;
      type?: TextInputType;
      /** Reference to the underlying native `<input>` for focus management. */
      input?: HTMLInputElement | null;
      /** Custom DOM id; defaults to a collision-free `$props.id()` value. */
      id?: string;
      /** Compact size variant (`data-size="sm"`). */
      size?: "sm";
      /** Sets `data-testid` on the native `<input>`. */
      testId?: string;
      /** Inline validation error message; sets `aria-invalid="true"` and links via `aria-describedby`. */
      error?: string;
      /** Marks the field invalid even when no inline `error` text is rendered. */
      invalid?: boolean;
      /** Additional `aria-describedby` id(s) to merge with description and error ids. */
      ariaDescribedBy?: string;
      /** Extra classes applied to the native `<input>` (merged after `gp-field` unless `unstyled`). */
      class?: string;
      /** Classes applied to the outer wrapper when a label, description, or error is rendered. */
      wrapperClass?: string;
      /** Omit the default `gp-field` class for custom-chrome inputs (e.g. search pills). */
      unstyled?: boolean;
      /** Optional Svelte 5 attachment forwarded to the native `<input>`. */
      attach?: Attachment<HTMLInputElement>;
    };

  let {
    label,
    description = "",
    ariaLabel = "",
    requirement,
    value = $bindable(""),
    type = "text",
    input = $bindable(),
    id,
    size,
    testId,
    error = "",
    invalid = false,
    ariaDescribedBy = "",
    class: inputClass = "",
    wrapperClass = "",
    unstyled = false,
    attach,
    disabled = false,
    ...rest
  }: Props = $props();

  const uid = $props.id();
  const fieldId = $derived(id ?? `text-field-${uid}`);
  const isInvalid = $derived(Boolean(error) || invalid);
  const describedBy = $derived(
    [description ? `${fieldId}-description` : "", error ? `${fieldId}-error` : "", ariaDescribedBy]
      .filter(Boolean)
      .join(" ") || undefined,
  );
  const computedClass = $derived(
    unstyled ? inputClass || undefined : inputClass ? `gp-field ${inputClass}` : "gp-field",
  );
</script>

<FieldFrame {fieldId} {label} {description} {error} {requirement} {disabled} {wrapperClass}>
  <input
    {...rest}
    {@attach attach}
    bind:this={input}
    bind:value
    id={fieldId}
    {type}
    {disabled}
    data-size={size}
    data-testid={testId}
    class={computedClass}
    aria-label={ariaLabel || undefined}
    aria-describedby={describedBy}
    aria-invalid={isInvalid ? "true" : undefined}
  />
</FieldFrame>
