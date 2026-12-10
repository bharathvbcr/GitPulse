import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { sectionsFor } from "../views/viewRegistry";
import { RETIRED_VIEWS, sanitizeViewSections } from "../repos/persist";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsView.svelte"), "utf8");

describe("InsightsView", () => {
  it("hosts the scans that were separate header entries plus machine-wide Host operations", () => {
    expect(sectionsFor("insights").map((s) => s.id)).toEqual([
      "pulse",
      "coverage",
      "health",
      "storage",
      "host",
      "search",
    ]);
  });

  it("restores a remembered Secrets section onto Health, where secrets live now", () => {
    // Secrets folded into Health. Falling back to the view's default would
    // open Pulse, which reads as the scan having been deleted.
    expect(sanitizeViewSections({ insights: "secrets" })).toEqual({ insights: "health" });
    expect(sanitizeViewSections({ insights: "storage" })).toEqual({ insights: "storage" });
    // The alias is per view: no other view gains a "secrets" redirect.
    expect(sanitizeViewSections({ history: "secrets" })).toEqual({ history: "graph" });
  });

  it("keeps every pane lazy", () => {
    // Opening Insights for the activity heatmap must not pay for the coverage
    // parser, the dependency and secrets scanners or the disk walker.
    for (const loader of [
      "loadPulse",
      "loadCoverage",
      "loadHealth",
      "loadStorage",
      "loadHost",
      "loadSearch",
    ]) {
      expect(source).toContain(`${loader}: ViewLoader`);
      expect(source).toContain(`load={${loader}}`);
    }
    expect(source).toContain('keyByRepo={section !== "host"}');
    // Shared section chrome is not a pane: it carries no view content and is
    // imported by every host by design. Matching on the spelling "Panel"
    // alone would forbid the tabpanel wrapper the tablist points at.
    const SECTION_CHROME = ["ViewContextBar", "ViewSectionPanel"];
    const staticPanes = [...source.matchAll(/import\s+(\w*(?:Panel|Viewer))\s+from/g)]
      .map(([, name]) => name)
      .filter((name) => !SECTION_CHROME.includes(name));
    expect(staticPanes).toEqual([]);
  });

  it("opens on Pulse when nothing is remembered", () => {
    // The {:else} arm is the default, and it must agree with the registry's
    // first section or the segmented control would highlight the wrong pane.
    expect(source).toContain("{:else}");
    expect(source).toContain('load={loadPulse}');
    expect(sectionsFor("insights")[0].id).toBe("pulse");
  });

  it("gives each merged view a section that a restored session lands on", () => {
    for (const id of ["pulse", "coverage", "health", "storage"]) {
      expect(RETIRED_VIEWS[id], `${id} was not recorded as retired`).toEqual({
        tab: "insights",
        section: id,
      });
    }
  });

  it("removes the permanent Provenance & MCP toolbar and mounts the inspector only on demand", () => {
    expect(source).not.toContain("Provenance &amp; MCP:");
    expect(source).not.toContain('data-testid="insights-fts-toggle"');
    expect(source).not.toContain('data-testid="insights-mcp-toggle"');
    expect(source).toContain("{#if $insightsInspectorState.open}");
    expect(source).toContain('data-testid="insights-inspector-drawer"');
    expect(source).toContain("load={loadSearchInspector}");
  });

  it("exposes Session Search & MCP Inspector via the command palette", () => {
    const catalog = readFileSync(join(here, "../palette/catalog.ts"), "utf8");
    expect(catalog).toContain('id: "insights:search-inspector"');
    expect(catalog).toContain('label: "Open Session Search & MCP Inspector"');
    expect(catalog).toContain('openInsightsInspector("fts")');
  });
});
