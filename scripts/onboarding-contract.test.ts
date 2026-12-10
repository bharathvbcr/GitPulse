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
    expect(gate).toContain("onMount(() => tour.initialize());");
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

  it("gates CoachMark and showFirstRunCard behind ProductTour/SetupWizard and relocates CoachMark to top-center", () => {
    const app = read("src/App.svelte");
    const gate = read("src/lib/components/onboarding/ProductTourGate.svelte");

    expect(gate).toContain("open = $bindable(false)");
    expect(gate).toContain("open = $tour.open;");

    expect(app).toContain("let productTourOpen = $state(false);");
    expect(app).toContain("const onboardingModalOpen = $derived(productTourOpen || $setupWizard.open);");
    expect(app).toContain("bind:open={productTourOpen}");

    const gateIdx = app.indexOf("{#if !onboardingModalOpen}");
    const coachIdx = app.indexOf("<CoachMark", gateIdx);
    const firstRunIdx = app.indexOf("{#if $showFirstRunCard}", gateIdx);
    expect(gateIdx).toBeGreaterThan(-1);
    expect(coachIdx).toBeGreaterThan(gateIdx);
    expect(firstRunIdx).toBeGreaterThan(coachIdx);

    expect(app).toContain('class="top-14 left-1/2 -translate-x-1/2"');
    expect(app).not.toContain('class="bottom-10 right-6"');
  });
});
