import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import GithubAlertsSection from "./GithubAlertsSection.svelte";
import HealthSection from "./HealthSection.svelte";
import HealthTable from "./HealthTable.svelte";
import * as sections from "../../health/sections";
import { HEALTH_SECTIONS } from "../../health/sections";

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

  it("collapses secondary sections by default while keeping count and tone chip visible", () => {
    // Host load and terminal incidents moved to Insights → Host (#239), so they
    // are no longer Health sections.
    const secondary = ["issues", "outdated", "packages", "code-graph", "dead-code"];
    for (const id of secondary) {
      const { body } = render(HealthSection, {
        props: {
          id,
          count: { shown: 2, total: 2 },
          tone: "warn",
          children: (() => {}) as never,
        },
      });
      expect(body, `${id} should start collapsed`).toContain('data-collapsed="true"');
      expect(body, `${id} should expose aria-expanded="false"`).toContain('aria-expanded="false"');
      expect(body, `${id} should show count while collapsed`).toContain("(2)");
      expect(body, `${id} should show tone chip while collapsed`).toContain('data-tone="warn"');
    }
  });

  it("keeps summary, plan, and security findings expanded by default", () => {
    const primary = ["summary", "plan", "vulnerabilities", "dependabot", "code-scanning", "secrets"];
    for (const id of primary) {
      const { body } = render(HealthSection, {
        props: { id, children: (() => {}) as never },
      });
      expect(body, `${id} should not start collapsed`).not.toContain('data-collapsed="true"');
    }
  });

  it("shows no Machine-wide scope badge on repository-scoped sections", () => {
    // The machine-wide sections (terminal incidents, host load) live in
    // Insights → Host now, so no Health section carries the badge.
    const { body: repoBody } = render(HealthSection, {
      props: { id: "vulnerabilities", children: (() => {}) as never },
    });
    expect(repoBody).not.toContain("Machine-wide");
  });

  it("renders expanded collapsible sections with aria-expanded=true and a visible body", () => {
    const { body } = render(HealthSection, {
      props: {
        id: "dead-code",
        count: { shown: 3, total: 12, atLeast: true },
        tone: "unknown",
        caveat: "Query stopped at its token budget.",
        collapsible: true,
        open: true,
        children: (() => {}) as never,
      },
    });
    expect(body).toContain('aria-expanded="true"');
    expect(body).toContain('aria-controls="health-body-dead-code"');
    expect(body).toContain('id="health-body-dead-code"');
    expect(body).not.toContain('data-collapsed="true"');
    expect(body).not.toContain("data-health-section-caveat-indicator");
    expect(body).toContain("(at least 12; showing 3)");
    expect(body).toContain("text-warn");
    expect(body).toContain("Query stopped at its token budget.");
  });

  it("renders collapsed sections as compact headers that keep heading, bounded count, tone, and caveat visible", () => {
    const { body } = render(HealthSection, {
      props: {
        id: "dead-code",
        count: { shown: 3, total: 12, atLeast: true },
        tone: "unknown",
        caveat: "Query stopped at its token budget.",
        collapsible: true,
        open: false,
        children: (() => {}) as never,
      },
    });
    expect(body).toContain('data-collapsed="true"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).toContain('aria-controls="health-body-dead-code"');
    expect(body).toContain("Dead-code candidates");
    expect(body).toContain("(at least 12; showing 3)");
    expect(body).toContain("text-warn");
    expect(body).toContain("data-health-section-caveat-indicator");
    expect(body).toContain("Query stopped at its token budget.");
    expect(body).toMatch(/id="health-body-dead-code"[^>]*\bhidden\b/);
  });

  it("tags every catalog section with a valid domain category and filters consistently", () => {
    const validDomains = new Set(["security", "dependencies", "code-map", null]);
    for (const spec of HEALTH_SECTIONS) {
      expect(validDomains.has(spec.domain), `${spec.id} has unexpected domain ${String(spec.domain)}`).toBe(true);
    }
    expect(sections.sectionMatchesDomain("summary", "security")).toBe(true);
    expect(sections.sectionMatchesDomain("plan", "code-map")).toBe(true);
    expect(sections.sectionMatchesDomain("secrets", "security")).toBe(true);
    expect(sections.sectionMatchesDomain("secrets", "code-map")).toBe(false);
    expect(sections.sectionMatchesDomain("dead-code", "code-map")).toBe(true);
    expect(sections.sectionMatchesDomain("dead-code", "all")).toBe(true);
    // Host load moved to Insights → Host (#239): no Health domain matches it.
    expect(sections.sectionMatchesDomain("host-load", "security")).toBe(false);
  });

  it("hides redundant non-unknown heading tone chips when HealthSummaryCard is present", () => {
    for (const tone of ["clear", "note", "warn", "critical"] as const) {
      const { body } = render(HealthSection, {
        props: {
          id: "issues",
          tone,
          summaryPresent: true,
          children: (() => {}) as never,
        },
      });
      expect(body, `tone=${tone}`).not.toContain("gp-chip");
    }
  });

  it("keeps the unknown heading tone chip even when HealthSummaryCard is present", () => {
    const { body } = render(HealthSection, {
      props: {
        id: "issues",
        tone: "unknown",
        summaryPresent: true,
        children: (() => {}) as never,
      },
    });
    expect(body).toContain("gp-chip");
    expect(body).toContain('data-tone="unknown"');
  });

  it("renders any heading tone chip when HealthSummaryCard is absent", () => {
    const { body } = render(HealthSection, {
      props: {
        id: "issues",
        tone: "warn",
        summaryPresent: false,
        children: (() => {}) as never,
      },
    });
    expect(body).toContain("gp-chip");
    expect(body).toContain('data-tone="warn"');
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

  it("puts the verdict ahead of the GitHub freshness strip, which leads the GitHub alerts sections", () => {
    // With a report loaded, the GitHub freshness strip and Check GitHub alerts
    // button live inside `githubSections()` directly above Dependabot, after
    // the verdict card; before a report or error exists, the strip still leads.
    const githubStart = panel.indexOf("{#snippet githubSections()}");
    // (Indentation-free: each alerts section sits inside its own visibility branch.)
    const dependabotOffset = panel.slice(githubStart).search(/<GithubAlertsSection\s+id="dependabot"/);
    expect(dependabotOffset).toBeGreaterThan(-1);
    const dependabotStart = githubStart + dependabotOffset;
    const inGithub = panel.indexOf("{@render githubFreshness()}", githubStart);
    const lead = panel.indexOf("{#if !shownReport && !errorMsg}\n      {@render githubFreshness()}");
    const verdict = panel.indexOf("<HealthSummaryCard");
    const renderedGithub = panel.indexOf("{@render githubSections()}", verdict);
    expect(inGithub).toBeGreaterThan(githubStart);
    expect(inGithub).toBeLessThan(dependabotStart);
    expect(lead).toBeGreaterThan(-1);
    expect(verdict).toBeGreaterThan(lead);
    expect(renderedGithub).toBeGreaterThan(verdict);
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
