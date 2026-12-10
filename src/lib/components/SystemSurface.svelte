<script lang="ts">
  import { Activity, Cpu, RotateCw } from "@lucide/svelte";
  import { interfaceStore, type SystemSurfaceTab } from "../stores/interfaceStore";
  import PageHeader from "./PageHeader.svelte";
  import PageBody from "./PageBody.svelte";
  import HealthSection from "./health/HealthSection.svelte";
  import HostLoadSection from "./health/HostLoadSection.svelte";
  import HostReliefSection from "./health/HostReliefSection.svelte";
  import TerminalIncidentsSection from "./health/TerminalIncidentsSection.svelte";
  import InsightsSearchInspector from "./insights/InsightsSearchInspector.svelte";

  const SYSTEM_TABS: readonly {
    id: SystemSurfaceTab;
    label: string;
    title: string;
  }[] = [
    {
      id: "host-load",
      label: "Host Load",
      title: "Machine-wide memory pressure, active leases, orphan processes, and relief controls",
    },
    {
      id: "terminal-recovery",
      label: "Terminal Recovery",
      title: "Terminal sessions ended together by external signals and durable crash recovery offers",
    },
    {
      id: "agent-mcp",
      label: "Agent & MCP",
      title: "Cross-session FTS5 transcript search and live MCP call inspector",
    },
  ];

  const activeTab = $derived<SystemSurfaceTab>($interfaceStore.systemTab);
</script>

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden" data-testid="system-surface">
  <PageHeader title="System">
    {#snippet actions()}
      <div class="gp-segmented" role="group" aria-label="System section">
        {#each SYSTEM_TABS as tab (tab.id)}
          <button
            type="button"
            class="gp-seg-btn inline-flex items-center gap-1.5"
            aria-pressed={activeTab === tab.id}
            data-active={activeTab === tab.id ? "true" : "false"}
            data-testid={`system-tab-${tab.id}`}
            title={tab.title}
            onclick={() => interfaceStore.setSystemTab(tab.id)}
          >
            {#if tab.id === "host-load"}
              <Cpu size={12} aria-hidden="true" />
            {:else if tab.id === "terminal-recovery"}
              <RotateCw size={12} aria-hidden="true" />
            {:else}
              <Activity size={12} aria-hidden="true" />
            {/if}
            <span>{tab.label}</span>
          </button>
        {/each}
      </div>
    {/snippet}
  </PageHeader>

  <PageBody>
    {#if activeTab === "host-load"}
      <HealthSection id="host-load">
        <HostLoadSection />
        <HostReliefSection />
      </HealthSection>
    {:else if activeTab === "terminal-recovery"}
      <TerminalIncidentsSection />
    {:else}
      <InsightsSearchInspector />
    {/if}
  </PageBody>
</div>
