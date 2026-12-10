import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CoachMark from "./CoachMark.svelte";
import { resetHostPlatformForTests } from "../stores/platformStore";
import { onboardingCoordinator } from "../tools/onboardingCoordinator";
import { LAYERS } from "../ui/layers";
import { productTour } from "../tools/productTour";
import { closeSetupWizard, onboardingStore } from "../tools/onboardingStore";

/**
 * A coach mark floats over the shell. It is mounted as the shell column's
 * last child, after the status bar, so if it ever sits in flow again it takes
 * its own height out of that column and pushes the status bar up while it
 * shows. The card owns its float, so a caller's placement classes
 * (`top-14 right-6`) only ever say where, never whether.
 */
const MACOS_PLATFORM = {
  os: "macos",
  dock_hiding: true,
  browser_sessions: true,
  native_material: false,
  liquid_glass: false,
  high_refresh: false,
  keep_awake: true,
  macos_bundle_trust: true,
  pty_host_daemon: true,
  agent_op_hooks: true,
} as const;

function renderCoachMark(extraClass = "top-14 right-6"): string {
  resetHostPlatformForTests(MACOS_PLATFORM);
  return render(CoachMark, {
    props: {
      id: "coach-test-layer",
      title: "Command Palette",
      description: "Press ⌘K anytime to search files.",
      shortcut: "⌘K",
      class: extraClass,
    },
  }).body;
}

function rootTag(): string {
  const body = renderCoachMark();
  const match = body.match(/<div[^>]*role="tooltip"[^>]*>/);
  expect(match, "the coach mark rendered").not.toBeNull();
  return match![0];
}

afterEach(() => {
  resetHostPlatformForTests();
  productTour.closeForSession();
  closeSetupWizard();
  onboardingCoordinator.reset();
});

describe("coach mark layer", () => {
  it("floats out of the layout flow", () => {
    const tag = rootTag();
    expect(tag).toMatch(/class="[^"]*\bfixed\b/);
    expect(tag).toContain("top-14 right-6");
  });

  it("stacks on the tour layer, not a literal z class", () => {
    const tag = rootTag();
    expect(tag).toContain(`z-index: ${LAYERS.TOUR}`);
    expect(tag).not.toMatch(/\bz-\d+\b/);
  });

  it("does not pulse its icon badge", () => {
    const body = renderCoachMark();
    expect(body).not.toContain("animate-pulse");
  });

  it("stays hidden while ProductTour is open", () => {
    productTour.open();
    const body = renderCoachMark();
    expect(body).not.toContain('role="tooltip"');
  });

  it("stays hidden while SetupWizard is open", () => {
    onboardingStore.wizard.update((w) => ({ ...w, open: true }));
    const body = renderCoachMark();
    expect(body).not.toContain('role="tooltip"');
  });

  it("stays hidden when inactive or when the tour or setup wizard holds the onboarding slot", () => {
    resetHostPlatformForTests(MACOS_PLATFORM);
    const inactive = render(CoachMark, {
      props: {
        id: "coach-test-inactive",
        title: "Command Palette",
        description: "Press ⌘K anytime.",
        active: false,
      },
    }).body;
    expect(inactive).not.toContain('role="tooltip"');

    onboardingCoordinator.claim("tour");
    const underTour = render(CoachMark, {
      props: {
        id: "coach-test-under-tour",
        title: "Command Palette",
        description: "Press ⌘K anytime.",
      },
    }).body;
    expect(underTour).not.toContain('role="tooltip"');

    onboardingCoordinator.release("tour");
    onboardingCoordinator.claim("setup-wizard");
    const underWizard = render(CoachMark, {
      props: {
        id: "coach-test-under-wizard",
        title: "Command Palette",
        description: "Press ⌘K anytime.",
      },
    }).body;
    expect(underWizard).not.toContain('role="tooltip"');
  });
});
