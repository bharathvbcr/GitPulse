import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import GithubAlertsSection from "./GithubAlertsSection.svelte";
import HealthSection from "./HealthSection.svelte";
import HealthSummaryCard from "./HealthSummaryCard.svelte";
import HealthTable from "./HealthTable.svelte";
import HostReliefPanel from "./HostReliefPanel.svelte";
import * as sections from "../../health/sections";
import { HEALTH_SECTIONS } from "../../health/sections";
import type { HealthSummary } from "../../health/summary";
import type { RuntimeHealthSummary } from "../../health/runtimeSummary";

const here = dirname(fileURLToPath(import.meta.url));
const source = (file: string) => readFileSync(join(here, file), "utf8");
const componentFiles = readdirSync(here).filter((name) => name.endsWith(".svelte"));

/**
 * The branch-order contract for GitHub alerts, which used to be asserted
 * twice against two hand-written copies of the same five-state machine in
 * `HealthPanel.svelte`. There is one implementation now, so there is one
 * assertion — and unlike the old pair it cannot pass for Dependabot while
 * code scanning has drifted, because there is nothing left to drift from.
 */
describe("GithubAlertsSection — a failed fetch is not a missing CLI", () => {
  const text = source("GithubAlertsSection.svelte");

  it("tests the error branch before the missing-CLI branch", () => {
    const unchecked = text.indexOf("{#if !report}");
    const errorBranch = text.indexOf("{:else if report.error}");
    const missingCli = text.indexOf("{:else if !report.cli_present}");
    const empty = text.indexOf("{:else if empty}");
    expect(unchecked).toBeGreaterThan(-1);
    expect(errorBranch).toBeGreaterThan(unchecked);
    expect(missingCli).toBeGreaterThan(errorBranch);
    expect(empty).toBeGreaterThan(missingCli);
  });

  it("gates the install hint on the request having actually reached GitHub", () => {
    // A request that failed before it could ask anything also reports no CLI.
    // Telling the reader to install `gh` then sends them to fix a tool that is
    // already installed.
    const errorBranch = text.slice(
      text.indexOf("{:else if report.error}"),
      text.indexOf("{:else if !report.cli_present}"),
    );
    expect(errorBranch).toContain("!requestFailed");
    expect(errorBranch).toContain("report.is_github_remote");
  });

  it("states 'not checked' rather than rendering it as an empty result", () => {
    const unchecked = text.slice(text.indexOf("{#if !report}"), text.indexOf("{:else if report.error}"));
    expect(unchecked).toContain("Not checked");
    expect(unchecked).toContain("not the same as there being none");
  });

  it("takes the wire types rather than redeclaring their shape", () => {
    expect(text).toContain("DependabotReport | CodeScanningReport");
    expect(text).not.toMatch(/interface\s+AlertsReport\s*\{/);
  });

  // A result missing severity tiers is neither "could not fetch" nor an
  // all-clear: the rows it has are shown with the missing tiers named.
  describe("a result missing severity tiers", () => {
    const report = (alerts: unknown[], partial_tiers: string[]) => ({
      available: true,
      cli_present: true,
      is_github_remote: true,
      slug: "o/r",
      alerts,
      truncated: partial_tiers.length > 0,
      partial_tiers,
      error: null,
    });
    const props = (r: ReturnType<typeof report>, shown: number) => ({
      id: "dependabot",
      report: r as never,
      requestFailed: false,
      count: { shown, total: shown, atLeast: true },
      noun: "Dependabot alerts",
      rowCount: shown,
      columns: [{ label: "Severity" }],
      row: (() => {}) as never,
    });

    it("names the missing tiers and never says the fetch failed", () => {
      const { body } = render(GithubAlertsSection, {
        props: props(report([{ number: 1 }], ["critical", "high"]), 1),
      });
      expect(body).toContain('data-testid="github-alerts-partial"');
      expect(body).toContain("critical, high");
      expect(body).not.toContain("Couldn't fetch");
    });

    it("does not render an empty partial result as 'No open alerts'", () => {
      const { body } = render(GithubAlertsSection, {
        props: props(report([], ["critical"]), 0),
      });
      expect(body).toContain('data-testid="github-alerts-partial"');
      expect(body).not.toContain("No open Dependabot alerts");
    });

    it("shows no notice for a complete result", () => {
      const { body } = render(GithubAlertsSection, { props: props(report([], []), 0) });
      expect(body).not.toContain("github-alerts-partial");
      expect(body).toContain("No open Dependabot alerts");
    });
  });
});

describe("HealthSection", () => {
  it("renders the catalog's heading, description and DOM ids", () => {
    const { body } = render(HealthSection, {
      props: { id: "outdated", children: (() => {}) as never },
    });
    expect(body).toContain('id="health-section-outdated"');
    expect(body).toContain('id="health-heading-outdated"');
    expect(body).toContain("Outdated npm packages");
    expect(body).toContain("npm packages behind their latest published release");
  });

  it("renders nothing for an id the catalog does not carry", () => {
    const { body } = render(HealthSection, {
      props: { id: "not-a-section", children: (() => {}) as never },
    });
    expect(body).not.toContain("health-section-not-a-section");
  });

  it("is focusable so a summary chip's jump moves keyboard focus too", () => {
    expect(source("HealthSection.svelte")).toContain('tabindex="-1"');
  });

  it("renders a bounded count with its shortfall, in the warn role", () => {
    const { body } = render(HealthSection, {
      props: {
        id: "issues",
        count: { shown: 3, total: 12 },
        children: (() => {}) as never,
      },
    });
    expect(body).toContain("(12; showing 3)");
    expect(body).toContain("text-warn");
  });

  it("renders a complete count plainly", () => {
    const { body } = render(HealthSection, {
      props: {
        id: "issues",
        count: { shown: 3, total: 3 },
        children: (() => {}) as never,
      },
    });
    expect(body).toContain("(3)");
  });

  it("puts the caveat above the content, not after it", () => {
    const text = source("HealthSection.svelte");
    expect(text.indexOf("{#if caveat}")).toBeLessThan(text.indexOf("{@render children()}"));
  });
});

describe("HealthTable", () => {
  it("gives every table an accessible name", () => {
    const { body } = render(HealthTable, {
      props: {
        caption: "Known vulnerabilities",
        columns: [{ label: "Severity" }],
        children: (() => {}) as never,
      },
    });
    expect(body).toContain("<caption");
    expect(body).toContain("Known vulnerabilities");
    expect(body).toContain("sr-only");
  });

  it("requires the caption rather than accepting an unnamed table", () => {
    // An optional accessible name is one the next table is written without.
    const text = source("HealthTable.svelte");
    expect(text).toMatch(/caption:\s*string;/);
    expect(text).not.toMatch(/caption\?\s*:/);
  });

  it("keeps a hidden column label in the accessibility tree", () => {
    const { body } = render(HealthTable, {
      props: {
        caption: "Alerts",
        columns: [{ label: "Open on GitHub", width: "w-8", hideLabel: true }],
        children: (() => {}) as never,
      },
    });
    expect(body).toContain("Open on GitHub");
    expect(body).toContain('scope="col"');
  });

  it("wraps cell values without splitting header words", () => {
    // `anywhere` on the <table> reaches the header. A header is one word, and
    // anywhere lets that word's minimum width fall to one character, so a
    // narrow pane renders SEVER/ITY and PACKA/GE. The body still needs it:
    // break-word will not shrink a 300-character package name.
    const text = source("HealthTable.svelte");
    const tableTag = text.slice(text.indexOf("<table"), text.indexOf(">", text.indexOf("<table")) + 1);
    const tbodyTag = text.slice(text.indexOf("<tbody"), text.indexOf(">", text.indexOf("<tbody")) + 1);
    expect(tableTag).not.toContain("overflow-wrap:anywhere");
    expect(tableTag).toContain("table-fixed");
    expect(tbodyTag).toContain("overflow-wrap:anywhere");
    // One wrapping cell used to vertically center the badge and the version.
    expect(tbodyTag).toContain("align-top");
    expect(text).toContain("whitespace-nowrap");
  });

  it("pins the short columns so a name keeps the spare width", () => {
    // Equal shares made the severity badge as wide as the advisory, and let
    // "devDependencies" break mid-word while Current sat in the same width.
    const panel = readFileSync(join(here, "../HealthPanel.svelte"), "utf8");
    const block = (name: string) => panel.slice(panel.indexOf(`const ${name}`), panel.indexOf("];", panel.indexOf(`const ${name}`)));
    for (const name of ["DEPENDABOT_COLUMNS", "VULNERABILITY_COLUMNS"]) {
      const cols = block(name);
      expect(cols).toContain('label: "Severity", width: "w-24"');
      expect(cols).toContain('label: "Fix", width: "w-28"');
    }
    expect(block("CODE_SCANNING_COLUMNS")).toContain('label: "Severity", width: "w-24"');
    expect(block("OUTDATED_COLUMNS")).toContain('label: "Type", width: "w-36"');
    expect(block("DEAD_CODE_COLUMNS")).toContain('label: "Confidence", width: "w-24"');
  });

  it("survives duplicate column labels without dropping a header cell", () => {
    const { body } = render(HealthTable, {
      props: {
        caption: "Alerts",
        columns: [{ label: "Fix" }, { label: "Fix" }],
        children: (() => {}) as never,
      },
    });
    // `<th\b`, not `<th` — the latter also counts the `<thead>` around them.
    expect([...body.matchAll(/<th\b/g)]).toHaveLength(2);
  });
});

describe("Health components fill the pane and share one link affordance", () => {
  /**
   * The panel used to cap its sections at `max-w-5xl` (and its notices at
   * `max-w-3xl`) through two exported constants, which left dead space beside
   * every section on a wide pane. That contract is retired: the page is fluid
   * (`PageBody`, DESIGN_LANGUAGE 7a), so no health component may carry a named
   * `max-w-*` content cap, and the constants must not come back.
   */
  it("no health component carries a content width cap, and the retired constants are gone", () => {
    for (const file of componentFiles) {
      const text = source(file);
      const widths = [...text.matchAll(/max-w-(\d?xl|screen-\w+|prose)/g)].map((m) => m[0]);
      expect(widths, `${file} caps its content at ${widths.join(", ")}; page content fills the pane`).toEqual([]);
    }
    expect(Object.keys(sections)).not.toContain("HEALTH_CONTENT_WIDTH");
    expect(Object.keys(sections)).not.toContain("HEALTH_PROSE_WIDTH");
  });

  it("names every icon-only control", () => {
    // `title` is a tooltip, not a reliable accessible name. A table of twelve
    // alerts used to offer twelve controls that all announced as "button".
    const text = source("AlertLinkButton.svelte");
    expect(text).toContain("aria-label={label}");
    expect(text).toMatch(/label:\s*string;/);
    expect(text).toContain('aria-hidden="true"');
  });

  it("keeps the catalog and the components agreed on section ids", () => {
    const panel = readFileSync(join(here, "..", "HealthPanel.svelte"), "utf8");
    const used = new Set(
      [...panel.matchAll(/\bid="([a-z-]+)"\s*$/gm)].map((m) => m[1]),
    );
    const known = new Set(HEALTH_SECTIONS.map((s) => s.id));
    for (const id of used) {
      if (!/^(summary|plan|vulnerabilities|dependabot|code-scanning|issues|outdated|packages|code-graph|dead-code)$/.test(id)) {
        continue;
      }
      expect(known, `HealthPanel renders section "${id}" with no catalog entry`).toContain(id);
    }
  });
});

describe("HealthPanel — verdict first, identifiers truncated", () => {
  const panel = readFileSync(join(here, "..", "HealthPanel.svelte"), "utf8");

  it("puts the verdict ahead of the GitHub freshness line once a report is loaded", () => {
    // The freshness disclosure used to open the scroll in every state. With a
    // report it now follows the verdict card; before one exists it still leads.
    // The branches are gated on `shownReport` (the report of the repository
    // open now), not on `report`; see its comment in HealthPanel.svelte.
    const lead = panel.indexOf("{#if !shownReport}\n      {@render githubFreshness()}");
    const verdict = panel.indexOf("<HealthSummaryCard");
    const after = panel.indexOf("{@render githubFreshness()}", verdict);
    expect(lead).toBeGreaterThan(-1);
    expect(verdict).toBeGreaterThan(lead);
    expect(after).toBeGreaterThan(verdict);
    expect(panel.match(/\{@render githubFreshness\(\)\}/g)).toHaveLength(2);
  });

  it("prints every severity chip through one case helper", () => {
    expect(panel).toContain("severityLabel(alert.severity)");
    expect(panel).toContain("severityLabel(vuln.severity)");
    expect(panel).toContain("severityLabel(issue.severity)");
    // `capitalize` leaves GitHub's "HIGH" alone, which is how one page showed
    // HIGH, High and Warning.
    expect(panel).not.toMatch(/gp-chip capitalize/);
  });

  it("truncates package names and paths and keeps the full text on a title", () => {
    for (const cell of [
      'title={alert.package}',
      "title={vuln.name}",
      "title={pkg.name}",
      "title={sym.symbol_name}",
      "title={sym.file_path}",
      "title={where}",
      "title={vulnWhere}",
    ]) {
      expect(panel, cell).toContain(cell);
    }
    expect(panel).toMatch(/font-mono text-textPrimary truncate" title=\{pkg\.name\}/);
  });
});

describe("HealthSummaryCard — split Repository and Agent & host tracks", () => {
  const clearRepo: HealthSummary = {
    tone: "clear",
    headline: "Every scan completed with no findings.",
    facets: [
      { id: "vulnerabilities", label: "Vulnerabilities", value: "none found", tone: "clear" },
      { id: "dependabot", label: "Dependabot", value: "0 open", tone: "clear" },
      { id: "code-scanning", label: "Code scanning", value: "0 open", tone: "clear" },
      { id: "secrets", label: "Secrets", value: "none", tone: "clear" },
      { id: "issues", label: "Issues", value: "none", tone: "clear" },
      { id: "outdated", label: "Outdated", value: "none", tone: "clear" },
      { id: "dead-code", label: "Dead code", value: "none", tone: "clear" },
    ],
    caveats: [],
    clearClaimable: true,
  };

  const rendered = new Set([
    "vulnerabilities",
    "dependabot",
    "code-scanning",
    "secrets",
    "issues",
    "outdated",
    "dead-code",
    "terminal-incidents",
    "host-load",
    "host-relief",
  ]);

  it("blocks the green all-clear when repository is clear but runtime has a critical failure", () => {
    const runtime: RuntimeHealthSummary = {
      tone: "critical",
      headline: "Action needed: Host load critical · Memory protection 1 paused",
      facets: [
        { id: "terminal-incidents", label: "Terminal incidents", value: "none", tone: "clear" },
        { id: "host-load", label: "Host load", value: "critical", tone: "critical", caveat: "Kernel memory pressure is critical." },
        { id: "host-relief", label: "Memory protection", value: "1 paused", tone: "critical", caveat: "1 build or test paused by memory protection." },
      ],
      caveats: [
        "Kernel memory pressure is critical.",
        "1 build or test paused by memory protection.",
      ],
      clearClaimable: false,
    };

    const { body } = render(HealthSummaryCard, {
      props: {
        summary: clearRepo,
        runtimeSummary: runtime,
        overallTone: "critical",
        overallClearClaimable: false,
        rendered,
      },
    });

    expect(body).toContain('data-testid="health-summary-card"');
    expect(body).toContain('data-tone="danger"');
    expect(body).toContain('data-testid="health-track-repository"');
    expect(body).toContain('data-testid="health-track-runtime"');
    expect(body).toContain("Repository");
    expect(body).toContain("Agent &amp; host");
    expect(body).toContain("Action needed: Host load critical · Memory protection 1 paused");
    expect(body).toContain("Kernel memory pressure is critical.");
    expect(body).not.toContain("Every scanner this repository supports ran to completion.");
  });

  it("renders dashed unknown tone and exact sensor caveat when runtime sensors are unverified", () => {
    const runtime: RuntimeHealthSummary = {
      tone: "unknown",
      headline: "Not established: Memory protection stale",
      facets: [
        { id: "terminal-incidents", label: "Terminal incidents", value: "none", tone: "clear" },
        { id: "host-load", label: "Host load", value: "normal", tone: "clear" },
        { id: "host-relief", label: "Memory protection", value: "stale", tone: "unknown", caveat: "Supervisor writer is no longer running." },
      ],
      caveats: ["Supervisor writer is no longer running."],
      clearClaimable: false,
    };

    const { body } = render(HealthSummaryCard, {
      props: {
        summary: clearRepo,
        runtimeSummary: runtime,
        overallTone: "unknown",
        overallClearClaimable: false,
        rendered,
      },
    });

    expect(body).toContain('data-tone="unknown"');
    expect(body).toContain("Not established: Memory protection stale");
    expect(body).toContain("Supervisor writer is no longer running.");
    expect(body).not.toContain("Every scanner this repository supports ran to completion.");
  });

  it("renders green all-clear only when both repository and runtime tracks are clear", () => {
    const clearRuntime: RuntimeHealthSummary = {
      tone: "clear",
      headline: "Agent and host checks are clear.",
      facets: [
        { id: "terminal-incidents", label: "Terminal incidents", value: "none", tone: "clear" },
        { id: "host-load", label: "Host load", value: "normal", tone: "clear" },
        { id: "host-relief", label: "Memory protection", value: "idle", tone: "clear" },
      ],
      caveats: [],
      clearClaimable: true,
    };

    const { body } = render(HealthSummaryCard, {
      props: {
        summary: clearRepo,
        runtimeSummary: clearRuntime,
        overallTone: "clear",
        overallClearClaimable: true,
        rendered,
      },
    });

    expect(body).toContain('data-tone="ok"');
    expect(body).toContain("Every scanner this repository supports ran to completion.");
    expect(body).not.toContain("data-health-caveats");
  });

  it("gives HostReliefPanel a stable focusable anchor ID for the Memory protection jump chip", () => {
    const { body } = render(HostReliefPanel, {
      props: { outcome: { state: "absent" } },
    });
    expect(body).toContain('id="health-section-host-relief"');
    expect(body).toContain('tabindex="-1"');
  });
});
