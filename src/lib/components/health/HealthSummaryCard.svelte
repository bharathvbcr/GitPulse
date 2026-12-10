<script lang="ts">
  // `ShieldQuestionMark`, not the `ShieldQuestion` alias: that one is
  // deprecated upstream and resolves through the aliases barrel.
  import { ShieldAlert, ShieldCheck, ShieldQuestionMark } from "@lucide/svelte";
  import { roleTextClass, roleTone } from "./tone";
  import type { HealthSummary } from "../../health/summary";

  /**
   * The verdict banner, above the split pane.
   *
   * Single-row summary of the scan's overall tone and headline alongside the
   * expandable caveats disclosure. Per-area status and navigation live in the
   * left domain rail so every section is visible above the fold without
   * repeating facet chips here.
   *
   * What it will not do is claim an all-clear it cannot support.
   * `summary.clearClaimable` is false the moment any facet is unestablished,
   * and the caveat list names every one of them in the scanner's own words.
   * A check that could not run must never read like one that ran and passed.
   */
  let {
    summary,
    /** Retained for backwards compatibility with callers/tests. */
    rendered: _rendered = new Set<string>(),
  }: {
    summary: HealthSummary;
    rendered?: ReadonlySet<string>;
  } = $props();
</script>

<!-- The verdict is a notice: its tone is the summary's tone, and `unknown` is
     drawn dashed by the notice itself, so a verdict that could not be
     established never looks like one that came back clear. -->
<div class="gp-notice px-3.5 py-2.5 shadow-card" data-tone={roleTone(summary.tone)}>
  <div class="min-w-0 flex-1 space-y-1.5">
    <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-1.5">
      <div class="flex items-center gap-2 min-w-0">
        {#if summary.tone === "clear"}
          <ShieldCheck size={16} class="{roleTextClass(roleTone(summary.tone))} shrink-0" aria-hidden="true" />
        {:else if summary.tone === "unknown"}
          <ShieldQuestionMark size={16} class="{roleTextClass(roleTone(summary.tone))} shrink-0" aria-hidden="true" />
        {:else}
          <ShieldAlert size={16} class="{roleTextClass(roleTone(summary.tone))} shrink-0" aria-hidden="true" />
        {/if}
        <p class="text-xs leading-snug text-textPrimary font-medium">
          {summary.headline}
        </p>
      </div>

      {#if summary.caveats.length === 0}
        <p class="text-meta text-ok shrink-0">
          Every scanner this repository supports ran to completion.
        </p>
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
    {/if}
  </div>
</div>
