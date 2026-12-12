import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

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

  it("reads coverage from the shared metric instead of scanning for itself", () => {
    expect(source).toContain('activeTab === "hotspots"');
    // The header chips show repository and diff coverage on every tab, so the
    // view subscribes to the one measurement CoverageViewer and DiffViewer
    // share (metrics/repoMetrics.ts) and never sends the scan command itself.
    expect(source).toContain("coverageMetric.subscribe(path, (snap) => {");
    expect(source).not.toContain("cmd_scan_coverage");
    const metrics = readFileSync(new URL("../../metrics/repoMetrics.ts", import.meta.url), "utf8");
    expect(metrics).toContain('invoke<CoverageReport>("cmd_scan_coverage", { repoPath })');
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
    expect(source).toContain('new CustomEvent("waylode:diagnostics")');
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
