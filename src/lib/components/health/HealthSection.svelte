<script lang="ts">
  import { AlertTriangle, ChevronDown, ChevronRight } from "@lucide/svelte";
  import {
    healthSection,
    healthSectionBodyId,
    healthSectionDomId,
    healthSectionHeadingId,
  } from "../../health/sections";
  import { formatSectionCount, isBounded, type SectionCount } from "../../health/counts";
  import { toneLabel } from "../../health/format";
  import { roleTone } from "./tone";
  import type { HealthTone } from "../../health/summary";

  /**
   * One section of the Health view.
   *
   * Every section used to hand-roll its own `<section>`, `<h3>`, width and
   * count sentence. That is why the widths stepped between `2xl` and `5xl`
   * down the page, why some headings carried a count and others did not, and
   * why three separate sections each had to remember, on their own, to say
   * that their list had been cut short.
   *
   * The disclosure is the point. `count` is a `SectionCount`, not a
   * pre-rendered string, so there is no path through this component that
   * prints the number of surviving rows without also printing what the scan
   * actually observed. A section added later cannot reintroduce the bug by
   * writing a heading that merely looks compliant.
   */
  let {
    /** Catalog id. The label, heading, description and DOM ids come from it. */
    id,
    count = null,
    /** Verdict tone for this section, shown as a chip beside the heading. */
    tone = null,
    /**
     * Why this section's result is not complete — the scanner's own words.
     * Rendered under the heading, above the content, so it cannot be scrolled
     * past on the way to a table that looks authoritative.
     */
    caveat = null,
    /** Whether this section can collapse to a compact single-line header row. */
    collapsible = false,
    /** Expanded state when `collapsible` is true. Ignored when not collapsible. */
    open = true,
    /** Called when the user toggles a collapsible section header. */
    ontoggle,
    /** Controls for this section, rendered opposite the heading. */
    actions,
    children,
  }: {
    id: string;
    count?: SectionCount | null;
    tone?: HealthTone | null;
    caveat?: string | null;
    collapsible?: boolean;
    open?: boolean;
    ontoggle?: (open: boolean) => void;
    actions?: import("svelte").Snippet;
    children: import("svelte").Snippet;
  } = $props();

  const spec = $derived(healthSection(id));
  const domId = $derived(healthSectionDomId(id));
  const headingId = $derived(healthSectionHeadingId(id));
  const bodyId = $derived(healthSectionBodyId(id));
  const bounded = $derived(count ? isBounded(count) : false);
  const isCollapsed = $derived(collapsible && !open);
</script>

{#if spec}
  <!-- `tabindex="-1"` so a summary chip's jump can move keyboard focus here
       as well as the viewport. Without it `focus()` is a no-op on a section
       and the next Tab resumes from the top of the page, which is the usual
       way an in-page jump is unusable without a mouse. -->
  <section
    id={domId}
    tabindex="-1"
    aria-labelledby={headingId}
    aria-describedby={`${headingId}-desc`}
    data-health-section={id}
    data-collapsed={isCollapsed ? "true" : undefined}
    class="scroll-mt-2 focus:outline-hidden {isCollapsed ? '' : 'space-y-2'}"
  >
    <span id={`${headingId}-desc`} class="sr-only">{spec.summary}</span>
    <div
      class={isCollapsed
        ? "flex items-center justify-between gap-3 rounded-xl border border-edge bg-surface px-3 py-1.5"
        : "flex items-center justify-between gap-3 flex-wrap"}
    >
      <h3 id={headingId} class="gp-label flex items-center gap-2 min-w-0">
        {#if collapsible}
          <button
            type="button"
            aria-expanded={open}
            aria-controls={bodyId}
            onclick={() => ontoggle?.(!open)}
            class="inline-flex items-center gap-1.5 text-left cursor-pointer hover:text-textPrimary focus-visible:outline-2 focus-visible:outline-accent rounded-sm min-w-0"
          >
            {#if open}
              <ChevronDown size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
            {:else}
              <ChevronRight size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
            {/if}
            <span class="shrink-0">{spec.heading}</span>
            {#if count}
              <!-- The count and its disclosure are one string from one owner, so
                   a bounded section cannot print only what survived the bound. -->
              <span class="font-mono shrink-0 {bounded ? 'text-warn' : 'text-textMuted'}">({formatSectionCount(count)})</span>
            {/if}
            {#if tone}
              <span class="gp-chip self-center shrink-0" data-kind="label" data-tone={roleTone(tone)}>{toneLabel(tone)}</span>
            {/if}
            {#if isCollapsed && caveat}
              <span
                class="inline-flex items-center gap-1 text-meta font-normal normal-case tracking-normal text-warn truncate min-w-0"
                data-health-section-caveat-indicator
                title={caveat}
              >
                <AlertTriangle size={12} class="shrink-0" aria-hidden="true" />
                <span class="truncate">{caveat}</span>
              </span>
            {/if}
          </button>
        {:else}
          <span>{spec.heading}</span>
          {#if count}
            <!-- The count and its disclosure are one string from one owner, so
                 a bounded section cannot print only what survived the bound. -->
            <span class="font-mono {bounded ? 'text-warn' : 'text-textMuted'}">({formatSectionCount(count)})</span>
          {/if}
          {#if tone}
            <span class="gp-chip self-center" data-kind="label" data-tone={roleTone(tone)}>{toneLabel(tone)}</span>
          {/if}
        {/if}
      </h3>
      {@render actions?.()}
    </div>
    <div id={bodyId} class="space-y-2" hidden={isCollapsed}>
      {#if caveat}
        <p class="text-meta text-warn leading-relaxed">{caveat}</p>
      {/if}
      {@render children()}
    </div>
  </section>
{/if}
