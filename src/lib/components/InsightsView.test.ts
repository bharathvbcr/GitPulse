import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { sectionsFor } from "../views/viewRegistry";
import { RETIRED_VIEWS, sanitizeViewSections } from "../repos/persist";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsView.svelte"), "utf8");

describe("InsightsView", () => {
  it("hosts the scans and provenance diagnostics as registered sections", () => {
    expect(sectionsFor("insights").map((s) => s.id)).toEqual([
      "pulse",
      "coverage",
      "health",
      "storage",
      "provenance",
    ]);
  });

  it("restores a remembered Secrets section onto Health, where secrets live now", () => {
    // Secrets folded into Health. Falling back to the view's default would
    // open Pulse, which reads as the scan having been deleted.
    expect(sanitizeViewSections({ insights: "secrets" })).toEqual({ insights: "health" });
    expect(sanitizeViewSections({ insights: "storage" })).toEqual({ insights: "storage" });
    expect(sanitizeViewSections({ insights: "provenance" })).toEqual({ insights: "provenance" });
    // The alias is per view: no other view gains a "secrets" redirect.
    expect(sanitizeViewSections({ history: "secrets" })).toEqual({ history: "graph" });
  });

  it("keeps every pane lazy", () => {
    // Opening Insights for the activity heatmap must not pay for the coverage
    // parser, the dependency and secrets scanners, the disk walker or the
    // provenance search inspector.
    for (const loader of [
      "loadPulse",
      "loadCoverage",
      "loadHealth",
      "loadStorage",
      "loadProvenance",
    ]) {
      expect(source).toContain(`${loader}: ViewLoader`);
      expect(source).toContain(`load={${loader}}`);
    }
    // Shared section chrome is not a pane: it carries no view content and is
    // imported by every host by design. Matching on the spelling "Panel"
    // alone would forbid the tabpanel wrapper the tablist points at.
    const SECTION_CHROME = ["ViewContextBar", "ViewSectionPanel"];
    const staticPanes = [...source.matchAll(/import\s+(\w*(?:Panel|Viewer|Inspector))\s+from/g)]
      .map(([, name]) => name)
      .filter((name) => !SECTION_CHROME.includes(name));
    expect(staticPanes).toEqual([]);
  });

  it("mounts ViewSectionPanel directly with no bg-surface toolbar above it", () => {
    expect(source).not.toMatch(/\bbg-surface(\/\d+)?\b/);
    expect(source).toMatch(
      /<div class="flex-1 flex flex-col min-h-0">\s*<ViewSectionPanel \{view\} \{section\}>/,
    );
    expect(source).toContain('<PageHeader');
    expect(source).toContain('title="Provenance"');
    expect(source).toContain("<PageBody>");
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
});
