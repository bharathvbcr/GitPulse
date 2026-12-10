<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import Dialog from "./Dialog.svelte";
  import { closeInsightsInspector, insightsInspectorState } from "../insights/inspectorStore";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "insights" as const;
  const loadSearchInspector: ViewLoader = () => import("./insights/InsightsSearchInspector.svelte");

  /**
   * Insights: what this repository is like, as opposed to what is happening
   * in it.
   *
   * Pulse, Coverage, Health (with its secrets scan), Storage, and Search are
   * on-demand views that must say when they were capped rather than presenting
   * a floor as a total. Gathering them here is what lets that contract have
   * one owner.
   *
   * Every section stays lazily loaded. A user who opens Insights for the
   * activity heatmap should not pay for the coverage parser or search
   * inspector, and the entry chunk must not regain any of them.
   */

  let {
    loadPulse,
    loadCoverage,
    loadHealth,
    loadStorage,
    loadHost,
    loadSearch,
  }: {
    loadPulse: ViewLoader;
    loadCoverage: ViewLoader;
    loadHealth: ViewLoader;
    loadStorage: ViewLoader;
    loadHost: ViewLoader;
    loadSearch: ViewLoader;
  } = $props();

  const section = $derived(activeSectionFor("insights", $repoStore.viewSections));
</script>

<div class="flex-1 flex flex-col min-h-0">
  <ViewSectionPanel {view} {section} keyByRepo={section !== "host"}>
    {#if section === "coverage"}
      <LazyView load={loadCoverage} name="Coverage" />
    {:else if section === "health"}
      <LazyView load={loadHealth} name="Health" />
    {:else if section === "storage"}
      <LazyView load={loadStorage} name="Storage" />
    {:else if section === "host"}
      <LazyView load={loadHost} name="Host" />
    {:else if section === "search"}
      <LazyView load={loadSearch} name="Search" />
    {:else}
      <LazyView load={loadPulse} name="Pulse" />
    {/if}
  </ViewSectionPanel>
</div>

{#if $insightsInspectorState.open}
  <Dialog
    open={true}
    size="sheet"
    edge="right"
    portal={true}
    title="Session Search & MCP Inspector"
    scrimDim="soft"
    cardClass="max-w-2xl! bg-background"
    bodyClass="flex-1 overflow-y-auto p-4"
    onclose={closeInsightsInspector}
  >
    <div data-testid="insights-inspector-drawer">
      <LazyView
        load={loadSearchInspector}
        name="Session Search & MCP Inspector"
        props={{ initialTab: $insightsInspectorState.tab }}
      />
    </div>
  </Dialog>
{/if}
