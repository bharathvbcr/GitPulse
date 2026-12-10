import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { sectionsFor } from "../views/viewRegistry";
import { RETIRED_VIEWS, sanitizeViewSections } from "../repos/persist";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsView.svelte"), "utf8");

describe("InsightsView", () => {
  it("hosts the scans that were separate header entries", () => {
    expect(sectionsFor("insights").map((s) => s.id)).toEqual([
      "pulse",
      "coverage",
      "security",
      "dependencies",
      "code-quality",
      "storage",
    ]);
  });

  it("restores remembered Health and Secrets sections onto Security", () => {
    // Health split into Security, Dependencies, and Code Quality; Secrets and
    // Health both redirect to Security rather than falling back to Pulse.
    expect(sanitizeViewSections({ insights: "secrets" })).toEqual({ insights: "security" });
    expect(sanitizeViewSections({ insights: "health" })).toEqual({ insights: "security" });
    expect(sanitizeViewSections({ insights: "storage" })).toEqual({ insights: "storage" });
    // The alias is per view: no other view gains a "secrets" redirect.
    expect(sanitizeViewSections({ history: "secrets" })).toEqual({ history: "graph" });
  });

  it("keeps every pane lazy and removes the pinned MCP toolbar", () => {
    // Opening Insights for the activity heatmap must not pay for the coverage
    // parser, the security/dependency/code-quality scanners or the disk walker.
    for (const loader of [
      "loadPulse",
      "loadCoverage",
      "loadSecurity",
      "loadDependencies",
      "loadCodeQuality",
      "loadStorage",
    ]) {
      expect(source).toContain(`${loader}: ViewLoader`);
      expect(source).toContain(`load={${loader}}`);
    }
    expect(source).not.toContain("InsightsSearchInspector");
    expect(source).not.toContain("Provenance & MCP");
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
    for (const [id, section] of [
      ["pulse", "pulse"],
      ["coverage", "coverage"],
      ["health", "security"],
      ["storage", "storage"],
    ] as const) {
      expect(RETIRED_VIEWS[id], `${id} was not recorded as retired`).toEqual({
        tab: "insights",
        section,
      });
    }
  });
});
