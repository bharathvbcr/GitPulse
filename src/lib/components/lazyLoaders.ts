import type { MountLoader } from "@waylode/ui/components/LazyMount.svelte";

/**
 * Loaders for components kept out of the entry chunk (see lazyChunks.test.ts).
 *
 * Declared once, here, because `LazyMount` caches a component by the IDENTITY of
 * its loader: the warm-up below, the call sites and the harnesses must all hand
 * it these very functions, or a "warmed" chunk would be fetched again as a
 * second, separately cached copy.
 */
export const loadProductTour: MountLoader = () => import("@waylode/ui/components/onboarding/ProductTour.svelte");
export const loadMergeBranchDialog: MountLoader = () => import("@waylode/ui/components/MergeBranchDialog.svelte");
export const loadNativeNotificationBridge: MountLoader = () => import("@waylode/ui/components/NativeNotificationBridgeView.svelte");
/**
 * Draws only after a crash or reboot left agent sessions interrupted, and reads
 * the session ledger itself once mounted, so it needs nothing from App to start:
 * the ledger code (and the notice) load after first paint instead of before it.
 */
export const loadInterruptedAgentsNotice: MountLoader = () => import("@waylode/ui/components/InterruptedAgentsNotice.svelte");
/** Draws only after a crash, and asks the backend itself once mounted. */
export const loadCrashReportDialog: MountLoader = () => import("@waylode/ui/components/CrashReportDialog.svelte");
export const loadViewGuideArt: MountLoader = () => import("@waylode/ui/components/ViewGuideArt.svelte");
export const loadHostLoadSegment: MountLoader = () => import("@waylode/ui/components/HostLoadSegment.svelte");
export const loadRepoLogoBrowser: MountLoader = () => import("@waylode/ui/components/RepoLogoBrowser.svelte");
export const loadRepoLogoChoices: MountLoader = () => import("@waylode/ui/components/RepoLogoChoices.svelte");
export const loadBlastRadiusPanel: MountLoader = () => import("@waylode/ui/components/BlastRadiusPanel.svelte");
export const loadWorkspaceActions: MountLoader = () => import("@waylode/ui/components/WorkspaceActions.svelte");
export const loadLanguageSegment: MountLoader = () => import("@waylode/ui/components/LanguageSegment.svelte");
export const loadSlotHost: MountLoader = () => import("@waylode/ui/components/mods/SlotHost.svelte");
export const loadWorkspacePresetPicker: MountLoader = () =>
  import("@waylode/ui/components/onboarding/WorkspacePresetPicker.svelte");
export const loadHookRunNotice: MountLoader = () => import("@waylode/ui/components/HookRunNotice.svelte");
export const loadIdentityPrompt: MountLoader = () => import("@waylode/ui/components/IdentityPrompt.svelte");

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
