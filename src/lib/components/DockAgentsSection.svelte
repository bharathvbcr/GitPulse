<script module lang="ts">
  export type { DockAgentRow } from "../terminal/dockAgents";
</script>

<script lang="ts">
  /**
   * The bottom dock is strictly a local shell terminal strip.
   * Agent monitoring, search, filters, and attention triage now live in the
   * unified master-detail Agents workspace (`AgentsView.svelte`).
   */
  import { ArrowUpRight } from "@lucide/svelte";
  import type { DockAgentFilter, DockAgentRow } from "../terminal/dockAgents";
  import type { SessionKind } from "../terminal/tabs";

  interface Props {
    here?: DockAgentRow[];
    elsewhere?: DockAgentRow[];
    launchers?: { kind: SessionKind; label: string; disabled: boolean; title: string }[];
    followAgent?: boolean;
    canFollow?: boolean;
    currentRepoPath?: string | null;
    currentRepoName?: string | null;
    initialGroupMode?: "auto" | "repo" | "flat";
    initialFilter?: DockAgentFilter;
    onOpenGlobalAgents?: () => void;
    onSelect?: (id: string) => void;
    onGoTo?: (id: string) => void;
    onLaunch?: (kind: SessionKind) => void;
    onToggleFollow?: () => void;
  }

  let { onOpenGlobalAgents = undefined }: Props = $props();
</script>

<section
  aria-label="Agents moved"
  data-testid="dock-agents"
  class="flex h-full min-h-0 flex-col items-center justify-center gap-2 p-4 text-center"
>
  <p class="text-meta font-medium text-textPrimary">
    Agents now live in the unified Agents workspace.
  </p>
  <p class="text-micro text-textMuted">
    The bottom dock is reserved for your local shell terminals.
  </p>
  {#if onOpenGlobalAgents}
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1"
      data-size="sm"
      data-testid="dock-agents-open-global"
      onclick={onOpenGlobalAgents}
    >
      <span>Open Agents</span>
      <ArrowUpRight size={12} aria-hidden="true" />
    </button>
  {/if}
</section>
