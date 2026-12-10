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
    EyeOff,
    GitBranch,
    RefreshCw,
    Plug,
    RotateCcw,
    Search,
    X,
    SquareTerminal,
  } from "@lucide/svelte";
  import { askConfirm } from "../stores/modalStore";
  import { productTour } from "../tools/productTour";
  import {
    SETTINGS_SECTIONS,
    resolveSettingsSection,
    type SettingsSectionId,
  } from "../ui/settingsSections";
  import {
    matchSettings,
    unsupportedSettingIds,
    SECTION_RESET_FIELDS,
    isSectionModified,
  } from "../ui/settingsCatalog";
  import {
    groupTooltip,
    sectionTooltip,
    visibleGroups,
    type VisibleGroup,
  } from "../ui/settingsGroups";
  import { hostPlatform } from "../stores/platformStore";
  import { escapeClearsSearch, isDialogEscape } from "../keyboard/dialogEscape";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import {
    MANVI_FOCUS_TARGETS,
    manviFocusRequest,
    manviSectionId,
    takeManviFocusFor,
    type ManviFocusId,
  } from "../ui/manviFocus";
  import AppearanceSettings from "./AppearanceSettings.svelte";
  import WorkspaceSettingsPanel from "./settings/WorkspaceSettingsPanel.svelte";
  import GitSettingsPanel from "./settings/GitSettingsPanel.svelte";
  import TerminalShortcutsPanel from "./settings/TerminalShortcutsPanel.svelte";
  import AgentsSettingsPanel from "./settings/AgentsSettingsPanel.svelte";
  import PowerPrivacyPanel from "./settings/PowerPrivacyPanel.svelte";
  import SystemSyncPanel from "./settings/SystemSyncPanel.svelte";

  const loadWorkspaceImporter = () => import("./settings/WorkspaceImportModal.svelte");
  let workspaceImporterOpen = $state(false);
  let workspaceImporterMounted = $state(false);
  $effect(() => {
    if (workspaceImporterOpen) workspaceImporterMounted = true;
  });

  let {
    isOpen = false,
    requestedSection = null,
    onClose,
  }: {
    isOpen?: boolean;
    requestedSection?: string | null;
    onClose?: () => void;
  } = $props();

  let activeSection = $state<SettingsSectionId>("appearance");
  let themePreference = $state<ThemePreference>(themeStore.preference());

  async function applyRequestedSection(rawSection: unknown) {
    const resolved = resolveSettingsSection(rawSection);
    if (!resolved) return;
    query = "";
    activeSection = resolved.section;
    if (!resolved.group) return;
    await tick();
    const group = visibleGroups(resolved.section, shown).find((g) => g.label === resolved.group);
    if (group) jumpToGroup(resolved.section, group);
  }

  $effect(() => {
    const onOpenSettings = (event: Event) => {
      const section = (event as CustomEvent<{ section?: unknown }>).detail?.section;
      void applyRequestedSection(section);
    };
    window.addEventListener("waylode:open-settings", onOpenSettings);
    return () => window.removeEventListener("waylode:open-settings", onOpenSettings);
  });

  $effect(() => {
    if (isOpen && requestedSection) {
      const target = requestedSection;
      untrack(() => {
        void applyRequestedSection(target);
      });
    }
  });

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
  // Thirty-odd controls across seven domains is past the point where
  // grouping alone finds one: knowing that "wrap" lives under Git & Code
  // means already knowing the taxonomy. The catalog answers that instead.
  let query = $state("");
  let modifiedOnly = $state(false);
  let peekPreview = $state(false);
  let railEl = $state<HTMLElement>();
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
  const noMatches = $derived(!filter.all && railSections.length === 0);

  /** Whether one control survives the filter; `data-setting` ids match the catalog. */
  const shown = (id: string): boolean =>
    !unsupported.has(id) && (filter.all || matchedSettings.has(id));

  /**
   * What each page holds, by group, after the filter and host support: the
   * pills across the top of a page and the lines of its rail tooltip.
   */
  const groupsBySection = $derived(
    new Map(SETTINGS_SECTIONS.map((entry) => [entry.id, visibleGroups(entry.id, shown)])),
  );
  /** The open page's groups, for the pill bar; none while nothing matches. */
  const activeGroups = $derived(noMatches ? [] : (groupsBySection.get(activeSection) ?? []));

  // A filter that leaves the open panel behind would show an empty pane and
  // read as "no results" while results sit one category away.
  $effect(() => {
    if (railSections.length === 0) return;
    if (!railSections.some((entry) => entry.id === activeSection)) {
      untrack(() => { activeSection = railSections[0].id; });
    }
  });

  // --- Manvi deep links & group jumps --------------------------------------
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

  /**
   * Brings a card to the top of the panel, holds it there while the panel
   * settles, moves focus onto it and flashes it. The one path for every jump
   * inside Settings: Manvi deep links, legacy alias deep links, and group pills.
   */
  function revealCard(card: HTMLElement) {
    if (card instanceof HTMLDetailsElement) card.open = true;
    const parentDetails = card.closest("details");
    if (parentDetails) parentDetails.open = true;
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
    activeSection = destination.section;
    await tick();
    const card = document.getElementById(manviSectionId(id));
    if (card) revealCard(card);
  }

  function groupTarget(section: SettingsSectionId, group: VisibleGroup): HTMLElement | null {
    const panelEl = document.getElementById(`settings-panel-${section}`);
    const first = group.settings[0]?.id;
    if (!panelEl || !first) return null;
    const row = Array.from(panelEl.querySelectorAll<HTMLElement>("[data-setting]")).find(
      (el) => el.dataset.setting === first,
    );
    if (!row) return null;
    const card = row.closest<HTMLElement>(".gp-card");
    return card && card !== panelEl && panelEl.contains(card) ? card : row;
  }

  function jumpToGroup(section: SettingsSectionId, group: VisibleGroup) {
    const target = groupTarget(section, group);
    if (!target) return;
    if (!target.hasAttribute("tabindex")) target.tabIndex = -1;
    currentGroup = group.label;
    spyHeld = true;
    revealCard(target);
  }

  // --- where the reader is -------------------------------------------------
  let bodyEl = $state<HTMLElement>();
  let currentGroup = $state<string | null>(null);
  let spyHeld = false;
  const SPY_OFFSET_PX = 48;
  const SPY_RELEASE_EVENTS = ["wheel", "touchstart", "keydown", "pointerdown"] as const;

  function syncCurrentGroup() {
    if (spyHeld) return;
    const body = bodyEl;
    const groups = activeGroups;
    if (!body || groups.length < 2) {
      currentGroup = null;
      return;
    }
    const top = body.getBoundingClientRect().top + SPY_OFFSET_PX;
    const atEnd = body.scrollTop > 0 && body.scrollTop + body.clientHeight >= body.scrollHeight - 2;
    let next = groups[0].label;
    for (const group of groups) {
      const target = groupTarget(activeSection, group);
      if (!target) continue;
      if (atEnd || target.getBoundingClientRect().top <= top) next = group.label;
    }
    currentGroup = next;
  }

  $effect(() => {
    const body = bodyEl;
    if (!body) return;
    let frame = 0;
    const onScroll = () => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        syncCurrentGroup();
      });
    };
    const release = () => {
      spyHeld = false;
    };
    body.addEventListener("scroll", onScroll, { passive: true });
    for (const event of SPY_RELEASE_EVENTS) body.addEventListener(event, release, { passive: true });
    return () => {
      cancelAnimationFrame(frame);
      body.removeEventListener("scroll", onScroll);
      for (const event of SPY_RELEASE_EVENTS) body.removeEventListener(event, release);
    };
  });

  $effect(() => {
    void activeSection;
    void activeGroups;
    if (!isOpen) return;
    spyHeld = false;
    void tick().then(syncCurrentGroup);
  });

  $effect(() => {
    if ($manviFocusRequest === null || !isOpen) return;
    const id = takeManviFocusFor("settings");
    if (id) void revealManviFocus(id);
  });

  $effect(() => {
    if (!isOpen) {
      clearFlash();
      clearRealign();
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
    activeSection = railSections[next].id;
    railEl?.querySelector<HTMLElement>(`#settings-tab-${railSections[next].id}`)?.focus();
  }

  /**
   * Restores every preference this modal owns, across all three stores, so
   * "defaults" means what it says rather than "the ones on this panel".
   */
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
    git: GitBranch,
    terminal: SquareTerminal,
    agents: Plug,
    privacy: ShieldCheck,
    system: RefreshCw,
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

      <!-- Category rail + panel. Both scroll independently so a long panel
           can never push the rail (or the footer) out of a 900x600 window. -->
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
              onclick={() => (activeSection = entry.id)}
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
          {#if activeGroups.length > 1}
            <nav
              aria-label="On this page"
              class="shrink-0 px-8 pt-4 pb-1 flex flex-wrap items-center gap-1.5"
              data-settings-groups={activeSection}
            >
              {#each activeGroups as group (group.label)}
                {@const current = currentGroup === group.label}
                <button
                  type="button"
                  class="gp-chip cursor-pointer {current ? '' : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
                  data-kind="label"
                  data-tone={current ? "accent" : undefined}
                  aria-current={current ? "true" : undefined}
                  title={groupTooltip(group)}
                  onclick={() => jumpToGroup(activeSection, group)}
                >
                  <span class="truncate">{group.label}</span>
                </button>
              {/each}
            </nav>
          {/if}
          <div bind:this={bodyEl} class="min-h-0 flex-1 overflow-y-auto min-w-0 px-8 pt-6 pb-8 scroll-py-8" data-dialog-body use:scrollEdgeFade>
            {#if noMatches}
              <p class="text-textMuted text-meta" role="status">
                Nothing on this page matches <span class="text-textPrimary">“{query}”</span>.
                Try a shorter term, or clear the search to see every category again.
              </p>
            {/if}
            {#each SETTINGS_SECTIONS as entry (entry.id)}
              <div
                id="settings-panel-{entry.id}"
                role="tabpanel"
                aria-labelledby="settings-tab-{entry.id}"
                hidden={noMatches || activeSection !== entry.id}
              >
                <div class="flex items-start justify-between gap-4 mb-6">
                  <div>
                    <h2 class="gp-surface-title">{entry.label}</h2>
                    <p class="text-textMuted text-xs mt-1">{entry.summary}</p>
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
                    {themePreference}
                    onTheme={setTheme}
                    {tipsStatus}
                    onResetTips={resetTips}
                    onReplayTour={replayWalkthrough}
                  />
                {:else if entry.id === "workspace"}
                  <WorkspaceSettingsPanel
                    {isOpen}
                    {shown}
                  />
                {:else if entry.id === "git"}
                  <GitSettingsPanel
                    active={isOpen && activeSection === "git"}
                    {shown}
                  />
                {:else if entry.id === "terminal"}
                  <TerminalShortcutsPanel
                    active={isOpen && activeSection === "terminal"}
                    {shown}
                  />
                {:else if entry.id === "agents"}
                  <AgentsSettingsPanel
                    {isOpen}
                    active={isOpen && activeSection === "agents"}
                    {shown}
                    filtering={!filter.all}
                    {onClose}
                    onRunToolsSetup={runToolsSetup}
                  />
                {:else if entry.id === "privacy"}
                  <PowerPrivacyPanel
                    active={isOpen && activeSection === "privacy"}
                    {shown}
                    filtering={!filter.all}
                  />
                {:else if entry.id === "system"}
                  <SystemSyncPanel
                    active={isOpen && activeSection === "system"}
                    {shown}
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
          class="gp-btn flex items-center gap-1.5" data-size="sm"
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
