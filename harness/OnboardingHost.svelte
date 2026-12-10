<script module lang="ts">
  import type { ViewTab } from "../src/lib/repos/persist";
  export interface OnboardingWorkspace {
    path: string | null;
    view: ViewTab;
    tasks: boolean;
    settings: boolean;
    fleet: boolean;
    agents: boolean;
    recentRepos: readonly { name: string; path: string; branch: string }[];
  }
</script>
<script lang="ts">
  import type { Writable } from "svelte/store";
  import { FolderOpen, GitBranch } from "@lucide/svelte";
  import Logo from "../src/lib/components/Logo.svelte";
  import LazyMount from "../src/lib/components/LazyMount.svelte";
  import { loadWorkspacePresetPicker } from "../src/lib/components/lazyLoaders";
  import ShortcutsModal from "../src/lib/components/ShortcutsModal.svelte";
  import InlineToolSetupPanel from "../src/lib/components/onboarding/InlineToolSetupPanel.svelte";
  import { VIEW_REGISTRY } from "../src/lib/views/viewRegistry";

  let {
    workspace,
    openRepository,
    openClone = () => {},
    openSettings,
    openPalette = () => {},
  }: {
    workspace: Writable<OnboardingWorkspace>;
    openRepository: (path?: string) => Promise<void> | void;
    openClone?: () => void;
    openSettings: () => void;
    openPalette?: () => void;
  } = $props();

  let shortcutsOpen = $state(false);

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
  function openGuide() {
    window.dispatchEvent(new CustomEvent("waylode:open-walkthrough"));
  }
</script>

<div class="gp-shell bg-background text-textPrimary font-sans min-h-screen flex flex-col">
  <header class="bg-surface border-b border-edge flex items-center justify-between gap-3 px-4 h-14 shrink-0">
    <div class="flex items-center gap-3">
      <div class="flex items-center gap-2 pr-1">
        <Logo size={24} variant="badge" />
        <strong class="text-sm font-semibold tracking-tight">Waylode</strong>
      </div>
      <nav aria-label="Primary" class="flex items-center gap-2">
        <button type="button" data-tour="fleet" class="gp-btn" onclick={fleet}>Fleet</button>
        <button type="button" data-tour="agents" class="gp-btn" onclick={agents}>Agents</button>
        <button type="button" data-tour="tasks" class="gp-btn" onclick={tasks}>Tasks</button>
        <button type="button" data-tour="repository" class="gp-btn" aria-label="Open repository" onclick={() => void openRepository()}>Open</button>
      </nav>
      {#if $workspace.path}
        <div data-tour="views" class="flex gap-1.5 ml-2" role="tablist" aria-label="Workspace views">
          {#each Object.values(VIEW_REGISTRY) as entry (entry.id)}
            <button
              type="button"
              role="tab"
              aria-selected={!$workspace.agents && !$workspace.fleet && !$workspace.tasks && $workspace.view === entry.id}
              class="gp-btn"
              onclick={() => view(entry.id)}
            >
              {entry.label}
            </button>
          {/each}
        </div>
      {/if}
    </div>
    <div class="flex items-center gap-2">
      <button type="button" data-tour="palette" class="gp-btn" onclick={openPalette}>Palette</button>
      <button type="button" data-tour="settings" class="gp-btn" onclick={openSettings}>Settings</button>
      <button type="button" id="help-guide" class="gp-btn" onclick={openGuide}>Help</button>
    </div>
  </header>

  {#if !$workspace.path && !$workspace.agents && !$workspace.fleet && !$workspace.tasks}
    <main class="flex-1 flex items-center justify-center px-6 py-8">
      <div class="w-full max-w-4xl grid grid-cols-1 md:grid-cols-12 gap-8 md:gap-12 items-start">
        <section aria-labelledby="welcome-heading" class="md:col-span-6 flex flex-col text-left">
          <div class="mb-5">
            <Logo size={44} variant="badge" animated />
          </div>
          <h1 id="welcome-heading" class="text-2xl font-semibold text-textPrimary tracking-tight">
            Welcome to Waylode
          </h1>
          <p class="mt-2 text-sm text-textMuted leading-relaxed">
            Open a local repository to begin. Core Git works with zero extra setup.
          </p>
          <div class="mt-6 flex flex-wrap items-center gap-3">
            <button
              type="button"
              onclick={() => void openRepository()}
              class="gp-btn-primary py-2.5! px-4! text-xs! inline-flex items-center gap-2"
            >
              <FolderOpen size={15} />
              <span>Open repository</span>
            </button>
            <button
              type="button"
              onclick={openClone}
              class="gp-btn py-2.5! px-4! text-xs! inline-flex items-center gap-2"
            >
              <GitBranch size={15} />
              <span>Clone repository</span>
            </button>
          </div>
          {#if $workspace.recentRepos.length > 0}
            <div class="mt-8 w-full text-left">
              <div class="gp-label mb-3">Recent repositories</div>
              <div class="space-y-2">
                {#each $workspace.recentRepos as repo (repo.path)}
                  <button
                    type="button"
                    onclick={() => void openRepository(repo.path)}
                    class="w-full px-3.5 py-2.5 rounded-xl bg-surface/70 hover:bg-surfaceHover border border-edge hover:border-accent/60 flex items-center justify-between gap-3 text-left transition-colors group"
                  >
                    <div class="flex items-center gap-3 min-w-0">
                      <FolderOpen size={15} class="text-textMuted group-hover:text-accent shrink-0 transition-colors" />
                      <div class="min-w-0">
                        <div class="text-xs font-medium text-textPrimary truncate">{repo.name}</div>
                        <div class="text-micro text-textMuted font-mono truncate">{repo.path}</div>
                      </div>
                    </div>
                    <span class="text-micro text-textMuted shrink-0">{repo.branch}</span>
                  </button>
                {/each}
              </div>
            </div>
          {/if}
        </section>

        <div class="md:col-span-6 w-full">
          <LazyMount load={loadWorkspacePresetPicker} name="the workspace preset picker" />
        </div>
      </div>
    </main>
  {:else if $workspace.agents}
    <main class="flex-1 p-8 max-w-3xl mx-auto w-full space-y-4" data-testid="agents-surface">
      <h2 class="text-lg font-semibold text-textPrimary">Agents</h2>
      <p class="text-xs text-textMuted">No agent work yet.</p>
      <InlineToolSetupPanel tool="manvi" />
    </main>
  {:else if $workspace.view === "code"}
    <main class="flex-1 p-8 max-w-3xl mx-auto w-full space-y-4" data-testid="code-map-surface">
      <h2 class="text-lg font-semibold text-textPrimary">Code → Map</h2>
      <InlineToolSetupPanel tool="devmap" />
    </main>
  {:else}
    <main class="flex-1 p-8 max-w-3xl mx-auto w-full space-y-2" data-testid="repo-surface">
      <h2 class="text-lg font-semibold text-textPrimary">
        {$workspace.tasks ? "Tasks" : $workspace.fleet ? "Fleet" : VIEW_REGISTRY[$workspace.view].label}
      </h2>
      <p class="text-xs text-textMuted">
        {$workspace.path ? `Opened ${$workspace.path}. Zero floating corner cards or coach marks.` : "Workspace view."}
      </p>
    </main>
  {/if}

  <ShortcutsModal bind:isOpen={shortcutsOpen} onClose={() => (shortcutsOpen = false)} />
</div>
