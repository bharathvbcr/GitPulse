import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import HealthPanel, { dependabotFreshness } from "./HealthPanel.svelte";
import {
  HEALTH_SECTIONS,
  HOST_HEALTH_SECTIONS,
  REPOSITORY_HEALTH_SECTIONS,
} from "../health/sections";
import { requestHealthSubtab, takeHealthSubtab } from "../health/subtab";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "HealthPanel.svelte"),
  "utf8",
);

afterEach(() => {
  takeHealthSubtab();
});

describe("HealthPanel rendering", () => {
  it("renders the Health header and initial scan state", () => {
    const { body } = render(HealthPanel);
    expect(body).toContain("Health");
    expect(body).toContain("Scan");
    expect(body).toContain('data-testid="health-subtab-repository"');
    expect(body).toContain('data-testid="health-subtab-host"');
    expect(body).toContain("GitHub alerts are checked when Waylode starts");
    // With no repository open there is nothing to have checked, so the
    // Dependabot state chip stays out of the header entirely.
    expect(body).not.toContain("Dependabot not checked");
    expect(body).not.toContain("Code scanning not checked");
    expect(body).toContain("Open a repository to scan dependency health");
    // Default Repository subtab omits machine-wide host sections.
    expect(body).not.toContain('data-health-section="host-load"');
    expect(body).not.toContain('data-health-section="terminal-incidents"');
  });

  it("renders the Host subtab ungated with no repository open and hides repository-only controls", () => {
    requestHealthSubtab("host");
    const { body } = render(HealthPanel);
    expect(body).toContain('data-testid="health-subtab-host"');
    expect(body).toContain('data-health-section="host-load"');
    expect(body).toContain('data-health-section="terminal-incidents"');
    // Host load appears ahead of Terminal incidents so memory protection is
    // visible immediately without scrolling.
    expect(body.indexOf('data-health-section="host-load"')).toBeLessThan(
      body.indexOf('data-health-section="terminal-incidents"'),
    );
    // Repository-only header actions and empty-repo gate stay hidden on Host.
    expect(body).not.toContain("Check GitHub alerts");
    expect(body).not.toContain("Copy report");
    expect(body).not.toContain("Fix with Manvi");
    expect(body).not.toContain("Scan local");
    expect(body).not.toContain("Open a repository to scan dependency health");
    expect(body).not.toContain('aria-label="Send a health task to a coding agent"');
    // The one-shot deep-link was consumed so a later plain render defaults back to Repository.
    const next = render(HealthPanel).body;
    expect(next).toContain("Open a repository to scan dependency health");
    expect(next).not.toContain('data-health-section="host-load"');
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

  it("renders repository sections and host sections in catalog order, with host sections outside shownReport", () => {
    const repoBranchStart = source.indexOf('{:else if shownReport}');
    const hostBranchStart = source.indexOf('{:else}\n  <!-- Machine-wide');
    expect(repoBranchStart).toBeGreaterThan(-1);
    expect(hostBranchStart).toBeGreaterThan(repoBranchStart);

    const repoBranch = source.slice(repoBranchStart, hostBranchStart);
    const hostBranch = source.slice(hostBranchStart);

    // Every repository section appears in REPOSITORY_HEALTH_SECTIONS order inside shownReport.
    const repoOrder = REPOSITORY_HEALTH_SECTIONS.map((s) => {
      if (s.id === "dependabot" || s.id === "code-scanning") {
        return repoBranch.indexOf("{@render githubSections()}");
      }
      if (s.id === "secrets") {
        return repoBranch.indexOf("{@render secretsSection()}");
      }
      return repoBranch.indexOf(`id="${s.id}"`);
    });
    expect(repoOrder.every((pos) => pos > -1)).toBe(true);
    for (let i = 1; i < repoOrder.length; i++) {
      expect(repoOrder[i]).toBeGreaterThanOrEqual(repoOrder[i - 1]);
    }
    expect(repoBranch).not.toContain("<HostLoadSection");
    expect(repoBranch).not.toContain("<HostReliefSection");
    expect(repoBranch).not.toContain("<TerminalIncidentsSection");

    // Host sections live in the ungated Host subtab branch in HOST_HEALTH_SECTIONS order.
    expect(HOST_HEALTH_SECTIONS.map((s) => s.id)).toEqual(["host-load", "terminal-incidents"]);
    const hostLoadPos = hostBranch.indexOf('<HealthSection id="host-load">');
    const hostReliefPos = hostBranch.indexOf("<HostReliefSection />");
    const terminalPos = hostBranch.indexOf("<TerminalIncidentsSection />");
    expect(hostLoadPos).toBeGreaterThan(-1);
    expect(hostReliefPos).toBeGreaterThan(hostLoadPos);
    expect(terminalPos).toBeGreaterThan(hostReliefPos);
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
