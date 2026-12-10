<script lang="ts">
  import {
    Activity,
    Bot,
    LayoutGrid,
    ListChecks,
    PanelLeftClose,
    PanelLeftOpen,
  } from "@lucide/svelte";
  import { maviStore } from "../mavi/store.svelte";
  import { repoStore } from "../stores/repoStore";
  import { harnessStore } from "../stores/harnessStore";
  import { interfaceStore, type GlobalSurface } from "../stores/interfaceStore";
  import { featureStore } from "../features/featureStore";
  import { surfaceDisabled } from "../features/clamp";
  import type { GlobalSurfaceName } from "../features/catalog";
  import { terminalSessions } from "../terminal/sessionRegistry";
  import { agentDirectories } from "../agents/cwd";
  import { liveAgentCount, plural } from "../agents/plane";
  import { taskChrome } from "../workbench/taskTabs";
  import { activeSectionFor, VIEW_PANE_ID } from "../views/viewRegistry";
  import { destinationGuide, tipGuideDescId, tipGuideKey } from "../views/viewGuide";
  import type { ViewTab } from "../repos/persist";
  import { formatViewTabLabel } from "../views/viewNav";
  import { visibleSectionsFor, visibleViewNav } from "../views/viewVisibility";
  import { sectionIcon, VIEW_ICONS } from "../views/viewIcons";
  import { sectionAttention, viewAttention, type AttentionContext } from "../views/viewAttention";
  import { handleTablistKeydown, tabProps } from "../dom/tablist";

  /**
   * Collapsible left navigation rail.
   *
   * Replaces the horizontal header view/section tabs and inline global surface
   * tabs with a single always-visible vertical hierarchy:
   *   1. Workspace: Fleet, Agents, Tasks, Host Diagnostics
   *   2. Repository: Work, Mavi, Code, History, Insights + nested labeled sections
   *
   * Expanded width stays at 212px (<= 220px) with every destination labeled
   * inline (no hover flyouts, no 1100px icon-only collapse). Collapsed mode is
   * 56px icon-only with full keyboard focus and accessible labels, persisted in
   * `interfaceStore.navRailCollapsed`.
   */

  let { conflictedCount = 0 }: { conflictedCount?: number } = $props();

  const collapsed = $derived($interfaceStore.navRailCollapsed);
  const globalSurface = $derived($interfaceStore.globalSurface);
  const onRepository = $derived(globalSurface === "repository");
  const hasRepository = $derived(Boolean($repoStore.currentPath));
  const activeTab = $derived($repoStore.activeTab);

  const liveAgents = $derived(liveAgentCount($terminalSessions, $agentDirectories));
  const openTasks = $derived($taskChrome.openTabs);

  interface WorkspaceNavItem {
    readonly id: GlobalSurfaceName;
    readonly label: string;
    readonly title: string;
    readonly icon: typeof LayoutGrid;
    readonly count?: number;
    readonly countLabel?: string;
    readonly tour: string;
  }

  const workspaceItems = $derived.by<WorkspaceNavItem[]>(() => {
    const items: WorkspaceNavItem[] = [
      {
        id: "fleet",
        label: "Fleet",
        title: "Fleet — every open repository at a glance: changes, sync, worktrees, agents and health.",
        icon: LayoutGrid,
        tour: "fleet",
      },
      {
        id: "agents",
        label: "Agents",
        title: "Agents — checkouts on disk, processes this window started, and runs that need you.",
        icon: Bot,
        count: liveAgents,
        countLabel: liveAgents > 0 ? `${plural(liveAgents, "live agent terminal", "live agent terminals")} running` : undefined,
        tour: "agents",
      },
      {
        id: "tasks",
        label: "Tasks",
        title: "Tasks — global, workspace and repository Kanban boards.",
        icon: ListChecks,
        count: openTasks,
        countLabel: openTasks > 0 ? `${openTasks} open ${openTasks === 1 ? "task" : "tasks"}` : undefined,
        tour: "tasks",
      },
      {
        id: "diagnostics",
        label: "Host Diagnostics",
        title: "Host Diagnostics — machine-wide memory pressure, load relief, and terminal incidents.",
        icon: Activity,
        tour: "diagnostics",
      },
    ];
    return items.filter(
      (item) =>
        !surfaceDisabled(item.id, $featureStore.disabled) &&
        (globalSurface === item.id || !$interfaceStore.hiddenSurfaces.includes(item.id)),
    );
  });

  function enabledSections(view: ViewTab) {
    return visibleSectionsFor(
      view,
      $interfaceStore.hiddenSections,
      { activeSection: activeSectionFor(view, $repoStore.viewSections), conflictedCount },
      $featureStore.disabled,
    );
  }

  const navItems = $derived(
    visibleViewNav(
      $interfaceStore.hiddenViews,
      { activeTab, conflictedCount, viewOrder: $interfaceStore.viewOrder },
      undefined,
      $featureStore.disabled,
    ),
  );

  const maviCounts = $derived(maviStore.attention());
  const attention: AttentionContext = $derived({
    conflictedCount,
    verdictStatus: $harnessStore.lastVerdict?.status ?? null,
    maviNeedsYou: maviCounts.needsYou,
    maviFailed: maviCounts.failed,
  });

  function selectSurface(surface: GlobalSurface) {
    interfaceStore.setGlobalSurface(surface);
  }

  function selectView(tab: ViewTab, section?: string) {
    interfaceStore.setGlobalSurface("repository");
    repoStore.setActiveTab(tab, section);
  }

  function onSectionTablistKeydown(
    event: KeyboardEvent,
    viewId: ViewTab,
    sections: readonly { id: string }[],
    currentSectionId: string,
  ) {
    const currentIndex = Math.max(
      0,
      sections.findIndex((s) => s.id === currentSectionId),
    );
    const key =
      event.key === "ArrowDown"
        ? "ArrowRight"
        : event.key === "ArrowUp"
          ? "ArrowLeft"
          : event.key;
    const next = handleTablistKeydown(key, currentIndex, sections.length);
    if (next === null) return;
    event.preventDefault();
    const target = sections[next];
    if (!target) return;
    selectView(viewId, target.id);
    const list = event.currentTarget as HTMLElement | null;
    const buttons = list?.querySelectorAll<HTMLButtonElement>('[role="tab"]');
    buttons?.[next]?.focus();
  }
