<script lang="ts">
  /**
   * Lazy-loaded Configure workspace mounted inside AgentsView.
   *
   * Shares the active repository scope with Plane and Inbox and organizes agent
   * configuration into four focused sub-tabs: Defaults, Rules, MCP Servers, and
   * Skills & Prompts.
   */
  import {
    BookOpen,
    FileCode2,
    FolderGit2,
    Server,
    SlidersHorizontal,
    X,
  } from "@lucide/svelte";
  import type { ConfigureSubTab } from "../../agents/configureFocus";
  import { agentsRepositoryScope, setAgentsRepositoryScope } from "../../agents/scope";
  import { displayName } from "../../repos/paths";
  import { repoStore } from "../../stores/repoStore";
  import { isMacOS } from "../../platform";
  import RepoLogo from "../RepoLogo.svelte";
  import ConfigureDefaultsTab from "./ConfigureDefaultsTab.svelte";
  import ConfigureMcpTab from "./ConfigureMcpTab.svelte";
  import ConfigureRulesTab from "./ConfigureRulesTab.svelte";
  import ConfigureSkillsPromptsTab from "./ConfigureSkillsPromptsTab.svelte";

  interface Props {
    repoPath?: string;
    scopeLabel?: string;
    initialTab?: ConfigureSubTab;
    focusSeq?: number;
  }

  let {
    repoPath = "",
    scopeLabel = "",
    initialTab = "defaults",
    focusSeq = 0,
  }: Props = $props();

  const macos = isMacOS();
  let activeTab = $state<ConfigureSubTab>("defaults");
  let lastAppliedSeq = $state(0);

  $effect(() => {
    if (focusSeq > lastAppliedSeq) {
      lastAppliedSeq = focusSeq;
      activeTab = initialTab;
    }
  });

  const effectiveRepoPath = $derived(
    repoPath || $agentsRepositoryScope || $repoStore.currentPath || "",
  );
  const effectiveLabel = $derived(
    scopeLabel || (effectiveRepoPath ? displayName(effectiveRepoPath) : ""),
  );
  const openTabs = $derived($repoStore.openTabs);
</script>

<div
  class="flex-1 flex flex-col min-h-0 min-w-0 bg-background"
  data-testid="agents-configure-view"
>
  <div class="shrink-0 flex flex-wrap items-center justify-between gap-2 px-3.5 py-2">
    <div class="gp-segmented" class:gp-liquid-tabs={macos} role="tablist" aria-label="Configure sections">
      <button
        type="button"
        role="tab"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        aria-selected={activeTab === "defaults"}
        data-active={activeTab === "defaults"}
        data-testid="agents-configure-tab-defaults"
        onclick={() => (activeTab = "defaults")}
      >
        <SlidersHorizontal size={12} aria-hidden="true" />
        <span>Defaults</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        aria-selected={activeTab === "rules"}
        data-active={activeTab === "rules"}
        data-testid="agents-configure-tab-rules"
        onclick={() => (activeTab = "rules")}
      >
        <FileCode2 size={12} aria-hidden="true" />
        <span>Rules</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        aria-selected={activeTab === "mcp"}
        data-active={activeTab === "mcp"}
        data-testid="agents-configure-tab-mcp"
        onclick={() => (activeTab = "mcp")}
      >
        <Server size={12} aria-hidden="true" />
        <span>MCP Servers</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        aria-selected={activeTab === "skills"}
        data-active={activeTab === "skills"}
        data-testid="agents-configure-tab-skills"
        onclick={() => (activeTab = "skills")}
      >
        <BookOpen size={12} aria-hidden="true" />
        <span>Skills &amp; Prompts</span>
      </button>
    </div>

    <div class="flex items-center gap-2 min-w-0">
      {#if effectiveRepoPath}
        <span class="gp-chip" data-tone="accent" data-testid="configure-repo-scope">
          <RepoLogo path={effectiveRepoPath} name={effectiveLabel} size={12} />
          <span class="truncate max-w-48">{effectiveLabel}</span>
          {#if $agentsRepositoryScope}
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Clear repository scope"
              title="Clear repository scope"
              onclick={() => setAgentsRepositoryScope(null)}
            >
              <X size={10} />
            </button>
          {/if}
        </span>
      {:else if openTabs.length > 0}
        <span class="text-micro text-textMuted inline-flex items-center gap-1">
          <FolderGit2 size={12} aria-hidden="true" />
          <span>No repository selected</span>
        </span>
      {/if}
    </div>
  </div>

  <div class="flex-1 min-h-0 overflow-y-auto flex flex-col">
    {#if activeTab === "defaults"}
      <ConfigureDefaultsTab />
    {:else if activeTab === "rules"}
      <ConfigureRulesTab repoPath={effectiveRepoPath} />
    {:else if activeTab === "mcp"}
      <ConfigureMcpTab repoPath={effectiveRepoPath} />
    {:else}
      <ConfigureSkillsPromptsTab />
    {/if}
  </div>
</div>
