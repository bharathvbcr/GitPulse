<script lang="ts">
  import type { Snippet } from "svelte";

  /**
   * Shared label/requirement/error/description frame for the typed form
   * primitives (`TextField`, `SelectField`, `NumberField`, `TextAreaField`).
   * Renders only the bare control when no label, description, or error is set.
   */
  interface Props {
    fieldId: string;
    label?: string;
    description?: string;
    error?: string;
    requirement?: "required" | "optional";
    disabled?: boolean;
    wrapperClass?: string;
    children: Snippet;
  }

  let {
    fieldId,
    label,
    description = "",
    error = "",
    requirement,
    disabled = false,
    wrapperClass = "",
    children,
  }: Props = $props();
</script>

{#if label || description || error}
  <div class="flex flex-col gap-1 {wrapperClass}">
    {#if label}
      <div class="flex items-center justify-between gap-2">
        <label class="text-meta font-medium text-textPrimary" class:opacity-40={disabled} for={fieldId}>
          {label}
        </label>
        {#if requirement === "required"}
          <span class="text-micro text-accent">Required</span>
        {:else if requirement === "optional"}
          <span class="text-micro text-textMuted">Optional</span>
        {/if}
      </div>
    {/if}
    {@render children()}
    {#if error}
      <span id="{fieldId}-error" role="alert" class="text-micro text-danger">{error}</span>
    {/if}
    {#if description}
      <span id="{fieldId}-description" class="text-micro text-textMuted">{description}</span>
    {/if}
  </div>
{:else}
  {@render children()}
{/if}
