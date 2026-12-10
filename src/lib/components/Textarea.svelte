<script lang="ts">
  import type { HTMLTextareaAttributes } from "svelte/elements";

  /**
   * The shared multi-line text input primitive (paired with `Checkbox.svelte`).
   *
   * Every multi-line field requires a `label` string bound to the native
   * `<textarea>` via `<label for={fieldId}>` (WCAG 2.2 SC 1.3.1 / 4.1.2,
   * Technique H44). Pass `visuallyHidden` when surrounding context already
   * communicates the field's purpose visually: the `<label>` stays in the DOM
   * with `.sr-only` so assistive technology always announces an accessible name
   * without shifting existing layouts.
   */
  type Props = Omit<HTMLTextareaAttributes, "value" | "id" | "class"> & {
    /** Required accessible label text rendered in `<label for={fieldId}>`. */
    label: string;
    /** Visually hide the label using `.sr-only` while keeping `<label for>` bound. */
    visuallyHidden?: boolean;
    /** Optional helper text linked to the `<textarea>` via `aria-describedby`. */
    description?: string;
    /** Bindable text value. */
    value?: string;
    /** DOM id for `<textarea>` and `<label for>`. Defaults to a `$props.id()`-derived id. */
    id?: string;
    /** Sets `data-testid` on the native `<textarea>`. */
    testId?: string;
    /** Additional classes applied to the `<textarea>` element. */
    class?: string;
    /** Additional classes applied to the outer wrapper when the label is visible. */
    wrapperClass?: string;
    /** Optional bindable reference to the native `<textarea>` element. */
    element?: HTMLTextAreaElement | null;
  };

  let {
    label,
    visuallyHidden = false,
    description = "",
    value = $bindable(""),
    id,
    testId,
    class: className = "",
    wrapperClass = "",
    element = $bindable<HTMLTextAreaElement | null>(null),
    "aria-describedby": ariaDescribedBy,
    ...rest
  }: Props = $props();

  const uid = $props.id();
  const generatedId = `textarea-${uid}`;
  const fieldId = $derived(id ?? generatedId);
  const descriptionId = $derived(`${fieldId}-description`);
  const describedBy = $derived(
    [ariaDescribedBy, description ? descriptionId : undefined]
      .filter((part): part is string => Boolean(part && part.trim()))
      .join(" ") || undefined,
  );
  const textareaClass = $derived(
    className.trim() ? `gp-field gp-field-multi ${className}` : "gp-field gp-field-multi",
  );
</script>

{#snippet field()}
  <textarea
    bind:this={element}
    bind:value
    id={fieldId}
    data-testid={testId}
    class={textareaClass}
    aria-describedby={describedBy}
    {...rest}
  ></textarea>
{/snippet}

{#if visuallyHidden}
  <label for={fieldId} class="sr-only">{label}</label>
  {@render field()}
  {#if description}
    <span id={descriptionId} class="sr-only">{description}</span>
  {/if}
{:else}
  <div class={wrapperClass.trim() ? `flex flex-col gap-1 ${wrapperClass}` : "flex flex-col gap-1"}>
    <label for={fieldId} class="block text-meta font-medium text-textPrimary">{label}</label>
    {@render field()}
    {#if description}
      <span id={descriptionId} class="block text-micro text-textMuted">{description}</span>
    {/if}
  </div>
{/if}
