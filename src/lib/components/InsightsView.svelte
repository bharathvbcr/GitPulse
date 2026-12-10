<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "insights" as const;

  /**
   * Insights: what this repository is like, as opposed to what is happening
   * in it.
   *
   * Pulse, Coverage, Security, Dependencies, Code Quality and Storage are
   * on-demand measurements that must say when they were capped rather than
   * presenting a floor as a total. Gathering them here is what lets that
   * contract have one owner.
   *
   * Every section stays lazily loaded. A user who opens Insights for the
   * activity heatmap should not pay for the coverage parser, security scanners,
   * dependency audits, code-map queries or disk walker, and the entry chunk
   * must not regain any of them.
   */

  let {
    loadPulse,
    loadCoverage,
    loadSecurity,
    loadDependencies,
    loadCodeQuality,
    loadStorage,
  }: {
    loadPulse: ViewLoader;
    loadCoverage: ViewLoader;
    loadSecurity: ViewLoader;
    loadDependencies: ViewLoader;
    loadCodeQuality: ViewLoader;
    loadStorage: ViewLoader;
  } = $props();

  const section = $derived(activeSectionFor("insights", $repoStore.viewSections));
</script>

<div class="flex-1 flex flex-col min-h-0">
  <ViewSectionPanel {view} {section}>
    {#if section === "coverage"}
      <LazyView load={loadCoverage} name="Coverage" />
    {:else if section === "security"}
      <LazyView load={loadSecurity} name="Security" />
    {:else if section === "dependencies"}
      <LazyView load={loadDependencies} name="Dependencies" />
    {:else if section === "code-quality"}
      <LazyView load={loadCodeQuality} name="Code Quality" />
    {:else if section === "storage"}
      <LazyView load={loadStorage} name="Storage" />
    {:else}
      <LazyView load={loadPulse} name="Pulse" />
    {/if}
  </ViewSectionPanel>
</div>
