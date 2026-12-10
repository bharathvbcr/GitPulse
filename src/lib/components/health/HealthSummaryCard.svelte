<script lang="ts">
  // `ShieldQuestionMark`, not the `ShieldQuestion` alias: that one is
  // deprecated upstream and resolves through the aliases barrel.
  import { ShieldAlert, ShieldCheck, ShieldQuestionMark } from "@lucide/svelte";
  import { toneLabel } from "../../health/format";
  import { roleTextClass, roleTone } from "./tone";
  import { healthSectionDomId } from "../../health/sections";
  import type { HealthFacet, HealthSummary } from "../../health/summary";

  /**
   * The verdict, at the top of the scroll.
   *
   * The panel had nothing of the kind. A reader arrived at a page that opened
   * with a paragraph about GitHub CLI permissions, then an inventory of
   * package manifests, and reached the repository's one high-severity
   * vulnerability roughly a thousand pixels down. The header's attempt at a
   * summary was five `truncate` spans in one flex row, which is why it
   * rendered as "58 outd… · Dependabot 0 … · Code scanning unav…".
   *
   * Two jobs, one control: each facet is both a line of the verdict and the
   * jump to the section it summarises, so the page gains navigation without
   * spending a second row of chrome on it.
   *
   * What it will not do is claim an all-clear it cannot support.
   * `summary.clearClaimable` is false the moment any facet is unestablished,
   * and the caveat list below names every one of them in the scanner's own
   * words. A check that could not run must never read like one that ran and
   * passed.
   */
  let {
    summary,
    /**
     * Section ids actually present in the DOM. A facet whose section did not
     * render (no code graph, so no dead-code table) still states its verdict,
     * but as text rather than as a control that would scroll nowhere.
     */
    rendered,
  }: {
    summary: HealthSummary;
    rendered: ReadonlySet<string>;
  } = $props();

  const repoFacets = $derived(
    summary.facets.filter((facet) => (facet.group ?? "repository") === "repository"),
  );
  const runtimeFacets = $derived(
    summary.facets.filter((facet) => facet.group === "runtime"),
  );

  function jump(id: string) {
    const target = document.getElementById(healthSectionDomId(id));
    if (!target) return;
    target.scrollIntoView({ behavior: "smooth", block: "start" });
    // Move focus as well as the viewport: a scroll that keyboard focus does
    // not follow leaves the next Tab back at the top of the page.
    target.focus({ preventScroll: true });
  }
</script>

{#snippet facetChip(facet: HealthFacet)}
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
{/snippet}

<!-- The verdict is a notice: its tone is the summary's tone, and `unknown` is
     drawn dashed by the notice itself, so a verdict that could not be
     established never looks like one that came back clear. -->
<div class="gp-notice p-4 shadow-card" data-tone={roleTone(summary.tone)}>
  <div class="min-w-0 flex-1 space-y-3">
  <div class="flex items-start gap-2.5">
    {#if summary.tone === "clear"}
      <ShieldCheck size={18} class="{roleTextClass(roleTone(summary.tone))} shrink-0 mt-px" aria-hidden="true" />
    {:else if summary.tone === "unknown"}
      <ShieldQuestionMark size={18} class="{roleTextClass(roleTone(summary.tone))} shrink-0 mt-px" aria-hidden="true" />
    {:else}
      <ShieldAlert size={18} class="{roleTextClass(roleTone(summary.tone))} shrink-0 mt-px" aria-hidden="true" />
    {/if}
    <p class="text-sm leading-snug text-textPrimary font-medium">
      {summary.headline}
    </p>
  </div>

  <div class="space-y-1.5" aria-label="Health summary by area">
    {#if repoFacets.length > 0}
      <div class="flex flex-wrap items-center gap-x-2 gap-y-1.5" data-health-facet-group="repository">
        <span class="text-micro text-textMuted font-medium shrink-0">Repository</span>
        <ul class="flex flex-wrap gap-1.5" aria-label="Repository health summary">
          {#each repoFacets as facet (facet.id)}
            {@render facetChip(facet)}
          {/each}
        </ul>
      </div>
    {/if}
    {#if runtimeFacets.length > 0}
      <div class="flex flex-wrap items-center gap-x-2 gap-y-1.5" data-health-facet-group="runtime">
        <span class="text-micro text-textMuted font-medium shrink-0">Agent &amp; host</span>
        <ul class="flex flex-wrap gap-1.5" aria-label="Agent and host health summary">
          {#each runtimeFacets as facet (facet.id)}
            {@render facetChip(facet)}
          {/each}
        </ul>
      </div>
    {/if}
  </div>

  {#if summary.caveats.length > 0}
    <details class="group" data-health-caveats>
      <summary
        class="cursor-pointer text-meta text-warn marker:content-[''] select-none"
      >
        <span class="group-open:hidden">
          {summary.caveats.length}
          {summary.caveats.length === 1 ? "reason" : "reasons"} this is not a complete
          all-clear — show
        </span>
        <span class="hidden group-open:inline">Hide what this scan couldn't establish</span>
      </summary>
      <ul class="mt-2 space-y-1 text-meta text-textSecondary list-disc pl-4">
        {#each summary.caveats as caveat, index (`${index}:${caveat}`)}
          <li class="leading-relaxed">{caveat}</li>
        {/each}
      </ul>
    </details>
  {:else}
    <p class="text-meta text-ok">
      Every scanner this repository supports ran to completion.
    </p>
  {/if}
  </div>
</div>
