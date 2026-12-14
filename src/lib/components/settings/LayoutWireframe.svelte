<script lang="ts">
  import type { LayoutNode } from "../../layouts/types";
  import LayoutWireframe from "./LayoutWireframe.svelte";

  let { node }: { node: LayoutNode } = $props();

  function paneLabel(pane: Extract<LayoutNode, { type: "pane" }>): string {
    if (pane.title && pane.title.trim()) return pane.title;
    if (pane.agent && pane.agent.trim()) return `${pane.agent} agent`;
    return pane.kind.charAt(0).toUpperCase() + pane.kind.slice(1);
  }
</script>

{#if node.type === "split"}
  <div
    class="flex flex-1 min-w-0 min-h-0 gap-1 {node.direction === 'horizontal' ? 'flex-row' : 'flex-col'}"
    data-wireframe-split={node.direction}
  >
    <div class="flex min-w-0 min-h-0" style="flex: {Math.max(0.1, Math.min(0.9, node.ratio))} 1 0%;">
      <LayoutWireframe node={node.first} />
    </div>
    <div class="flex min-w-0 min-h-0" style="flex: {1 - Math.max(0.1, Math.min(0.9, node.ratio))} 1 0%;">
      <LayoutWireframe node={node.second} />
    </div>
  </div>
{:else}
  <div
    class="flex-1 flex items-center justify-center rounded border border-edge bg-surface/90 px-1.5 py-0.5 text-micro font-medium text-textMuted truncate min-w-0 min-h-0"
    data-wireframe-pane={node.kind}
  >
    <span class="truncate">{paneLabel(node)}</span>
  </div>
{/if}
