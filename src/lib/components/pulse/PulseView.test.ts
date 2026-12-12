import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import {
  closePulseInspector,
  openPulseInspector,
  pulseInspector,
  resetPulseInspector,
  togglePulseInspector,
} from "../../pulse/pulseInspector";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseView.svelte"),
  "utf8",
);
const heatmap = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseHeatmap.svelte"),
  "utf8",
);

describe("PulseView honesty contracts", () => {
  it("does not present a failed language scan as zero LOC", () => {
    expect(source).toContain('status: "failed"');
    expect(source).not.toContain("totalLoc = 0");
    expect(source).toContain("LOC is not shown as zero");
  });

  it("surfaces a partial language scan instead of a complete count", () => {
    // Two ways the headline count can be a floor rather than a total: the
    // backend's own scan budget fired, or the repository changed after the
    // measurement. Both must land in "partial" — a stale count rendered as
    // "ok" is the same lie as a truncated one.
    expect(source).toContain("snap.value.truncated === true || snap.stale !== null");
    expect(source).toContain('status: truncated ? "partial" : "ok"');
  });

  it("records a LOC history point only from a complete, current measurement", () => {
    // A truncated or stale reading appended to the trend would draw a dip the
    // repository never had.
    expect(source).toContain(
      "if (snap.value && snap.stale === null && snap.value.truncated !== true)",
    );
  });

  it("shares one coverage measurement with CoverageViewer instead of scanning twice", () => {
    expect(source).toContain("coverageMetric.subscribe(path,");
    expect(source).not.toContain('invoke<CoverageReport>("cmd_scan_coverage"');
  });

  it("does not deepen a payload-capped walk", () => {
    expect(source).toContain("!report?.payload_truncated");
  });

  /**
   * Regression: "Log output hit the payload budget" was printed whenever the
   * stream was a prefix, including when the engine failed to read it to the
   * end — which is not a budget problem and is not fixed by lowering the cap.
   */
  it("names the cause the backend reported rather than assuming the budget", () => {
    expect(source).not.toContain("hit the payload budget");
    expect(source).toContain("report.payload_truncation_reason");
    expect(source).toContain('?? "is incomplete"');
  });

  it("scopes personal tiles behind an explicit author filter", () => {
    expect(source).toContain("All contributors (every local and remote branch)");
    expect(source).toContain("authorFilter");
  });

  it("lazy-loads coverage on the hotspots tab", () => {
    expect(source).toContain('activeTab === "hotspots"');
    expect(source).toContain("cmd_scan_coverage");
  });

  it("keys the load effect on the repository alone so it cannot self-invalidate", () => {
    // The effect reads only the repository path store and does all its work
    // untracked, so nothing it writes can re-run it — the job a hand-kept
    // `loadedPath` used to do.
    expect(source).not.toContain("loadedPath");
    expect(source).toContain("$effect(() => {\n    const path = $currentRepoPath;\n    untrack(() => {\n      if (!path) {\n        pulseStore.reset();");
  });

  it("resets the author filter without tracking that write from the load effect", () => {
    const start = source.indexOf("$effect(() => {\n    const path = $currentRepoPath;");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, source.indexOf("// LOC now tracks the repository"));
    expect(effect).toContain("untrack(() => {");
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf('authorFilter = "all"'));
  });
});

