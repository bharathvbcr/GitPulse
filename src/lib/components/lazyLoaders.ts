// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
/** The live AI spend pill: its pricing and summary code is about 13 KB unminified, and it has nothing to say before main is ready. */
export const loadLiveSpendHud: MountLoader = () => import("./LiveSpendHud.svelte");
/** Draws only during a file drag, so nothing waits for it at first paint. */
export const loadFileDropTargets: MountLoader = () => import("./FileDropTargets.svelte");
export const loadLanguageSegment: MountLoader = () => import("./LanguageSegment.svelte");
export const loadSlotHost: MountLoader = () => import("./mods/SlotHost.svelte");
export const loadWorkspacePresetPicker: MountLoader = () =>
  import("./onboarding/WorkspacePresetPicker.svelte");
export const loadRepoPanel: MountLoader = () => import("./RepoPanel.svelte");
export const loadBranchList: MountLoader = () => import("./BranchList.svelte");
export const loadWorktreesPanel: MountLoader = () => import("./WorktreesPanel.svelte");
export const loadMarkdownBody: MountLoader = () => import("./MarkdownBody.svelte");
export const loadRepoTabBarMenus: MountLoader = () => import("./RepoTabBarMenus.svelte");
export const loadRepoGroupPicker: MountLoader = () => import("./RepoGroupPicker.svelte");
export const loadCoAuthorsPopover: MountLoader = () => import("./CoAuthorsPopover.svelte");
export const loadHarnessBadge: MountLoader = () => import("./HarnessBadge.svelte");
export const loadAgentCommitMenu: MountLoader = () => import("./AgentCommitMenu.svelte");
export const loadCommitComposer: MountLoader = () => import("./CommitComposer.svelte");
export const loadSidebarFileMenu: MountLoader = () => import("./SidebarFileMenu.svelte");
export const loadSidebarPushMenu: MountLoader = () => import("./SidebarPushMenu.svelte");
export const loadMaviBridge: MountLoader = () => import("./mavi/MaviBridge.svelte");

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
