<script lang="ts">
  // `ShieldQuestionMark`, not the `ShieldQuestion` alias: that one is
  // deprecated upstream and resolves through the aliases barrel.
  import { ShieldAlert, ShieldCheck, ShieldQuestionMark } from "@lucide/svelte";
  import { toneLabel } from "../../health/format";
  import { roleTextClass, roleTone } from "./tone";
  import { healthSectionDomId } from "../../health/sections";
  import { worstTone, type HealthFacet, type HealthSummary, type HealthTone } from "../../health/summary";
  import type { RuntimeHealthSummary } from "../../health/runtimeSummary";

  /**
   * The verdict, at the top of the scroll.
   *
   * Two tracks inside one card: Repository (the 7 repository scan facets) on
   * the left and Agent & host (terminal incidents, host load, memory
   * protection) on the right, stacking into a single column when the desktop
   * pane narrows. A unified caveats disclosure sits below both tracks.
   *
   * Two jobs, one control: each facet is both a line of the verdict and the
   * jump to the section it summarises, so the page gains navigation without
   * spending a second row of chrome on it.
   *
   * What it will not do is claim an all-clear it cannot support.
   * `overallClearClaimable` is false the moment either track has a non-clear
   * facet, and the caveat list below names every one of them in the scanner's
   * own words. A check that could not run must never read like one that ran and
   * passed.
   */
  let {
    summary,
    runtimeSummary = null,
    overallTone = null,
    overallClearClaimable = null,
    /**
     * Section ids actually present in the DOM. A facet whose section did not
     * render (no code graph, so no dead-code table) still states its verdict,
     * but as text rather than as a control that would scroll nowhere.
     */
    rendered,
  }: {
    summary: HealthSummary;
    runtimeSummary?: RuntimeHealthSummary | null;
    overallTone?: HealthTone | null;
    overallClearClaimable?: boolean | null;
    rendered: ReadonlySet<string>;
  } = $props();

  const effectiveTone = $derived<HealthTone>(
    overallTone ?? (runtimeSummary ? worstTone([summary.tone, runtimeSummary.tone]) : summary.tone),
  );
  const effectiveClearClaimable = $derived<boolean>(
    overallClearClaimable ??
      (runtimeSummary ? summary.clearClaimable && runtimeSummary.clearClaimable : summary.clearClaimable),
  );
  const combinedCaveats = $derived<string[]>([
    ...summary.caveats,
    ...(runtimeSummary?.caveats ?? []),
  ]);

  function jump(id: string) {
    const target = document.getElementById(healthSectionDomId(id));
    if (!target) return;
    target.scrollIntoView({ behavior: "smooth", block: "start" });
    // Move focus as well as the viewport: a scroll that keyboard focus does
    // not follow leaves the next Tab back at the top of the page.
    target.focus({ preventScroll: true });
  }
</script>

{#snippet facetChips(facets: HealthFacet[], ariaLabel: string)}
  <ul class="flex flex-wrap gap-1.5" aria-label={ariaLabel}>
    {#each facets as facet (facet.id)}
      <li>
        {#if rendered.has(facet.id)}
          <button
            type="button"
            onclick={() => jump(facet.id)}
            class="gp-chip cursor-pointer hover:brightness-125 focus-visible:outline-2 focus-visible:outline-accent"
            data-kind="label"
            data-tone={roleTone(facet.tone)}
            title={facet.caveat ?? `${facet.label}: ${facet.value}`}
          >
            <span class="font-medium">{facet.label}</span>
            <span class="opacity-80">{facet.value}</span>
            <span class="sr-only">— {toneLabel(facet.tone)}. Jump to section.</span>
          </button>
        {:else}
          <span
            class="gp-chip"
            data-kind="label"
            data-tone={roleTone(facet.tone)}
            title={facet.caveat ?? `${facet.label}: ${facet.value}`}
          >
            <span class="font-medium">{facet.label}</span>
            <span class="opacity-80">{facet.value}</span>
            <span class="sr-only">— {toneLabel(facet.tone)}.</span>
          </span>
        {/if}
      </li>
    {/each}
  </ul>
{/snippet}

{#snippet trackHeader(label: string, tone: HealthTone, headline: string)}
  <div class="space-y-1.5">
    <div class="gp-label">{label}</div>
    <div class="flex items-start gap-2">
      {#if tone === "clear"}
        <ShieldCheck size={17} class="{roleTextClass(roleTone(tone))} shrink-0 mt-0.5" aria-hidden="true" />
      {:else if tone === "unknown"}
        <ShieldQuestionMark size={17} class="{roleTextClass(roleTone(tone))} shrink-0 mt-0.5" aria-hidden="true" />
      {:else}
        <ShieldAlert size={17} class="{roleTextClass(roleTone(tone))} shrink-0 mt-0.5" aria-hidden="true" />
      {/if}
      <p class="text-sm leading-snug text-textPrimary font-medium">
        {headline}
      </p>
    </div>
  </div>
{/snippet}

<!-- The verdict is a notice: its tone is the composite tone, and `unknown` is
     drawn dashed by the notice itself, so a verdict that could not be
     established never looks like one that came back clear. -->
<div
  class="gp-notice p-4 shadow-card"
  data-tone={roleTone(effectiveTone)}
  data-testid="health-summary-card"
>
  <div class="min-w-0 flex-1 space-y-3 @container">
    {#if runtimeSummary}
      <div class="grid grid-cols-1 @xl:grid-cols-2 gap-4">
        <div class="min-w-0 space-y-2.5" data-testid="health-track-repository">
          {@render trackHeader("Repository", summary.tone, summary.headline)}
          {@render facetChips(summary.facets, "Health summary by area")}
        </div>
        <div
          class="min-w-0 space-y-2.5"
          data-testid="health-track-runtime"
          data-tone={roleTone(runtimeSummary.tone)}
        >
          {@render trackHeader("Agent & host", runtimeSummary.tone, runtimeSummary.headline)}
          {@render facetChips(runtimeSummary.facets, "Agent and host summary by area")}
        </div>
      </div>
    {:else}
      <div class="min-w-0 space-y-2.5" data-testid="health-track-repository">
        {@render trackHeader("Repository", summary.tone, summary.headline)}
        {@render facetChips(summary.facets, "Health summary by area")}
      </div>
    {/if}

    {#if combinedCaveats.length > 0}
      <details class="group pt-1" data-health-caveats>
        <summary
          class="cursor-pointer text-meta text-warn marker:content-[''] select-none"
        >
          <span class="group-open:hidden">
            {combinedCaveats.length}
            {combinedCaveats.length === 1 ? "reason" : "reasons"} this is not a complete
            all-clear — show
          </span>
          <span class="hidden group-open:inline">Hide what this scan couldn't establish</span>
        </summary>
        <ul class="mt-2 space-y-1 text-meta text-textSecondary list-disc pl-4">
          {#each combinedCaveats as caveat, index (`${index}:${caveat}`)}
            <li class="leading-relaxed">{caveat}</li>
          {/each}
        </ul>
      </details>
    {:else if effectiveClearClaimable}
      <p class="text-meta text-ok">
        Every scanner this repository supports ran to completion.
      </p>
    {/if}
  </div>
</div>
