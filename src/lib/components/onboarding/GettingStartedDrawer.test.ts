import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import GettingStartedDrawer from "./GettingStartedDrawer.svelte";
import { onboardingStore } from "../../tools/onboardingStore";
import { resetHostPlatformForTests } from "../../stores/platformStore";

const source = readFileSync(new URL("./GettingStartedDrawer.svelte", import.meta.url), "utf8");
const appSource = readFileSync(new URL("../../../App.svelte", import.meta.url), "utf8");
const statusBarSource = readFileSync(new URL("../StatusBar.svelte", import.meta.url), "utf8");

function seedOnboarding(dismissed = false) {
  onboardingStore.status.set({
    devmap: { installed: false, binary: null, version: null, install_ready: true },
    manvi: { installed: false, binary: null, version: null, install_ready: true },
  } as never);
  onboardingStore.config.set({
    config: {
      version: 1,
      devmap: {},
      manvi: {},
      onboarding: { skipped_tools: [], dismissed },
    },
    path: "/tmp/tools.json",
    stale: [],
  });
}

afterEach(() => {
  onboardingStore.status.set(null);
  onboardingStore.config.set(null);
  resetHostPlatformForTests();
});

describe("GettingStartedDrawer", () => {
  it("renders only the collapsed status-bar trigger when first-run onboarding is active", () => {
    seedOnboarding(false);
    const { body } = render(GettingStartedDrawer);
    expect(body).toContain('data-testid="getting-started-trigger"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).toContain("Getting started");
    expect(body).not.toContain('data-testid="getting-started-drawer"');
  });

  it("renders nothing once onboarding has been dismissed", () => {
    seedOnboarding(true);
    const { body } = render(GettingStartedDrawer);
    expect(body).not.toContain('data-testid="getting-started-trigger"');
    expect(body).not.toContain('data-testid="getting-started-drawer"');
  });

  it("wires Command Palette, lazy WorkspacePresetPicker, SetupWizard, and dismissFirstRun", () => {
    expect(source).toContain('new CustomEvent("gitpulse:palette")');
    expect(source).toContain('<LazyMount load={loadWorkspacePresetPicker}');
    expect(source).toContain('openSetupWizard("devmap", "explain")');
    expect(source).toContain("await dismissFirstRun()");
  });

  it("replaces stacked corner overlays in App.svelte with the status-bar drawer and keeps Welcome unobstructed", () => {
    expect(appSource).not.toContain("<CoachMark");
    expect(appSource).not.toContain("showFirstRunCard");
    expect(appSource).toContain('data-testid="welcome-take-tour"');
    expect(appSource).toContain('new CustomEvent("waylode:open-walkthrough")');
    expect(statusBarSource).toContain("<GettingStartedDrawer />");
  });
});
