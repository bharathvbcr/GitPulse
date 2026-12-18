import { describe, expect, it } from "vitest";
import {
  loadBlastRadiusPanel,
  loadEnvironmentReadinessStrip,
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
  ["ProductTour", loadProductTour, () => import("./onboarding/ProductTour.svelte")],
  ["MergeBranchDialog", loadMergeBranchDialog, () => import("./MergeBranchDialog.svelte")],
  ["NativeNotificationBridgeView", loadNativeNotificationBridge, () => import("./NativeNotificationBridgeView.svelte")],
  ["InterruptedAgentsNotice", loadInterruptedAgentsNotice, () => import("./InterruptedAgentsNotice.svelte")],
  ["ViewGuideArt", loadViewGuideArt, () => import("./ViewGuideArt.svelte")],
  ["HostLoadSegment", loadHostLoadSegment, () => import("./HostLoadSegment.svelte")],
  ["RepoLogoBrowser", loadRepoLogoBrowser, () => import("./RepoLogoBrowser.svelte")],
  ["RepoLogoChoices", loadRepoLogoChoices, () => import("./RepoLogoChoices.svelte")],
  ["BlastRadiusPanel", loadBlastRadiusPanel, () => import("./BlastRadiusPanel.svelte")],
  ["LanguageSegment", loadLanguageSegment, () => import("./LanguageSegment.svelte")],
  ["SlotHost", loadSlotHost, () => import("./mods/SlotHost.svelte")],
  ["WorkspacePresetPicker", loadWorkspacePresetPicker, () => import("./onboarding/WorkspacePresetPicker.svelte")],
  ["EnvironmentReadinessStrip", loadEnvironmentReadinessStrip, () => import("./onboarding/EnvironmentReadinessStrip.svelte")],
] as const;

describe("deferred component loaders", () => {
  it.each(CASES)("loadX for %s resolves to that component", async (_name, loader, direct) => {
    const [viaLoader, viaImport] = await Promise.all([loader(), direct()]);
    expect(typeof viaLoader.default).toBe("function");
    expect(viaLoader.default).toBe(viaImport.default);
  }, 30_000);
});
