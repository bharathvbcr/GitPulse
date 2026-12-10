import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import NavRail from "./NavRail.svelte";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { REGISTERED_VIEWS, sectionsFor } from "../views/viewRegistry";
import { destinationGuide, tipGuideKey } from "../views/viewGuide";
import { panelId } from "../dom/tablist";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "NavRail.svelte"),
  "utf8",
);

const rail = (conflictedCount = 0) =>
  render(NavRail, { props: { conflictedCount } }).body;

beforeEach(() => {
  interfaceStore.setGlobalSurface("repository");
  interfaceStore.setNavRailCollapsed(false);
  interfaceStore.showAllViews();
});

afterEach(() => {
  interfaceStore.setGlobalSurface("repository");
  interfaceStore.setNavRailCollapsed(false);
  interfaceStore.showAllViews();
});

describe("NavRail structure and geometry", () => {
  it("renders expanded at 212px (<= 220px) with Workspace and Repository groups labeled inline", () => {
    const body = rail();
    expect(body).toContain("data-nav-rail");
    expect(body).toContain('data-collapsed="false"');
    expect(body).toContain("w-[212px]");
    expect(body).toContain('data-nav-group="workspace"');
    expect(body).toContain('data-nav-group="repository"');
    expect(body).toContain("Workspace");
    expect(body).toContain("Repository");
    // Workspace global surfaces
    for (const [id, label] of [
      ["fleet", "Fleet"],
      ["agents", "Agents"],
      ["tasks", "Tasks"],
      ["diagnostics", "Host Diagnostics"],
    ] as const) {
      expect(body).toContain(`data-nav-surface="${id}"`);
      expect(body).toContain(label);
    }
    // Repository views and nested sections are labeled inline (no hover flyouts)
    for (const view of REGISTERED_VIEWS) {
      expect(body).toContain(`data-view-button="${view.id}"`);
      expect(body).toContain(view.label);
      const sections = sectionsFor(view.id);
      if (sections.length > 1) {
        for (const section of sections) {
          expect(body).toContain(`data-view-section="${view.id}:${section.id}"`);
          expect(body).toMatch(new RegExp(`data-section-label(?:="")?>${section.label}</span>`));
        }
      }
    }
  });

  it("has no hover flyout or 1100px icon-only collapse logic", () => {
    expect(source).not.toContain("gp-view-flyout");
    expect(source).not.toContain("@min-[1100px]");
    expect(source).not.toContain("onmouseenter");
    expect(source).not.toContain("previewUncommitted");
  });

  it("collapses to a 56px icon-only rail with accessible labels and aria-expanded toggle", () => {
    interfaceStore.setNavRailCollapsed(true);
    const body = rail();
    expect(body).toContain('data-collapsed="true"');
    expect(body).toContain("w-[56px]");
    expect(body).toContain('data-testid="nav-rail-toggle"');
    expect(body).toContain('aria-label="Expand navigation rail"');
    expect(body).toContain('aria-expanded="false"');
    // Accessible labels remain on every workspace and repository button
    expect(body).toContain('aria-label="Fleet"');
    expect(body).toContain('aria-label="Host Diagnostics"');
    expect(body).toContain('aria-label="Work"');
  });

  it("marks active global surface with aria-current and clears repository active state", () => {
    interfaceStore.setGlobalSurface("diagnostics");
    const body = rail();
    const diagBtn = /<button\b[^>]*data-nav-surface="diagnostics"[^>]*>/.exec(body)?.[0] ?? "";
    expect(diagBtn).toContain('data-active="true"');
    expect(diagBtn).toContain('aria-current="page"');
    expect(body).not.toContain('data-active-view="true"');
  });

  it("exposes active view sections as a tablist pointing at real tabpanels", async () => {
    await repoStore.openRepo("/repo/nav-rail-test", { allowBroken: true, activate: true });
    try {
      repoStore.setActiveTab("history", "graph");
      const body = rail();
      expect(body).toContain('role="tablist"');
      expect(body).toContain('aria-label="History sections"');
      expect(body.match(/role="tab"/g)).toHaveLength(sectionsFor("history").length);
      expect(body.match(/aria-selected="true"/g)).toHaveLength(1);
      expect(body).toContain(`aria-controls="${panelId("history", "graph")}"`);
    } finally {
      await repoStore.closeActiveTab();
    }
  });

  it("ships destination guides for every view and section", () => {
    const body = rail();
    for (const view of REGISTERED_VIEWS) {
      const vKey = tipGuideKey(view.id);
      const vGuide = destinationGuide(vKey);
      expect(vGuide, vKey).not.toBeNull();
      expect(body, vKey).toContain(`data-tip-guide="${vKey}"`);
      for (const section of sectionsFor(view.id)) {
        const sKey = tipGuideKey(view.id, section.id);
        const sGuide = destinationGuide(sKey);
        expect(sGuide, sKey).not.toBeNull();
        expect(body, sKey).toContain(`data-tip-guide="${sKey}"`);
      }
    }
  });

  it("omits hidden repository views", () => {
    interfaceStore.setViewHidden("insights", true);
    const body = rail();
    expect(body).not.toContain('data-view-button="insights"');
    expect(body).toContain('data-nav-surface="fleet"');
    expect(body).toContain('data-nav-surface="diagnostics"');
    expect(body).toContain('data-view-button="work"');
  });

  it("does not render retired Work -> Tasks section", () => {
    const body = rail();
    expect(body).not.toContain('data-view-section="work:tasks"');
  });
});
