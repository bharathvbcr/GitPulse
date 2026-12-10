<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "insights" as const;
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  const loadSearchInspector: ViewLoader = () => import("./insights/InsightsSearchInspector.svelte");
  let drawerMode = $state<"fts" | "mcp" | "collapsed">("fts");

  /**
   * Insights: what this repository is like, as opposed to what is happening
   * in it.
   *
   * Pulse, Coverage, Health (with its secrets scan) and Storage are on-demand measurements
   * that must say when they were capped rather than presenting a floor as a
   * total. Gathering them here is what lets that contract have one owner.
   *
   * Every section stays lazily loaded. A user who opens Insights for the
   * activity heatmap should not pay for the coverage parser, and the entry
   * chunk must not regain any of them.
   */

  let {
    loadPulse,
    loadCoverage,
    loadHealth,
    loadStorage,
  }: {
    loadPulse: ViewLoader;
    loadCoverage: ViewLoader;
    loadHealth: ViewLoader;
    loadStorage: ViewLoader;
  } = $props();

  const section = $derived(activeSectionFor("insights", $repoStore.viewSections));

  function handleWindowKeydown(event: KeyboardEvent) {
    if ((event.metaKey || event.ctrlKey) && event.shiftKey && event.key.toLowerCase() === "f") {
      event.preventDefault();
      drawerMode = "fts";
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<div class="flex-1 flex flex-col min-h-0">
  <div class="shrink-0 px-4 py-1.5 flex items-center justify-between gap-2 bg-surface/40">
    <div class="flex items-center gap-2">
      <span class="text-micro font-medium text-textMuted">Provenance Drawer:</span>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant={drawerMode === "fts" ? "primary" : undefined}
        aria-pressed={drawerMode === "fts"}
        data-testid="insights-fts-toggle"
        onclick={() => (drawerMode = drawerMode === "fts" ? "collapsed" : "fts")}
      >
        Provenance Search
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant={drawerMode === "mcp" ? "primary" : undefined}
        aria-pressed={drawerMode === "mcp"}
        data-testid="insights-mcp-toggle"
        onclick={() => (drawerMode = drawerMode === "mcp" ? "collapsed" : "mcp")}
      >
        Live MCP Inspector
      </button>
    </div>
    {#if drawerMode !== "collapsed"}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="insights-drawer-collapse"
        onclick={() => (drawerMode = "collapsed")}
      >
        Hide Drawer
      </button>
    {/if}
  </div>
  {#if drawerMode !== "collapsed"}
    <div class="shrink-0 px-4 py-3 bg-surface/60" data-testid="insights-provenance-drawer">
      <LazyView
        load={loadSearchInspector}
        name="Provenance Search & MCP Inspector"
        props={{ initialTab: drawerMode }}
      />
    </div>
  {/if}
  <ViewSectionPanel {view} {section}>
    {#if section === "coverage"}
      <LazyView load={loadCoverage} name="Coverage" />
    {:else if section === "health"}
      <LazyView load={loadHealth} name="Health" />
    {:else if section === "storage"}
      <LazyView load={loadStorage} name="Storage" />
    {:else}
      <LazyView load={loadPulse} name="Pulse" />
    {/if}
  </ViewSectionPanel>
</div>
