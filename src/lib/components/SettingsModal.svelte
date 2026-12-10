<script lang="ts">
  import { tick, untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import { themeStore, type ThemePreference } from "../stores/themeStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import LazyMount from "./LazyMount.svelte";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { LAYERS } from "../ui/layers";
  import {
    Settings,
    ShieldCheck,
    Palette,
    PanelsTopLeft,
    Eye,
    FileCode,
    RotateCcw,
    Search,
    X,
    SquareTerminal,
    EyeOff,
    Zap,
  } from "@lucide/svelte";
  import { askConfirm } from "../stores/modalStore";
  import { productTour } from "../tools/productTour";
  import {
    SETTINGS_SECTIONS,
    defaultSubTabFor,
    getSettingsSection,
    isSubTabOf,
    resolveSettingsTarget,
    type SettingsSectionId,
    type SettingsSubTabId,
  } from "../ui/settingsSections";
  import {
    matchSettings,
    unsupportedSettingIds,
    SECTION_RESET_FIELDS,
    isSectionModified,
    isSubTabModified,
  } from "../ui/settingsCatalog";
  import {
    sectionTooltip,
    visibleGroups,
  } from "../ui/settingsGroups";
  import { hostPlatform } from "../stores/platformStore";
  import { escapeClearsSearch, isDialogEscape } from "../keyboard/dialogEscape";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import AppearanceSettings from "./AppearanceSettings.svelte";
  import WorkspaceSettingsPanel from "./settings/WorkspaceSettingsPanel.svelte";
  import CodeSettingsPanel from "./settings/CodeSettingsPanel.svelte";
  import AgentsSettingsPanel from "./settings/AgentsSettingsPanel.svelte";
  import SystemSettingsPanel from "./settings/SystemSettingsPanel.svelte";
  import {
    MANVI_FOCUS_TARGETS,
    manviFocusRequest,
    manviSectionId,
    takeManviFocusFor,
    type ManviFocusId,
  } from "../ui/manviFocus";

  const loadTerminalSection = () => import("./settings/TerminalSettingsSection.svelte");
  const loadWorkspaceImporter = () => import("./settings/WorkspaceImportModal.svelte");

  let workspaceImporterOpen = $state(false);
  let workspaceImporterMounted = $state(false);
  $effect(() => {
    if (workspaceImporterOpen) workspaceImporterMounted = true;
  });

  let {
    isOpen = false,
    requestedSection = null,
    requestedSubTab = null,
    onClose,
  }: {
    isOpen?: boolean;
    requestedSection?: SettingsSectionId | string | null;
    requestedSubTab?: SettingsSubTabId | string | null;
    onClose?: () => void;
  } = $props();

  let activeSection = $state<SettingsSectionId>("appearance");
  let activeSubTab = $state<SettingsSubTabId>("theme");
  let requestedDisclosures = $state<ReadonlySet<string>>(new Set());

  function selectSection(
    section: SettingsSectionId,
    subTab?: SettingsSubTabId,
    disclosure?: string,
  ) {
    activeSection = section;
    activeSubTab =
      subTab && isSubTabOf(section, subTab) ? subTab : defaultSubTabFor(section);
    requestedDisclosures = disclosure ? new Set([disclosure]) : new Set();
  }

  $effect(() => {
    const onOpenSettings = (event: Event) => {
      const detail = (
        event as CustomEvent<{ section?: unknown; subTab?: unknown; disclosure?: unknown }>
      ).detail;
      const target = resolveSettingsTarget(detail?.section, detail?.subTab);
      if (!target) return;
      const disclosure =
        typeof detail?.disclosure === "string" ? detail.disclosure : target.disclosure;
      query = "";
      selectSection(target.section, target.subTab, disclosure);
    };
    window.addEventListener("waylode:open-settings", onOpenSettings);
    return () => window.removeEventListener("waylode:open-settings", onOpenSettings);
  });

  $effect(() => {
    if (isOpen && requestedSection) {
      const target = resolveSettingsTarget(requestedSection, requestedSubTab);
      if (target) {
        untrack(() => {
          query = "";
          selectSection(target.section, target.subTab, target.disclosure);
        });
      }
    }
  });

  let themePreference = $state<ThemePreference>(themeStore.preference());

  /**
   * Settings is the only entry point to the tour, so it has to get out of the
   * way first: the guide sits at LAYERS.TOUR, deliberately below this dialog,
   * and its live steps point at header controls this modal covers.
   */
  function replayWalkthrough() {
    onClose?.();
    productTour.open();
  }

  /**
   * The wizard is its own dialog and Settings would paint over it (and hold
   * focus in a hidden dialog), so Settings gets out of the way first, the same
   * as `replayWalkthrough`.
   */
  function runToolsSetup() {
    onClose?.();
    window.dispatchEvent(new CustomEvent("gitpulse:setup-tools"));
  }

  /** Tells the reader the click did something; cleared when Settings closes. */
  let tipsStatus = $state("");
  function resetTips() {
    interfaceStore.resetCoachMarks();
    tipsStatus = "Tips restored";
  }
  $effect(() => {
    if (!isOpen) tipsStatus = "";
  });

  function setTheme(preference: ThemePreference) {
    themePreference = preference;
    themeStore.setPreference(preference);
  }

  // --- filter ------------------------------------------------------------
  let query = $state("");
  let modifiedOnly = $state(false);
  let peekPreview = $state(false);
  let railEl = $state<HTMLElement>();
  let subTabEl = $state<HTMLElement>();
  let bodyEl = $state<HTMLElement>();
  let searchInputEl = $state<HTMLInputElement>();

  const unsupported = $derived(
    unsupportedSettingIds({
      dockHiding: $hostPlatform.dock_hiding,
      appleIntelligence: $hostPlatform.os === "macos",
      macos: $hostPlatform.os === "macos",
      nativeMaterial: $hostPlatform.native_material,
      liquidGlass: $hostPlatform.liquid_glass,
      highRefresh: $hostPlatform.high_refresh,
    }),
  );
  const filter = $derived(matchSettings(query, unsupported));
  const matchedSettings = $derived(new Set(filter.settings));
  const railSections = $derived(
    SETTINGS_SECTIONS.filter(
      (entry) =>
        filter.sections.includes(entry.id) &&
        (!modifiedOnly || isSectionModified(entry.id, $interfaceStore)),
    ),
  );
  const noMatches = $derived((!filter.all || modifiedOnly) && railSections.length === 0);

  /** Whether one control survives the filter; `data-setting` ids match the catalog. */
  const shown = (id: string): boolean =>
    !unsupported.has(id) && (filter.all || matchedSettings.has(id));

  const groupsBySection = $derived(
    new Map(SETTINGS_SECTIONS.map((entry) => [entry.id, visibleGroups(entry.id, shown)])),
  );

  const activeSectionDef = $derived(getSettingsSection(activeSection));
  const visibleSubTabs = $derived.by(() => {
    if (noMatches) return [];
    const matching = new Set(filter.subTabsBySection.get(activeSection) ?? []);
    return activeSectionDef.subTabs.filter(
      (tab) =>
        (filter.all || matching.has(tab.id)) &&
        (!modifiedOnly || isSubTabModified(activeSection, tab.id, $interfaceStore)),
    );
  });

  const expandedDisclosures = $derived.by<ReadonlySet<string>>(() => {
    if (requestedDisclosures.size === 0) return filter.expandedDisclosures;
    const merged = new Set<string>(filter.expandedDisclosures);
    for (const id of requestedDisclosures) merged.add(id);
    return merged;
  });

  // A filter that leaves the open panel behind would show an empty pane and
  // read as "no results" while results sit one category away.
  $effect(() => {
    if (railSections.length === 0) return;
    if (!railSections.some((entry) => entry.id === activeSection)) {
      untrack(() => {
        const nextSection = railSections[0].id;
        activeSection = nextSection;
        const matchingTabs = filter.subTabsBySection.get(nextSection);
        activeSubTab = matchingTabs?.[0] ?? defaultSubTabFor(nextSection);
      });
    }
  });

  // Keep the active sub-tab valid for the active domain and current filter.
  $effect(() => {
    if (visibleSubTabs.length === 0) return;
    if (!visibleSubTabs.some((tab) => tab.id === activeSubTab)) {
      untrack(() => {
        activeSubTab = visibleSubTabs[0].id;
      });
    }
  });

  // Reset scroll position when switching domains or sub-tabs.
  $effect(() => {
    void activeSection;
    void activeSubTab;
    if (bodyEl) bodyEl.scrollTop = 0;
  });

  // --- Manvi deep links ----------------------------------------------------
  let flashTimer: number | null = null;
  let flashed: HTMLElement | null = null;
  let realignTimers: number[] = [];
  const REALIGN_DELAYS_MS = [0, 250];
  const REALIGN_EVENTS = ["wheel", "touchstart", "keydown"] as const;

  function clearFlash() {
    if (flashTimer !== null) {
      window.clearTimeout(flashTimer);
      flashTimer = null;
    }
    flashed?.classList.remove("gp-focus-flash");
    flashed = null;
  }

  function clearRealign() {
    for (const timer of realignTimers) window.clearTimeout(timer);
    realignTimers = [];
    for (const event of REALIGN_EVENTS) window.removeEventListener(event, clearRealign);
  }

  function keepAligned(card: HTMLElement) {
    clearRealign();
    for (const delay of REALIGN_DELAYS_MS) {
      realignTimers.push(window.setTimeout(() => card.scrollIntoView({ block: "start" }), delay));
    }
    for (const event of REALIGN_EVENTS) {
      window.addEventListener(event, clearRealign, { once: true, passive: true });
    }
  }

  function revealCard(card: HTMLElement) {
    card.scrollIntoView({ block: "start" });
    keepAligned(card);
    card.focus({ preventScroll: true });
    clearFlash();
    card.classList.add("gp-focus-flash");
    flashed = card;
    flashTimer = window.setTimeout(clearFlash, 1600);
  }

  async function revealManviFocus(id: ManviFocusId) {
    const destination = MANVI_FOCUS_TARGETS[id].destination;
    if (destination.kind !== "settings") return;
    query = "";
    selectSection(destination.section, destination.subTab);
    await tick();
    const card = document.getElementById(manviSectionId(id));
    if (card) revealCard(card);
  }

  $effect(() => {
    if ($manviFocusRequest === null || !isOpen) return;
    const id = takeManviFocusFor("settings");
    if (id) void revealManviFocus(id);
  });

  $effect(() => {
    if (!isOpen) {
      clearFlash();
      clearRealign();
      requestedDisclosures = new Set();
    }
  });
  $effect(() => () => {
    clearFlash();
    clearRealign();
  });

  $effect(() => {
    if (!isOpen) query = "";
  });

  $effect(() => {
    if (isOpen) themePreference = themeStore.preference();
  });

  const storedThemePreference = themeStore.preferenceState;
  $effect(() => {
    themePreference = $storedThemePreference;
  });

  function onRailKeydown(event: KeyboardEvent) {
    const keys = ["ArrowDown", "ArrowUp", "Home", "End"];
    if (!keys.includes(event.key)) return;
    const index = railSections.findIndex((entry) => entry.id === activeSection);
    if (index < 0) return;
    const last = railSections.length - 1;
    const next =
      event.key === "ArrowDown"
        ? index === last
          ? 0
          : index + 1
        : event.key === "ArrowUp"
          ? index === 0
            ? last
            : index - 1
          : event.key === "Home"
            ? 0
            : last;
    event.preventDefault();
    selectSection(railSections[next].id);
    railEl?.querySelector<HTMLElement>(`#settings-tab-${railSections[next].id}`)?.focus();
  }

  function onSubTabKeydown(event: KeyboardEvent) {
    const keys = ["ArrowRight", "ArrowLeft", "Home", "End"];
    if (!keys.includes(event.key)) return;
    const index = visibleSubTabs.findIndex((tab) => tab.id === activeSubTab);
    if (index < 0) return;
    const last = visibleSubTabs.length - 1;
    const next =
      event.key === "ArrowRight"
        ? index === last
          ? 0
          : index + 1
        : event.key === "ArrowLeft"
          ? index === 0
            ? last
            : index - 1
          : event.key === "Home"
            ? 0
            : last;
    event.preventDefault();
    activeSubTab = visibleSubTabs[next].id;
    subTabEl
      ?.querySelector<HTMLElement>(`#settings-subtab-${activeSection}-${visibleSubTabs[next].id}`)
      ?.focus();
  }

  async function restoreDefaults() {
    const confirmed = await askConfirm({
      title: "Restore default settings?",
      message:
        "Appearance (theme, colors, type, shape, material, motion, density, timestamps), layout, view visibility, graph, diff and analysis preferences all go back to their defaults. Repositories, tabs and history are untouched.",
      confirmLabel: "Restore defaults",
    });
    if (!confirmed) return;
    interfaceStore.restoreUserDefaults();
    setTheme("system");
  }

  const SECTION_ICONS: Record<SettingsSectionId, typeof Settings> = {
    appearance: Palette,
    workspace: PanelsTopLeft,
    code: FileCode,
    terminal: SquareTerminal,
    agents: Zap,
    system: ShieldCheck,
  };
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="settings-modal-title"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && onClose?.()}
    onkeydown={(e) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        searchInputEl?.focus();
        searchInputEl?.select();
        return;
      }
      return isDialogEscape(e) && onClose?.();
    }}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim {peekPreview ? 'bg-black/5' : 'bg-black/40'} flex items-center justify-center p-4 select-none gp-gpu transition-colors"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-5xl h-184 max-h-[calc(100vh-2rem)] min-h-0 gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu transition-opacity {peekPreview ? 'opacity-25 hover:opacity-95' : ''}"
    >
      <div class="px-6 pt-5 pb-4 flex items-center justify-between gap-4 shrink-0">
        <div
          id="settings-modal-title"
          class="flex items-center gap-2.5 text-base font-semibold text-textPrimary shrink-0"
        >
          <Settings size={18} class="text-accent" />
          <span>Settings</span>
        </div>

        <div class="flex items-center gap-2 flex-1 justify-end min-w-0">
          <div class="relative min-w-0 flex-1 max-w-64">
            <Search
              size={13}
              class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted"
            />
            <input
              bind:this={searchInputEl}
              type="search"
              bind:value={query}
              onkeydown={(e) => {
                if (escapeClearsSearch(e, query)) {
                  e.preventDefault();
                  e.stopPropagation();
                  query = "";
                }
              }}
              placeholder={`Search settings ${shortcutTextLabel("(⌘F)", $hostPlatform.os)}`}
              aria-label="Search settings"
              class="w-full rounded-lg border border-edge bg-surfaceHover/40 py-1.5 pl-8 pr-7 text-xs text-textPrimary placeholder:text-textMuted focus:border-(--field-focus-edge) focus:outline-hidden"
            />
            {#if query}
              <button
                type="button"
                onclick={() => (query = "")}
                aria-label="Clear settings search"
                class="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-textMuted hover:text-textPrimary"
              >
                <X size={12} />
              </button>
            {/if}
          </div>
          <button
            type="button"
            class="gp-btn {modifiedOnly ? 'border-accent text-accent' : ''}"
            data-size="sm"
            aria-pressed={modifiedOnly}
            title="Show only sections modified from defaults"
            onclick={() => (modifiedOnly = !modifiedOnly)}
          >
            Modified
          </button>
          <button
            type="button"
            class="gp-icon-btn {peekPreview ? 'text-accent' : ''}"
            data-size="sm"
            aria-pressed={peekPreview}
            title="Peek workspace & wallpaper behind Settings"
            onclick={() => (peekPreview = !peekPreview)}
          >
            {#if peekPreview}<EyeOff size={14} />{:else}<Eye size={14} />{/if}
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Close settings"
            onclick={onClose}
          >
            <X size={15} />
          </button>
        </div>
      </div>

      <!-- 6-domain rail + horizontal sub-tab bar + scrolling panel -->
      <div class="flex flex-1 min-h-0">
        <div
          bind:this={railEl}
          role="tablist"
          aria-label="Settings sections"
          aria-orientation="vertical"
          class="w-52 shrink-0 overflow-y-auto bg-surfaceHover/30 px-3 py-3 flex flex-col gap-0.5"
        >
          {#each railSections as entry (entry.id)}
            {@const Icon = SECTION_ICONS[entry.id]}
            {@const active = activeSection === entry.id}
            {@const modified = isSectionModified(entry.id, $interfaceStore)}
            <button
              type="button"
              role="tab"
              id="settings-tab-{entry.id}"
              aria-selected={active}
              aria-controls="settings-panel-{entry.id}"
              tabindex={active ? 0 : -1}
              onclick={() => selectSection(entry.id)}
              onkeydown={onRailKeydown}
              title={sectionTooltip(entry.label, groupsBySection.get(entry.id) ?? [])}
              class="w-full flex items-center gap-2.5 rounded-lg px-3 py-2 text-left text-xs transition-colors {active
                ? 'bg-surface text-accent font-semibold shadow-xs'
                : 'text-textMuted hover:text-textPrimary hover:bg-surface/60'}"
            >
              <Icon size={14} class="shrink-0" />
              <span class="truncate flex-1">{entry.label}</span>
              {#if modified}
                <span class="w-1.5 h-1.5 rounded-full bg-accent shrink-0" title="Modified from default"></span>
              {/if}
            </button>
          {/each}
          {#if noMatches}
            <p class="px-3 py-2 text-micro text-textMuted">
              No setting matches that.
            </p>
          {/if}
        </div>

        <div class="flex min-h-0 min-w-0 flex-1 flex-col">
          {#if !noMatches && activeSectionDef.subTabs.length > 1 && visibleSubTabs.length > 0}
            <div
              bind:this={subTabEl}
              role="tablist"
              aria-label="{activeSectionDef.label} sections"
              aria-orientation="horizontal"
              data-settings-subtabs={activeSection}
              class="shrink-0 px-8 pt-2 bg-surfaceHover/15 flex items-center gap-5 overflow-x-auto"
            >
              {#each visibleSubTabs as tab (tab.id)}
                {@const selected = activeSubTab === tab.id}
                {@const subModified = isSubTabModified(activeSection, tab.id, $interfaceStore)}
                <button
                  type="button"
                  role="tab"
                  id="settings-subtab-{activeSection}-{tab.id}"
                  aria-selected={selected}
                  tabindex={selected ? 0 : -1}
                  onclick={() => (activeSubTab = tab.id)}
                  onkeydown={onSubTabKeydown}
                  class="relative shrink-0 pb-2.5 pt-1.5 text-xs transition-colors flex items-center gap-1.5 cursor-pointer {selected
                    ? 'text-accent font-medium'
                    : 'text-textMuted hover:text-textPrimary'}"
                >
                  <span>{tab.label}</span>
                  {#if subModified}
                    <span class="w-1.5 h-1.5 rounded-full bg-accent shrink-0" title="Modified from default"></span>
                  {/if}
                  {#if selected}
                    <span aria-hidden="true" class="absolute inset-x-0 bottom-0 h-0.5 rounded-full bg-accent"></span>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}

          <div
            bind:this={bodyEl}
            class="min-h-0 flex-1 overflow-y-auto min-w-0 px-8 pt-6 pb-8 scroll-py-8"
            data-dialog-body
            use:scrollEdgeFade
          >
            {#if noMatches}
              <p class="text-textMuted text-meta" role="status">
                {#if query}
                  Nothing on this page matches <span class="text-textPrimary">“{query}”</span>.
                  Try a shorter term, or clear the search to see every category again.
                {:else}
                  No settings have been modified from their defaults.
                {/if}
              </p>
            {/if}
            {#each SETTINGS_SECTIONS as entry (entry.id)}
              {@const currentTab =
                entry.subTabs.find((tab) => tab.id === activeSubTab) ?? entry.subTabs[0]}
              <div
                id="settings-panel-{entry.id}"
                role="tabpanel"
                aria-labelledby="settings-tab-{entry.id}"
                hidden={noMatches || activeSection !== entry.id}
              >
                <div class="flex items-start justify-between gap-4 mb-6">
                  <div>
                    <h2 class="gp-surface-title">
                      {entry.subTabs.length > 1 ? currentTab.label : entry.label}
                    </h2>
                    <p class="text-textMuted text-xs mt-1">
                      {entry.subTabs.length > 1 ? currentTab.summary : entry.summary}
                    </p>
                  </div>
                  {#if SECTION_RESET_FIELDS[entry.id] && isSectionModified(entry.id, $interfaceStore)}
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      onclick={() => interfaceStore.resetSection(SECTION_RESET_FIELDS[entry.id]!)}
                    >
                      <RotateCcw size={11} />
                      <span>Reset section</span>
                    </button>
                  {/if}
                </div>

                {#if entry.id === "appearance"}
                  <AppearanceSettings
                    {shown}
                    filtering={!filter.all}
                    activeSubTab={activeSection === "appearance" ? activeSubTab : "theme"}
                    {themePreference}
                    onTheme={setTheme}
                    {tipsStatus}
                    onResetTips={resetTips}
                    onReplayTour={replayWalkthrough}
                  />
                {:else if entry.id === "workspace"}
                  <WorkspaceSettingsPanel
                    active={isOpen && activeSection === "workspace"}
                    activeSubTab={activeSection === "workspace" ? activeSubTab : "layout"}
                    {shown}
                    {expandedDisclosures}
                  />
                {:else if entry.id === "code"}
                  <CodeSettingsPanel
                    active={isOpen && activeSection === "code"}
                    activeSubTab={activeSection === "code" ? activeSubTab : "graph"}
                    {shown}
                  />
                {:else if entry.id === "terminal"}
                  <div class="flex flex-col gap-4">
                    <div data-setting="terminal-dock" hidden={!shown("terminal-dock")}>
                      {#if isOpen && activeSection === "terminal"}
                        <LazyMount load={loadTerminalSection} name="Terminal settings" props={{ part: "dock" }} />
                      {/if}
                    </div>
                    <div data-setting="terminal-type" hidden={!shown("terminal-type")}>
                      {#if isOpen && activeSection === "terminal"}
                        <LazyMount load={loadTerminalSection} name="Terminal settings" props={{ part: "type" }} />
                      {/if}
                    </div>
                    <div data-setting="terminal-input" hidden={!shown("terminal-input")}>
                      {#if isOpen && activeSection === "terminal"}
                        <LazyMount load={loadTerminalSection} name="Terminal settings" props={{ part: "input" }} />
                      {/if}
                    </div>
                  </div>
                {:else if entry.id === "agents"}
                  <AgentsSettingsPanel
                    {isOpen}
                    active={isOpen && activeSection === "agents"}
                    activeSubTab={activeSection === "agents" ? activeSubTab : "defaults"}
                    {shown}
                    {expandedDisclosures}
                    {onClose}
                    onRunToolsSetup={runToolsSetup}
                  />
                {:else if entry.id === "system"}
                  <SystemSettingsPanel
                    active={isOpen && activeSection === "system"}
                    activeSubTab={activeSection === "system" ? activeSubTab : "diagnostics"}
                    {shown}
                    filtering={!filter.all}
                    {expandedDisclosures}
                    onOpenWorkspaceImporter={() => (workspaceImporterOpen = true)}
                  />
                {/if}
              </div>
            {/each}
          </div>
        </div>
      </div>

      <div
        class="px-6 py-3.5 bg-surfaceHover/30 flex items-center justify-between gap-2 shrink-0"
      >
        <button
          type="button"
          onclick={restoreDefaults}
          class="gp-btn flex items-center gap-1.5"
          data-size="sm"
          title="Restore every setting on this page to its default"
        >
          <RotateCcw size={11} />
          <span>Restore defaults</span>
        </button>
        <button onclick={onClose} class="gp-btn" data-size="sm">Done</button>
      </div>
    </div>
  </div>
  {#if workspaceImporterMounted}
    <LazyMount
      load={loadWorkspaceImporter}
      name="Workspace Importer"
      props={{ isOpen: workspaceImporterOpen, onClose: () => (workspaceImporterOpen = false) }}
    />
  {/if}
{/if}
