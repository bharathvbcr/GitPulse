<script lang="ts">
  import type { Attachment } from "svelte/attachments";
  import type { HTMLTextareaAttributes } from "svelte/elements";
  import FieldFrame from "./FieldFrame.svelte";

  /**
   * The typed multiline textarea primitive.
   *
   * Renders a native `<textarea>` wearing `gp-field-multi` (unless `unstyled`
   * is set) so multiline editing, undo history, and form semantics stay native.
   *
   * Every textarea requires an accessible name at compile time: pass a visible
   * `label` (bound via `<label for>` per WCAG 2.2 Technique H44) or a required
   * `ariaLabel` (Technique ARIA14) for compact composers.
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
    HTMLTextareaAttributes,
    "aria-label" | "aria-describedby" | "aria-invalid" | "class" | "id" | "value"
  >;

  type Props = NativeAttrs &
    (Named | Anonymous) & {
      value?: string;
      /** Reference to the underlying native `<textarea>` for focus management. */
      textarea?: HTMLTextAreaElement | null;
      /** Custom DOM id; defaults to a collision-free `$props.id()` value. */
      id?: string;
      /** Sets `data-testid` on the native `<textarea>`. */
      testId?: string;
      /** Inline validation error message; sets `aria-invalid="true"` and links via `aria-describedby`. */
      error?: string;
      /** Marks the field invalid even when no inline `error` text is rendered. */
      invalid?: boolean;
      /** Additional `aria-describedby` id(s) to merge with description and error ids. */
      ariaDescribedBy?: string;
      /** Extra classes applied to the native `<textarea>` (merged after `gp-field-multi` unless `unstyled`). */
      class?: string;
      /** Classes applied to the outer wrapper when a label, description, or error is rendered. */
      wrapperClass?: string;
      /** Omit the default `gp-field-multi` class for custom-chrome composers. */
      unstyled?: boolean;
      /** Optional Svelte 5 attachment forwarded to the native `<textarea>`. */
      attach?: Attachment<HTMLTextAreaElement>;
    };

  let {
    label,
    description = "",
    ariaLabel = "",
    requirement,
    value = $bindable(""),
    textarea = $bindable(),
    id,
    testId,
    error = "",
    invalid = false,
    ariaDescribedBy = "",
    class: textareaClass = "",
    wrapperClass = "",
    unstyled = false,
    attach,
    disabled = false,
    ...rest
  }: Props = $props();

  const uid = $props.id();
  const fieldId = $derived(id ?? `textarea-field-${uid}`);
  const isInvalid = $derived(Boolean(error) || invalid);
  const describedBy = $derived(
    [description ? `${fieldId}-description` : "", error ? `${fieldId}-error` : "", ariaDescribedBy]
      .filter(Boolean)
      .join(" ") || undefined,
  );
  const computedClass = $derived(
    unstyled
      ? textareaClass || undefined
      : textareaClass
        ? `gp-field-multi ${textareaClass}`
        : "gp-field-multi",
  );
</script>

<FieldFrame {fieldId} {label} {description} {error} {requirement} {disabled} {wrapperClass}>
  <textarea
    {...rest}
    {@attach attach}
    bind:this={textarea}
    bind:value
    id={fieldId}
    {disabled}
    data-testid={testId}
    class={computedClass}
    aria-label={ariaLabel || undefined}
    aria-describedby={describedBy}
    aria-invalid={isInvalid ? "true" : undefined}
  ></textarea>
</FieldFrame>
