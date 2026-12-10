<script lang="ts">
  import { tick } from "svelte";
  import { AlertTriangle, ChevronDown, ChevronRight } from "@lucide/svelte";
  import {
    healthSection,
    healthSectionBodyId,
    healthSectionDomId,
    healthSectionHeadingId,
  } from "../../health/sections";
  import { formatSectionCount, isBounded, type SectionCount } from "../../health/counts";
  import { toneLabel } from "../../health/format";
  import { healthFocusRequest, takeHealthFocusFor } from "../../health/focusRequest";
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
     * Whether `HealthSummaryCard` is rendered above this section. When present,
     * the summary card already shows each section's status chip, so the heading
     * only repeats the tone chip for `unknown` (unverified) states.
     */
    summaryPresent = false,
    /**
     * Why this section's result is not complete — the scanner's own words.
     * Rendered under the heading, above the content, so it cannot be scrolled
     * past on the way to a table that looks authoritative.
     */
    caveat = null,
    /** Whether this section can collapse into a disclosure row. Defaults to the catalog's `defaultCollapsed`. */
    collapsible,
    /** Controlled/bindable open state when collapsible. Defaults to false for `defaultCollapsed` sections, true otherwise. */
    open = $bindable<boolean | undefined>(undefined),
    /** Optional scope qualifier badge (e.g. "Machine-wide"). Defaults to the catalog's `scopeBadge`. */
    scopeBadge,
    /** Called when the user (or a focus request) toggles a collapsible section. */
    ontoggle,
    /** Controls for this section, rendered opposite the heading. */
    actions,
    children,
  }: {
    id: string;
    count?: SectionCount | null;
    tone?: HealthTone | null;
    summaryPresent?: boolean;
    caveat?: string | null;
    collapsible?: boolean;
    open?: boolean;
    scopeBadge?: string | null;
    ontoggle?: (open: boolean) => void;
    actions?: import("svelte").Snippet;
    children: import("svelte").Snippet;
  } = $props();

  const spec = $derived(healthSection(id));
  const domId = $derived(healthSectionDomId(id));
  const headingId = $derived(healthSectionHeadingId(id));
  const bodyId = $derived(healthSectionBodyId(id));
  const bounded = $derived(count ? isBounded(count) : false);
  const isCollapsible = $derived(collapsible ?? Boolean(spec?.defaultCollapsed));
  const resolvedScopeBadge = $derived(scopeBadge !== undefined ? scopeBadge : (spec?.scopeBadge ?? null));

  let internalOpen = $state<boolean | null>(null);
  const isOpen = $derived(
    !isCollapsible ? true : (open ?? internalOpen ?? !spec?.defaultCollapsed),
  );

  let sectionEl = $state<HTMLElement | null>(null);

  function setOpen(next: boolean): void {
    if (open !== undefined) open = next;
    else internalOpen = next;
    // A controlled parent (HealthPanel's domain filter / overrides) owns the state.
    ontoggle?.(next);
  }

  function toggle(): void {
    setOpen(!isOpen);
  }

  $effect(() => {
    const req = $healthFocusRequest;
    if (!req || req.sectionId !== id) return;
    if (!takeHealthFocusFor(id)) return;
    if (isCollapsible && !isOpen) setOpen(true);
    void tick().then(() => {
      const target = sectionEl ?? document.getElementById(domId);
      if (!target) return;
      target.scrollIntoView({ behavior: "smooth", block: "start" });
      target.focus({ preventScroll: true });
    });
  });
  const isCollapsed = $derived(isCollapsible && !isOpen);
  const showToneChip = $derived(tone !== null && (tone === "unknown" || !summaryPresent));
</script>

{#if spec}
  <!-- `tabindex="-1"` so a summary chip's jump can move keyboard focus here
       as well as the viewport. Without it `focus()` is a no-op on a section
       and the next Tab resumes from the top of the page, which is the usual
       way an in-page jump is unusable without a mouse. -->
  <section
    bind:this={sectionEl}
    id={domId}
    tabindex="-1"
    aria-labelledby={headingId}
    aria-describedby={`${headingId}-desc`}
    data-health-section={id}
    data-collapsed={isCollapsed ? "true" : undefined}
    class={isCollapsed
      ? "scroll-mt-2 rounded-xl border border-edge bg-surface/60 px-3 py-2 focus:outline-hidden"
      : "scroll-mt-2 space-y-2 focus:outline-hidden"}
  >
    <span id={`${headingId}-desc`} class="sr-only">{spec.summary}</span>
    <div class="flex items-center justify-between gap-3 flex-wrap">
      <h3 id={headingId} class="gp-label flex items-baseline gap-2">
        {#if isCollapsible}
          <button
            type="button"
            class="inline-flex items-center gap-1.5 text-left cursor-pointer hover:text-textPrimary focus-visible:outline-2 focus-visible:outline-accent rounded"
            aria-expanded={isOpen}
            aria-controls={bodyId}
            data-health-section-toggle={id}
            onclick={toggle}
          >
            {#if isOpen}
              <ChevronDown size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
            {:else}
              <ChevronRight size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
            {/if}
            <span>{spec.heading}</span>
            {#if count}
              <!-- The count and its disclosure are one string from one owner, so
                   a bounded section cannot print only what survived the bound. -->
              <span class="font-mono {bounded ? 'text-warn' : 'text-textMuted'}">({formatSectionCount(count)})</span>
            {/if}
            {#if showToneChip && tone}
              <span class="gp-chip self-center" data-kind="label" data-tone={roleTone(tone)}>{toneLabel(tone)}</span>
            {/if}
            {#if resolvedScopeBadge}
              <span class="gp-chip self-center" data-kind="label" data-tone="neutral" data-testid="health-scope-badge">{resolvedScopeBadge}</span>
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
          {#if showToneChip && tone}
            <span class="gp-chip self-center" data-kind="label" data-tone={roleTone(tone)}>{toneLabel(tone)}</span>
          {/if}
          {#if resolvedScopeBadge}
            <span class="gp-chip self-center" data-kind="label" data-tone="neutral" data-testid="health-scope-badge">{resolvedScopeBadge}</span>
          {/if}
        {/if}
      </h3>
      {@render actions?.()}
    </div>
    <div id={bodyId} hidden={isCollapsed} class="space-y-2">
      {#if caveat}
        <p class="text-meta text-warn leading-relaxed">{caveat}</p>
      {/if}
      {@render children()}
    </div>
  </section>
{/if}
