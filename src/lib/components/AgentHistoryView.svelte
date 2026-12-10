<script lang="ts">
  import { Activity, GitBranch, History, MessagesSquare, Terminal } from "@lucide/svelte";
  import {
    agentHistoryNav,
    setAgentHistoryCategory,
  } from "../agentHistory/navigation";
  import type { AgentHistoryCategory } from "../agentHistory/types";
  import ActionLogTab from "./agentHistory/ActionLogTab.svelte";
  import ConversationsTab from "./agentHistory/ConversationsTab.svelte";
  import GitRefsTab from "./agentHistory/GitRefsTab.svelte";
  import McpStatsTab from "./agentHistory/McpStatsTab.svelte";
  import TerminalLogsTab from "./agentHistory/TerminalLogsTab.svelte";

  const CATEGORIES: readonly {
    readonly id: AgentHistoryCategory;
    readonly label: string;
  }[] = [
    { id: "terminal-logs", label: "Terminal logs" },
    { id: "action-log", label: "Action log" },
    { id: "conversations", label: "Conversations" },
    { id: "git-refs", label: "Git refs" },
    { id: "mcp-stats", label: "MCP stats" },
  ];

  const category = $derived($agentHistoryNav.category);
</script>

<div class="flex-1 flex flex-col min-h-0 p-4 gap-3" data-testid="agent-history-view">
  <header class="flex items-center justify-between gap-3 flex-wrap">
    <div class="gp-segmented" role="tablist" aria-label="Agent history category">
      {#each CATEGORIES as item (item.id)}
        {@const active = category === item.id}
        <button
          type="button"
          role="tab"
          class="gp-seg-btn inline-flex items-center gap-1.5"
          aria-selected={active}
          data-active={active}
          onclick={() => setAgentHistoryCategory(item.id)}
          data-testid={`agent-history-tab-${item.id}`}
        >
          {#if item.id === "terminal-logs"}
            <Terminal size={12} />
          {:else if item.id === "action-log"}
            <History size={12} />
          {:else if item.id === "conversations"}
            <MessagesSquare size={12} />
          {:else if item.id === "git-refs"}
            <GitBranch size={12} />
          {:else}
            <Activity size={12} />
          {/if}
          <span>{item.label}</span>
        </button>
      {/each}
    </div>
    <span class="gp-chip" data-tone="neutral">Read-only</span>
  </header>

  <div class="flex-1 flex flex-col min-h-0" role="tabpanel">
    {#if category === "terminal-logs"}
      <TerminalLogsTab />
    {:else if category === "action-log"}
      <ActionLogTab />
    {:else if category === "conversations"}
      <ConversationsTab />
    {:else if category === "git-refs"}
      <GitRefsTab />
    {:else}
      <McpStatsTab />
    {/if}
  </div>
</div>