</script>

<aside
  aria-label="Primary navigation"
  data-nav-rail
  data-collapsed={collapsed ? "true" : "false"}
  data-waylode-moddable="true"
  data-waylode-region="nav-rail"
  class="shrink-0 flex flex-col bg-surface/70 select-none overflow-hidden {collapsed ? 'w-[56px]' : 'w-[212px]'}"
>
  <div class="sr-only">
    {#each navItems as item (item.id)}
      {@const guide = destinationGuide(tipGuideKey(item.id))}
      {#if guide}
        <span id={tipGuideDescId(tipGuideKey(item.id))}>{guide.summary}</span>
      {/if}
      {#each enabledSections(item.id) as section (section.id)}
        {@const sectionGuide = destinationGuide(tipGuideKey(item.id, section.id))}
        {#if sectionGuide}
          <span id={tipGuideDescId(tipGuideKey(item.id, section.id))}>{sectionGuide.summary}</span>
        {/if}
      {/each}
    {/each}
  </div>

  <nav aria-label="Workspace and repository navigation" class="flex-1 min-h-0 overflow-y-auto overflow-x-hidden py-2 px-1.5 space-y-3">
    <!-- Group 1: Workspace surfaces -->
    <div role="group" aria-label="Workspace" data-nav-group="workspace" class="space-y-0.5">
      {#if !collapsed}
        <div class="gp-label px-2 pb-1">
          Workspace
        </div>
      {/if}
      {#each workspaceItems as item (item.id)}
        {@const active = globalSurface === item.id}
        {@const Icon = item.icon}
        <button
          type="button"
          data-nav-surface={item.id}
          data-active={active ? "true" : "false"}
          data-tour={item.tour}
          aria-current={active ? "page" : undefined}
          aria-label={item.countLabel ? `${item.label} (${item.countLabel})` : item.label}
          title={item.title}
          onclick={() => selectSurface(item.id)}
          class="group relative flex w-full items-center rounded-lg text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {collapsed
            ? 'h-9 justify-center px-0'
            : 'h-7 gap-2 px-2'} {active
            ? 'bg-accent/15 text-textPrimary font-medium'
            : 'text-textSecondary hover:bg-surfaceHover hover:text-textPrimary'}"
        >
          <Icon size={14} class="shrink-0 {active ? 'text-accent' : 'text-textMuted group-hover:text-textPrimary'}" aria-hidden="true" />
          {#if !collapsed}
            <span class="min-w-0 flex-1 truncate text-left">{item.label}</span>
            {#if item.count && item.count > 0}
              <span
                class="shrink-0 rounded-full bg-surfaceHover px-1.5 py-0.2 text-micro font-mono tabular-nums text-textMuted"
                aria-hidden="true"
              >{item.count}</span>
            {/if}
          {:else if item.count && item.count > 0}
            <span
              class="absolute top-1 right-1.5 min-w-[14px] h-[14px] px-0.5 rounded-full bg-accent text-micro leading-[14px] font-mono font-semibold text-white text-center"
              aria-hidden="true"
            >{item.count > 99 ? "99+" : item.count}</span>
          {/if}
        </button>
      {/each}
    </div>

    <!-- Group 2: Repository views & nested sections -->
    <div
      role="group"
      aria-label="Repository"
      data-nav-group="repository"
      data-repo-open={hasRepository ? "true" : "false"}
      data-tour="views"
      class="space-y-1 pt-1"
    >
      {#if !collapsed}
        <div class="gp-label px-2 pb-0.5">
          Repository
        </div>
      {/if}
      {#each navItems as item (item.id)}
        {@const viewActive = onRepository && activeTab === item.id}
        {@const guideKey = tipGuideKey(item.id)}
        {@const guide = destinationGuide(guideKey)}
        {@const Icon = VIEW_ICONS[item.id]}
        {@const sections = enabledSections(item.id)}
        {@const currentSection = activeSectionFor(item.id, $repoStore.viewSections)}
        {@const flag = viewActive ? null : viewAttention(item.id, sections.map((s) => s.id), attention)}
        {@const conflictWarn = item.id === "work" && conflictedCount > 0}
        <div data-view-group={item.id} data-active={viewActive ? "true" : "false"} class="space-y-0.5">
          <button
            type="button"
            data-view-button={item.id}
            data-active-view={viewActive ? "true" : "false"}
            data-active={viewActive ? "true" : "false"}
            data-tip-guide={guideKey}
            aria-current={viewActive ? "page" : undefined}
            aria-controls={viewActive ? VIEW_PANE_ID : undefined}
            aria-describedby={guide ? tipGuideDescId(guideKey) : undefined}
            aria-label={flag ? `${formatViewTabLabel(item, conflictedCount)} — ${flag.reason}` : formatViewTabLabel(item, conflictedCount)}
            title={guide?.summary ?? item.label}
            onclick={() => selectView(item.id)}
            class="group relative flex w-full items-center rounded-lg text-xs transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {collapsed
              ? 'h-9 justify-center px-0'
              : 'h-7 gap-2 px-2'} {viewActive
              ? 'bg-accent/15 text-textPrimary font-medium'
              : 'text-textSecondary hover:bg-surfaceHover hover:text-textPrimary'} {conflictWarn && viewActive ? 'text-warn!' : ''}"
          >
            <Icon size={14} class="shrink-0 {viewActive ? (conflictWarn ? 'text-warn' : 'text-accent') : 'text-textMuted group-hover:text-textPrimary'}" aria-hidden="true" />
            {#if !collapsed}
              <span class="min-w-0 flex-1 truncate text-left">{formatViewTabLabel(item, conflictedCount)}</span>
              {#if flag}
                <span
                  class="shrink-0 rounded-full px-1.5 text-micro font-semibold text-white {flag.tone === 'rose' ? 'bg-danger' : 'bg-warn'}"
                  aria-hidden="true"
                >{flag.count ?? "!"}</span>
              {/if}
            {:else if flag}
              <span
                class="absolute top-1.5 right-1.5 h-2 w-2 rounded-full {flag.tone === 'rose' ? 'bg-danger' : 'bg-warn'}"
                aria-hidden="true"
              ></span>
            {/if}
          </button>

          {#if !collapsed && sections.length > 1}
            <div
              role={viewActive ? "tablist" : "group"}
              aria-label="{item.label} sections"
              onkeydown={viewActive ? (e) => onSectionTablistKeydown(e, item.id, sections, currentSection) : undefined}
              class="ml-3.5 pl-2 space-y-0.5"
            >
              {#each sections as section (section.id)}
                {@const sectionActive = viewActive && currentSection === section.id}
                {@const props = viewActive ? tabProps(item.id, section.id, sectionActive) : null}
                {@const SectionIcon = sectionIcon(item.id, section.id)}
                {@const sectionGuideKey = tipGuideKey(item.id, section.id)}
                {@const sectionGuide = destinationGuide(sectionGuideKey)}
                {@const sFlag = sectionAttention(item.id, section.id, attention)}
                <button
                  type="button"
                  role={props?.role}
                  id={props?.id}
                  tabindex={props?.tabindex}
                  aria-selected={props?.["aria-selected"]}
                  aria-controls={props?.["aria-controls"]}
                  aria-current={!props && sectionActive ? "page" : undefined}
                  aria-describedby={sectionGuide ? tipGuideDescId(sectionGuideKey) : undefined}
                  aria-label={sFlag ? `${section.label} — ${sFlag.reason}` : section.label}
                  data-section={section.id}
                  data-view-section="{item.id}:{section.id}"
                  data-active={sectionActive ? "true" : "false"}
                  data-tip-guide={sectionGuideKey}
                  title={sectionGuide?.summary ?? section.label}
                  onclick={() => selectView(item.id, section.id)}
                  class="group flex w-full h-6 items-center gap-1.5 rounded-md px-2 text-meta transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {sectionActive
                    ? 'bg-surfaceHover text-textPrimary font-medium'
                    : 'text-textMuted hover:bg-surfaceHover/70 hover:text-textPrimary'}"
                >
                  <SectionIcon size={12} class="shrink-0 {sectionActive ? 'text-accent' : 'text-textMuted group-hover:text-textPrimary'}" aria-hidden="true" />
                  <span class="min-w-0 flex-1 truncate text-left" data-section-label>{section.label}</span>
                  {#if sFlag}
                    <span
                      class="shrink-0 rounded-full px-1 text-micro font-semibold text-white {sFlag.tone === 'rose' ? 'bg-danger' : 'bg-warn'}"
                      aria-hidden="true"
                    >{sFlag.count ?? "!"}</span>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/each}
    </div>
  </nav>

  <!-- Rail collapse toggle -->
  <div class="shrink-0 p-1.5 pt-2">
    <button
      type="button"
      data-testid="nav-rail-toggle"
      aria-label={collapsed ? "Expand navigation rail" : "Collapse navigation rail"}
      aria-expanded={!collapsed}
      title={collapsed ? "Expand navigation rail" : "Collapse navigation rail"}
      onclick={() => interfaceStore.toggleNavRail()}
      class="flex w-full items-center rounded-lg text-xs text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent {collapsed
        ? 'h-8 justify-center px-0'
        : 'h-7 gap-2 px-2'}"
    >
      {#if collapsed}
        <PanelLeftOpen size={14} class="shrink-0" aria-hidden="true" />
      {:else}
        <PanelLeftClose size={14} class="shrink-0" aria-hidden="true" />
        <span class="truncate">Collapse rail</span>
      {/if}
    </button>
  </div>
</aside>
