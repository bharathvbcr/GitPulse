import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import HealthPanel, { dependabotFreshness } from "./HealthPanel.svelte";
import {
  HEALTH_DOMAINS,
  HEALTH_SECTIONS,
  healthSectionsInGroup,
} from "../health/sections";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "HealthPanel.svelte"),
  "utf8",
);

describe("HealthPanel rendering", () => {
  it("renders the Health header and initial scan state", () => {
    const { body } = render(HealthPanel);
    expect(body).toContain("Health");
    expect(body).toContain("Scan");
    expect(body).toContain("GitHub alerts are checked when Waylode starts");
    // With no repository open there is nothing to have checked, so the
    // Dependabot state chip stays out of the header entirely.
    expect(body).not.toContain("Dependabot not checked");
    expect(body).not.toContain("Code scanning not checked");
    expect(body).toContain("Open a repository to scan dependency health");
  });

  it("gives a Dependabot result an unambiguous machine timestamp and a local label", () => {
    const freshness = dependabotFreshness(Date.UTC(2026, 8, 3, 12, 34, 56));
    expect(freshness.iso).toBe("2026-09-03T12:34:56.000Z");
    expect(freshness.label.length).toBeGreaterThan(0);
  });

  it("scans automatically only through the shared settle, reusing a fresh audit", () => {
    // Behaviour is pinned in harness/healthChecks.js (vitest never mounts the
    // panel); this keeps the wiring from being inlined back into the
    // repository follower.
    const start = source.indexOf("function followRepository(path: string | null) {");
    expect(start).toBeGreaterThan(-1);
    const follow = source.slice(start, source.indexOf("async function openExternal"));
    expect(follow).toContain("isScanStale(cached.scannedAtMs, Date.now())");
    expect(follow).toContain("scheduleAutoScan({");
    expect(follow).toContain("scan(path, { deps: cached.deps, scannedAtMs: cached.scannedAtMs })");
    // No bare `void scan(path);` is left in it: that was the
    // scan-on-every-mount.
    expect(follow).not.toMatch(/^\s*void scan\(path\);/m);
    // It follows the store's subscription, not an `$effect`: a reset written
    // inside an effect lands in a later update than the switch, the likeliest
    // way the report's children rendered against a null report on CI.
    expect(source).toContain("currentRepoPath.subscribe((path) => untrack(() => followRepository(path)))");
    expect(source).not.toContain("$effect(() => {\n    const path = $currentRepoPath;");
    expect(source).toContain("onclick={() => scan()}");
  });

  it("labels outdated results as npm-only, through the catalog heading", () => {
    expect(HEALTH_SECTIONS.find((s) => s.id === "outdated")?.heading).toBe(
      "Outdated npm packages",
    );
  });
});

/**
 * What used to follow here was ~170 `toContain`/`toMatch` assertions on this
 * component's source text. The behaviour lives in harness/health.html and
 * harness/healthChecks.js, which drive the mounted panel through fixture IPC
 * (copied and model-bound report, remediation steps and their journal, agent
 * launch and its cancellation, local-versus-GitHub separation, scan lifecycle,
 * failure separation, dead-code states, observed-total counts, ecosystem and
 * census disclosure, the failed-scanner wording), and each check was shown to
 * fail under a mutation of the source it covers.
 *
 * What remains cannot be seen from a rendered page. Each test says why.
 */
