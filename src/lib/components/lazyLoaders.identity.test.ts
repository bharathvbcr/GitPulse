import { describe, expect, it } from "vitest";
import {
  loadBlastRadiusPanel,
  loadHostLoadSegment,
  loadInterruptedAgentsNotice,
  loadLanguageSegment,
  loadMergeBranchDialog,
  loadNativeNotificationBridge,
  loadProductTour,
  loadRepoLogoBrowser,
  loadRepoLogoChoices,
  loadSlotHost,
  loadViewGuideArt,
  loadWorkspacePresetPicker,
} from "./lazyLoaders";

// Each loader must resolve to the very component its name promises: LazyMount
// mounts whatever default export it gets, so a loader pointed at the wrong file
// would draw the wrong surface without any error.
const CASES = [
  ["ProductTour", loadProductTour, () => import("@waylode/ui/components/onboarding/ProductTour.svelte")],
  ["MergeBranchDialog", loadMergeBranchDialog, () => import("@waylode/ui/components/MergeBranchDialog.svelte")],
  ["NativeNotificationBridgeView", loadNativeNotificationBridge, () => import("@waylode/ui/components/NativeNotificationBridgeView.svelte")],
  ["InterruptedAgentsNotice", loadInterruptedAgentsNotice, () => import("@waylode/ui/components/InterruptedAgentsNotice.svelte")],
  ["ViewGuideArt", loadViewGuideArt, () => import("@waylode/ui/components/ViewGuideArt.svelte")],
  ["HostLoadSegment", loadHostLoadSegment, () => import("@waylode/ui/components/HostLoadSegment.svelte")],
  ["RepoLogoBrowser", loadRepoLogoBrowser, () => import("@waylode/ui/components/RepoLogoBrowser.svelte")],
  ["RepoLogoChoices", loadRepoLogoChoices, () => import("@waylode/ui/components/RepoLogoChoices.svelte")],
  ["BlastRadiusPanel", loadBlastRadiusPanel, () => import("@waylode/ui/components/BlastRadiusPanel.svelte")],
  ["LanguageSegment", loadLanguageSegment, () => import("@waylode/ui/components/LanguageSegment.svelte")],
  ["SlotHost", loadSlotHost, () => import("@waylode/ui/components/mods/SlotHost.svelte")],
  ["WorkspacePresetPicker", loadWorkspacePresetPicker, () => import("@waylode/ui/components/onboarding/WorkspacePresetPicker.svelte")],
] as const;

describe("deferred component loaders", () => {
  it.each(CASES)("loadX for %s resolves to that component", async (_name, loader, direct) => {
    const [viaLoader, viaImport] = await Promise.all([loader(), direct()]);
    expect(typeof viaLoader.default).toBe("function");
    expect(viaLoader.default).toBe(viaImport.default);
  }, 30_000);
});
