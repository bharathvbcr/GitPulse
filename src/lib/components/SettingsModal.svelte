<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick, untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import { themeStore, type ThemePreference } from "../stores/themeStore";
  import { interfaceStore, type StatusBarWidgetId } from "../stores/interfaceStore";
  import { resetSectionWithUndo } from "../settings/bulkResetUndo";
  import LazyMount from "./LazyMount.svelte";
  import ExtensionSlot from "./ExtensionSlot.svelte";
  import { extensionSlotRegistry } from "../ui/extensionSlots";
  const extensionSettingsSections = extensionSlotRegistry.settingsSections;
  import { REGISTERED_VIEWS } from "../views/viewRegistry";
  import type { GlobalSurfaceName } from "../features/catalog";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import Checkbox from "./Checkbox.svelte";
  import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";
  import ClaimGuardSettings from "./ClaimGuardSettings.svelte";
  import CompilerCacheSettings from "./CompilerCacheSettings.svelte";
  import { LAYERS } from "../ui/layers";
  import Settings from "@lucide/svelte/icons/settings";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Palette from "@lucide/svelte/icons/palette";
  import PanelsTopLeft from "@lucide/svelte/icons/panels-top-left";
  import Eye from "@lucide/svelte/icons/eye";
  import ToggleRight from "@lucide/svelte/icons/toggle-right";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import FileCode from "@lucide/svelte/icons/file-code";
  import FlaskConical from "@lucide/svelte/icons/flask-conical";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Plug from "@lucide/svelte/icons/plug";
  import Lock from "@lucide/svelte/icons/lock";
  import Copy from "@lucide/svelte/icons/copy";
  import Check from "@lucide/svelte/icons/check";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Search from "@lucide/svelte/icons/search";
  import KeyRound from "@lucide/svelte/icons/key-round";
  import Keyboard from "@lucide/svelte/icons/keyboard";
  import X from "@lucide/svelte/icons/x";
  import Puzzle from "@lucide/svelte/icons/puzzle";
  import Blocks from "@lucide/svelte/icons/blocks";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import Sliders from "@lucide/svelte/icons/sliders";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import Moon from "@lucide/svelte/icons/moon";

  const loadModsSection = () => import("./settings/ModsSettingsSection.svelte");
  const loadExtensionsSection = () => import("./settings/ExtensionsSettingsSection.svelte");
  const loadTerminalSection = () => import("./settings/TerminalSettingsSection.svelte");
  const loadBrowserSection = () => import("./settings/BrowserSettingsSection.svelte");
  const loadProfilesSection = () => import("./settings/ProfilesSettingsSection.svelte");
  const loadFolderSyncSection = () => import("./settings/FolderSyncSection.svelte");
  import { getMcpInfo } from "../insights/client";
  import type { McpInfo } from "../insights/types";
  import { copyText } from "../desktop/clipboard";
  import { APP_VERSION } from "../diagnostics/diagnostics";
  import {
    RELEASES_URL,
    checkForAppUpdate,
    describeInstallGuidance,
    describeUpdateCheck,
    formatChecksumsCommand,
    isBetaVersion,
    isDismissed,
    lastUpdateCheck,
    updateChannelMatches,
    updateCheckInFlight,
    type UpdateCheck,
    type UpdateStatus,
  } from "../updates/updateCheck";
  import {
    OSS_RELEASE_CHANNELS,
    applyStagedUpdate,
    canUpdateInPlace,
    getUpdaterChannelStatus,
    getUpdaterReadiness,
    onUpdaterStatusChanged,
    resolveActiveUpdateChannel,
    rollbackLastUpdateSwap,
    setUpdaterChannel,
    stageVerifiedUpdate,
    updaterChannelStatus,
    updaterStatusEvent,
    type OssReleaseChannel,
    type UpdateReadiness,
  } from "../updates/updaterClient";
  import { updateRestriction } from "../enterprise/restrictions";
  import { carryBetaPreference } from "../updates/betaCarryOver";
  import { enterprisePolicyStore, loadEnterprisePolicy } from "../stores/enterprisePolicyStore";
  import { isTauri } from "../platform";
  import { openExternal } from "../desktop/openExternal";
  import { formatError } from "../ui/formatError";
  import { askConfirm } from "../stores/modalStore";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { productTour } from "../tools/productTour";
  import {
    SETTINGS_SECTIONS,
    isSettingsSectionId,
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
  import {
    describeLaunchAtLogin,
    readLaunchAtLogin,
    writeLaunchAtLogin,
    type LaunchAtLogin,
  } from "../desktop/launchAtLogin";
  import { launchAtLoginMechanism, shortcutTextLabel, statusIconLocationName, statusIconSettingLabel } from "../ui/platformCopy";
  import { appleIntelligenceStatus, appleReady, type AppleIntelligenceStatus } from "../ai/appleIntelligence";
  import { VIEW_NAV } from "../views/viewNav";
  import type { GraphWidthMode } from "../graph/graphLayout";
  import { parseGraphRefCap, type GraphRefCap, type LinearRunCollapseMode, type RefScope } from "../graph/refScope";
  import type { GraphOrder, LaneLayout } from "../graph/graphOrder";
  import type { StatusBarMode } from "../ui/statusBarMode";
  import type { DiagnosticsButtonMode } from "../ui/diagnosticsButton";
  import type { HeaderLabelMode } from "../ui/headerLabels";
  import type { CodePercentageMode } from "../language/barStats";
  import {
    TAB_WIDTHS,
    type DiffLayout,
    type TabWidth,
  } from "../ui/codeDisplay";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import AppearanceSettings from "./AppearanceSettings.svelte";
  import FeatureSettings from "./FeatureSettings.svelte";
  import EnterprisePolicySection from "./EnterprisePolicySection.svelte";
  import PermissionsSettings from "./PermissionsSettings.svelte";
  import ExternalToolsPanel from "./ExternalToolsPanel.svelte";
  import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";
  import ManviConnection from "./ManviConnection.svelte";
  import LocalModelServers from "./LocalModelServers.svelte";
  import AutoVerifySettings from "./AutoVerifySettings.svelte";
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
  import HostLoadSetting from "./HostLoadSetting.svelte";
  import IdleMemorySetting from "./IdleMemorySetting.svelte";
  import HostLoadInputSetting from "./HostLoadInputSetting.svelte";
  import HostLoadDiskGuardSetting from "./HostLoadDiskGuardSetting.svelte";
  import WatchScopeSetting from "./WatchScopeSetting.svelte";
  import {
    EDITOR_SEGMENT_OPTIONS,
    isCustomEditorChoice,
    isEditorPreset,
    type EditorSegmentValue,
  } from "../desktop/editorChoice";
  import AgentLimitSetting from "./AgentLimitSetting.svelte";
  import { DEFAULT_LIVE_RUNS, MAX_LIVE_RUNS } from "../workbench/vocabulary";
  import { DEFAULT_TERMINAL_SESSIONS, MAX_TERMINAL_SESSIONS } from "../terminal/sessionLimit";
  import LicencesSetting from "./LicencesSetting.svelte";
  import KeepTerminalsSetting from "./KeepTerminalsSetting.svelte";
  import AgentShellReadsSetting from "./AgentShellReadsSetting.svelte";
  import AgentDelegationSetting from "./AgentDelegationSetting.svelte";
  import MaviClaudeSettings from "./MaviClaudeSettings.svelte";
  import MaviManviSetting from "./MaviManviSetting.svelte";
  import MaviRemoteSettings from "./MaviRemoteSettings.svelte";
  import UsageLimitResumeSetting from "./UsageLimitResumeSetting.svelte";
  import ConversationIndexSetting from "./ConversationIndexSetting.svelte";
  import AgentStartSettings from "./AgentStartSettings.svelte";
  import AgentGitWrapperSetting from "./AgentGitWrapperSetting.svelte";
  import CursorCommandGateSetting from "./CursorCommandGateSetting.svelte";
  import LaunchGuardSetting from "./LaunchGuardSetting.svelte";
  import MaviCiWatchSetting from "./MaviCiWatchSetting.svelte";
  import SpendBreakerSettings from "./SpendBreakerSettings.svelte";
  import ManviPrReviewSetting from "./ManviPrReviewSetting.svelte";
  import AgentSettingSourcesSetting from "./AgentSettingSourcesSetting.svelte";
  import AgentModelSettings from "./AgentModelSettings.svelte";
  import GlobalCleaner from "./GlobalCleaner.svelte";
  import HygieneDefaultsPanel from "./HygieneDefaultsPanel.svelte";
  import KeybindingsSettings from "./KeybindingsSettings.svelte";
  import CustomLaunchersEditor from "./settings/CustomLaunchersEditor.svelte";
  import DiagnosticsBundleCard from "./settings/DiagnosticsBundleCard.svelte";
  import IntegrationsSettingsSection from "./settings/IntegrationsSettingsSection.svelte";

  const loadWorkspaceImporter = () => import("./settings/WorkspaceImportModal.svelte");
  let workspaceImporterOpen = $state(false);
  let workspaceImporterMounted = $state(false);
  $effect(() => {
    if (workspaceImporterOpen) workspaceImporterMounted = true;
  });
  import AwakeSettings from "./AwakeSettings.svelte";

  let {
    isOpen = false,
    requestedSection = null,
    requestedSetting = null,
    onClose,
  }: {
    isOpen?: boolean;
    requestedSection?: SettingsSectionId | null;
    requestedSetting?: string | null;
    onClose?: () => void;
  } = $props();

  // Identifiers that are data, not copy: the first agent tool to try, and the
  // two CLIs the install ladder manages.
  const FIRST_AGENT_TOOL = "waylode_insights";
  // Backend setting keys the two limit rows write; `AgentLimitSetting` owns the IPC.
  const LIMIT_FIELDS = { liveRuns: "max_live_runs", terminalSessions: "max_terminal_sessions" } as const;
  // The catalog ids of the host-load input rows, one per governor input.
  const HOST_LOAD_INPUT_ROWS = [
    "host-load-swap",
    "host-load-compressor",
    "host-load-cpu",
    "host-load-thermal",
    "host-load-battery",
    "host-load-disk",
    "host-load-disk-fill",
    "host-load-disk-coverage",
  ] as const;
  // The host-load input id behind the compressor row: a stored threshold key, not copy.
  const COMPRESSOR_INPUT = "compressor_segments" as const;
  const CLI_NAMES = { codeMap: "devmap", policy: "manvi" } as const;

  let activeSection = $state<SettingsSectionId>("appearance");

  $effect(() => {
    const onOpenSettings = (event: Event) => {
      const detail = (event as CustomEvent<{ section?: unknown; setting?: unknown }>).detail;
      const section = detail?.section;
      if (!isSettingsSectionId(section)) return;
      const setting = typeof detail?.setting === "string" && detail.setting.length > 0 ? detail.setting : null;
      void openDestination(section, setting);
    };
    window.addEventListener("waylode:open-settings", onOpenSettings);
    return () => window.removeEventListener("waylode:open-settings", onOpenSettings);
  });

  $effect(() => {
    if (isOpen && requestedSection && isSettingsSectionId(requestedSection)) {
      const section = requestedSection;
      const setting = typeof requestedSetting === "string" && requestedSetting.length > 0 ? requestedSetting : null;
      untrack(() => {
        void openDestination(section, setting);
      });
    }
  });
  let themePreference = $state<ThemePreference>(themeStore.preference());
  // Only the very first open shows "Checking…"; later opens keep the last known
  // state while the read-back runs, so the toggle does not blink disabled.
  let launchAtLogin = $state<LaunchAtLogin>({ state: "loading" });
  const launchRow = $derived(describeLaunchAtLogin(launchAtLogin));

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

  async function refreshLaunchAtLogin() {
    launchAtLogin = await readLaunchAtLogin();
  }

  async function setLaunchAtLogin(next: boolean) {
    launchAtLogin = await writeLaunchAtLogin(next);
  }

  $effect(() => {
    if (isOpen) void refreshLaunchAtLogin();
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

  // Keyed on the preference itself (identity-compared; the store keeps the
  // value across unrelated writes). A bare `$interfaceStore` read re-ran this
  // on every preference write and put the saved template back over one the
  // reader was still typing.
  const preferredEditor = $derived($interfaceStore.preferredEditor);
  $effect(() => {
    const pref = preferredEditor;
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
   * The card holding a specific `data-setting` row within `section`. Looked up
   * via `dataset.setting` rather than an attribute selector so arbitrary deep-link
   * values cannot throw, and stopping at the panel so the dialog's own `gp-card`
   * is never returned.
   */
  function settingCard(section: SettingsSectionId, setting: string): HTMLElement | null {
    const panelEl = document.getElementById(`settings-panel-${section}`);
    if (!panelEl) return null;
    const row = Array.from(panelEl.querySelectorAll<HTMLElement>("[data-setting]")).find(
      (el) => el.dataset.setting === setting,
    );
    if (!row) return null;
    const card = row.closest<HTMLElement>(".gp-card");
    return card && card !== panelEl && panelEl.contains(card) ? card : row;
  }

  /**
   * Switches to `section` and, when a `setting` target is provided, reveals and
   * focuses its card after the panel renders.
   */
  async function openDestination(section: SettingsSectionId, setting?: string | null) {
    query = "";
    activeSection = section;
    if (!setting) return;
    await tick();
    if (!isOpen || activeSection !== section) return;
    const card = settingCard(section, setting);
    if (!card) return;
    if (!card.hasAttribute("tabindex")) card.tabIndex = -1;
    revealCard(card);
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

  /** Result of the most recent manual check; null until one is pressed or synced. */
  let manualUpdateResult = $state<UpdateCheck | null>(null);
  let updateOpenError = $state<string | null>(null);
  let checkingUpdate = $state(false);
  let updateBusy = $derived(checkingUpdate || $updateCheckInFlight);
  /** A channel the organization pins is the one Rust checks, whatever the preference says. */
  let activeUpdateChannel = $derived(
    $enterprisePolicyStore.status?.pinned_channel ??
      resolveActiveUpdateChannel($updaterChannelStatus, $interfaceStore.includeBetaUpdates),
  );
  let displayedUpdate = $derived.by(() => {
    const candidate = manualUpdateResult ?? $lastUpdateCheck;
    if (!candidate) return null;
    // A failed check names the preferred channel. Under a pin there is only the
    // pinned one, so the failure is about it and must not disappear.
    const failedUnderPin = !candidate.checked && !!$enterprisePolicyStore.status?.pinned_channel;
    if (!failedUnderPin && !updateChannelMatches(candidate.channel, activeUpdateChannel)) return null;
    return candidate;
  });
  let updateStatus = $derived<UpdateStatus | null>(
    displayedUpdate ? describeUpdateCheck(displayedUpdate) : null,
  );
  let updateUrl = $derived(displayedUpdate?.releaseUrl ?? "");
  let installGuidance = $derived(
    displayedUpdate ? describeInstallGuidance(displayedUpdate) : null,
  );
  let checksumsCommand = $derived(
    displayedUpdate ? formatChecksumsCommand(displayedUpdate, $hostPlatform.os) : null,
  );
  let updateAlreadySkipped = $derived(
    displayedUpdate
      ? isDismissed(displayedUpdate, $interfaceStore.dismissedUpdateVersion)
      : false,
  );
  let installedBuildChannel = $derived(isBetaVersion(APP_VERSION) ? "beta" : "stable");
  let lastCheckedLabel = $derived(
    $interfaceStore.lastUpdateCheckAt > 0
      ? new Date($interfaceStore.lastUpdateCheckAt).toLocaleString()
      : "Never",
  );
  let updaterChannelInfo = $derived($updaterChannelStatus);
  let updaterReadiness = $state<UpdateReadiness | null>(null);
  let updaterActionBusy = $state(false);
  let updaterActionMessage = $state<string | null>(null);
  let updaterActionError = $state<string | null>(null);
  let activeOssChannel = $derived<OssReleaseChannel>(
    updaterChannelInfo?.channel === "oss-beta"
      ? "oss-beta"
      : updaterChannelInfo?.channel === "oss-stable"
        ? "oss-stable"
        : activeUpdateChannel.endsWith("beta")
          ? "oss-beta"
          : "oss-stable",
  );
  let updaterChannelError = $state<string | null>(null);
  let restriction = $derived(updateRestriction($enterprisePolicyStore.status));
  /**
   * The channel to show as chosen: null when it could not be read, and for a
   * pinned one not read yet, because the preference is not what applies there.
   */
  let shownChannel = $derived(
    updaterChannelError !== null
      ? null
      : restriction.channelLocked
        ? (updaterChannelInfo?.channel ?? null)
        : activeOssChannel,
  );
  /** False until Rust says otherwise: without an answer there is no apply button. */
  let inPlaceUpdates = $derived(updaterChannelError === null && canUpdateInPlace(updaterChannelInfo));
  /**
   * What kind of install this is does not change when the channel cannot be
   * read, and going back must stay possible then: a rejected policy fails that read.
   */
  let canRollBack = $derived(canUpdateInPlace(updaterChannelInfo));
  let rollbackDisabled = $derived(
    updaterActionBusy || !canRollBack || !updaterChannelInfo?.rollback_available,
  );
  let applyStagedDisabled = $derived(
    updaterActionBusy ||
      restriction.updatesOff ||
      !inPlaceUpdates ||
      !updaterChannelInfo?.staged_version ||
      updaterReadiness?.ready_to_restart === false,
  );
  let ptydPreservationNote = $derived(
    updaterReadiness?.ptyd_note || "waylode-ptyd preserves terminal sessions across restart.",
  );
  /** Counted up when the Cursor command check is saved, so the connect panel reads its plan again. */
  let cursorGateSaves = $state(0);
  let mcpInfo = $state<McpInfo | null>(null);
  let mcpError = $state<string | null>(null);
  let mcpCopied = $state("");
  let mcpCopyTimer: ReturnType<typeof setTimeout> | undefined;

  let hiddenViews = $derived($interfaceStore.hiddenViews);

  $effect(() => {
    // Clearing stale manual status whenever the user switches release channels.
    void activeUpdateChannel;
    manualUpdateResult = null;
    updateOpenError = null;
  });

  $effect(() => {
    // Clear any prior external-open error when a new update result lands.
    void displayedUpdate;
    updateOpenError = null;
  });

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

  $effect(() => {
    if (!isOpen || activeSection !== "updates") return;
    void loadEnterprisePolicy();
    void refreshUpdaterChannelInfo();
  });

  $effect(() => {
    if (!isOpen) return;
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void onUpdaterStatusChanged((ev) => {
      if (disposed) return;
      if (ev.phase === "staged" || ev.phase === "applied" || ev.phase === "rolled_back") {
        void refreshUpdaterChannelInfo();
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  });

  async function refreshUpdaterChannelInfo() {
    // A plain browser has no updater to ask, which is not a failure to report.
    if (!isTauri()) return;
    try {
      const info = await carryBetaPreference(await getUpdaterChannelStatus());
      updaterChannelError = null;
      updaterChannelStatus.set(info);
      const isBeta = info.channel.endsWith("beta");
      if ($interfaceStore.includeBetaUpdates !== isBeta) {
        interfaceStore.setIncludeBetaUpdates(isBeta);
      }
      if (canUpdateInPlace(info) && info.staged_version) {
        try {
          updaterReadiness = await getUpdaterReadiness();
        } catch {
          // Readiness remains inspectable on demand if initial probe fails.
        }
      }
    } catch (error) {
      updaterChannelError = formatError(error);
    }
  }

  async function switchUpdaterChannel(channel: OssReleaseChannel) {
    if (updaterActionBusy || restriction.channelLocked) return;
    updaterActionBusy = true;
    updaterActionError = null;
    updaterActionMessage = null;
    try {
      const info = await setUpdaterChannel(channel);
      updaterChannelError = null;
      updaterChannelStatus.set(info);
      updaterReadiness = null;
      const isBeta = info.channel.endsWith("beta");
      if ($interfaceStore.includeBetaUpdates !== isBeta) {
        interfaceStore.setIncludeBetaUpdates(isBeta);
      }
      updaterActionMessage = `Switched release channel to ${info.channel}.`;
    } catch (error) {
      updaterActionError = formatError(error);
    } finally {
      updaterActionBusy = false;
    }
  }

  async function runStageVerifiedUpdate() {
    if (updaterActionBusy || restriction.updatesOff || !inPlaceUpdates) return;
    updaterActionBusy = true;
    updaterActionError = null;
    updaterActionMessage = null;
    try {
      const staged = await stageVerifiedUpdate();
      updaterActionMessage = `Verified and staged Waylode ${staged.version} (${staged.channel}).`;
      await refreshUpdaterChannelInfo();
      updaterReadiness = await getUpdaterReadiness();
    } catch (error) {
      updaterActionError = formatError(error);
    } finally {
      updaterActionBusy = false;
    }
  }

  async function runCheckUpdaterReadiness() {
    if (updaterActionBusy) return;
    updaterActionBusy = true;
    updaterActionError = null;
    try {
      updaterReadiness = await getUpdaterReadiness();
    } catch (error) {
      updaterActionError = formatError(error);
    } finally {
      updaterActionBusy = false;
    }
  }

  async function runApplyStagedUpdate() {
    if (applyStagedDisabled) return;
    updaterActionBusy = true;
    updaterActionError = null;
    updaterActionMessage = null;
    try {
      const outcome = await applyStagedUpdate();
      updaterActionMessage = outcome.applied
        ? `Applied Waylode ${outcome.version}. Restart to launch the updated build.`
        : `Update swap did not complete (rolled back: ${outcome.rolled_back}).`;
      await refreshUpdaterChannelInfo();
    } catch (error) {
      updaterActionError = formatError(error);
    } finally {
      updaterActionBusy = false;
    }
  }

  async function runRollbackLastSwap() {
    if (rollbackDisabled) return;
    const previousVersion = updaterChannelInfo?.rollback_version;
    const targetLabel = previousVersion ? `Waylode ${previousVersion}` : "the previous version";
    const confirmed = await askConfirm({
      title: "Rollback last update swap?",
      message: `This will replace the current binaries with the saved backup of ${targetLabel}. Restart Waylode after rollback completes.`,
      confirmLabel: previousVersion ? `Rollback to ${previousVersion}` : "Rollback",
      destructive: true,
    });
    if (!confirmed) return;
    updaterActionBusy = true;
    updaterActionError = null;
    updaterActionMessage = null;
    try {
      const outcome = await rollbackLastUpdateSwap();
      updaterActionMessage = `Restored Waylode ${outcome.restored_version}.`;
      updaterReadiness = null;
      await refreshUpdaterChannelInfo();
    } catch (error) {
      updaterActionError = formatError(error);
    } finally {
      updaterActionBusy = false;
    }
  }

  async function resetSettingsSection(entry: { id: SettingsSectionId; label: string }) {
    const sectionId = entry.id;
    if (!SECTION_RESET_FIELDS[sectionId]) return;
    // The release channel is Rust's to keep, so the reset and its Undo go there.
    if (sectionId === "updates" && isTauri()) {
      const before = updaterChannelInfo?.channel;
      const switches = !restriction.channelLocked && (!before || before === "oss-beta");
      resetSectionWithUndo(entry.label, ["checkForUpdates"], () => {
        if (switches && before === "oss-beta") void switchUpdaterChannel(before);
      });
      if (switches) await switchUpdaterChannel("oss-stable");
      return;
    }
    resetSectionWithUndo(entry.label, SECTION_RESET_FIELDS[entry.id]!);
  }

  async function runManualUpdateCheck() {
    if (updateBusy || restriction.updatesOff) return;
    const expectedChannel = activeUpdateChannel;
    checkingUpdate = true;
    manualUpdateResult = null;
    updateOpenError = null;
    updaterActionError = null;
    try {
      const result = await checkForAppUpdate({ manual: true });
      if (activeUpdateChannel !== expectedChannel) return;
      manualUpdateResult = result;
      if (result.checked) {
        interfaceStore.markUpdateChecked(Date.now());
        void refreshUpdaterChannelInfo();
      }
    } finally {
      checkingUpdate = false;
    }
  }

  async function openExternalUrl(url: string) {
    if (!url) return;
    updateOpenError = null;
    try {
      await openExternal(url);
    } catch (error) {
      updateOpenError = formatError(error);
    }
  }

  function skipAvailableUpdate() {
    if (!displayedUpdate?.checked || !displayedUpdate.updateAvailable) return;
    interfaceStore.dismissUpdateVersion(displayedUpdate.latestVersion);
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
    layout: PanelsTopLeft,
    views: Eye,
    features: ToggleRight,
    mods: Puzzle,
    extensions: Blocks,
    terminal: SquareTerminal,
    profiles: Sliders,
    graph: GitBranch,
    diff: FileCode,
    analysis: FlaskConical,
    keybindings: Keyboard,
    agents: Plug,
    integrations: KeyRound,
    permissions: Lock,
    hygiene: ShieldCheck,
    awake: Moon,
    updates: RefreshCw,
  };

  const SIDEBAR_SIDE_OPTIONS = [
    { value: "left" as const, label: "Left", title: "Dock sidebar on the left edge" },
    { value: "right" as const, label: "Right", title: "Dock sidebar on the right edge" },
  ];

  const STATUS_WIDGET_LABELS: readonly { id: StatusBarWidgetId; label: string }[] = [
    { id: "language", label: "Language bar" },
    { id: "cadence", label: "Commit cadence" },
    { id: "host_load", label: "Host load meter" },
    { id: "manvi", label: "Manvi badge" },
    { id: "palette", label: "Palette button" },
    { id: "shortcuts", label: "Shortcuts button" },
  ];

  const SURFACE_VISIBILITY_OPTIONS: readonly { id: GlobalSurfaceName; label: string }[] = [
    { id: "fleet", label: "Fleet" },
    { id: "agents", label: "Agents" },
    { id: "tasks", label: "Tasks" },
  ];

  function moveViewOrder(index: number, delta: -1 | 1) {
    const order = [...$interfaceStore.viewOrder];
    const target = index + delta;
    if (target < 0 || target >= order.length) return;
    const [moved] = order.splice(index, 1);
    order.splice(target, 0, moved);
    interfaceStore.setViewOrder(order);
  }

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

  const GRAPH_ORDER_OPTIONS: readonly { value: GraphOrder; label: string; title: string }[] = [
    { value: "topo", label: "By branch", title: "Keep each branch's commits together" },
    { value: "mainline_first", label: "Main first", title: "List your current branch and main near the top" },
    { value: "date", label: "By date", title: "List the newest commits first, whichever branch they are on" },
  ];

  const GRAPH_LANE_OPTIONS: readonly { value: LaneLayout; label: string; title: string }[] = [
    { value: "compact", label: "Compact", title: "Use as few columns as possible" },
    {
      value: "head_beside_main",
      label: "Current branch beside main",
      title: "Draw the branch you have checked out in the second column",
    },
  ];

  const REF_CAP_OPTIONS: readonly { value: `${GraphRefCap}`; label: string; title: string }[] = [
    {
      value: "auto",
      label: "Auto",
      title: "Automatically cap at 32 most-recently-active branches/remotes when a repository exceeds 50 refs",
    },
    {
      value: "32",
      label: "32",
      title: "Keep HEAD, mainline, pinned refs, and up to 32 most-recently-active branches/remotes",
    },
    {
      value: "64",
      label: "64",
      title: "Keep HEAD, mainline, pinned refs, and up to 64 most-recently-active branches/remotes",
    },
    {
      value: "unlimited",
      label: "Unlimited",
      title: "Walk and draw every branch and remote ref with no cap",
    },
  ];

  const LINEAR_RUN_COLLAPSE_OPTIONS: readonly {
    value: LinearRunCollapseMode;
    label: string;
    title: string;
  }[] = [
    {
      value: "auto",
      label: "Auto",
      title: "Collapse unlabelled single-parent linear runs automatically when history exceeds 5,000 commits",
    },
    {
      value: "on",
      label: "Always",
      title: "Always collapse unlabelled single-parent linear runs into expandable summary rows",
    },
    {
      value: "off",
      label: "Off",
      title: "Render every commit row individually without collapsing linear runs",
    },
  ];

  const STATUS_BAR_OPTIONS: readonly { value: StatusBarMode; label: string; title: string }[] = [
    { value: "full", label: "Full", title: "Branch, changes, commit cadence and shortcut hints" },
    { value: "minimal", label: "Compact", title: "Branch and anything needing attention only" },
    { value: "hidden", label: "Hidden", title: "No status bar unless something needs attention" },
  ];

  const HEADER_LABEL_OPTIONS: readonly {
    value: HeaderLabelMode;
    label: string;
    title: string;
  }[] = [
    { value: "auto", label: "Automatic", title: "Show words on header buttons when the window is wide enough" },
    { value: "icons", label: "Icons only", title: "Keep header buttons to their icons at every width" },
  ];

  const DIAGNOSTICS_OPTIONS: readonly {
    value: DiagnosticsButtonMode;
    label: string;
    title: string;
  }[] = [
    { value: "always", label: "Always", title: "Keep the diagnostics button in the header" },
    {
      value: "issues",
      label: "When recorded",
      title: "Show it only once an error or warning has been recorded",
    },
  ];

  const CODE_PERCENTAGE_OPTIONS: readonly {
    value: CodePercentageMode;
    label: string;
    title: string;
  }[] = [
    {
      value: "code-only",
      label: "Only code files",
      title: "Exclude Markdown, notes, and documentation from code percentage",
    },
    {
      value: "all",
      label: "Include notes",
      title: "Include markdowns and notes with an explanatory note",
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
            aria-label="Peek workspace and wallpaper behind Settings"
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
                    onclick={() => void resetSettingsSection(entry)}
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
              {:else if entry.id === "layout"}
                <div class="flex flex-col gap-4">
                  <section
                    class="gp-card p-4 flex flex-col gap-1"
                    hidden={!any(["status-icon", "hide-dock", "status-icon-counts", "launch-at-login"])}
                  >
                    <h3 class="gp-label mb-1">Background and startup</h3>
                  <div data-setting="status-icon" hidden={!shown("status-icon")}>
                    <SettingToggle
                      label={statusIconSettingLabel($hostPlatform.os)}
                      description="Show repository status while Waylode is in the background. Closing the window hides it; use Quit to exit."
                      ariaLabel={`Show ${statusIconLocationName($hostPlatform.os)} status icon`}
                      checked={$interfaceStore.showStatusIcon}
                      onchange={(next) => interfaceStore.setShowStatusIcon(next)}
                    />
                  </div>
                  <!-- Both rows act only while the status icon is on, so they sit
                       under it, indented. -->
                  <div class="flex flex-col gap-1 pl-4">
                    <div data-setting="hide-dock" hidden={!shown("hide-dock")}>
                      <SettingToggle
                        label="Hide Dock icon while closed"
                        description="Keep Waylode in the menu bar only after you close the window. Opening Waylode from the status panel restores the Dock."
                        ariaLabel="Hide Dock icon while the main window is closed"
                        checked={$interfaceStore.hideDockWhenClosed}
                        disabled={!$interfaceStore.showStatusIcon}
                        onchange={(next) => interfaceStore.setHideDockWhenClosed(next)}
                      />
                    </div>
                    <div data-setting="status-icon-counts" hidden={!shown("status-icon-counts")}>
                      <SettingToggle
                        label="Show counts beside the icon"
                        description={`Optional changed and conflict counts next to the ${statusIconLocationName($hostPlatform.os)} glyph. Off by default.`}
                        ariaLabel={`Show counts beside the ${statusIconLocationName($hostPlatform.os)} status icon`}
                        checked={$interfaceStore.statusIconCounts}
                        disabled={!$interfaceStore.showStatusIcon}
                        onchange={(next) => interfaceStore.setStatusIconCounts(next)}
                      />
                    </div>
                  </div>
                  <div data-setting="launch-at-login" hidden={!shown("launch-at-login")}>
                    <SettingToggle
                      label="Open at login"
                      description={`Start Waylode when you sign in. Uses ${launchAtLoginMechanism($hostPlatform.os)}; the operating system is the source of truth.`}
                      ariaLabel="Open Waylode at login"
                      checked={launchAtLogin.state === "on"}
                      disabled={launchRow.disabled}
                      onchange={(next) => void setLaunchAtLogin(next)}
                    />
                    {#if launchRow.note}
                      <p
                        class="mt-1 text-micro {launchRow.note.tone === 'warn' ? 'text-warn' : 'text-textMuted'}"
                        role="status"
                      >
                        {launchRow.note.text}
                      </p>
                    {/if}
                  </div>
                  </section>

                  <section
                    class="gp-card p-4 flex flex-col gap-4"
                    hidden={!any(["header-labels", "diagnostics-button"])}
                  >
                    <h3 class="gp-label">Header</h3>
                  <div data-setting="header-labels" hidden={!shown("header-labels")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Button labels</div>
                    <SettingSegment
                      ariaLabel="Header button labels"
                      options={HEADER_LABEL_OPTIONS}
                      value={$interfaceStore.headerLabels}
                      onselect={(mode) => interfaceStore.setHeaderLabels(mode)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      Automatic shows words on the header's buttons from 1100 px of window width
                      and icons below it.
                    </p>
                  </div>

                  <div data-setting="diagnostics-button" hidden={!shown("diagnostics-button")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Diagnostics button</div>
                    <SettingSegment
                      ariaLabel="Diagnostics button visibility"
                      options={DIAGNOSTICS_OPTIONS}
                      value={$interfaceStore.diagnosticsButton}
                      onselect={(mode) => interfaceStore.setDiagnosticsButton(mode)}
                    />
                  </div>
                  </section>

                  <section
                    class="gp-card p-4 flex flex-col gap-1"
                    hidden={!any(["status-bar", "language-bar", "harness-badges"])}
                  >
                    <h3 class="gp-label mb-1">Status bar</h3>
                  <div data-setting="status-bar" hidden={!shown("status-bar")} class="pb-2">
                    <div class="text-textPrimary text-meta font-medium mb-2">Detail</div>
                    <SettingSegment
                      ariaLabel="Status bar detail"
                      options={STATUS_BAR_OPTIONS}
                      value={$interfaceStore.statusBarMode}
                      onselect={(mode) => interfaceStore.setStatusBarMode(mode)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      A hidden bar still comes back for a parked merge or rebase, unresolved
                      conflicts, or a stalled file watcher — decluttering never costs you a
                      warning.
                    </p>
                  </div>
                    <div data-setting="language-bar" hidden={!shown("language-bar")}>
                      <SettingToggle
                        label="Language mix"
                        description="Dominant language in the status bar; click it for the full breakdown."
                        ariaLabel="Show the language mix in the status bar"
                        checked={$interfaceStore.showLanguageBar}
                        onchange={(next) => interfaceStore.setShowLanguageBar(next)}
                      />
                      {#if $interfaceStore.showLanguageBar}
                        <div class="mt-1 mb-2 pl-4 flex flex-col gap-1.5">
                          <div class="text-textPrimary text-meta font-medium">Code percentage basis</div>
                          <SettingSegment
                            ariaLabel="Code percentage calculation options"
                            options={CODE_PERCENTAGE_OPTIONS}
                            value={$interfaceStore.codePercentageMode}
                            onselect={(mode) => interfaceStore.setCodePercentageMode(mode)}
                          />
                          <p class="text-textMuted text-micro">
                            {$interfaceStore.codePercentageMode === "code-only"
                              ? "Percentages reflect only programming code files; markdowns and notes are excluded."
                              : "Note: Markdowns and note files are counted toward percentages with an explanatory note."}
                          </p>
                        </div>
                      {/if}
                    </div>
                    <div data-setting="harness-badges" hidden={!shown("harness-badges")}>
                      <SettingToggle
                        label="Manvi status"
                        description="Policy and local-model status: in the status bar on a repository, in the title bar on Fleet, Agents and Tasks."
                        ariaLabel="Show Manvi status"
                        checked={$interfaceStore.showHarnessBadges}
                        onchange={(next) => interfaceStore.setShowHarnessBadges(next)}
                      />
                    </div>
                  </section>

                  <section
                    class="gp-card p-4 flex flex-col gap-1"
                    hidden={!any(["repo-tabs", "stack-worktree-tabs", "collapse-inactive-group-tabs", "collapse-inactive-include-shells"])}
                  >
                    <h3 class="gp-label mb-1">Repository tabs</h3>
                    <div data-setting="repo-tabs" hidden={!shown("repo-tabs")}>
                      <SettingToggle
                        label="Hide repository tabs when alone"
                        description="Drops the tab strip while only one repository is open."
                        ariaLabel="Hide the repository tab strip while a single repository is open"
                        checked={$interfaceStore.autoHideRepoTabs}
                        onchange={(next) => interfaceStore.setAutoHideRepoTabs(next)}
                      />
                    </div>
                    <div data-setting="stack-worktree-tabs" hidden={!shown("stack-worktree-tabs")}>
                      <SettingToggle
                        label="Stack worktree tabs"
                        description="Worktrees of one repository share a tab with a switcher, instead of a tab each."
                        ariaLabel="Stack the worktrees of one repository into a single tab"
                        checked={$interfaceStore.stackWorktreeTabs}
                        onchange={(next) => interfaceStore.setStackWorktreeTabs(next)}
                      />
                    </div>
                    <div data-setting="collapse-inactive-group-tabs" hidden={!shown("collapse-inactive-group-tabs")}>
                      <SettingToggle
                        label="Collapse inactive tabs in groups"
                        description="In tab groups, collapses inactive tabs into the group header to focus on active tabs."
                        ariaLabel="Collapse inactive tabs in tab groups to focus on active tabs"
                        checked={$interfaceStore.collapseInactiveGroupTabs}
                        onchange={(next) => interfaceStore.setCollapseInactiveGroupTabs(next)}
                      />
                    </div>
                    <div data-setting="collapse-inactive-include-shells" hidden={!shown("collapse-inactive-include-shells")}>
                      <SettingToggle
                        label="Collapse tabs with active shells"
                        description="When collapsing inactive tabs in groups, also collapse tabs running background terminal shells."
                        ariaLabel="Collapse inactive tabs with active terminal shells"
                        checked={$interfaceStore.collapseInactiveIncludeShells}
                        onchange={(next) => interfaceStore.setCollapseInactiveIncludeShells(next)}
                      />
                    </div>
                  </section>

                  <section
                    class="gp-card p-4 flex flex-col gap-3"
                    hidden={!shown("workspace-chrome")}
                  >
                    <h3 class="gp-label">Workspace frame &amp; status bar widgets</h3>
                    <div data-setting="workspace-chrome" hidden={!shown("workspace-chrome")} class="flex flex-col gap-3">
                      <div class="flex items-center justify-between gap-4">
                        <div>
                          <div class="text-xs font-medium text-textPrimary">Sidebar placement</div>
                          <p class="text-micro text-textMuted">Dock the primary sidebar on the left or right side.</p>
                        </div>
                        <SettingSegment
                          ariaLabel="Sidebar placement"
                          options={SIDEBAR_SIDE_OPTIONS}
                          value={$interfaceStore.sidebarSide}
                          onselect={(side) => interfaceStore.setSidebarSide(side)}
                        />
                      </div>
                      <SettingToggle
                        label="Zen focus mode"
                        description={`Hide header, sidebar, and status bar chrome for focused code or diff reading ${shortcutTextLabel("(⌥⇧Z)", $hostPlatform.os)}.`}
                        ariaLabel="Toggle Zen focus mode"
                        checked={$interfaceStore.zenMode}
                        onchange={(next) => interfaceStore.setZenMode(next)}
                      />
                      <div>
                        <div class="text-textPrimary text-meta font-medium mb-1.5">Status bar widgets</div>
                        <div class="grid grid-cols-2 sm:grid-cols-3 gap-x-4 gap-y-1">
                          {#each STATUS_WIDGET_LABELS as w (w.id)}
                            <Checkbox
                              label={w.label}
                              ariaLabel="Show {w.label} in status bar"
                              checked={$interfaceStore.statusBarWidgets[w.id]}
                              onchange={(next) => interfaceStore.setStatusBarWidget(w.id, next)}
                            />
                          {/each}
                        </div>
                      </div>
                    </div>
                  </section>
                </div>
              {:else if entry.id === "views"}
                <div class="flex flex-col gap-4">
                <div class="gp-card p-4 flex flex-col gap-4" data-setting="view-visibility" hidden={!shown("view-visibility")}>
                  <p class="text-textMuted text-micro leading-relaxed">
                    Unchecking a view removes it from the header only. It stays reachable from
                    the command palette ({shortcutTextLabel("⌘K", $hostPlatform.os)}) and the View menu, the view you are currently in
                    always shows, and Work reappears on its own while conflicts are
                    unresolved — its Dashboard leads with the conflict editor until they are.
                  </p>

                  <!-- One flat list: the header is four tabs, so grouping
                       them under "header tabs" / "header menu" headings would
                       be describing a distinction that no longer exists. -->
                  <div class="grid grid-cols-2 gap-x-6 gap-y-1">
                    {#each VIEW_NAV as item (item.id)}
                      {@const isShown = !hiddenViews.includes(item.id)}
                      <Checkbox
                        label={item.label}
                        ariaLabel="Show {item.label} in the header"
                        checked={isShown}
                        onchange={(picked) => interfaceStore.setViewHidden(item.id, !picked)}
                      />
                    {/each}
                  </div>

                  <div class="flex items-center justify-between gap-3">
                    <span class="text-textMuted text-micro">
                      {hiddenViews.length === 0
                        ? "Every view is listed in the header."
                        : `${hiddenViews.length} view${hiddenViews.length === 1 ? "" : "s"} hidden from the header.`}
                    </span>
                    <button
                      type="button"
                      onclick={() => interfaceStore.showAllViews()}
                      disabled={hiddenViews.length === 0}
                      class="gp-btn shrink-0" data-size="sm"
                    >
                      Show all
                    </button>
                  </div>
                </div>
                <div class="gp-card p-4 flex flex-col gap-4" data-setting="view-sections" hidden={!shown("view-sections")}>
                  <div>
                    <h3 class="gp-label mb-1">Header view order</h3>
                    <div class="flex flex-col gap-1">
                      {#each $interfaceStore.viewOrder as tab, idx (tab)}
                        {@const label = VIEW_NAV.find((v) => v.id === tab)?.label ?? tab}
                        <div class="flex items-center justify-between py-1 px-2 rounded-lg bg-background/40 border border-edge">
                          <span class="text-xs text-textPrimary">{label}</span>
                          <div class="flex items-center gap-1">
                            <button type="button" class="gp-icon-btn" disabled={idx === 0} onclick={() => moveViewOrder(idx, -1)} aria-label="Move {label} earlier">
                              <ArrowUp size={12} />
                            </button>
                            <button type="button" class="gp-icon-btn" disabled={idx === $interfaceStore.viewOrder.length - 1} onclick={() => moveViewOrder(idx, 1)} aria-label="Move {label} later">
                              <ArrowDown size={12} />
                            </button>
                          </div>
                        </div>
                      {/each}
                    </div>
                  </div>
                  <div>
                    <h3 class="gp-label mb-1">Global surfaces in header</h3>
                    <div class="grid grid-cols-3 gap-2">
                      {#each SURFACE_VISIBILITY_OPTIONS as surf (surf.id)}
                        <Checkbox
                          label={surf.label}
                          ariaLabel="Show {surf.label} in header"
                          checked={!$interfaceStore.hiddenSurfaces.includes(surf.id)}
                          onchange={(picked) => interfaceStore.setSurfaceHidden(surf.id, !picked)}
                        />
                      {/each}
                    </div>
                  </div>
                  <div>
                    <div class="flex items-center justify-between mb-1">
                      <h3 class="gp-label">Hidden view sections</h3>
                      {#if $interfaceStore.hiddenSections.length > 0}
                        <button type="button" class="gp-btn" data-size="sm" onclick={() => interfaceStore.showAllSections()}>Show all sections</button>
                      {/if}
                    </div>
                    <div class="grid grid-cols-2 gap-x-6 gap-y-1">
                      {#each Object.values(REGISTERED_VIEWS) as view (view.id)}
                        {#each view.sections ?? [] as section (section.id)}
                          {@const key = `${view.id}:${section.id}`}
                          <Checkbox
                            label="{view.label} → {section.label}"
                            ariaLabel="Show {view.label} {section.label}"
                            checked={!$interfaceStore.hiddenSections.includes(key)}
                            onchange={(picked) => interfaceStore.setSectionHidden(view.id, section.id, !picked)}
                          />
                        {/each}
                      {/each}
                    </div>
                  </div>
                </div>
                </div>
              {:else if entry.id === "features"}
                <div class="flex flex-col gap-4">
                  <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-views" hidden={!shown("features-views")}>
                    <FeatureSettings group="views" />
                  </div>
                  <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-sections" hidden={!shown("features-sections")}>
                    <FeatureSettings group="sections" />
                  </div>
                  <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-surfaces" hidden={!shown("features-surfaces")}>
                    <FeatureSettings group="surfaces" />
                  </div>
                  <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-hide" hidden={!shown("features-hide")}>
                    <FeatureSettings group="hide" />
                  </div>
                  <div class="gp-card p-4 flex flex-col gap-4" data-setting="features-background" hidden={!shown("features-background")}>
                    <FeatureSettings group="background" />
                  </div>
                </div>
              {:else if entry.id === "mods"}
                <div data-setting="mods-manager" hidden={!shown("mods-manager")}>
                  {#if isOpen && activeSection === "mods"}
                    <LazyMount load={loadModsSection} name="Mods manager" />
                  {/if}
                </div>
              {:else if entry.id === "extensions"}
                <div data-setting="extensions-manager" hidden={!shown("extensions-manager")}>
                  {#if isOpen && activeSection === "extensions"}
                    <LazyMount load={loadExtensionsSection} name="VS Code extensions" />
                  {/if}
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
                  <div data-setting="terminal-browser" hidden={!shown("terminal-browser")}>
                    {#if isOpen && activeSection === "terminal"}
                      <LazyMount load={loadBrowserSection} name="Browser settings" />
                    {/if}
                  </div>
                </div>
              {:else if entry.id === "profiles"}
                <div class="flex flex-col gap-4">
                  <div data-setting="profiles-presets" hidden={!shown("profiles-presets")}>
                    {#if isOpen && activeSection === "profiles"}
                      <LazyMount load={loadProfilesSection} name="Profiles & sync" props={{ part: "presets" }} />
                    {/if}
                  </div>
                  <div data-setting="profiles-folder" hidden={!shown("profiles-folder")}>
                    {#if isOpen && activeSection === "profiles"}
                      <LazyMount load={loadFolderSyncSection} name="Settings sync" />
                    {/if}
                  </div>
                  <div data-setting="profiles-portable" hidden={!shown("profiles-portable")}>
                    {#if isOpen && activeSection === "profiles"}
                      <LazyMount load={loadProfilesSection} name="Profiles & sync" props={{ part: "portable" }} />
                    {/if}
                  </div>
                </div>
              {:else if entry.id === "graph"}
                <div class="flex flex-col gap-4">
                  <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["graph-width", "ref-scope", "graph-order", "graph-columns", "ref-cap", "linear-run-collapse"])}>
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
                  <div data-setting="graph-order" hidden={!shown("graph-order")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Commit order</div>
                    <SettingSegment
                      ariaLabel="Commit order"
                      options={GRAPH_ORDER_OPTIONS}
                      value={$interfaceStore.graphOrder}
                      onselect={(order) => interfaceStore.setGraphOrder(order)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      By branch keeps each branch's commits together. Main first shows your
                      current branch and main near the top even when an unmerged branch is
                      long. By date follows commit dates and can draw more crossings.
                    </p>
                  </div>
                  <div data-setting="graph-columns" hidden={!shown("graph-columns")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Branch columns</div>
                    <SettingSegment
                      ariaLabel="Branch columns"
                      options={GRAPH_LANE_OPTIONS}
                      value={$interfaceStore.graphLaneLayout}
                      onselect={(layout) => interfaceStore.setGraphLaneLayout(layout)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      Current branch beside main keeps the branch you have checked out in the
                      second column and puts your local branches before remote ones. Columns move
                      when you switch branches, and the graph can be wider.
                    </p>
                  </div>
                  <div data-setting="ref-cap" hidden={!shown("ref-cap")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Branch &amp; remote cap</div>
                    <SettingSegment
                      ariaLabel="Branch and remote cap"
                      options={REF_CAP_OPTIONS}
                      value={`${$interfaceStore.graphRefCap}`}
                      onselect={(choice) => {
                        const cap = parseGraphRefCap(choice);
                        if (cap !== null) interfaceStore.setGraphRefCap(cap);
                      }}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      In repositories with many worktrees or branches, bounding the walked
                      refs keeps graph column width readable while always keeping HEAD, the default
                      mainline branch, and pinned refs.
                    </p>
                  </div>
                  <div data-setting="linear-run-collapse" hidden={!shown("linear-run-collapse")}>
                    <div class="text-textPrimary text-meta font-medium mb-2">Collapse linear runs</div>
                    <SettingSegment
                      ariaLabel="Collapse linear runs"
                      options={LINEAR_RUN_COLLAPSE_OPTIONS}
                      value={$interfaceStore.graphCollapseLinearRuns}
                      onselect={(mode) => interfaceStore.setGraphCollapseLinearRuns(mode)}
                    />
                    <p class="text-textMuted text-micro mt-1.5">
                      Collapses unlabelled straight-line commit runs into expandable summary
                      rows to reduce payload size and decode time on large histories.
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
                </div>
              {:else if entry.id === "diff"}
                <div class="flex flex-col gap-4">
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

                  <section class="gp-card p-4 flex flex-col gap-1" hidden={!any(["markdown-code-colors", "markdown-math"])}>
                    <h3 class="gp-label mb-1">Markdown</h3>
                    <div data-setting="markdown-code-colors" hidden={!shown("markdown-code-colors")}>
                      <SettingToggle
                        label="Color code in Markdown"
                        description="Colors fenced code in rendered Markdown and names its language. Off, it stays plain. Colors step aside while you search inside a file."
                        ariaLabel="Color code in Markdown"
                        checked={$interfaceStore.markdownCodeColors}
                        onchange={(next) => interfaceStore.setMarkdownCodeColors(next)}
                      />
                    </div>
                    <div data-setting="markdown-math" hidden={!shown("markdown-math")}>
                      <SettingToggle
                        label="Typeset math in Markdown"
                        description="Shows LaTeX between dollar signs and in math blocks as formulas. Off, or when one can't be typeset, you see its LaTeX source."
                        ariaLabel="Typeset math in Markdown"
                        checked={$interfaceStore.markdownMath}
                        onchange={(next) => interfaceStore.setMarkdownMath(next)}
                      />
                    </div>
                  </section>
                </div>
              {:else if entry.id === "analysis"}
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
                      repoPath={$currentRepoPath}
                    />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["turn-checkpoints", "claim-guards", "launch-guard"])}>
                  <h3 class="gp-label">Agent safety and checkpoints</h3>
                  <div data-setting="turn-checkpoints" hidden={!shown("turn-checkpoints")}>
                    <TurnCheckpointsSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="claim-guards" hidden={!shown("claim-guards")}>
                    <ClaimGuardSettings active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="launch-guard" hidden={!shown("launch-guard")}>
                    <LaunchGuardSetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["agent-live-runs", "terminal-sessions", "keep-terminals", "agent-shell-reads", "agent-delegation", "usage-limit-resume", "conversation-index", "mavi-manvi-threads", "mavi-claude", "agent-starts", "compiler-cache", "spend-breakers"])}>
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
                  <div data-setting="agent-delegation" hidden={!shown("agent-delegation")}>
                    <AgentDelegationSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="mavi-manvi-threads" hidden={!shown("mavi-manvi-threads")}>
                    <MaviManviSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="mavi-remote" hidden={!shown("mavi-remote")}>
                    <MaviRemoteSettings active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="mavi-claude" hidden={!shown("mavi-claude")}>
                    <MaviClaudeSettings active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="usage-limit-resume" hidden={!shown("usage-limit-resume")}>
                    <UsageLimitResumeSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="conversation-index" hidden={!shown("conversation-index")}>
                    <ConversationIndexSetting active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="agent-starts" hidden={!shown("agent-starts")}>
                    <AgentStartSettings active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="compiler-cache" hidden={!shown("compiler-cache")}>
                    <CompilerCacheSettings active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="spend-breakers" hidden={!shown("spend-breakers")}>
                    <SpendBreakerSettings
                      active={isOpen && activeSection === "agents"}
                      repoPath={$currentRepoPath}
                    />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["session-alerts", "bell-asks", "mavi-ci-watch"])}>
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
                  <div data-setting="mavi-ci-watch" hidden={!shown("mavi-ci-watch")}>
                    <MaviCiWatchSetting active={isOpen && activeSection === "agents"} />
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
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["workspace-importer", "diagnostics-bundle", "crash-reports"])}>
                  <div data-setting="workspace-importer" hidden={!shown("workspace-importer")} class="flex items-center justify-between gap-3 flex-wrap">
                    <div>
                      <h4 class="gp-label">Workspace &amp; MCP Importer</h4>
                      <p class="text-micro text-textMuted">
                        Preview and import repositories and MCP servers from Cursor, VS Code, GitKraken, GitHub Desktop, Sublime Merge, Claude Code, Codex, and others.
                      </p>
                    </div>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => (workspaceImporterOpen = true)}
                      data-testid="open-workspace-importer-btn"
                    >
                      Import from Cursor / VS Code / GitKraken…
                    </button>
                  </div>
                  <div data-setting="diagnostics-bundle" hidden={!shown("diagnostics-bundle")}>
                    <DiagnosticsBundleCard />
                  </div>
                  <div data-setting="crash-reports" hidden={!shown("crash-reports")}>
                    <SettingToggle
                      label="Offer to report crashes"
                      description="On by default. After a crash, the next launch shows what Waylode recorded, for you to edit. Nothing is sent unless you press a send button."
                      ariaLabel="Offer to report crashes after Waylode quits unexpectedly"
                      checked={$interfaceStore.offerCrashReports}
                      onchange={(next) => interfaceStore.setOfferCrashReports(next)}
                    />
                  </div>
                </section>
                <div data-setting="manvi-policy" hidden={!shown("manvi-policy")}>
                  <ManviConnection onNavigate={() => onClose?.()} />
                </div>
                <div data-setting="local-model-servers" hidden={!shown("local-model-servers")}>
                  <LocalModelServers />
                </div>
                <div data-setting="auto-verify" hidden={!shown("auto-verify")}>
                  <AutoVerifySettings active={isOpen && activeSection === "agents"} />
                </div>
                <div data-setting="manvi-steward" hidden={!shown("manvi-steward")}>
                  <ManviStewardSettings active={isOpen && activeSection === "agents"} repoPath={$currentRepoPath} />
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
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["host-load"])}>
                  <div data-setting="host-load" hidden={!shown("host-load")}>
                    <HostLoadSetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["idle-memory"])}>
                  <div data-setting="idle-memory" hidden={!shown("idle-memory")}>
                    <IdleMemorySetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(HOST_LOAD_INPUT_ROWS)}>
                  <h3 class="gp-label">Host load inputs</h3>
                  <div data-setting="host-load-swap" hidden={!shown("host-load-swap")}>
                    <HostLoadInputSetting input="swap" active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-compressor" hidden={!shown("host-load-compressor")}>
                    <HostLoadInputSetting input={COMPRESSOR_INPUT} active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-cpu" hidden={!shown("host-load-cpu")}>
                    <HostLoadInputSetting input="load" active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-thermal" hidden={!shown("host-load-thermal")}>
                    <HostLoadInputSetting input="thermal" active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-battery" hidden={!shown("host-load-battery")}>
                    <HostLoadInputSetting input="battery" active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-disk" hidden={!shown("host-load-disk")}>
                    <HostLoadInputSetting input="disk" active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-disk-fill" hidden={!shown("host-load-disk-fill")}>
                    <HostLoadDiskGuardSetting guard="fill" active={isOpen && activeSection === "agents"} />
                  </div>
                  <div data-setting="host-load-disk-coverage" hidden={!shown("host-load-disk-coverage")}>
                    <HostLoadDiskGuardSetting guard="coverage" active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["watch-scope"])}>
                  <div data-setting="watch-scope" hidden={!shown("watch-scope")}>
                    <WatchScopeSetting />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["trusted-folders"])}>
                  <div data-setting="trusted-folders" hidden={!shown("trusted-folders")}>
                    <TrustedFoldersSetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["mcp-plugin", "cursor-command-gate", "agent-git-wrapper"])}>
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
                        role="alert"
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
                                  <span role="alert" class="text-warn break-all" data-testid="plugin-error">{mcpInfo.plugin_error.trim()}</span>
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
                      <AgentConnectPanel active={isOpen && activeSection === "agents"} revision={cursorGateSaves} />
                    </div>
                  </div>
                  <div data-setting="cursor-command-gate" hidden={!shown("cursor-command-gate")}>
                    <CursorCommandGateSetting
                      active={isOpen && activeSection === "agents"}
                      onsaved={() => (cursorGateSaves += 1)}
                    />
                  </div>
                  <div data-setting="agent-git-wrapper" hidden={!shown("agent-git-wrapper")}>
                    <AgentGitWrapperSetting active={isOpen && activeSection === "agents"} />
                  </div>
                </section>
                <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["external-tools", "manvi-pr-review"])}>
                  <div data-setting="external-tools" hidden={!shown("external-tools")} class="flex flex-col gap-2">
                    <h4 class="gp-label">
                      External CLIs
                    </h4>
                    <p class="text-textMuted text-micro">
                      Install or update <span class="font-mono">{CLI_NAMES.codeMap}</span> (the code map) and
                      <span class="font-mono">{CLI_NAMES.policy}</span> (policy checks) via the install ladder:
                      PATH → prebuilt release → local checkout. A prebuilt release is offered only if this
                      version can check it. Env vars still win over saved config.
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
                        repoPath={$currentRepoPath}
                        active={isOpen && activeSection === "agents"}
                      />
                    </div>
                  </div>
                  <div data-setting="manvi-pr-review" hidden={!shown("manvi-pr-review")}>
                    <ManviPrReviewSetting active={isOpen && activeSection === "agents"} />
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
              {:else if entry.id === "integrations"}
                <div class="flex flex-col gap-4">
                  <div data-setting="integration-gitlab" hidden={!shown("integration-gitlab")}>
                    <IntegrationsSettingsSection provider="gitlab" active={isOpen && activeSection === "integrations"} />
                  </div>
                  <div data-setting="integration-bitbucket" hidden={!shown("integration-bitbucket")}>
                    <IntegrationsSettingsSection provider="bitbucket" active={isOpen && activeSection === "integrations"} />
                  </div>
                  <div data-setting="integration-linear" hidden={!shown("integration-linear")}>
                    <IntegrationsSettingsSection provider="linear" active={isOpen && activeSection === "integrations"} />
                  </div>
                  <div data-setting="integration-jira" hidden={!shown("integration-jira")}>
                    <IntegrationsSettingsSection provider="jira" active={isOpen && activeSection === "integrations"} />
                  </div>
                </div>
              {:else if entry.id === "permissions"}
                <div class="flex flex-col gap-4">
                  <section class="gp-card p-4" hidden={!any(["organization-policy"])}>
                    <div data-setting="organization-policy" hidden={!shown("organization-policy")}>
                      <EnterprisePolicySection active={isOpen && activeSection === "permissions"} />
                    </div>
                  </section>
                  <PermissionsSettings
                    active={isOpen && activeSection === "permissions"}
                    {shown}
                    filtering={!filter.all}
                  />
                </div>
              {:else if entry.id === "hygiene"}
                <div class="flex flex-col gap-4">
                  <div class="gp-card p-4" data-setting="hygiene-defaults" hidden={!shown("hygiene-defaults")}>
                    {#if isOpen && activeSection === "hygiene"}<HygieneDefaultsPanel />{/if}
                  </div>
                  <div class="gp-card p-4" data-setting="global-cleaner" hidden={!shown("global-cleaner")}><GlobalCleaner active={isOpen && activeSection === "hygiene"} /></div>
                </div>
              {:else if entry.id === "awake"}
                <AwakeSettings
                  {shown}
                  filtering={!filter.all}
                  active={isOpen && activeSection === "awake"}
                />
              {:else if entry.id === "updates"}
                <section
                  class="gp-card p-4 flex flex-col gap-2"
                  hidden={!any(["update-check", "update-betas", "update-now", "update-oss-updater"])}
                >
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <h3 class="gp-label">Releases</h3>
                    <div class="flex items-center gap-2 text-micro text-textMuted">
                      <span class="font-mono text-textPrimary" data-installed-version>v{APP_VERSION}</span>
                      <span class="px-1.5 py-0.5 rounded bg-surfaceHover capitalize">{installedBuildChannel}</span>
                      <span>Last checked: {lastCheckedLabel}</span>
                    </div>
                  </div>
                  {#if restriction.channelLocked}
                    <div
                      id="updates-managed-note"
                      class="rounded-xl border border-edge bg-surfaceHover/35 px-3 py-2.5 flex items-start gap-2 text-micro"
                      role="note"
                      data-testid="updates-managed-note"
                    >
                      <Lock size={12} class="shrink-0 mt-0.5 text-textMuted" aria-hidden="true" />
                      <div class="min-w-0">
                        <div class="text-meta font-medium text-textPrimary">Managed by your organization</div>
                        <p class="text-textMuted break-words mt-0.5">{restriction.reason}</p>
                      </div>
                    </div>
                  {:else if $enterprisePolicyStore.error}
                    <p class="text-micro text-danger break-words" role="alert">
                      Couldn't read the organization policy, so what it restricts here is unknown. {$enterprisePolicyStore.error}
                    </p>
                  {/if}
                  <div data-setting="update-check" hidden={!shown("update-check")}>
                    <SettingToggle
                      label="Check for new releases"
                      description="Off by default. When on, Waylode contacts its own public repository at most once a day to compare release tags. It never downloads or installs anything."
                      ariaLabel="Automatically check for new Waylode releases"
                      checked={$interfaceStore.checkForUpdates}
                      disabled={restriction.updatesOff}
                      onchange={(next) => interfaceStore.setCheckForUpdates(next)}
                    />
                  </div>

                  <div data-setting="update-betas" hidden={!shown("update-betas")}>
                    <SettingToggle
                      label="Include beta releases"
                      description="Off by default. When on, a check also tells you about betas, which come before each stable release and get less testing. Applies to automatic checks and Check now."
                      ariaLabel="Include beta releases in update checks"
                      checked={activeUpdateChannel.endsWith("beta")}
                      disabled={updaterActionBusy || restriction.channelLocked}
                      onchange={(next) => void switchUpdaterChannel(next ? "oss-beta" : "oss-stable")}
                    />
                  </div>

                  <div
                    data-setting="update-now"
                    hidden={!shown("update-now")}
                    class="py-1.5 flex items-center justify-between gap-3"
                  >
                    <span class="text-textPrimary text-meta font-medium">Check now</span>
                    <button
                      type="button"
                      onclick={runManualUpdateCheck}
                      disabled={updateBusy || restriction.updatesOff}
                      aria-describedby={restriction.updatesOff ? "updates-managed-note" : undefined}
                      class="gp-btn flex items-center gap-1.5" data-size="sm"
                    >
                      <RefreshCw size={11} class={updateBusy ? "animate-spin" : ""} />
                      {updateBusy ? "Checking…" : "Check"}
                    </button>
                  </div>

                  {#if updateStatus}
                    <div
                      class="text-micro {updateStatus.kind === 'available'
                        ? 'text-accent'
                        : updateStatus.kind === 'failed'
                          ? 'text-danger'
                          : 'text-textMuted'}"
                      role="status"
                    >
                      {updateStatus.message}
                      {#if updateStatus.kind === "available" && updateUrl}
                        <button
                          type="button"
                          onclick={() => openExternalUrl(updateUrl)}
                          class="underline underline-offset-2 hover:text-textPrimary ml-1"
                        >
                          View release
                        </button>
                        {#if !updateAlreadySkipped}
                          <button
                            type="button"
                            onclick={skipAvailableUpdate}
                            class="underline underline-offset-2 text-textMuted hover:text-textPrimary ml-2"
                          >
                            Skip this version
                          </button>
                        {:else}
                          <span class="ml-2 text-textMuted">(Skipped)</span>
                        {/if}
                      {:else if updateStatus.kind === "failed" && updateUrl}
                        <button
                          type="button"
                          onclick={() => openExternalUrl(updateUrl)}
                          class="underline underline-offset-2 hover:text-textPrimary ml-1"
                        >
                          Open releases page
                        </button>
                      {/if}
                    </div>
                  {/if}

                  {#if updateOpenError}
                    <div class="text-micro text-danger" role="alert">
                      {updateOpenError}
                    </div>
                  {/if}

                  <div data-setting="update-oss-updater" hidden={!shown("update-oss-updater")}>
                  <div
                    class="mt-1 rounded-xl border border-edge bg-background/60 p-3.5 flex flex-col gap-3 text-micro"
                    data-updater-panel="oss"
                  >
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <h4 class="text-meta font-semibold text-textPrimary">{inPlaceUpdates ? "Signed in-app updater" : "Release channel"}</h4>
                      <span class="font-mono text-textMuted" data-updater-channel-status>
                        {shownChannel ?? (updaterChannelError !== null ? "unknown" : "not read yet")}{#if inPlaceUpdates && updaterChannelInfo?.staged_version}{" · "}staged v{updaterChannelInfo.staged_version}{/if}
                      </span>
                    </div>

                    <div class="flex flex-wrap items-center justify-between gap-3">
                      <span class="text-textMuted">Release channel</span>
                      <div
                        role="group"
                        aria-label="OSS release channel"
                        aria-describedby={restriction.channelLocked ? "updates-managed-note" : undefined}
                        class="inline-flex p-0.5 rounded-lg bg-surface border border-edge"
                      >
                        {#each OSS_RELEASE_CHANNELS as ch}
                          <button
                            type="button"
                            disabled={updaterActionBusy || restriction.channelLocked}
                            aria-pressed={shownChannel === ch}
                            onclick={() => switchUpdaterChannel(ch)}
                            data-updater-channel={ch}
                            class="px-2.5 py-1 rounded-md font-mono text-micro transition-colors disabled:opacity-40 disabled:cursor-not-allowed {shownChannel === ch
                              ? 'bg-surfaceHover text-textPrimary font-medium'
                              : 'text-textMuted hover:text-textPrimary'}"
                          >
                            {ch}
                          </button>
                        {/each}
                      </div>
                    </div>

                    {#if updaterChannelError !== null}
                      <p class="text-danger break-words" role="alert" data-updater-channel-error>
                        Couldn't read the release channel: {updaterChannelError}
                      </p>
                    {/if}

                    <div
                      class="flex flex-wrap items-center justify-between gap-2 py-2 px-3 rounded-lg bg-surface border border-edge"
                      role="status"
                      data-updater-readiness
                    >
                      {#if restriction.updatesOff}
                        <span class="text-textMuted">Waylode will not check for or install updates while your organization's policy blocks them.</span>
                      {:else if !inPlaceUpdates}
                        <span class="text-textMuted">New versions are installed from their release page.</span>
                        <button
                          type="button"
                          onclick={() => openExternalUrl(updateUrl || RELEASES_URL)}
                          class="underline underline-offset-2 text-textPrimary hover:text-accent"
                          data-updater-action="release-page"
                        >
                          Open release page
                        </button>
                      {:else if updaterReadiness && !updaterReadiness.ready_to_restart}
                        <div class="flex items-center gap-2 text-warn font-medium">
                          <span class="w-2 h-2 rounded-full bg-warn shrink-0" aria-hidden="true"></span>
                          <span>Restart deferred: {updaterReadiness.defer_reasons.join(", ") || updaterReadiness.status}</span>
                        </div>
                        <span class="text-textMuted">{ptydPreservationNote}</span>
                      {:else if updaterReadiness?.ready_to_restart}
                        <div class="flex items-center gap-2 text-textPrimary font-medium">
                          <span class="w-2 h-2 rounded-full bg-accent shrink-0" aria-hidden="true"></span>
                          <span>Ready to restart</span>
                        </div>
                        <span class="text-textMuted">{ptydPreservationNote}</span>
                      {:else}
                        <div class="flex items-center gap-2 text-textPrimary font-medium">
                          <span class="w-2 h-2 rounded-full bg-accent shrink-0" aria-hidden="true"></span>
                          <span>Minisign verified in-app updates</span>
                        </div>
                        <span class="text-textMuted">{ptydPreservationNote}</span>
                      {/if}
                    </div>

                    {#if canRollBack}
                    <div class="flex flex-wrap items-center gap-2">
                      {#if inPlaceUpdates}
                      <button
                        type="button"
                        disabled={updaterActionBusy || restriction.updatesOff || !displayedUpdate?.updateAvailable}
                        onclick={runStageVerifiedUpdate}
                        class="gp-btn"
                        data-size="sm"
                        data-updater-action="stage"
                      >
                        Download &amp; stage
                      </button>
                      <button
                        type="button"
                        disabled={updaterActionBusy || restriction.updatesOff}
                        onclick={runCheckUpdaterReadiness}
                        class="gp-btn"
                        data-size="sm"
                        data-updater-action="readiness"
                      >
                        Check readiness
                      </button>
                      <button
                        type="button"
                        disabled={applyStagedDisabled}
                        onclick={runApplyStagedUpdate}
                        class="gp-btn-primary"
                        data-size="sm"
                        data-updater-action="apply"
                      >
                        Apply staged update
                      </button>
                      {/if}
                      <button
                        type="button"
                        disabled={rollbackDisabled}
                        onclick={runRollbackLastSwap}
                        class="gp-btn"
                        data-size="sm"
                        data-updater-action="rollback"
                      >
                        Rollback last swap
                      </button>
                    </div>
                    {/if}

                    {#if inPlaceUpdates && $updaterStatusEvent && $updaterStatusEvent.phase !== "idle"}
                      <div class="text-textMuted" role="status" data-updater-phase={$updaterStatusEvent.phase}>
                        Phase: <span class="font-mono text-textPrimary">{$updaterStatusEvent.phase}</span>
                        {#if $updaterStatusEvent.message}
                          — {$updaterStatusEvent.message}
                        {/if}
                      </div>
                    {/if}

                    {#if updaterActionMessage}
                      <div class="text-textMuted" role="status">{updaterActionMessage}</div>
                    {/if}

                    {#if updaterActionError}
                      <div class="text-danger flex flex-wrap items-center gap-1.5" role="alert">
                        <span>{updaterActionError}</span>
                        <button
                          type="button"
                          onclick={() => openExternalUrl(updateUrl || RELEASES_URL)}
                          class="underline underline-offset-2 text-textPrimary hover:text-accent"
                        >
                          Open GitHub Releases
                        </button>
                      </div>
                    {/if}
                  </div>
                  </div>

                  {#if installGuidance && displayedUpdate}
                    <div class="mt-1 rounded-lg border border-edge bg-background/60 p-3 flex flex-col gap-2 text-micro">
                      <div class="flex items-center justify-between gap-2">
                        <span class="font-medium text-textPrimary">{installGuidance.title}</span>
                        {#if displayedUpdate.checksumsUrl}
                          <button
                            type="button"
                            onclick={() => openExternalUrl(displayedUpdate.checksumsUrl ?? "")}
                            class="underline underline-offset-2 text-textMuted hover:text-textPrimary"
                          >
                            SHA256SUMS.txt
                          </button>
                        {/if}
                      </div>
                      <p class="text-textMuted leading-relaxed">{installGuidance.steps}</p>
                      {#if checksumsCommand}
                        <div class="flex items-center justify-between gap-2 rounded border border-edge bg-surface px-2 py-1.5 font-mono text-meta text-textPrimary">
                          <code class="truncate">{checksumsCommand}</code>
                          <button
                            type="button"
                            onclick={() => copyMcp("update-checksum", checksumsCommand)}
                            class="gp-btn shrink-0 flex items-center gap-1"
                            data-size="sm"
                            aria-label="Copy SHA-256 verification command"
                          >
                            {#if mcpCopied === "update-checksum"}
                              <Check size={11} />
                              Copied
                            {:else}
                              <Copy size={11} />
                              Copy
                            {/if}
                          </button>
                        </div>
                      {/if}
                      {#if installGuidance.warning}
                        <p class="flex items-start gap-1.5 text-warn leading-relaxed">
                          <AlertTriangle size={12} class="shrink-0 mt-0.5" />
                          <span>{installGuidance.warning}</span>
                        </p>
                      {/if}
                    </div>
                  {/if}
                </section>
                <section class="gp-card p-4" hidden={!any(["licences"])}>
                  <div data-setting="licences" hidden={!shown("licences")}><LicencesSetting /></div>
                </section>
              {/if}
              <ExtensionSlot slot="settings:section-content" props={{ sectionId: entry.id, searchQuery: query }} />
            </div>
          {/each}
          {#each $extensionSettingsSections as extSection (extSection.id)}
            <div
              id="settings-panel-ext-{extSection.id}"
              role="tabpanel"
              data-waylode-extension-section={extSection.id}
              hidden={noMatches}
            >
              <LazyMount
                load={extSection.load}
                name={extSection.label}
                props={{ active: isOpen, searchQuery: query }}
              />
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
        <div class="flex items-center gap-2">
          <ExtensionSlot slot="settings:section-footer" props={{ sectionId: activeSection }} />
          <button onclick={onClose} class="gp-btn" data-size="sm">Done</button>
        </div>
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
