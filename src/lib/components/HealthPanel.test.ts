import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import SecurityPanel from "./health/SecurityPanel.svelte";
import DependenciesPanel from "./health/DependenciesPanel.svelte";
import CodeQualityPanel from "./health/CodeQualityPanel.svelte";
import { dependabotFreshness } from "../health/scanStore";
import { HEALTH_SECTIONS } from "../health/sections";

const here = dirname(fileURLToPath(import.meta.url));
const securitySource = readFileSync(join(here, "health/SecurityPanel.svelte"), "utf8");
const dependenciesSource = readFileSync(join(here, "health/DependenciesPanel.svelte"), "utf8");
const codeQualitySource = readFileSync(join(here, "health/CodeQualityPanel.svelte"), "utf8");
const scanStoreSource = readFileSync(join(here, "../health/scanStore.ts"), "utf8");
const allPanelsSource = [securitySource, dependenciesSource, codeQualitySource].join("\n");

describe("Split health panels rendering", () => {
  it("renders SecurityPanel header and initial scan state", () => {
    const { body } = render(SecurityPanel);
    expect(body).toContain("Security");
    expect(body).toContain("Scan");
    expect(body).toContain("GitHub alerts are checked when Waylode starts");
    expect(body).not.toContain("Dependabot not checked");
    expect(body).not.toContain("Code scanning not checked");
    expect(body).toContain("Open a repository to scan security");
  });

  it("renders DependenciesPanel header and initial scan state", () => {
    const { body } = render(DependenciesPanel);
    expect(body).toContain("Dependencies");
    expect(body).toContain("Scan");
    expect(body).toContain("Open a repository to inspect dependencies");
  });

  it("renders CodeQualityPanel header and initial scan state", () => {
    const { body } = render(CodeQualityPanel);
    expect(body).toContain("Code Quality");
    expect(body).toContain("Rescan");
    expect(body).toContain("Open a repository to inspect code quality");
  });

  it("gives a Dependabot result an unambiguous machine timestamp and a local label", () => {
    const freshness = dependabotFreshness(Date.UTC(2026, 8, 3, 12, 34, 56));
    expect(freshness.iso).toBe("2026-09-03T12:34:56.000Z");
    expect(freshness.label.length).toBeGreaterThan(0);
  });

  it("scans automatically only through the shared settle, reusing a fresh audit", () => {
    expect(scanStoreSource).toContain("isScanStale(cached.scannedAtMs, Date.now())");
    expect(scanStoreSource).toContain("scheduleAutoScan({");
    expect(securitySource).toContain("currentRepoPath.subscribe((path) => untrack(() => followRepository(path)))");
    expect(dependenciesSource).toContain("currentRepoPath.subscribe((path) => untrack(() => followRepository(path)))");
    expect(codeQualitySource).toContain("currentRepoPath.subscribe((path) => untrack(() => followRepository(path)))");
    expect(securitySource).not.toContain("$effect(() => {\n    const path = $currentRepoPath;");
    expect(dependenciesSource).not.toContain("$effect(() => {\n    const path = $currentRepoPath;");
    expect(codeQualitySource).not.toContain("$effect(() => {\n    const path = $currentRepoPath;");
  });

  it("labels outdated results as npm-only, through the catalog heading", () => {
    expect(HEALTH_SECTIONS.find((s) => s.id === "outdated")?.heading).toBe(
      "Outdated npm packages",
    );
  });
});

describe("Split health panels source contracts", () => {
  it("reaches the backend only through the shared runner", () => {
    expect(allPanelsSource).not.toContain("invoke<{");
    expect(allPanelsSource).not.toContain('"cmd_manvi_run_action"');
  });

  it("owns no headings and hands every counted section a count object", () => {
    expect(allPanelsSource).not.toMatch(/<h3\b/);
    expect([...allPanelsSource.matchAll(/<HealthSection\b/g)].length).toBeGreaterThan(5);
    const counts = [...allPanelsSource.matchAll(/count=\{([^}]*)\}/g)].map((m) => m[1].trim());
    expect(counts.length, "no counted sections found").toBeGreaterThan(3);
    expect(counts.filter((expression) => /["'`]/.test(expression))).toEqual([]);
  });

  it("takes the empty vulnerability sentence from the shared copy, not a hard-coded direct claim", () => {
    expect(securitySource).not.toContain('"No direct dependencies are vulnerable."');
    expect(securitySource).toContain("vulnerabilityEmptyMessage(filter, vulnerabilitiesCapped)");
  });

  it("releases pending work and feedback timers on teardown", () => {
    expect(securitySource).toContain("fixInflight?.cancel();");
    expect(securitySource).toContain("stepsInflight?.cancel();");
    expect(securitySource).toContain("copyFlash.dispose();");
    expect(securitySource).toContain("planCopyFlash.dispose();");
    expect(securitySource).toContain("agentCopyFlash.dispose();");
  });
});

describe("Split health panels scan-failure banner", () => {
  it("strips a trailing full stop from the error before adding its own", () => {
    expect(securitySource).toContain("{SCAN_FAILED}</span> {withoutTrailingPeriod(errorMsg ?? \"\")}");
    expect(dependenciesSource).toContain("{SCAN_FAILED}</span> {withoutTrailingPeriod(errorMsg ?? \"\")}");
  });
});

describe("CodeQualityPanel missing-code-map notice", () => {
  it("offers Set up / Build index on both cards when the graph is missing", () => {
    const graphCard = codeQualitySource.slice(
      codeQualitySource.indexOf('<HealthSection id="code-graph">'),
      codeQualitySource.indexOf('id="dead-code"'),
    );
    expect(graphCard).toContain("<MissingToolNotice");
    expect(graphCard).toContain("graph={codegraph}");
    const deadCard = codeQualitySource.slice(codeQualitySource.indexOf('id="dead-code"'));
    expect(deadCard).toContain("<MissingToolNotice");
    expect(graphCard).not.toContain("({codegraph.reason})");
  });

  it("does not offer install when the status read itself failed", () => {
    expect(scanStoreSource).toMatch(/codegraphReadError\s*=\s*graph\.status === "fulfilled" \? null : formatError\(graph\.reason\);/);
    expect(codeQualitySource).toContain("{#if codegraphReadError}");
    expect(codeQualitySource).toContain("That is not the same as");
  });

  it("rebuilds the scan after a successful Build index", () => {
    expect(codeQualitySource).toContain("onBuilt={() => void rescan()}");
  });
});
