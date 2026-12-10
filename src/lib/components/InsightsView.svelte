<script lang="ts">
  import { fade, fly } from "svelte/transition";
  import { X } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import { portal } from "../dom/portal";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut, CARD_IN_MS, CARD_OUT_MS } from "../ui/transitions";
  import { motionDuration } from "../motion/easing";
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

  function onDrawerKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeInsightsInspector();
    }
  }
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
  <div
    use:portal={"body"}
    class="fixed inset-0 flex justify-end bg-black/40"
    style="z-index: {LAYERS.MODAL}"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    role="presentation"
    onclick={(event) => {
      if (event.target === event.currentTarget) closeInsightsInspector();
    }}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="insights-inspector-title"
      data-testid="insights-inspector-drawer"
      tabindex="-1"
      onkeydown={onDrawerKeydown}
      in:fly={{ x: 24, duration: motionDuration(CARD_IN_MS) }}
      out:fly={{ x: 24, duration: motionDuration(CARD_OUT_MS) }}
      class="flex h-full w-full max-w-2xl flex-col bg-background shadow-2xl focus:outline-hidden"
    >
      <div class="gp-header shrink-0 justify-between px-4">
        <h2 id="insights-inspector-title" class="gp-surface-title">
          Session Search &amp; MCP Inspector
        </h2>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Close Session Search & MCP Inspector"
          data-testid="insights-inspector-close"
          onclick={closeInsightsInspector}
        >
          <X size={14} aria-hidden="true" />
        </button>
      </div>
      <div class="flex-1 overflow-y-auto p-4">
        <LazyView
          load={loadSearchInspector}
          name="Session Search & MCP Inspector"
          props={{ initialTab: $insightsInspectorState.tab }}
        />
      </div>
    </div>
  </div>
{/if}
