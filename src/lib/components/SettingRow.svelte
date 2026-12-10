<script lang="ts">
  import type { Snippet } from "svelte";

  /**
   * Shared horizontal settings row modeled on `SettingToggle`.
   * Pairs a clickable `<label for>` and optional description on the left with a
   * caller-owned `<select>` or `<input>` control on the right, guaranteeing unique
   * IDs via Svelte 5 `$props.id()` and `aria-describedby` wiring when description
   * text is present.
   */
  type Props = {
    /** Visible setting name; clicking it focuses or activates the paired control. */
    label: string;
    /** Optional helper line explaining what the setting changes. */
    description?: string;
    disabled?: boolean;
    /** Explicit DOM id; defaults to a unique Svelte 5 `$props.id()` value. */
    id?: string;
    /** Caller-owned control rendered on the right, receiving `{ id, describedBy }`. */
    children: Snippet<[{ id: string; describedBy: string | undefined }]>;
  };

  let {
    label,
    description = "",
    disabled = false,
    id,
    children,
  }: Props = $props();

  const uid = $props.id();
  const generatedId = `setting-row-${uid}`;
  const rowId = $derived(id ?? generatedId);
  const descriptionId = $derived(`${rowId}-description`);
  const describedBy = $derived(description ? descriptionId : undefined);
</script>

<div class="flex items-center justify-between gap-4">
  <div class="min-w-0" class:opacity-40={disabled}>
    <label
      class="block text-xs font-medium text-textPrimary {disabled ? 'cursor-not-allowed' : 'cursor-pointer'}"
      for={rowId}
    >
      {label}
    </label>
    {#if description}
      <p id={descriptionId} class="text-micro text-textMuted mt-0.5">{description}</p>
    {/if}
  </div>
  <div class="shrink-0">
    {@render children({ id: rowId, describedBy })}
  </div>
</div>
