<script lang="ts">
  import { Activity, Ellipsis, Search } from "@lucide/svelte";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popover, popoverExit, restoreFocusTo } from "../../ui/popover";
  import { openInsightsInspector, type InsightsInspectorTab } from "../../insights/inspectorStore";

  let open = $state(false);
  let triggerEl = $state<HTMLButtonElement | null>(null);

  function closeMenu(restoreFocus = false): void {
    open = false;
    if (restoreFocus) restoreFocusTo(triggerEl);
  }

  function launch(tab: InsightsInspectorTab): void {
    closeMenu(false);
    openInsightsInspector(tab);
  }

  const popoverConfig = $derived({
    anchor: {
      kind: "element" as const,
      element: triggerEl,
      gap: 4,
      place: "below" as const,
      align: "end" as const,
    },
    dismiss: {
      inside: "[data-insights-tools-menu], [data-insights-tools-trigger]",
      escape: "capture" as const,
      resize: true,
    },
    onDismiss: (reason: string) => closeMenu(reason === "escape"),
  });
</script>

<button
  bind:this={triggerEl}
  type="button"
  class="gp-icon-btn shrink-0"
  data-size="sm"
  data-insights-tools-trigger
  data-testid="insights-tools-overflow"
  aria-label="More insights tools"
  title="Session Search & MCP Inspector"
  aria-haspopup="menu"
  aria-expanded={open}
  onclick={() => (open = !open)}
>
  <Ellipsis size={14} aria-hidden="true" />
</button>

{#if open}
  <div
    use:portal={"body"}
    use:popover={popoverConfig}
    out:popoverExit
    data-insights-tools-menu
    data-testid="insights-tools-menu"
    role="menu"
    aria-label="Insights tools"
    class="fixed min-w-52 gp-menu gp-pop py-1 text-xs text-textPrimary"
    style="z-index: {LAYERS.MENU}"
  >
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="insights-menu-session-search"
      onclick={() => launch("fts")}
    >
      <Search size={12} aria-hidden="true" />
      <span>Agent Session Search</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="insights-menu-mcp-inspector"
      onclick={() => launch("mcp")}
    >
      <Activity size={12} aria-hidden="true" />
      <span>MCP Call Inspector</span>
    </button>
  </div>
{/if}
