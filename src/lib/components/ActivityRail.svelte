<script lang="ts">
  /**
   * Persistent left Activity Rail hosting top-level workspace destinations:
   * Repositories, Agents, Tasks, Fleet, and Settings.
   *
   * Keeps global surfaces cleanly separated from the repository-only tab strip
   * (`RepoTabBar`) at a compact 64px width so repository panes retain at least
   * 1200px on 1280px displays.
   */
  import { Bot, FolderGit2, ListChecks, Server, Settings } from "@lucide/svelte";
  import { interfaceStore, type GlobalSurface } from "../stores/interfaceStore";
  import { featureStore } from "../features/featureStore";
  import { surfaceDisabled } from "../features/clamp";
  import { terminalSessions } from "../terminal/sessionRegistry";
  import { liveAgentCount } from "../agents/plane";
  import { maviStore } from "../mavi/store.svelte";
  import { taskChrome } from "../workbench/taskTabs";
  import { LAYERS } from "../ui/layers";

  let {
    settingsOpen = false,
    onSelectSurface,
    onToggleSettings,
  }: {
    settingsOpen?: boolean;
    onSelectSurface: (surface: GlobalSurface) => void;
    onToggleSettings: () => void;
  } = $props();

  const activeSurface = $derived($interfaceStore.globalSurface);
  const reposActive = $derived(!settingsOpen && activeSurface === "repository");
  const agentsActive = $derived(!settingsOpen && activeSurface === "agents");
  const tasksActive = $derived(!settingsOpen && activeSurface === "tasks");
  const fleetActive = $derived(!settingsOpen && activeSurface === "fleet");

  const showAgents = $derived(!surfaceDisabled("agents", $featureStore.disabled));
  const showTasks = $derived(!surfaceDisabled("tasks", $featureStore.disabled));
  const showFleet = $derived(!surfaceDisabled("fleet", $featureStore.disabled));

  const liveAgentTerminals = $derived(liveAgentCount($terminalSessions));
  const maviAttentionCount = $derived(
    maviStore.records.filter((record) => {
      const status = maviStore.status(record);
      return status === "needs_you" || status === "failed";
    }).length,
  );
  const agentsBadgeCount = $derived(maviAttentionCount > 0 ? maviAttentionCount : liveAgentTerminals);
  const tasksBadgeCount = $derived($taskChrome.openTabs);
</script>

<aside
  aria-label="Activity Rail"
  data-activity-rail
  data-testid="activity-rail"
  class="flex h-full w-16 shrink-0 flex-col items-center justify-between bg-surface py-2.5 select-none"
  style:z-index={LAYERS.STICKY}
>
  <nav aria-label="Primary Activity Navigation" class="flex w-full flex-col items-center gap-1.5 px-1">
    <button
      type="button"
      data-testid="activity-rail-repos"
      data-tour="repos"
      aria-current={reposActive ? "page" : undefined}
      title="Repositories — open repositories and worktrees"
      onclick={() => onSelectSurface("repository")}
      class="group relative flex w-full flex-col items-center justify-center gap-1 rounded-lg py-1.5 transition-colors cursor-pointer {reposActive
        ? 'bg-accent/12 text-accent ring-1 ring-inset ring-accent/25 font-semibold'
        : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary font-medium'}"
    >
      <FolderGit2 size={18} strokeWidth={reposActive ? 2 : 1.75} aria-hidden="true" />
      <span class="text-micro leading-none">Code</span>
    </button>

    {#if showAgents}
      <button
        type="button"
        data-testid="activity-rail-agents"
        data-tour="agents"
        aria-current={agentsActive ? "page" : undefined}
        title="Agents — checkouts, live terminals, and Mavi conversations"
        onclick={() => onSelectSurface("agents")}
        class="group relative flex w-full flex-col items-center justify-center gap-1 rounded-lg py-1.5 transition-colors cursor-pointer {agentsActive
          ? 'bg-accent/12 text-accent ring-1 ring-inset ring-accent/25 font-semibold'
          : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary font-medium'}"
      >
        {#if agentsBadgeCount > 0}
          <span
            data-testid="activity-rail-agents-badge"
            class="absolute right-1.5 top-1 flex h-4 min-w-[16px] items-center justify-center rounded-full px-1 text-micro font-semibold leading-none tabular-nums {maviAttentionCount > 0
              ? 'bg-warn text-background'
              : 'bg-accent text-white'}"
            aria-label="{agentsBadgeCount} {maviAttentionCount > 0 ? 'needing attention' : 'live'}"
          >
            {agentsBadgeCount > 99 ? "99+" : agentsBadgeCount}
          </span>
        {/if}
        <Bot size={18} strokeWidth={agentsActive ? 2 : 1.75} aria-hidden="true" />
        <span class="text-micro leading-none">Agents</span>
      </button>
    {/if}

    {#if showTasks}
      <button
        type="button"
        data-testid="activity-rail-tasks"
        data-tour="tasks"
        aria-current={tasksActive ? "page" : undefined}
        title="Tasks — repository, workspace, and global Kanban boards"
        onclick={() => onSelectSurface("tasks")}
        class="group relative flex w-full flex-col items-center justify-center gap-1 rounded-lg py-1.5 transition-colors cursor-pointer {tasksActive
          ? 'bg-accent/12 text-accent ring-1 ring-inset ring-accent/25 font-semibold'
          : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary font-medium'}"
      >
        {#if tasksBadgeCount > 0}
          <span
            data-testid="activity-rail-tasks-badge"
            class="absolute right-1.5 top-1 flex h-4 min-w-[16px] items-center justify-center rounded-full bg-surfaceHover px-1 text-micro font-semibold leading-none text-textPrimary tabular-nums ring-1 ring-inset ring-edge"
          >
            {tasksBadgeCount > 99 ? "99+" : tasksBadgeCount}
          </span>
        {/if}
        <ListChecks size={18} strokeWidth={tasksActive ? 2 : 1.75} aria-hidden="true" />
        <span class="text-micro leading-none">Tasks</span>
      </button>
    {/if}

    {#if showFleet}
      <button
        type="button"
        data-testid="activity-rail-fleet"
        data-tour="fleet"
        aria-current={fleetActive ? "page" : undefined}
        title="Fleet — every open repository at a glance"
        onclick={() => onSelectSurface("fleet")}
        class="group relative flex w-full flex-col items-center justify-center gap-1 rounded-lg py-1.5 transition-colors cursor-pointer {fleetActive
          ? 'bg-accent/12 text-accent ring-1 ring-inset ring-accent/25 font-semibold'
          : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary font-medium'}"
      >
        <Server size={18} strokeWidth={fleetActive ? 2 : 1.75} aria-hidden="true" />
        <span class="text-micro leading-none">Fleet</span>
      </button>
    {/if}
  </nav>

  <div class="flex w-full flex-col items-center px-1.5">
    <button
      type="button"
      data-testid="activity-rail-settings"
      data-tour="settings"
      aria-current={settingsOpen ? "page" : undefined}
      title="Settings — workspace, git, agents, extensions, and system preferences"
      onclick={onToggleSettings}
      class="group relative flex w-full flex-col items-center justify-center gap-1 rounded-lg py-1.5 transition-colors cursor-pointer {settingsOpen
        ? 'bg-accent/12 text-accent ring-1 ring-inset ring-accent/25 font-semibold'
        : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary font-medium'}"
    >
      <Settings size={18} strokeWidth={settingsOpen ? 2 : 1.75} aria-hidden="true" />
      <span class="text-micro leading-none">Settings</span>
    </button>
  </div>
</aside>
