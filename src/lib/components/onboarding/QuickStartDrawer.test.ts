import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import QuickStartDrawer from "./QuickStartDrawer.svelte";
import { resetHostPlatformForTests } from "../../stores/platformStore";
import { LAYERS } from "../../ui/layers";

function renderDrawer(os: "macos" | "windows" | "linux" = "macos", repositoryPath: string | null = null) {
  resetHostPlatformForTests({
    os,
    dock_hiding: os === "macos",
    browser_sessions: true,
    native_material: false,
    liquid_glass: false,
    high_refresh: false,
  });
  return render(QuickStartDrawer, {
    props: {
      onOpenRepository: () => {},
      onCloneRepository: () => {},
      onPalette: () => {},
      onTools: () => {},
      onConnectAgent: () => {},
      onSettings: () => {},
      onOpenWalkthrough: () => {},
      repositoryPath,
    },
  }).body;
}

afterEach(() => resetHostPlatformForTests());

describe("QuickStartDrawer", () => {
  it("renders a non-blocking right-docked 3-step drawer on LAYERS.TOUR above the toast safe zone", () => {
    const body = renderDrawer("macos");
    const aside = body.match(/<aside[^>]*id="quick-start-drawer"[^>]*>/)?.[0] ?? "";
    expect(aside).toContain('aria-label="Quick Start"');
    expect(aside).toContain(`z-index: ${LAYERS.TOUR}`);
    expect(aside).toMatch(/\bfixed\b/);
    expect(aside).toContain("top-16");
    expect(aside).toContain("right-4");
    expect(aside).toContain("max-h-[calc(100vh-260px)]");
    // No dimming full-screen modal backdrop.
    expect(body).not.toContain("inset-0");
    expect(body).not.toContain('aria-modal="true"');
  });

  it("renders all 3 focused steps, optional tool status, walkthrough link, and dismiss action", () => {
    const body = renderDrawer("macos");
    expect(body).toContain("Quick Start");
    expect(body).toContain("3 steps");
    expect(body).toContain("Open or clone a repository");
    expect(body).toContain("Jump anywhere with Command Palette");
    expect(body).toContain("Optional tools when ready");
    expect(body).toContain('data-testid="quick-start-tool-status"');
    expect(body).toContain("Open full 9-step walkthrough");
    expect(body).toContain("Dismiss");
  });

  it("adapts the Command Palette shortcut badge for macOS and Windows/Linux", () => {
    expect(renderDrawer("macos")).toContain("⌘K");
    expect(renderDrawer("windows")).toContain("Ctrl+K");
    expect(renderDrawer("linux")).toContain("Ctrl+K");
  });
});
