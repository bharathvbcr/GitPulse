<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import PageBody from "./PageBody.svelte";
  import PageHeader from "./PageHeader.svelte";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "insights" as const;

  /**
   * Insights: what this repository is like, as opposed to what is happening
   * in it.
   *
   * Pulse, Coverage, Health (with its secrets scan), Storage and Provenance are
   * on-demand measurements and diagnostics. Gathering them here keeps the shell
   * clean and lets each section own its own page header and vertical space.
   *
   * Every section stays lazily loaded. A user who opens Insights for the
   * activity heatmap should not pay for the coverage parser or search inspector,
   * and the entry chunk must not regain any of them.
   */

  let {
    loadPulse,
    loadCoverage,
    loadHealth,
    loadStorage,
    loadProvenance,
  }: {
    loadPulse: ViewLoader;
    loadCoverage: ViewLoader;
    loadHealth: ViewLoader;
    loadStorage: ViewLoader;
    loadProvenance: ViewLoader;
  } = $props();

  const section = $derived(activeSectionFor("insights", $repoStore.viewSections));
</script>

<div class="flex-1 flex flex-col min-h-0">
  <ViewSectionPanel {view} {section}>
    {#if section === "coverage"}
      <LazyView load={loadCoverage} name="Coverage" />
    {:else if section === "health"}
      <LazyView load={loadHealth} name="Health" />
    {:else if section === "storage"}
      <LazyView load={loadStorage} name="Storage" />
    {:else if section === "provenance"}
      <div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden">
        <PageHeader
          title="Provenance"
          description="Cross-session transcript search and live MCP call inspection."
        />
        <PageBody>
          <LazyView load={loadProvenance} name="Provenance" />
        </PageBody>
      </div>
    {:else}
      <LazyView load={loadPulse} name="Pulse" />
    {/if}
  </ViewSectionPanel>
</div>