describe("PulseView export card wiring", () => {
  const optionsBlock = /<PulseExportModal[\s\S]*?options=\{\{([\s\S]*?)\}\}/.exec(source)?.[1];

  it("hands the card an options block", () => {
    expect(optionsBlock).toBeTruthy();
  });

  it("never collapses an unmeasured metric to zero on the exported card", () => {
    expect(optionsBlock).not.toMatch(/\?\?\s*0/);
    expect(optionsBlock).not.toMatch(/:\s*0\s*,/);
    for (const field of ["totalLoc", "busFactor", "halfLifeDays", "conventionalPct", "signedPct"]) {
      expect(optionsBlock).toMatch(new RegExp(`${field}:[^,]*null`));
    }
  });

  it("takes the commit count and its active days from one population", () => {
    expect(optionsBlock).toContain("totalCommits: cardWindow.commits");
    expect(optionsBlock).toContain("activeDays: cardWindow.activeDays");
    expect(source).toContain("computeCommitWindow(visibleCommits)");
  });

  it("tells the card which scans were capped and which author it is scoped to", () => {
    expect(optionsBlock).toContain("truncated: report.truncated");
    expect(optionsBlock).toContain("locPartial:");
    expect(optionsBlock).toContain("blamePartial:");
    expect(optionsBlock).toContain("authorScope: scopedAuthor");
  });

  it("treats a blame report that scanned nothing as unmeasured", () => {
    expect(source).toContain("(knowledge?.scanned_files ?? 0) > 0");
  });
});

describe("PulseHeatmap click-to-filter", () => {
  it("writes a date: prefix the Graph filter actually understands", () => {
    expect(heatmap).toContain("date:${day.date}");
    expect(heatmap).toContain('repoStore.setActiveTab("history")');
  });

  it("labels the 53-week calendar as 53 weeks", () => {
    expect(heatmap).toContain("(Past 53 weeks)");
    expect(heatmap).not.toMatch(/past 52 weeks/i);
  });
});

describe("PulseView diagnostics affordance", () => {
  const source = readFileSync(new URL("./PulseView.svelte", import.meta.url), "utf8");

  it("routes the user to Diagnostics, where the backend log tail lands", () => {
    expect(source).toContain('new CustomEvent("gitpulse:diagnostics")');
    expect(source).toContain("Open Diagnostics");
  });

  it("shows the underlying message rather than the headline alone", () => {
    expect(source).toContain("{error}");
  });

  it("hands each secondary failure to the panel that owns it", () => {
    expect(source).toContain("error={knowledgeError}");
    expect(source).toContain("error={doraError}");
  });
});

describe("PulseView provenance and MCP inspector controls", () => {
  it("places FTS5 Search and MCP Inspector toggles inside PageHeader actions", () => {
    const actionsStart = source.indexOf("{#snippet actions()}");
    const actionsEnd = source.indexOf("{/snippet}", actionsStart);
    expect(actionsStart).toBeGreaterThan(-1);
    const actionsBlock = source.slice(actionsStart, actionsEnd);
    expect(actionsBlock).toContain('data-testid="insights-fts-toggle"');
    expect(actionsBlock).toContain("FTS5 Search");
    expect(actionsBlock).toContain('data-testid="insights-mcp-toggle"');
    expect(actionsBlock).toContain("MCP Inspector");
  });

  it("lazily loads InsightsSearchInspector inside the body without a bg-surface band", () => {
    expect(source).toContain('<script module lang="ts">');
    expect(source).toContain('import("../insights/InsightsSearchInspector.svelte")');
    expect(source).toContain("load={loadSearchInspector}");
    expect(source).not.toMatch(/import\s+InsightsSearchInspector\s+from/);
    const panelStart = source.indexOf('data-testid="pulse-inspector-panel"');
    expect(panelStart).toBeGreaterThan(-1);
    const panelTag = source.slice(source.lastIndexOf("<", panelStart), source.indexOf(">", panelStart) + 1);
    expect(panelTag).not.toMatch(/\bbg-surface(\/\d+)?\b/);
  });

  it("toggles and switches pulseInspector tabs cleanly", () => {
    resetPulseInspector();
    expect(get(pulseInspector)).toBeNull();
    togglePulseInspector("fts");
    expect(get(pulseInspector)).toBe("fts");
    togglePulseInspector("mcp");
    expect(get(pulseInspector)).toBe("mcp");
    togglePulseInspector("mcp");
    expect(get(pulseInspector)).toBeNull();
    openPulseInspector("fts");
    expect(get(pulseInspector)).toBe("fts");
    closePulseInspector();
    expect(get(pulseInspector)).toBeNull();
  });
});
