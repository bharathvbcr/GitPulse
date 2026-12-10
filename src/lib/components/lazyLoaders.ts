import type { MountLoader } from "./LazyMount.svelte";

/**
 * Loaders for components kept out of the entry chunk (see lazyChunks.test.ts).
 *
 * Declared once, here, because `LazyMount` caches a component by the IDENTITY of
 * its loader: the warm-up below, the call sites and the harnesses must all hand
 * it these very functions, or a "warmed" chunk would be fetched again as a
 * second, separately cached copy.
 */
export const loadProductTour: MountLoader = () => import("./onboarding/ProductTour.svelte");
export const loadMergeBranchDialog: MountLoader = () => import("./MergeBranchDialog.svelte");
export const loadNativeNotificationBridge: MountLoader = () => import("./NativeNotificationBridgeView.svelte");
/**
 * Draws only after a crash or reboot left agent sessions interrupted, and reads
 * the session ledger itself once mounted, so it needs nothing from App to start:
 * the ledger code (and the notice) load after first paint instead of before it.
 */
export const loadInterruptedAgentsNotice: MountLoader = () => import("./InterruptedAgentsNotice.svelte");
/** Draws only after a crash, and asks the backend itself once mounted. */
export const loadCrashReportDialog: MountLoader = () => import("./CrashReportDialog.svelte");
export const loadViewGuideArt: MountLoader = () => import("./ViewGuideArt.svelte");
export const loadHostLoadSegment: MountLoader = () => import("./HostLoadSegment.svelte");
export const loadRepoLogoBrowser: MountLoader = () => import("./RepoLogoBrowser.svelte");
export const loadRepoLogoChoices: MountLoader = () => import("./RepoLogoChoices.svelte");
export const loadBlastRadiusPanel: MountLoader = () => import("./BlastRadiusPanel.svelte");
export const loadWorkspaceActions: MountLoader = () => import("./WorkspaceActions.svelte");
export const loadLanguageSegment: MountLoader = () => import("./LanguageSegment.svelte");
export const loadSlotHost: MountLoader = () => import("./mods/SlotHost.svelte");
export const loadWorkspacePresetPicker: MountLoader = () =>
  import("./onboarding/WorkspacePresetPicker.svelte");
export const loadMaviBridge: MountLoader = () => import("./mavi/MaviBridge.svelte");
export const loadRepoPanel: MountLoader = () => import("./RepoPanel.svelte");
export const loadMarkdownBody: MountLoader = () => import("./MarkdownBody.svelte");
export const loadLanguageLogo: MountLoader = () => import("./LanguageLogo.svelte");
export const loadSessionNotificationBridge: MountLoader = () => import("./SessionNotificationBridge.svelte");
export const loadDropOverlay: MountLoader = () => import("./DropOverlay.svelte");
export const loadCoachMark: MountLoader = () => import("./CoachMark.svelte");
export const loadCommitComposer: MountLoader = () => import("./CommitComposer.svelte");
export const loadAgentCommitMenu: MountLoader = () => import("./AgentCommitMenu.svelte");

/** TerminalPanel sub-panes and dock lenses kept out of the monolithic TerminalPanel chunk. */
export const loadBrowserSession: MountLoader = () => import("./BrowserSession.svelte");
export const loadTerminalFilePane: MountLoader = () => import("./TerminalFilePane.svelte");
export const loadDockAgentsSection: MountLoader = () => import("./DockAgentsSection.svelte");
export const loadDockConsoleSection: MountLoader = () => import("./DockConsoleSection.svelte");

/** SettingsModal sections loaded on demand when their section becomes active. */
export const loadAppearanceSettings: MountLoader = () => import("./AppearanceSettings.svelte");
export const loadAwakeSettings: MountLoader = () => import("./AwakeSettings.svelte");
export const loadManviStewardSettings: MountLoader = () => import("./ManviStewardSettings.svelte");
export const loadPermissionsSettings: MountLoader = () => import("./PermissionsSettings.svelte");
export const loadAgentModelSettings: MountLoader = () => import("./AgentModelSettings.svelte");
export const loadSessionAlertSettings: MountLoader = () => import("./SessionAlertSettings.svelte");
export const loadIsolationSettingsSection: MountLoader = () => import("./IsolationSettingsSection.svelte");
export const loadKeybindingsSettings: MountLoader = () => import("./KeybindingsSettings.svelte");

/**
 * Chunks worth having before the first interaction asks for them. Each is
 * opened by a hover or a click, where an import round trip is visible: the guide
 * tooltip would show an empty schematic band, and the merge dialog and the logo
 * browser would lag the button that opened them. The walkthrough is not here;
 * App mounts it at startup, and the host-load strip loads as the status bar mounts.
 */
export const WARMED_LOADERS: readonly MountLoader[] = [
  loadViewGuideArt,
  loadMergeBranchDialog,
  loadRepoLogoBrowser,
];

type Schedule = (task: () => void) => void;

/** Idle time where the webview has it; WKWebView does not, so a short timer there. */
const afterFirstPaint: Schedule = (task) => {
  if (typeof requestIdleCallback === "function") requestIdleCallback(() => task(), { timeout: 4000 });
  else setTimeout(task, 1500);
};

/**
 * Fetches the deferred chunks once the app has painted. A failure here is
 * deliberately quiet: nothing was asked for yet, and the real use goes through
 * `LazyMount`, which retries the import and reports a failure to the user.
 */
export function warmLazyChunks(
  schedule: Schedule = afterFirstPaint,
  loaders: readonly MountLoader[] = WARMED_LOADERS,
): void {
  schedule(() => {
    for (const load of loaders) void load().catch(() => undefined);
  });
}
