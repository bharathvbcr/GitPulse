<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "insights" as const;
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  const loadSearchInspector: ViewLoader = () => import("./insights/InsightsSearchInspector.svelte");
  let toolsMode = $state<"closed" | "fts" | "mcp">("closed");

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
    loadHost,
  }: {
    loadPulse: ViewLoader;
    loadCoverage: ViewLoader;
    loadHealth: ViewLoader;
    loadStorage: ViewLoader;
    loadHost: ViewLoader;
  } = $props();

  const section = $derived(activeSectionFor("insights", $repoStore.viewSections));
</script>

<div class="flex-1 flex flex-col min-h-0">
  <div class="shrink-0 px-4 py-1.5 flex items-center gap-2 bg-surface/40">
    <span class="text-micro text-textMuted">Provenance &amp; MCP:</span>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      aria-pressed={toolsMode === "fts"}
      data-testid="insights-fts-toggle"
      onclick={() => (toolsMode = toolsMode === "fts" ? "closed" : "fts")}
    >
      Cross-Session FTS5 Search
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      aria-pressed={toolsMode === "mcp"}
      data-testid="insights-mcp-toggle"
      onclick={() => (toolsMode = toolsMode === "mcp" ? "closed" : "mcp")}
    >
      Live MCP Inspector
    </button>
  </div>
  {#if toolsMode !== "closed"}
    <div class="shrink-0 p-3 bg-surface/60">
      <LazyView load={loadSearchInspector} name="Search & MCP Inspector" props={{ initialTab: toolsMode }} />
    </div>
  {/if}
  <ViewSectionPanel {view} {section} keyByRepo={section !== "host"}>

    {#if section === "coverage"}
      <LazyView load={loadCoverage} name="Coverage" />
    {:else if section === "health"}
      <LazyView load={loadHealth} name="Health" />
    {:else if section === "storage"}
      <LazyView load={loadStorage} name="Storage" />
    {:else if section === "host"}
      <LazyView load={loadHost} name="Host" />
    {:else}
      <LazyView load={loadPulse} name="Pulse" />
    {/if}
  </ViewSectionPanel>
</div>