describe("HealthPanel source contracts", () => {
  it("reaches the backend only through the shared runner", () => {
    // The IPC payload and journal entry are pinned in terminal/manviAction.test.ts;
    // an inline copy of the wire shape or of the command is not visible.
    expect(source).not.toContain("invoke<{");
    expect(source).not.toContain('"cmd_manvi_run_action"');
  });

  it("owns no headings and hands every counted section a count object", () => {
    // The structural half of the "no hand-built count" rule: the number each
    // heading prints is checked in the harness against the shared formatter,
    // but a heading or a quoted string written here could not be.
    expect(source).not.toMatch(/<h3\b/);
    expect([...source.matchAll(/<HealthSection\b/g)].length).toBeGreaterThan(5);
    const counts = [...source.matchAll(/count=\{([^}]*)\}/g)].map((m) => m[1].trim());
    expect(counts.length, "no counted sections found").toBeGreaterThan(3);
    expect(counts.filter((expression) => /["'`]/.test(expression))).toEqual([]);
  });

  it("takes the empty vulnerability sentence from the shared copy, not a hard-coded direct claim", () => {
    // The empty branch runs under both filters; a literal here said "direct"
    // under All and hid a cap that dropped the direct rows.
    expect(source).not.toContain('"No direct dependencies are vulnerable."');
    expect(source).toContain("vulnerabilityEmptyMessage(filter, vulnerabilitiesCapped)");
  });

  it("releases its pending work and feedback timers on teardown", () => {
    // A late completion writing into an unmounted panel, or a timer outliving
    // it, leaves nothing a page can show.
    const teardownStart = source.indexOf("return () => {");
    const teardown = source.slice(teardownStart, source.indexOf("};", teardownStart));
    const required = [
      "inflight?.cancel();", "dependabotInflight?.cancel();", "fixInflight?.cancel();", "stepsInflight?.cancel();",
      "copyFlash.dispose();", "planCopyFlash.dispose();", "agentCopyFlash.dispose();",
    ];
    expect(required.filter((line) => !teardown.includes(line))).toEqual([]);
  });
});

describe("HealthPanel scan-failure banner", () => {
  it("strips a trailing full stop from the error before adding its own", () => {
    // errorMsg often ends in "." already; appending another read "..".
    expect(source).toContain("{SCAN_FAILED}</span> {withoutTrailingPeriod(errorMsg ?? \"\")}");
  });
});

describe("HealthPanel missing-code-map notice", () => {
  it("offers Set up / Build index on both cards when the graph is missing", () => {
    const graphCard = source.slice(source.indexOf('<HealthSection id="code-graph">'), source.indexOf('id="dead-code"'));
    expect(graphCard).toContain("<MissingToolNotice");
    expect(graphCard).toContain("graph={codegraph}");
    const deadCard = source.slice(source.indexOf('id="dead-code"'), source.indexOf("<TerminalIncidentsSection"));
    expect(deadCard).toContain("<MissingToolNotice");
    // The raw reason is no longer printed inline.
    expect(graphCard).not.toContain("({codegraph.reason})");
  });

  it("does not offer install when the status read itself failed", () => {
    expect(source).toContain("codegraphReadError = graph.status === \"fulfilled\" ? null : formatError(graph.reason);");
    expect(source).toContain("{#if codegraphReadError}");
    expect(source).toContain("codegraph && !codegraph.available && !codegraphReadError");
    expect(source).toContain("That is not the same as");
  });

  it("rebuilds the scan after a successful Build index", () => {
    expect(source).toContain("onBuilt={() => void scan()}");
  });
});

describe("HealthPanel domain tabs", () => {
  it("groups all 11 diagnostic sections into the four domain tabs in catalog order", () => {
    expect(HEALTH_DOMAINS.map((d) => [d.id, d.label])).toEqual([
      ["security", "Security"],
      ["dependencies", "Dependencies"],
      ["code-map", "Code map"],
      ["agent-host", "Agent & host"],
    ]);
    expect(healthSectionsInGroup("security").map((s) => s.id)).toEqual([
      "vulnerabilities",
      "dependabot",
      "code-scanning",
      "secrets",
    ]);
    expect(healthSectionsInGroup("dependencies").map((s) => s.id)).toEqual([
      "issues",
      "outdated",
      "packages",
    ]);
    expect(healthSectionsInGroup("code-map").map((s) => s.id)).toEqual([
      "code-graph",
      "dead-code",
    ]);
    expect(healthSectionsInGroup("agent-host").map((s) => s.id)).toEqual([
      "terminal-incidents",
      "host-load",
    ]);
  });

  it("renders sections inside each domain branch in catalog order", () => {
    const panelStart = source.indexOf('role="tabpanel"');
    expect(panelStart).toBeGreaterThan(-1);
    const panelBody = source.slice(panelStart);
    const secBranch = panelBody.slice(
      panelBody.indexOf('activeDomain === "security"'),
      panelBody.indexOf('activeDomain === "dependencies"'),
    );
    const depsBranch = panelBody.slice(
      panelBody.indexOf('activeDomain === "dependencies"'),
      panelBody.indexOf('activeDomain === "code-map"'),
    );
    const codeBranch = panelBody.slice(
      panelBody.indexOf('activeDomain === "code-map"'),
      panelBody.indexOf('activeDomain === "agent-host"'),
    );
    const agentBranch = panelBody.slice(panelBody.indexOf('activeDomain === "agent-host"'));

    expect(secBranch.indexOf('id="vulnerabilities"')).toBeLessThan(secBranch.indexOf("{@render githubSections()}"));
    expect(secBranch.indexOf("{@render githubSections()}")).toBeLessThan(secBranch.indexOf("{@render secretsSection()}"));

    expect(depsBranch.indexOf('id="issues"')).toBeLessThan(depsBranch.indexOf('id="outdated"'));
    expect(depsBranch.indexOf('id="outdated"')).toBeLessThan(depsBranch.indexOf('id="packages"'));

    expect(codeBranch.indexOf('id="code-graph"')).toBeLessThan(codeBranch.indexOf('id="dead-code"'));

    expect(agentBranch.indexOf("<TerminalIncidentsSection")).toBeLessThan(agentBranch.indexOf('id="host-load"'));
  });

  it("implements an accessible tablist with roving keyboard navigation and pinned summary/plan above it", () => {
    expect(source).toContain('role="tablist"');
    expect(source).toContain('role="tabpanel"');
    expect(source).toContain("handleTablistKeydown");
    expect(source).toContain("activeDomainByRepo");
    const summaryPos = source.indexOf('<HealthSection id="summary">');
    const planPos = source.indexOf('<HealthSection id="plan">');
    const tablistPos = source.indexOf('role="tablist"');
    expect(summaryPos).toBeGreaterThan(-1);
    expect(planPos).toBeGreaterThan(summaryPos);
    expect(tablistPos).toBeGreaterThan(planPos);
  });
});
