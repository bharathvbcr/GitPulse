<script lang="ts">
  import type { Snippet } from "svelte";
  import type { HTMLAttributes } from "svelte/elements";

  export type FieldShellShape = "pill" | "rect" | "card";
  export type FieldShellDensity = "default" | "compact";
  export type FieldShellLayout = "row" | "stack";

  interface Props extends HTMLAttributes<HTMLDivElement> {
    shape?: FieldShellShape;
    density?: FieldShellDensity;
    layout?: FieldShellLayout;
    leading?: Snippet;
    children: Snippet;
    trailing?: Snippet;
    class?: string;
  }

  let {
    shape = "rect",
    density = "default",
    layout = "row",
    leading,
    children,
    trailing,
    class: className = "",
    ...rest
  }: Props = $props();

  const layoutClass = $derived(
    layout === "stack" ? "flex flex-col items-stretch" : "flex items-center gap-1.5",
  );

  const paddingClass = $derived.by(() => {
    if (shape === "card") {
      return density === "compact" ? "px-3 py-1" : "px-4 pt-3.5 pb-3";
    }
    if (shape === "pill") {
      return density === "compact" ? "px-2.5 py-0.5" : "px-2.5 py-1";
    }
    return density === "compact" ? "px-2 py-1" : "px-2.5 py-1.5";
  });
</script>

<div
  data-field-shell=""
  data-shape={shape}
  data-density={density}
  class="field-shell {layoutClass} {paddingClass} {className}"
  {...rest}
>
  {#if leading}
    {@render leading()}
  {/if}
  {@render children()}
  {#if trailing}
    {@render trailing()}
  {/if}
</div>

<style>
  .field-shell {
    border: 1px solid var(--gp-edge);
    background-color: rgb(var(--c-bg));
    transition:
      border-color var(--gp-dur-fast) var(--gp-ease-effect),
      background-color var(--gp-dur-fast) var(--gp-ease-effect);
  }

  .field-shell[data-shape="pill"] {
    border-radius: var(--gp-r-full);
  }

  .field-shell[data-shape="rect"] {
    border-radius: var(--gp-r-sm);
  }

  .field-shell[data-shape="card"] {
    border-radius: var(--gp-r-lg);
  }

  /* WCAG 2.2 SC 2.4.7 & SC 1.4.11 (Techniques G195, C15, C40):
     two-color focus indicator (surface offset + solid accent outer ring)
     paired with a transparent outline that Windows High Contrast paints
     in the system Highlight color when box-shadow is stripped. */
  .field-shell:focus-within {
    border-color: rgb(var(--c-accent));
    outline: 2px solid transparent;
    outline-offset: 2px;
    box-shadow:
      0 0 0 2px rgb(var(--c-bg)),
      0 0 0 4px rgb(var(--c-accent));
  }

  /* Keep descendant text inputs forced-colors-safe: transparent outline
     suppresses a duplicate inner box in normal themes while still letting
     Windows High Contrast draw a system Highlight outline. */
  .field-shell :global(input:focus),
  .field-shell :global(input:focus-visible),
  .field-shell :global(textarea:focus),
  .field-shell :global(textarea:focus-visible) {
    outline: 2px solid transparent;
    outline-offset: 2px;
  }

  @media (prefers-contrast: more) {
    .field-shell:focus-within {
      border-color: rgb(var(--c-accent));
      box-shadow:
        0 0 0 2px rgb(var(--c-bg)),
        0 0 0 5px rgb(var(--c-accent));
    }
  }

  @media (forced-colors: active) {
    .field-shell {
      border: 1px solid CanvasText;
    }

    .field-shell:focus-within {
      outline: 2px solid Highlight;
      outline-offset: 2px;
      box-shadow: none;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .field-shell {
      transition: none;
    }
  }
</style>
