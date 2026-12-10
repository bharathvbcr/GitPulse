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
    Palette,
    PanelsTopLeft,
    Eye,
    FileCode,
    Plug,
    Lock,
    Copy,
    Check,
    AlertTriangle,
    RotateCcw,
    Search,
    Keyboard,
    X,
    SquareTerminal,
    Sliders,
    EyeOff,
  } from "@lucide/svelte";

  const loadModsSection = () => import("./settings/ModsSettingsSection.svelte");
  const loadTerminalSection = () => import("./settings/TerminalSettingsSection.svelte");
  import { getMcpInfo } from "../insights/client";
  import type { McpInfo } from "../insights/types";
  import { copyText } from "../desktop/clipboard";
  import { formatError } from "../ui/formatError";
  import { askConfirm } from "../stores/modalStore";
  import { repoStore } from "../stores/repoStore";
  import { productTour } from "../tools/productTour";
  import {
    SETTINGS_SECTIONS,
    resolveSettingsSectionTarget,
    type SettingsSectionId,
    type SettingsSectionRequest,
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
  import { appleIntelligenceStatus, appleReady, type AppleIntelligenceStatus } from "../ai/appleIntelligence";
  import type { GraphWidthMode } from "../graph/graphLayout";
  import type { RefScope } from "../graph/refScope";
  import {
    TAB_WIDTHS,
    type DiffLayout,
    type TabWidth,
  } from "../ui/codeDisplay";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import AppearanceSettings from "./AppearanceSettings.svelte";
  import PermissionsSettings from "./PermissionsSettings.svelte";
  import ExternalToolsPanel from "./ExternalToolsPanel.svelte";
  import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";
  import ManviConnection from "./ManviConnection.svelte";
  import LocalModelServers from "./LocalModelServers.svelte";
  import ManviStewardSettings from "./ManviStewardSettings.svelte";
  import { harnessStore } from "../stores/harnessStore";
  import {
    MANVI_FOCUS_TARGETS,
    manviFocusRequest,
    manviSectionId,
    takeManviFocusFor,
    type ManviFocusId,
  } from "../ui/manviFocus";
  import DevcouncilSuitePanel from "./DevcouncilSuitePanel.svelte";
  import AgentIntegrationPanel from "./AgentIntegrationPanel.svelte";
  import AgentConnectPanel from "./AgentConnectPanel.svelte";
  import SessionAlertSettings from "./SessionAlertSettings.svelte";
  import AgentDefaultsSettings from "./AgentDefaultsSettings.svelte";
  import IsolationSettingsSection from "./IsolationSettingsSection.svelte";
  import LappiSettings from "./LappiSettings.svelte";
  import {
    EDITOR_SEGMENT_OPTIONS,
    isCustomEditorChoice,
    isEditorPreset,
    type EditorSegmentValue,
  } from "../desktop/editorChoice";
  import AgentLimitSetting from "./AgentLimitSetting.svelte";
  import { DEFAULT_LIVE_RUNS, MAX_LIVE_RUNS } from "../workbench/vocabulary";
  import { DEFAULT_TERMINAL_SESSIONS, MAX_TERMINAL_SESSIONS } from "../terminal/sessionLimit";
  import KeepTerminalsSetting from "./KeepTerminalsSetting.svelte";
  import AgentShellReadsSetting from "./AgentShellReadsSetting.svelte";
  import AgentSettingSourcesSetting from "./AgentSettingSourcesSetting.svelte";
  import AgentModelSettings from "./AgentModelSettings.svelte";
  import GlobalCleaner from "./GlobalCleaner.svelte";
  import HygieneDefaultsPanel from "./HygieneDefaultsPanel.svelte";
  import KeybindingsSettings from "./KeybindingsSettings.svelte";
  import CustomLaunchersEditor from "./settings/CustomLaunchersEditor.svelte";
  import WorkspaceSettingsPanel from "./settings/WorkspaceSettingsPanel.svelte";
  import SystemSettingsPanel, { loadAwakeSettings } from "./settings/SystemSettingsPanel.svelte";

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
    requestedSection?: SettingsSectionRequest | null;
    onClose?: () => void;
  } = $props();

  // Identifiers that are data, not copy: the first agent tool to try, and the
  // two CLIs the install ladder manages.
  const FIRST_AGENT_TOOL = "waylode_insights";
  // Backend setting keys the two limit rows write; `AgentLimitSetting` owns the IPC.
  const LIMIT_FIELDS = { liveRuns: "max_live_runs", terminalSessions: "max_terminal_sessions" } as const;
  const CLI_NAMES = { codeMap: "devmap", policy: "manvi" } as const;

  let activeSection = $state<SettingsSectionId>("appearance");

  async function openSectionRequest(raw: unknown) {
    const target = resolveSettingsSectionTarget(raw);
    if (!target) return;
    query = "";
    activeSection = target.section;
    if (!target.targetSetting) return;
    await tick();
    const findCard = (): HTMLElement | null => {
      const panelEl = document.getElementById(`settings-panel-${target.section}`);
      if (!panelEl) return null;
      const row = Array.from(panelEl.querySelectorAll<HTMLElement>("[data-setting]")).find(
        (el) => el.dataset.setting === target.targetSetting,
      );
      if (!row) return null;
      const card = row.closest<HTMLElement>(".gp-card");
      return card && card !== panelEl && panelEl.contains(card) ? card : row;
    };
    let card = findCard();
    if (!card && target.targetSetting.startsWith("awake-")) {
      await loadAwakeSettings();
      await tick();
      card = findCard();
    }
    if (card) {
      if (!card.hasAttribute("tabindex")) card.tabIndex = -1;
      revealCard(card);
    }
  }

  $effect(() => {
    const onOpenSettings = (event: Event) => {
      const section = (event as CustomEvent<{ section?: unknown }>).detail?.section;
      void openSectionRequest(section);
    };
    window.addEventListener("waylode:open-settings", onOpenSettings);
    return () => window.removeEventListener("waylode:open-settings", onOpenSettings);
  });

  $effect(() => {
    if (isOpen && requestedSection) {
      const section = requestedSection;
      untrack(() => {
        void openSectionRequest(section);
      });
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
  // Thirty-odd controls across eight categories is past the point where
  // grouping alone finds one: knowing that "wrap" lives under Diff & code
  // means already knowing the taxonomy. The catalog answers that instead.
  let query = $state("");
  let modifiedOnly = $state(false);
  let peekPreview = $state(false);
  let railEl = $state<HTMLElement>();
  let searchInputEl = $state<HTMLInputElement>();

  // Settings whose implementing code does not exist on this host. Excluded from
  // the catalog search too, so typing "dock" on Windows cannot open a section
  // that then renders nothing.
  // Live, not cached with the platform snapshot: a model can finish downloading
  // and Apple Intelligence can be switched off while GitPulse is running.
  let apple = $state<AppleIntelligenceStatus | null>(null);
  let customEditorSelected = $state(isCustomEditorChoice($interfaceStore.preferredEditor));
  let customEditorTemplate = $state(
    isCustomEditorChoice($interfaceStore.preferredEditor)
      ? $interfaceStore.preferredEditor.custom
      : "",
  );

  $effect(() => {
    const pref = $interfaceStore.preferredEditor;
    if (isCustomEditorChoice(pref)) {
      customEditorSelected = true;
      customEditorTemplate = pref.custom;
    } else if (!untrack(() => customEditorSelected)) {
      // Untracked: this effect writes the flag above, so reading it tracked
      // would make it invalidate itself. Leaving the custom segment clears the
      // template in `selectEditorSegment`, where the flag changes.
      customEditorTemplate = "";
    }
  });

  const selectedEditorSegment = $derived<EditorSegmentValue>(
    isCustomEditorChoice($interfaceStore.preferredEditor) || customEditorSelected
      ? "custom"
      : $interfaceStore.preferredEditor,
  );

  function selectEditorSegment(next: EditorSegmentValue) {
    if (next === "custom") {
      customEditorSelected = true;
      if (customEditorTemplate.trim().length > 0) {
        interfaceStore.setPreferredEditor({ custom: customEditorTemplate.trim() });
      }
      return;
    }
    customEditorSelected = false;
    customEditorTemplate = "";
    if (isEditorPreset(next)) {
      interfaceStore.setPreferredEditor(next);
    }
  }

  function updateCustomEditorTemplate(value: string) {
    customEditorTemplate = value;
    customEditorSelected = true;
    if (value.trim().length > 0) {
      interfaceStore.setPreferredEditor({ custom: value.trim() });
    }
  }

  async function loadApple() {
    const status = await appleIntelligenceStatus();
    if (isOpen) apple = status;
  }

  const unsupported = $derived(
    unsupportedSettingIds({
      dockHiding: $hostPlatform.dock_hiding,
      // "Could this host conceivably have it", not "is it working now" — the
      // live answer is the row's own content, and a Mac that merely has it
      // switched off still needs the row in order to be told so.
      appleIntelligence: $hostPlatform.os === "macos",
      macos: $hostPlatform.os === "macos",
      // By capability: the glass tokens mean something only over a native
      // translucent window, which the backend reports; the OS name does not.
      nativeMaterial: $hostPlatform.native_material,
      // The build has the code; whether this Mac's OS and WebKit allow it is
      // answered when it is switched on, and shown on the row.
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
  // One gate for both reasons a control is not on screen: the reader filtered it
  // out, or this host cannot support it. Unsupported rows stay in the DOM as
  // `hidden`, exactly as filtered rows do, so the row and its catalog entry
  // remain paired.
  const shown = (id: string): boolean =>
    !unsupported.has(id) && (filter.all || matchedSettings.has(id));

  /**
   * Whether a group card has any row left to show. A card is a wrapper, not a
   * setting: it carries no `data-setting` and hides only when every row it
   * holds is hidden, so a search never leaves an empty card behind.
   */
  const any = (ids: readonly string[]): boolean => ids.some(shown);

  /**
   * What each page holds, by group, after the filter and host support: the
   * pills across the top of a page and the lines of its rail tooltip. A long
   * page told the reader what was on it only by being scrolled through.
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


  // --- Manvi deep links ----------------------------------------------------
  // A control elsewhere in the app that says "open Manvi" names a card, not a
  // page. Settings is a dialog that mounts lazily, so the request is parked in
  // `manviFocusRequest` and taken here — on open, and again when one arrives
  // while the dialog is already showing.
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

  /**
   * Panels above the card keep settling for a moment (status probes resolve),
   * and each height change slides it off the top. Two bounded re-alignments
   * cover that; a scroll gesture cancels them, because yanking a reader back
   * is worse than drift.
   */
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
   * inside Settings: Manvi deep links and the page's group pills.
   */
  function revealCard(card: HTMLElement) {
    card.scrollIntoView({ block: "start" });
    keepAligned(card);
    // Keyboard users land where the scroll did.
    card.focus({ preventScroll: true });
    clearFlash();
    card.classList.add("gp-focus-flash");
    flashed = card;
    flashTimer = window.setTimeout(clearFlash, 1600);
  }

  async function revealManviFocus(id: ManviFocusId) {
    const destination = MANVI_FOCUS_TARGETS[id].destination;
    if (destination.kind !== "settings") return;
    // A query that hides the card would leave the reader on an empty pane.
    query = "";
    activeSection = destination.section;
    await tick();
    // The card carries tabindex="-1", so it can take the focus.
    const card = document.getElementById(manviSectionId(id));
    if (card) revealCard(card);
  }

  /**
   * The card holding a group's first visible setting: what its pill jumps to,
   * and what the scroll position is measured against.
   *
   * The card rather than the row, so the group's heading is in view too. The
   * row is looked up by its dataset rather than by an attribute selector, and
   * the card search stops at the panel: the dialog itself is a `gp-card`.
   */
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

  /** A group pill: bring its card to the top, and mark the pill current. */
  function jumpToGroup(section: SettingsSectionId, group: VisibleGroup) {
    const target = groupTarget(section, group);
    if (!target) return;
    // A programmatic focus target only, never a tab stop.
    if (!target.hasAttribute("tabindex")) target.tabIndex = -1;
    // The reader picked this group: it stays current until they scroll by
    // hand, even where the page cannot scroll it all the way to the top.
    currentGroup = group.label;
    spyHeld = true;
    revealCard(target);
  }

  // --- where the reader is -------------------------------------------------
  let bodyEl = $state<HTMLElement>();
  /** Label of the group under the top of the view; its pill reads as current. */
  let currentGroup = $state<string | null>(null);
  /** Set by a pill click, cleared by the reader's own scroll gesture. */
  let spyHeld = false;
  /** How far below the scroller's top edge a card may start and still be "here". */
  const SPY_OFFSET_PX = 48;
  const SPY_RELEASE_EVENTS = ["wheel", "touchstart", "keydown", "pointerdown"] as const;

  /**
   * Marks the last group whose card starts at or above the top of the view,
   * or the last group of all once the page is scrolled to its end (a short
   * final card can never reach the top).
   */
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

  // A new page, or a search that changes the page's groups, re-reads the
  // position once the panel has rendered.
  $effect(() => {
    void activeSection;
    void activeGroups;
    if (!isOpen) return;
    spyHeld = false;
    void tick().then(syncCurrentGroup);
  });

  $effect(() => {
    // Reading the store is what re-runs this for a request that arrives later.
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
  // An effect's cleanup rather than onDestroy: onDestroy also runs during
  // server rendering, where there is no window to remove listeners from.
  $effect(() => () => {
    clearFlash();
    clearRealign();
  });

  // Closing clears the query, so reopening starts on the whole page rather
  // than on whatever was being hunted for last time.
  $effect(() => {
    if (!isOpen) query = "";
  });

  // The theme preference is a snapshot, and ⌘-shortcuts and the native View
  // menu change it from outside this modal. Re-reading on open keeps the
  // segment from reporting a choice the app is no longer honouring — a
  // control that reads as selected while something else is in force is the
  // same failure as a setting that does nothing.
  $effect(() => {
    if (isOpen) themePreference = themeStore.preference();
  });

  // And while it is open: applying a theme preset switches the window to the
  // preset's own appearance from inside this modal, and the segment has to
  // say so rather than keep showing the choice that preset replaced.
  const storedThemePreference = themeStore.preferenceState;
  $effect(() => {
    themePreference = $storedThemePreference;
  });

  /**
   * Arrow-key movement for the category rail.
   *
   * Bound to each tab rather than the tablist: the tabs are what take focus
   * (the container never does, per the APG roving-tabindex pattern), and an
   * interactive-role container carrying a key handler it cannot receive is
   * exactly what svelte-check's `a11y_interactive_supports_focus` flags.
   *
   * The rail has always been a `tablist` of `tab`s; without this it was one
   * in name only — every category took a Tab stop and none responded to the
   * arrow keys the role promises. Roving `tabindex` makes the group a single
   * stop, and the keys move between its members.
   */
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
    // Selection follows focus, so the focused tab has to move with it or the
    // next arrow press would jump back to where the DOM focus was left.
    railEl?.querySelector<HTMLElement>(`#settings-tab-${railSections[next].id}`)?.focus();
  }

  let mcpInfo = $state<McpInfo | null>(null);
  let mcpError = $state<string | null>(null);
  let mcpCopied = $state("");
  let mcpCopyTimer: ReturnType<typeof setTimeout> | undefined;

  $effect(() => {
    if (!isOpen) return;
    void loadMcpInfo();
    // Only where the answer could be anything but "wrong OS"; elsewhere the row
    // is not rendered and the probe would be a call with nowhere to land.
    if ($hostPlatform.os === "macos") void loadApple();
  });

  $effect(() => () => {
    if (mcpCopyTimer) clearTimeout(mcpCopyTimer);
  });

  async function loadMcpInfo() {
    try {
      mcpInfo = await getMcpInfo();
      mcpError = null;
    } catch (error) {
      mcpInfo = null;
      mcpError = formatError(error);
    }
  }

  async function copyMcp(key: string, text: string) {
    if (!text) return;
    if (await copyText(text)) {
      mcpCopied = key;
      if (mcpCopyTimer) clearTimeout(mcpCopyTimer);
      mcpCopyTimer = setTimeout(() => (mcpCopied = ""), 1500);
    }
  }

  function buildHostMcpConfig(host: "cursor" | "antigravity" | "opencode", binaryPath: string): string {
    if (!binaryPath) return "";
    if (host === "opencode") {
      return `${JSON.stringify({ mcp: { waylode: { type: "local", command: [binaryPath] } } }, null, 2)}\n`;
    }
    return `${JSON.stringify({ mcpServers: { waylode: { type: "stdio", command: binaryPath } } }, null, 2)}\n`;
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
    code: FileCode,
    terminal: SquareTerminal,
    keybindings: Keyboard,
    agents: Plug,
    system: Sliders,
    permissions: Lock,
  };

  const GRAPH_WIDTH_OPTIONS: readonly { value: GraphWidthMode; label: string; title: string }[] = [
    { value: "balanced", label: "Balanced", title: "Balanced width keeps commit messages prominent" },
    { value: "wide", label: "Wide", title: "Wide graph viewport with more visible branch lanes" },
    { value: "full", label: "Full", title: "Use all safe graph space while preserving commit details" },
  ];

  const REF_SCOPE_OPTIONS: readonly { value: RefScope; label: string; title: string }[] = [
    {
      value: "named",
      label: "Named refs",
      title:
        "Branches, remote-tracking branches, tags and HEAD — every lane carries a name you can read",
    },
    {
      value: "all",
      label: "All refs",
      title:
        "Also walk custom namespaces (agent checkpoints, prefetch mirrors, CI pull refs); they are labelled by their full ref path",
    },
  ];

  const DIFF_LAYOUT_OPTIONS: readonly { value: DiffLayout; label: string; title: string }[] = [
    {
      value: "unified",
      label: "Unified",
      title: "One column of +/- rows; best for reading long lines",
    },
    {
      value: "split",
      label: "Split",
      title: "Old beside new; best for comparing two versions side by side",
    },
  ];

  const TAB_WIDTH_OPTIONS: readonly { value: string; label: string; title: string }[] =
    TAB_WIDTHS.map((width) => ({
      value: String(width),
      label: String(width),
      title: `Render a tab as ${width} columns`,
    }));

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
          <!-- Search narrows the rail AND the rows inside each panel, so a hit
               is visible without hunting down the category it landed in. -->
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
                // Escape with text in the field clears it; the dialog stays open.
                // On an empty field it bubbles up and closes Settings.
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
        <!-- What the open page holds, outside the scroller so it stays in view
             (a sticky bar would sit under the scroller's edge fade). The pill
             for the group under the top of the view is marked current. One
             group alone is the whole page, so it gets no bar. -->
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
                  active={activeSection === "workspace"}
                  {shown}
                />
              {:else if entry.id === "code"}
                <div class="flex flex-col gap-4">
                  <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["graph-width", "ref-scope"])}>
                    <h3 class="gp-label">Graph</h3>
                  <div data-setting="graph-width" hidden={!shown("graph-width")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Width</div>
                    <SettingSegment
                      ariaLabel="Graph width"
                      options={GRAPH_WIDTH_OPTIONS}
                      value={$interfaceStore.graphWidthMode}
                      onselect={(mode) => interfaceStore.setGraphWidthMode(mode)}
                    />
                  </div>
                  <div data-setting="ref-scope" hidden={!shown("ref-scope")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Refs drawn</div>
                    <SettingSegment
                      ariaLabel="Refs drawn"
                      options={REF_SCOPE_OPTIONS}
                      value={$interfaceStore.graphRefScope}
                      onselect={(scope) => interfaceStore.setGraphRefScope(scope)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      Namespaces outside branches, remotes and tags — agent turn
                      checkpoints, prefetch mirrors, CI pull refs — can add dozens of
                      branches nothing in the UI can name. They are left out by default,
                      and whatever is left out is named above the graph rather than
                      silently dropped.
                    </p>
                  </div>
                  </section>
                  <section class="gp-card p-4 flex flex-col gap-1" hidden={!any(["graph-avatars", "github-avatars"])}>
                    <h3 class="gp-label mb-1">Authors</h3>
                  <div data-setting="graph-avatars" hidden={!shown("graph-avatars")}>
                    <SettingToggle
                      label="Author avatars"
                      description="Initial badges beside the branches in the graph."
                      ariaLabel="Show author avatars in the commit graph"
                      checked={$interfaceStore.showGraphAvatars}
                      onchange={(next) => interfaceStore.setShowGraphAvatars(next)}
                    />
                  </div>
                  <div data-setting="github-avatars" hidden={!shown("github-avatars")}>
                    <SettingToggle
                      label="Show GitHub profile pictures"
                      description="On by default. When a repository has a GitHub remote, Waylode asks GitHub through the GitHub CLI which account each commit email belongs to, and loads profile pictures from avatars.githubusercontent.com. Commits made with a GitHub noreply address load their picture directly from there. Off shows initials only and makes no requests."
                      ariaLabel="Show GitHub profile pictures for commit authors"
                      checked={$interfaceStore.showGithubAvatars}
                      onchange={(next) => interfaceStore.setShowGithubAvatars(next)}
                    />
                  </div>
                  </section>

                  <section
                    class="gp-card p-4 flex flex-col gap-3"
                    hidden={!any(["diff-layout", "diff-wrap", "diff-syntax", "diff-whitespace"])}
                  >
                    <div>
                      <h3 class="gp-label">Opening a diff</h3>
                      <p class="text-textMuted text-micro mt-1">
                        These set what a diff <em>opens</em> as. The toolbar above each diff
                        still switches the file in front of you; what changes here is where it
                        starts, which used to reset on every file.
                      </p>
                    </div>

                  <div data-setting="diff-layout" hidden={!shown("diff-layout")} class="pb-1">
                    <div class="text-textPrimary text-meta font-medium mb-2">Default layout</div>
                    <SettingSegment
                      ariaLabel="Default diff layout"
                      options={DIFF_LAYOUT_OPTIONS}
                      value={$interfaceStore.diffLayout}
                      onselect={(layout) => interfaceStore.setDiffLayout(layout)}
                    />
                  </div>

                  <div class="flex flex-col gap-1">
                    <div data-setting="diff-wrap" hidden={!shown("diff-wrap")}>
                      <SettingToggle
                        label="Wrap long lines"
                        description="Reflows instead of scrolling sideways. Wrapping is only offered on diffs under 4,000 rows — beyond that the rows stay fixed-height so the list can stay windowed."
                        ariaLabel="Open diffs with word wrap on"
                        checked={$interfaceStore.diffWordWrap}
                        onchange={(next) => interfaceStore.setDiffWordWrap(next)}
                      />
                    </div>
                    <div data-setting="diff-syntax" hidden={!shown("diff-syntax")}>
                      <SettingToggle
                        label="Syntax highlighting"
                        description="Language coloring inside diff rows. Turning it off makes very large diffs cheaper to scroll."
                        ariaLabel="Open diffs with syntax highlighting on"
                        checked={$interfaceStore.diffSyntaxHighlight}
                        onchange={(next) => interfaceStore.setDiffSyntaxHighlight(next)}
                      />
                    </div>
                    <div data-setting="diff-whitespace" hidden={!shown("diff-whitespace")}>
                      <SettingToggle
                        label="Ignore whitespace"
                        description="Hides whitespace-only changes in newly opened repositories. Staging still applies the real bytes, so a hidden change is hidden from reading, never from the commit."
                        ariaLabel="Open repositories with whitespace-only changes ignored"
                        checked={$interfaceStore.diffIgnoreWhitespace}
                        onchange={(next) => interfaceStore.setDiffIgnoreWhitespace(next)}
                      />
                    </div>
                  </div>
                  </section>

                  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["tab-width", "preferred-editor"])}>
                    <h3 class="gp-label">Code display</h3>
                  <div data-setting="tab-width" hidden={!shown("tab-width")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Tab width</div>
                    <SettingSegment
                      ariaLabel="Tab width"
                      options={TAB_WIDTH_OPTIONS}
                      value={String($interfaceStore.tabWidth)}
                      onselect={(width) =>
                        interfaceStore.setTabWidth(Number(width) as TabWidth)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      Columns a literal tab advances to, in the diff, the file viewer,
                      blame and the conflict editor. Display only — Waylode never
                      rewrites the bytes in the file.
                    </p>
                  </div>
                  <div data-setting="preferred-editor" hidden={!shown("preferred-editor")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">External editor</div>
                    <select
                      aria-label="External editor"
                      data-testid="preferred-editor-select"
                      class="gp-select"
                      value={selectedEditorSegment}
                      onchange={(e) => selectEditorSegment((e.currentTarget as HTMLSelectElement).value as EditorSegmentValue)}
                    >
                      {#each EDITOR_SEGMENT_OPTIONS as option (option.value)}
                        <option value={option.value}>{option.label}</option>
                      {/each}
                    </select>
                    {#if selectedEditorSegment === "custom"}
                      <div class="mt-2 space-y-1">
                        <input
                          type="text"
                          aria-label="Custom editor command template"
                          data-testid="preferred-editor-custom-input"
                          class="gp-field w-full font-mono text-meta"
                          placeholder="nvim --server /tmp/nvim.pipe --remote +&#123;line&#125; &#123;file&#125;"
                          value={customEditorTemplate}
                          oninput={(e) => updateCustomEditorTemplate((e.currentTarget as HTMLInputElement).value)}
                        />
                        <p class="text-textMuted text-micro">
                          Supports placeholders for file, line, column, and repository root (<code>&#123;file&#125;</code>, <code>&#123;line&#125;</code>, <code>&#123;col&#125;</code>).
                        </p>
                      </div>
                    {/if}
                    <p class="text-textMuted text-micro mt-1.5">
                      Where Open in editor sends a file, at the selected line when there is
                      one. Auto tries installed editors in order; a chosen editor that is not installed
                      returns an error rather than substituting another.
                    </p>
                  </div>
                  </section>

                  <section
                    class="gp-card p-4 flex flex-col gap-1"
                    hidden={!any(["auto-github-alerts", "auto-coverage"])}
                  >
                    <h3 class="gp-label mb-1">When a repository opens</h3>
                    <div data-setting="auto-github-alerts" hidden={!shown("auto-github-alerts")}>
                      <SettingToggle
                        label="Check GitHub alerts on launch"
                        description="On by default. When a repository opens, Waylode uses the GitHub CLI, its credentials, and the network to fetch Dependabot and code scanning alerts. Critical and high findings raise a warning. A check that did not run is listed in Health, never toasted as an all-clear."
                        ariaLabel="Automatically check GitHub Dependabot and code scanning alerts when a repository opens"
                        checked={$interfaceStore.autoScanGithubAlerts}
                        onchange={(next) => interfaceStore.setAutoScanGithubAlerts(next)}
                      />
                    </div>
                    <div data-setting="auto-coverage" hidden={!shown("auto-coverage")}>
                      <SettingToggle
                        label="Generate coverage automatically"
                        description="Off by default. When on, opening a repository with missing coverage runs its test suites once per session — minutes of CPU on a large repository — and writes coverage artifacts into the working tree. A run that only completes because files were excluded is always labelled, never reported as a clean result."
                        ariaLabel="Automatically generate coverage for repositories that have none"
                        checked={$interfaceStore.autoRunCoverage}
                        onchange={(next) => interfaceStore.setAutoRunCoverage(next)}
                      />
                    </div>
                  </section>

                  <div class="gp-card p-4" data-setting="hygiene-defaults" hidden={!shown("hygiene-defaults")}>
                    {#if isOpen && activeSection === "code"}<HygieneDefaultsPanel />{/if}
                  </div>
                  <div class="gp-card p-4" data-setting="global-cleaner" hidden={!shown("global-cleaner")}>
                    <GlobalCleaner active={isOpen && activeSection === "code"} />
                  </div>
                </div>
              {:else if entry.id === "terminal"}
                <!-- One row per card, all from one lazily loaded chunk, so a
                     search and a pill each land on the card they name. -->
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
              {:else if entry.id === "keybindings"}
                <div class="flex flex-col gap-4">
                  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["keybindings-editor"])}>
                    <div data-setting="keybindings-editor" hidden={!shown("keybindings-editor")}>
                      <KeybindingsSettings mode="editor" />
                    </div>
                  </section>
                  <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["config-portability"])}>
                    <div data-setting="config-portability" hidden={!shown("config-portability")}>
                      <KeybindingsSettings mode="portability" />
                    </div>
                  </section>
                  <div data-setting="mods-manager" hidden={!shown("mods-manager")}>
                    {#if isOpen && activeSection === "keybindings"}
                      <LazyMount load={loadModsSection} name="Mods manager" />
                    {/if}
                  </div>
                </div>
              {:else if entry.id === "agents"}
                <div class="flex flex-col gap-4">
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["agent-defaults"])}>
                  <div data-setting="agent-defaults" hidden={!shown("agent-defaults")}>
                    <AgentDefaultsSettings active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["agent-isolation"])}>
                  <div data-setting="agent-isolation" hidden={!shown("agent-isolation")}>
                    <IsolationSettingsSection
                      active={isOpen && activeSection === "agents"}
                      repoPath={$repoStore.currentPath}
                    />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["agent-live-runs", "terminal-sessions", "keep-terminals", "agent-shell-reads"])}>
                  <h3 class="gp-label">Sessions and limits</h3>
                  <div data-setting="agent-live-runs" hidden={!shown("agent-live-runs")}>
                    <AgentLimitSetting
                      field={LIMIT_FIELDS.liveRuns}
                      label="Agents running at once"
                      testid="agent-live-runs"
                      max={MAX_LIVE_RUNS}
                      fallback={DEFAULT_LIVE_RUNS}
                      active={isOpen && activeSection === "agents"}
                    >
                      Task runs that may be live together, across every repository — up to {MAX_LIVE_RUNS}, {DEFAULT_LIVE_RUNS} unless you change it.
                      Each checkout still runs one at a time; a busy one gives the next run its own worktree.
                      Terminal runs also need a free terminal session.
                    </AgentLimitSetting>
                  </div>
                  <div data-setting="terminal-sessions" hidden={!shown("terminal-sessions")}>
                    <AgentLimitSetting
                      field={LIMIT_FIELDS.terminalSessions}
                      label="Terminal sessions open at once"
                      testid="terminal-sessions"
                      max={MAX_TERMINAL_SESSIONS}
                      fallback={DEFAULT_TERMINAL_SESSIONS}
                      active={isOpen && activeSection === "agents"}
                    >
                      Shells, agent tabs and task terminals that may be open together, across every repository — up to {MAX_TERMINAL_SESSIONS}, {DEFAULT_TERMINAL_SESSIONS} unless you change it.
                      Applies to the next session. Lowering it closes nothing; new sessions wait until enough close.
                    </AgentLimitSetting>
                  </div>
                  <div data-setting="keep-terminals" hidden={!shown("keep-terminals")}>
                    <KeepTerminalsSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="agent-shell-reads" hidden={!shown("agent-shell-reads")}>
                    <AgentShellReadsSetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["session-alerts", "bell-asks"])}>
                  <!-- Siblings of the external-tools wrapper, never inside it:
                       a search that matched one of these but not the CLIs hid
                       its parent and so hid it too, leaving an empty panel. -->
                  <div data-setting="session-alerts" hidden={!shown("session-alerts")}>
                    <SessionAlertSettings active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="bell-asks" hidden={!shown("bell-asks")}>
                    <SettingToggle
                      label="Count a terminal bell as waiting for you"
                      description="Off by default: turn this on so a terminal bell from an agent without hooks (Codex, Cursor, or a shell program) counts as waiting on the board, the task pane, the Agents view and the menu-bar count. While off, the Agents view also stops listing a bell as a reason, so a row no longer shows that one rang. Requests an agent reports through its hooks, and errors, always count."
                      ariaLabel="Count a terminal bell as waiting for you"
                      checked={$interfaceStore.bellAsksForReader}
                      onchange={(next) => interfaceStore.setBellAsksForReader(next)}
                    />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["agent-setting-sources", "agent-models"])}>
                  <h3 class="gp-label">Settings files and models</h3>
                  <div data-setting="agent-setting-sources" hidden={!shown("agent-setting-sources")}>
                    <AgentSettingSourcesSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="agent-models" hidden={!shown("agent-models")}>
                    <AgentModelSettings active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["custom-launchers"])}>
                  <div data-setting="custom-launchers" hidden={!shown("custom-launchers")}>
                    <CustomLaunchersEditor active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <div data-setting="manvi-policy" hidden={!shown("manvi-policy")}>
                  <ManviConnection onNavigate={() => onClose?.()} />
                </div>
                <div data-setting="local-model-servers" hidden={!shown("local-model-servers")}>
                  <LocalModelServers />
                </div>
                <div data-setting="manvi-steward" hidden={!shown("manvi-steward")}>
                  <ManviStewardSettings active={isOpen && activeSection === "agents"} repoPath={$repoStore.currentPath} />
                </div>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["apple-intelligence"])}>
                  <h3 class="gp-label">Apple Intelligence</h3>
                  <div data-setting="apple-intelligence" hidden={!shown("apple-intelligence")}>
                    <p class="text-textMuted text-micro mb-2">
                      Drafts task titles and descriptions with the on-device model. Nothing leaves
                      this computer, and no local model server is needed. Choose it per task in
                      the enhancement panel.
                    </p>
                    <div class="flex items-start gap-1.5 text-micro"
                      class:text-warn={apple !== null && !appleReady(apple)}
                      class:text-textMuted={apple === null || appleReady(apple)}>
                      {#if apple !== null && !appleReady(apple)}
                        <AlertTriangle size={12} class="shrink-0 mt-px" />
                      {/if}
                      <!-- Already specific to the cause. A build compiled without
                           the bridge says exactly that, and never blames the Mac:
                           this row is the only place that answer is ever shown,
                           because the per-task control hides an option nothing in
                           the app can enable. -->
                      <span data-testid="apple-intelligence-status">
                        {apple?.detail ?? "Checking whether Apple Intelligence is available…"}
                      </span>
                    </div>
                    <button
                      type="button"
                      onclick={() => void loadApple()}
                      class="gp-btn mt-2" data-size="sm"
                    >
                      Refresh
                    </button>
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["lappi"])}>
                  <div data-setting="lappi" hidden={!shown("lappi")}>
                    <LappiSettings active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["trusted-folders"])}>
                  <div data-setting="trusted-folders" hidden={!shown("trusted-folders")}>
                    <TrustedFoldersSetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["mcp-plugin"])}>
                  <h3 class="gp-label">MCP plugin</h3>
                  <div data-setting="mcp-plugin" hidden={!shown("mcp-plugin")}>
                    <p class="text-textMuted text-micro mb-2">
                      Claude Code, Codex, Cursor, Antigravity, and OpenCode connect through the unified
                      Waylode plugin package, which ships a manifest for each. The default copy below
                      includes <code class="font-mono">.codex-plugin/plugin.json</code> +
                      <code class="font-mono">.mcp.json</code> plus host configs; all of them speak
                      MCP 2026-07-28. The Insights discovery surface is read-only by default (mutating
                      tools require explicit invocation).
                    </p>
                    {#if mcpError}
                      <div
                        class="flex items-start gap-1.5 text-warn text-micro mb-2"
                      >
                        <AlertTriangle size={12} class="shrink-0 mt-px" />
                        <span>{mcpError}</span>
                      </div>
                    {:else if !mcpInfo}
                      <p class="text-textMuted text-micro mb-2" data-testid="mcp-info-pending">Reading plugin info…</p>
                    {:else}
                      <div class="space-y-1.5 rounded-xl border border-edge bg-surfaceHover/40 p-2.5">
                        <div class="flex items-start gap-2">
                          <Plug size={13} class="text-accent shrink-0 mt-0.5" />
                          <div class="min-w-0">
                            <div class="text-textPrimary text-meta font-medium">
                              {mcpInfo.server_name} · MCP {mcpInfo.protocol_version}
                            </div>
                            <div class="text-textMuted text-micro font-mono break-all">
                              {#if mcpInfo.binary_found}
                                {mcpInfo.binary_path}
                              {:else}
                                {mcpInfo.binary_error}
                              {/if}
                            </div>
                            <div class="text-textMuted text-micro font-mono break-all" data-testid="hook-binary-status">
                              waylode-hook:
                              {#if mcpInfo.hook_found}
                                {mcpInfo.hook_path}
                              {:else}
                                not reachable. {mcpInfo.hook_error}
                              {/if}
                            </div>
                            {#if !mcpInfo.binary_on_path || !mcpInfo.hook_on_path}
                              <div class="text-warn text-micro mt-1" data-testid="path-status">
                                {#if !mcpInfo.binary_on_path && !mcpInfo.hook_on_path}
                                  <code class="font-mono">waylode-mcp</code> and <code class="font-mono">waylode-hook</code> are not on PATH, so the plugin's own manifests cannot start them.
                                {:else if !mcpInfo.binary_on_path}
                                  <code class="font-mono">waylode-mcp</code> is not on PATH, so the plugin's own manifest cannot start it.
                                {:else}
                                  <code class="font-mono">waylode-hook</code> is not on PATH, so the plugin's own hooks cannot start it and the collision guard and command gate are off.
                                {/if}
                                Copy the manifests below instead: they name the binaries by absolute path.
                              </div>
                            {/if}
                            <div class="text-textMuted text-micro mt-1">
                              {#if mcpInfo.plugin_found}
                                Plugin: {mcpInfo.plugin_path}
                                {#if mcpInfo.plugin_error.trim()}
                                  <span class="text-warn break-all" data-testid="plugin-error">{mcpInfo.plugin_error.trim()}</span>
                                {/if}
                              {:else}
                                {mcpInfo.plugin_error}
                              {/if}
                            </div>
                          </div>
                        </div>
                        <div class="flex flex-wrap gap-1.5 pt-1">
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1" data-size="sm"
                            disabled={!mcpInfo.plugin_manifest_json}
                            onclick={() => void copyMcp("plugin", mcpInfo?.plugin_manifest_json ?? "")}
                          >
                            {#if mcpCopied === "plugin"}<Check size={10} />{:else}<Copy size={10} />{/if}
                            .codex-plugin/plugin.json
                          </button>
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1" data-size="sm"
                            disabled={!mcpInfo.mcp_config_json}
                            onclick={() => void copyMcp("mcp", mcpInfo?.mcp_config_json ?? "")}
                          >
                            {#if mcpCopied === "mcp"}<Check size={10} />{:else}<Copy size={10} />{/if}
                            .mcp.json
                          </button>
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1" data-size="sm"
                            disabled={!mcpInfo.hooks_config_json}
                            onclick={() => void copyMcp("hooks", mcpInfo?.hooks_config_json ?? "")}
                          >
                            {#if mcpCopied === "hooks"}<Check size={10} />{:else}<Copy size={10} />{/if}
                            hooks.json
                          </button>
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1" data-size="sm"
                            disabled={!mcpInfo.binary_found}
                            onclick={() => void copyMcp("cursor", buildHostMcpConfig("cursor", mcpInfo?.binary_path ?? ""))}
                          >
                            {#if mcpCopied === "cursor"}<Check size={10} />{:else}<Copy size={10} />{/if}
                            Cursor mcp.json
                          </button>
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1" data-size="sm"
                            disabled={!mcpInfo.binary_found}
                            onclick={() => void copyMcp("antigravity", buildHostMcpConfig("antigravity", mcpInfo?.binary_path ?? ""))}
                          >
                            {#if mcpCopied === "antigravity"}<Check size={10} />{:else}<Copy size={10} />{/if}
                            Antigravity MCP config
                          </button>
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1" data-size="sm"
                            disabled={!mcpInfo.binary_found}
                            onclick={() => void copyMcp("opencode", buildHostMcpConfig("opencode", mcpInfo?.binary_path ?? ""))}
                          >
                            {#if mcpCopied === "opencode"}<Check size={10} />{:else}<Copy size={10} />{/if}
                            OpenCode opencode.json
                          </button>
                        </div>
                        {#if mcpInfo.hooks_config_json}
                          <p class="text-micro text-textMuted" data-testid="hooks-version-floor">
                            On Windows the copied safety hooks block a call when waylode-hook cannot start only on Claude Code 2.1.295 or later; older versions let it through.
                          </p>
                        {/if}
                        {#if mcpInfo.tools.length > 0}
                          <details class="pt-1">
                            <summary class="cursor-pointer text-micro text-textMuted">
                              {mcpInfo.tools.length} tools (start with {FIRST_AGENT_TOOL})
                            </summary>
                            <ul class="mt-1 space-y-0.5 max-h-32 overflow-y-auto">
                              {#each mcpInfo.tools as tool, i (`${tool.name}#${i}`)}
                                <li class="font-mono text-micro text-textPrimary">
                                  {tool.name}
                                  <span class="text-textMuted font-sans"> — {tool.title}</span>
                                </li>
                              {/each}
                            </ul>
                          </details>
                        {/if}
                      </div>
                    {/if}
                    <div class="pt-3">
                      <AgentConnectPanel active={isOpen && activeSection === "agents"} />
                    </div>
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["external-tools"])}>
                  <div data-setting="external-tools" hidden={!shown("external-tools")} class="flex flex-col gap-2">
                    <h4 class="gp-label">
                      External CLIs
                    </h4>
                    <p class="text-textMuted text-micro">
                      Install or update <span class="font-mono">{CLI_NAMES.codeMap}</span> (the code map) and
                      <span class="font-mono">{CLI_NAMES.policy}</span> (policy checks) via the install ladder:
                      PATH → prebuilt release → cargo/go install → local checkout. Env vars still win
                      over saved config.
                    </p>
                    <button
                      type="button"
                      class="gp-btn" data-size="sm"
                      onclick={runToolsSetup}
                    >
                      Run setup
                    </button>
                    <ExternalToolsPanel onInstalled={(tool) => { if (tool === "manvi") void harnessStore.reconnect(); }} />
                    <div class="pt-3">
                      <DevcouncilSuitePanel
                        repoPath={$repoStore.currentPath}
                        active={isOpen && activeSection === "agents"}
                      />
                    </div>
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["external-tools"])}>
                  <!-- Part of the external-tools entry (it has no catalog row of
                       its own), so it follows that entry's visibility. -->
                  <div hidden={!shown("external-tools")}>
                    <AgentIntegrationPanel
                      repoPath={isOpen && activeSection === "agents"
                        ? $repoStore.currentPath
                        : null}
                    />
                  </div>
                </section>
                </div>
              {:else if entry.id === "system"}
                <SystemSettingsPanel
                  active={isOpen && activeSection === "system"}
                  {shown}
                  filtering={!filter.all}
                  onOpenWorkspaceImporter={() => (workspaceImporterOpen = true)}
                />
              {:else if entry.id === "permissions"}
                <PermissionsSettings
                  active={isOpen && activeSection === "permissions"}
                  {shown}
                  filtering={!filter.all}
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
