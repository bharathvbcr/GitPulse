<script lang="ts">
  import type { Snippet } from "svelte";

  /**
   * Shared form-field wrapper that pairs a native `<label for>` with a caller-owned
   * `<input>`, `<select>`, or `<textarea>`, plus optional helper text wired through
   * `aria-describedby`.
   *
   * Follows the `Named | Anonymous` prop contract used by `Checkbox` and `Slider`:
   * pass visible `label` text for persistent labels (WCAG 2.2 SC 3.3.2 / G131), or
   * a required `ariaLabel` for compact single-field inputs where the label is
   * visually hidden (`sr-only`) while still preserving native `<label for>` wiring.
   */
  type Named = {
    /** Visible persistent label rendered above the control. */
    label: string;
    /** Optional helper text wired to the control via `aria-describedby`. */
    description?: string;
    /** Optional override when the spoken name needs extra context beyond `label`. */
    ariaLabel?: string;
  };
  type Anonymous = {
    label?: undefined;
    description?: undefined;
    /** Required when no visible label is shown; rendered inside an `sr-only` `<label for>`. */
    ariaLabel: string;
  };
  type Props = (Named | Anonymous) & {
    /** Explicit DOM id; defaults to a unique Svelte 5 `$props.id()` value. */
    id?: string;
    disabled?: boolean;
    /** Optional wrapper classes (e.g. `flex-1 min-w-0`). */
    class?: string;
    /** Caller-owned form control receiving `{ id, describedBy }`. */
    children: Snippet<[{ id: string; describedBy: string | undefined }]>;
  };

  let {
    label,
    description = "",
    ariaLabel = "",
    id,
    disabled = false,
    class: className = "",
    children,
  }: Props = $props();

  const uid = $props.id();
  const generatedId = `field-${uid}`;
  const fieldId = $derived(id ?? generatedId);
  const descriptionId = $derived(`${fieldId}-description`);
  const describedBy = $derived(description ? descriptionId : undefined);
</script>

{#if label}
  <div class="flex flex-col gap-1 {className}" class:opacity-40={disabled}>
    <label
      class="text-meta font-medium text-textMuted {disabled ? 'cursor-not-allowed' : 'cursor-pointer'}"
      for={fieldId}
    >
      {label}
    </label>
    {@render children({ id: fieldId, describedBy })}
    {#if description}
      <span id={descriptionId} class="text-micro text-textMuted">{description}</span>
    {/if}
  </div>
{:else}
  <div class={className} class:opacity-40={disabled}>
    <label class="sr-only" for={fieldId}>{ariaLabel}</label>
    {@render children({ id: fieldId, describedBy: undefined })}
  </div>
{/if}
