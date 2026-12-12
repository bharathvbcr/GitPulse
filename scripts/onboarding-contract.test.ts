import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");
describe("onboarding integration and native permission purposes", () => {
  it.each(["Desktop", "Documents", "Downloads"])("explains repository access to %s", folder => {
    const plist = read("src-tauri/Info.plist");
    const purpose = plist.match(new RegExp(`<key>NS${folder}FolderUsageDescription</key>\\s*<string>([^<]+)</string>`))?.[1];
    expect(purpose).toContain("repositories you open");
    expect(purpose).toContain("Git operations you request");
  });
  it("does not introduce unrelated privacy requests or broader webview scopes", () => {
    const plist = read("src-tauri/Info.plist");
    expect(plist).not.toMatch(/NS(Camera|Microphone|AppleEvents)UsageDescription/);
    const capability = JSON.parse(read("src-tauri/capabilities/default.json"));
    expect(capability.windows).toEqual(["main"]);
    expect(capability.remote).toBeUndefined();
  });
  it("mounts the production tour with existing actions", () => {
    const app = read("src/App.svelte");
    // The tour rides its own chunk (19 KB the entry chunk was over budget for):
    // App mounts the gate, which reads the saved tour at launch and loads the
    // tour through the shared loader only once it is open.
    expect(app).toContain('import ProductTour from "./lib/components/onboarding/ProductTourGate.svelte";');
    expect(app).not.toContain('import ProductTour from "./lib/components/onboarding/ProductTour.svelte"');
    expect(app).not.toContain("load={loadProductTour}");
    const gate = read("src/lib/components/onboarding/ProductTourGate.svelte");
    expect(gate).toContain('import { loadProductTour } from "../lazyLoaders";');
    // The gate is the first-run entry point, so it is the one caller that asks
    // the tour to open itself for someone who has not seen it.
    expect(gate).toContain("onMount(() => tour.initialize({ autoOpen: true }));");
    expect(gate).toContain('window.addEventListener("waylode:open-walkthrough"');
    expect(app).toContain("<ProductTour onOpenRepository={() => repoStore.pickAndOpenRepo()}");
    expect(app).toContain("onSettings={() => (isSettingsModalOpen = true)}");
    expect(app).toContain('onTools={() => openSetupWizard("devmap", "explain")}');
    expect(app).toContain("onTasks={() => interfaceStore.setTasksOpen(true)}");
    expect(app).toContain('repoStore.setActiveTab(view)');
    expect(app).toContain('repositoryPath={$repoStore.currentPath}');
    expect(app).toContain('settingsOpen={isSettingsModalOpen}');
    const repoTabs = read("src/lib/components/RepoTabBar.svelte");
    expect(repoTabs).toContain('data-tour="repository"');
    expect(read("src/lib/components/ViewTabBar.svelte")).toContain('data-tour="views"');
    // The surface tabs name their tour stops as data (`tour: ...`, rendered as data-tour).
    expect(repoTabs).toContain('tour: "fleet"');
    expect(repoTabs).toContain('tour: "agents"');
    expect(repoTabs).toContain('tour: "tasks"');
    expect(repoTabs).toContain("data-tour={spec.tour}");
    expect(read("src/lib/components/StatusBar.svelte")).toContain('data-tour="palette"');
  });

  it("keeps the title bar clear of the walkthrough pill and replays from Settings", () => {
    // These two halves are one fact. The pill was the only production caller
    // of productTour.open(), so dropping it without rehoming replay strands
    // the tour the first time anyone defers it.
    const app = read("src/App.svelte");
    expect(app).not.toContain('data-tour="replay"');
    expect(app).not.toContain("productTour.open()");
    expect(app).not.toContain('from "./lib/tools/productTour"');

    const settings = read("src/lib/components/SettingsModal.svelte");
    expect(settings).toContain('import { productTour } from "../tools/productTour";');
    // The row moved into AppearanceSettings; the modal still owns replayWalkthrough and hands it down.
    const appearance = read("src/lib/components/AppearanceSettings.svelte");
    expect(appearance).toContain('data-setting="walkthrough-replay"');
    expect(appearance).toContain("onclick={onReplayTour}");
    expect(settings).toContain("onReplayTour={replayWalkthrough}");
    // Settings has to close before the guide opens: the tour renders below
    // this dialog by design, and its live steps point at controls it covers.
    expect(settings).toMatch(
      /function replayWalkthrough\(\) \{\s*onClose\?\.\(\);\s*productTour\.open\(\);\s*\}/,
    );
  });

  it("offers opt-in walkthrough entry on Welcome, omits the global first-run card, and keeps CoachMark clear of toasts", () => {
    const app = read("src/App.svelte");
    expect(app).toContain('data-testid="welcome-walkthrough-trigger"');
    expect(app).toContain('new CustomEvent("waylode:open-walkthrough")');
    expect(app).not.toContain("showFirstRunCard");
    expect(app).not.toContain("bottom-10 right-6");
    // The palette coach mark is no longer mounted (the Getting started checklist's
    // "Try Command Palette" item replaced it); if it ever returns it must sit
    // below the header, clear of ToastContainer.
    if (app.includes("<CoachMark")) expect(app).toContain('class="top-14 right-6"');
  });
});
