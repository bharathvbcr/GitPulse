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
  it("replaces upfront tour and setup modals with contextual inline onboarding", () => {
    const app = read("src/App.svelte");
    expect(app).not.toContain("ProductTourGate");
    expect(app).not.toContain("ProductTour");
    expect(app).not.toContain("SetupWizard");
    expect(app).not.toContain("<CoachMark");
    expect(app).not.toContain("$showFirstRunCard");
    expect(app).toContain("loadWorkspacePresetPicker");
    expect(app).toContain('window.addEventListener("waylode:open-walkthrough", openShortcuts)');
    const shortcuts = read("src/lib/components/ShortcutsModal.svelte");
    expect(shortcuts).toContain("Keyboard shortcuts &amp; guide");
    expect(shortcuts).toContain('window.addEventListener("waylode:open-walkthrough"');
    const mapPanel = read("src/lib/components/RepoMapPanel.svelte");
    expect(mapPanel).toContain("InlineToolSetupPanel");
    const agentsView = read("src/lib/components/AgentsView.svelte");
    expect(agentsView).toContain("InlineToolSetupPanel");
  });

  it("keeps the title bar clear of the walkthrough pill and opens the guide sheet from Settings", () => {
    const app = read("src/App.svelte");
    expect(app).not.toContain('data-tour="replay"');
    expect(app).not.toContain("productTour.open()");
    expect(app).not.toContain('from "./lib/tools/productTour"');

    const settings = read("src/lib/components/SettingsModal.svelte");
    expect(settings).not.toContain('from "../tools/productTour"');
    const appearance = read("src/lib/components/AppearanceSettings.svelte");
    expect(appearance).toContain('data-setting="walkthrough-replay"');
    expect(appearance).toContain("onclick={onReplayTour}");
    expect(settings).toContain("onReplayTour={replayWalkthrough}");
    expect(settings).toMatch(
      /function replayWalkthrough\(\) \{\s*onClose\?\.\(\);\s*window\.dispatchEvent\(new CustomEvent\("waylode:open-walkthrough"\)\);\s*\}/,
    );
  });
});
