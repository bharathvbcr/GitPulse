// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { svelteFiles } from "../src/lib/stores/sourceScan";
import { TOUR_STEPS } from "../src/lib/tools/productTour";
import { selectorForStep } from "../src/lib/tools/productTourTarget";

const ROOT = resolve(import.meta.dirname, "..");
const read = (path: string) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

/** Collect every declared `data-tour` target value in `src/` Svelte components,
 *  including data-driven surface tabs (`tour: "..."` paired with `data-tour={...tour}`). */
function declaredTourTargets(): Set<string> {
  const targets = new Set<string>();
  for (const file of svelteFiles(resolve(ROOT, "src"))) {
    const content = readFileSync(file, "utf8");
    for (const match of content.matchAll(/data-tour=["']([^"']+)["']/g)) {
      targets.add(match[1]);
    }
    if (/data-tour=\{[^}]*\.tour\}/.test(content)) {
      for (const match of content.matchAll(/\btour:\s*["']([^"']+)["']/g)) {
        targets.add(match[1]);
      }
    }
  }
  return targets;
}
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
    expect(app).toContain('repositoryPath={$currentRepoPath}');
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

  it("wires every selectorForStep target and the replay target in src/ and derives Settings step count dynamically", () => {
    const tourSource = read("src/lib/components/onboarding/ProductTour.svelte");
    expect(tourSource).toContain("selectorForStep(");

    const declared = declaredTourTargets();
    const stateVariants = [
      { repositoryVisible: true, agentsOpen: false, fleetOpen: false },
      { repositoryVisible: false, agentsOpen: false, fleetOpen: false },
      { repositoryVisible: true, agentsOpen: true, fleetOpen: false },
      { repositoryVisible: true, agentsOpen: true, fleetOpen: true },
    ];
    const queriedSelectors = new Set<string>(["[data-tour='replay']"]);
    for (const step of TOUR_STEPS) {
      for (const state of stateVariants) {
        const selector = selectorForStep(step, state);
        if (selector && selector !== "[data-tour='unavailable']") {
          queriedSelectors.add(selector);
        }
      }
    }

    for (const selector of queriedSelectors) {
      const match = selector.match(/^\[data-tour='([^']+)'\]$/);
      expect(match, `unexpected selector format: ${selector}`).not.toBeNull();
      const targetName = match![1];
      expect(declared.has(targetName), `missing data-tour="${targetName}" in src/`).toBe(true);
    }

    const app = read("src/App.svelte");
    const titlebarActions = app.slice(
      app.indexOf('class="gp-titlebar-actions'),
      app.indexOf("</header>"),
    );
    const settingsIdx = titlebarActions.indexOf('data-tour="settings"');
    const diagnosticsIdx = titlebarActions.indexOf('badgedIconLabel("Open Diagnostics"');
    expect(settingsIdx).toBeGreaterThan(-1);
    expect(diagnosticsIdx).toBeGreaterThan(-1);
    expect(settingsIdx).toBeLessThan(diagnosticsIdx);
    const settingsTagStart = titlebarActions.lastIndexOf("<button", settingsIdx);
    const settingsTagEnd = titlebarActions.indexOf(">", settingsIdx);
    expect(titlebarActions.slice(settingsTagStart, settingsTagEnd + 1)).toContain(
      'data-waylode-protected="true"',
    );

    const appearance = read("src/lib/components/AppearanceSettings.svelte");
    expect(appearance).toContain('import { TOUR_STEPS } from "../tools/productTour";');
    expect(appearance).toContain("{TOUR_STEPS.length}-step");
    expect(appearance).not.toContain("six-step");
    expect(appearance).toContain('data-tour="replay"');
  });
});
