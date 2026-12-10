<script module lang="ts">
  import type { ViewTab } from "../src/lib/repos/persist";
  export interface TourWorkspace {
    path: string | null;
    view: ViewTab;
    tasks: boolean;
    settings: boolean;
    fleet: boolean;
    agents: boolean;
    terminal: boolean;
    hideTargets: boolean;
  }
</script>

<script lang="ts">
  import type { Writable } from "svelte/store";
  // The gate, as App mounts it: it decides when the tour's chunk loads, so the
  // harness has to go through it or it tests a mount path production never takes.
  import ProductTour from "../src/lib/components/onboarding/ProductTourGate.svelte";
  import Logo from "../src/lib/components/Logo.svelte";
  import { VIEW_REGISTRY } from "../src/lib/views/viewRegistry";
  import type { ProductTourStore } from "../src/lib/tools/productTour";
  import { trapFocus } from "../src/lib/ui/focusTrap";
  let {
    tour,
    workspace,
    openRepository,
    openSettings,
    openTools,
    openPalette = () => {},
    openShortcuts = () => {},
    openPermissions = openSettings,
    openAgentSettings = openSettings,
  }: {
    tour: ProductTourStore;
    workspace: Writable<TourWorkspace>;
    openRepository: () => Promise<void>;
    openSettings: () => void;
    openTools: () => void;
    openPalette?: () => void;
    openShortcuts?: () => void;
    openPermissions?: () => void;
    openAgentSettings?: () => void;
  } = $props();
  function view(id: ViewTab) {
    workspace.update((s) => ({ ...s, view: id, tasks: false, fleet: false, agents: false }));
  }
  function tasks() {
    workspace.update((s) => ({ ...s, tasks: true, fleet: false, agents: false }));
  }
  function fleet() {
    workspace.update((s) => ({ ...s, fleet: true, tasks: false, agents: false }));
  }
  function agents() {
    workspace.update((s) => ({ ...s, agents: true, tasks: false, fleet: false }));
  }
  function toggleTerminal() {
    workspace.update((s) => ({ ...s, terminal: !s.terminal }));
  }
</script>

<div class="gp-shell bg-background text-textPrimary font-sans min-h-screen">
  <header class="bg-surface border-b border-border flex items-center gap-3 px-5 h-14">
    <Logo size={24} variant="badge" /><strong>Waylode</strong>
    {#if !$workspace.hideTargets}
      <button data-tour="fleet" class="gp-btn" onclick={fleet}>Fleet</button>
      <button data-tour="agents" class="gp-btn" onclick={agents}>Agents</button>
      <button data-tour="tasks" class="gp-btn" onclick={tasks}>Tasks</button>
    {/if}
    <button
      class:hidden={$workspace.hideTargets}
      data-tour="repository"
      class="gp-btn"
      aria-label="Open repository"
      onclick={() => void openRepository()}
    >
      Open
    </button>
    {#if $workspace.path && !$workspace.hideTargets}
      <div data-tour="views" class="flex gap-2" role="tablist" aria-label="Workspace views">
        {#each Object.values(VIEW_REGISTRY) as entry, _idx (_idx)}
          <button
            role="tab"
            aria-selected={$workspace.view === entry.id}
            tabindex={$workspace.view === entry.id ? 0 : -1}
            class="gp-btn"
            onclick={() => view(entry.id)}
          >
            {entry.label}
          </button>
        {/each}
      </div>
    {/if}
    <div class="ml-auto flex items-center gap-2">
      {#if !$workspace.hideTargets}
        <button data-tour="palette" class="gp-btn" onclick={openPalette}>Palette</button>
        <button data-tour="settings" class="gp-btn" onclick={openSettings}>Settings</button>
      {/if}
      <button id="replay" data-tour="replay" class="gp-btn" onclick={() => tour.open()}>
        Walkthrough
      </button>
    </div>
  </header>
  <div class="flex items-center gap-3 p-3 border-b border-border">
    <span class="text-xs text-textMuted">
      Interactive walkthrough fixture · no repository operations
    </span>
  </div>
  <main class="p-12">
    <h2 class="text-2xl font-semibold">
      {$workspace.tasks
        ? "Tasks"
        : $workspace.fleet
          ? "Fleet"
          : $workspace.agents
            ? "Agents"
            : $workspace.path
              ? VIEW_REGISTRY[$workspace.view].label
              : "Welcome to Waylode"}
    </h2>
    <p class="mt-3 max-w-md text-textMuted">
      {$workspace.tasks
        ? "Capture ideas, connect repositories, and review work."
        : $workspace.fleet
          ? "Workspace-wide repository grid."
          : $workspace.agents
            ? "Live agent sessions and worktrees."
            : $workspace.path
              ? VIEW_REGISTRY[$workspace.view].summary
              : "Open a repository to explore the workspace. The walkthrough uses the same production component as the desktop app."}
    </p>
  </main>
  <ProductTour
    {tour}
    onOpenRepository={openRepository}
    onSettings={openSettings}
    onTools={openTools}
    onTasks={tasks}
    onView={view}
    onFleet={fleet}
    onAgents={agents}
    onToggleTerminal={toggleTerminal}
    onPalette={openPalette}
    onShortcuts={openShortcuts}
    onPermissions={openPermissions}
    onAgentSettings={openAgentSettings}
    repositoryPath={$workspace.path}
    activeView={$workspace.view}
    repositoryVisible={!$workspace.tasks && !$workspace.fleet && !$workspace.agents}
    tasksOpen={$workspace.tasks}
    settingsOpen={$workspace.settings}
    fleetOpen={$workspace.fleet}
    agentsOpen={$workspace.agents}
    terminalOpen={$workspace.terminal}
  />
  {#if $workspace.settings}
    <div class="fixed inset-0 bg-black/40 grid place-items-center" style:z-index={50}>
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Settings fixture"
        class="gp-card rounded-xl p-8"
        use:trapFocus
      >
        <h2>Settings</h2>
        <p class="my-4">Settings interaction fixture. No system preferences are changed.</p>
        <button class="gp-btn" onclick={() => workspace.update((s) => ({ ...s, settings: false }))}>
          Close Settings
        </button>
      </div>
    </div>
  {/if}
</div>
