// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  loadAgentCommitMenu,
  loadBlastRadiusPanel,
  loadCommitComposer,
  loadCrashReportDialog,
  loadWorkspaceActions,
  loadRepoPanel,
  loadBranchList,
  loadWorktreesPanel,
  loadMarkdownBody,
  loadRepoTabBarMenus,
  loadRepoGroupPicker,
  loadCoAuthorsPopover,
  loadFileDropTargets,
  loadHarnessBadge,
  loadHostLoadSegment,
  loadInterruptedAgentsNotice,
  loadLanguageSegment,
  loadLiveSpendHud,
  loadMaviBridge,
  loadMergeBranchDialog,
  loadNativeNotificationBridge,
  loadProductTour,
  loadRepoLogoBrowser,
  loadRepoLogoChoices,
  loadSidebarFileMenu,
  loadSidebarPushMenu,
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
  ["LiveSpendHud", loadLiveSpendHud, () => import("./LiveSpendHud.svelte")],
  ["FileDropTargets", loadFileDropTargets, () => import("./FileDropTargets.svelte")],
  ["LanguageSegment", loadLanguageSegment, () => import("./LanguageSegment.svelte")],
  ["SlotHost", loadSlotHost, () => import("./mods/SlotHost.svelte")],
  ["WorkspacePresetPicker", loadWorkspacePresetPicker, () => import("./onboarding/WorkspacePresetPicker.svelte")],
  ["HarnessBadge", loadHarnessBadge, () => import("./HarnessBadge.svelte")],
  ["AgentCommitMenu", loadAgentCommitMenu, () => import("./AgentCommitMenu.svelte")],
  ["CommitComposer", loadCommitComposer, () => import("./CommitComposer.svelte")],
  ["SidebarFileMenu", loadSidebarFileMenu, () => import("./SidebarFileMenu.svelte")],
  ["SidebarPushMenu", loadSidebarPushMenu, () => import("./SidebarPushMenu.svelte")],
  ["MaviBridge", loadMaviBridge, () => import("./mavi/MaviBridge.svelte")],
  ["CrashReportDialog", loadCrashReportDialog, () => import("./CrashReportDialog.svelte")],
  ["WorkspaceActions", loadWorkspaceActions, () => import("./WorkspaceActions.svelte")],
  ["RepoPanel", loadRepoPanel, () => import("./RepoPanel.svelte")],
  ["BranchList", loadBranchList, () => import("./BranchList.svelte")],
  ["WorktreesPanel", loadWorktreesPanel, () => import("./WorktreesPanel.svelte")],
  ["MarkdownBody", loadMarkdownBody, () => import("./MarkdownBody.svelte")],
  ["RepoTabBarMenus", loadRepoTabBarMenus, () => import("./RepoTabBarMenus.svelte")],
  ["RepoGroupPicker", loadRepoGroupPicker, () => import("./RepoGroupPicker.svelte")],
  ["CoAuthorsPopover", loadCoAuthorsPopover, () => import("./CoAuthorsPopover.svelte")],
] as const;

describe("deferred component loaders", () => {
  it.each(CASES)("loadX for %s resolves to that component", async (_name, loader, direct) => {
    const [viaLoader, viaImport] = await Promise.all([loader(), direct()]);
    expect(typeof viaLoader.default).toBe("function");
    expect(viaLoader.default).toBe(viaImport.default);
  }, 30_000);
});
