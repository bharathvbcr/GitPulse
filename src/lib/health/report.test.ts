// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { coverageGap, failedAudits, formatHealthReport, inventoryOnlyTruncation, skippedAudits } from "./report";
import type {
  CodeScanningAlertInfo,
  CodeScanningReport,
  DeadCodeFinding,
  DeadCodeReport,
  DependabotAlertInfo,
  DependabotReport,
  DepsHealthReport,
} from "./types";
import type { SecretFinding, SecretsReport } from "../secrets/types";

function emptyReport(): DepsHealthReport {
  return {
    node_version: "22.1.0",
    npm_version: "10.8.0",
    npm_cli_present: true,
    cargo_audit_present: false,
    manifests: [],
    ecosystems: [],
    issues: [],
    vulnerabilities: [],
    audit: { info: 0, low: 0, moderate: 0, high: 0, critical: 0, total: 0 },
    outdated: [],
    truncated: false,
    scanners_ran: ["npm"],
    audit_complete: true,
    limit_notices: [],
  };
}

function dependabotAlert(overrides: Partial<DependabotAlertInfo> = {}): DependabotAlertInfo {
  return {
    number: 1,
    package: "lodash",
    ecosystem: "npm",
    manifest_path: "package.json",
    scope: "runtime",
    severity: "high",
    title: "Prototype Pollution in lodash",
    advisory_id: "GHSA-xxxx-yyyy-zzzz",
    cve_id: "CVE-2020-8203",
    vulnerable_range: "< 4.17.19",
    first_patched: "4.17.19",
    url: "https://github.com/acme/repo/security/dependabot/1",
    created_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

function dependabotReport(
  overrides: Partial<DependabotReport> = {},
  alerts: DependabotAlertInfo[] = [dependabotAlert()],
): DependabotReport {
  return {
    available: true,
    cli_present: true,
    is_github_remote: true,
    slug: "acme/repo",
    alerts,
    truncated: false,
    error: null,
    ...overrides,
  };
}

function codeScanningAlert(
  overrides: Partial<CodeScanningAlertInfo> = {},
): CodeScanningAlertInfo {
  return {
    number: 1,
    rule_id: "js/clear-text-logging",
    rule_name: "Clear-text logging of sensitive information",
    severity: "high",
    state: "open",
    tool: "CodeQL",
    tool_version: "2.20.0",
    title: "Clear-text logging of sensitive information",
    path: "src/auth.rs",
    start_line: 42,
    url: "https://github.com/acme/repo/security/code-scanning/1",
    dismissed_reason: "",
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-02T00:00:00Z",
    ...overrides,
  };
}

function codeScanningReport(
  overrides: Partial<CodeScanningReport> = {},
  alerts: CodeScanningAlertInfo[] = [codeScanningAlert()],
): CodeScanningReport {
  return {
    available: true,
    cli_present: true,
    is_github_remote: true,
    slug: "acme/repo",
    alerts,
    truncated: false,
    error: null,
    ...overrides,
  };
}

function deadFinding(overrides: Partial<DeadCodeFinding> = {}): DeadCodeFinding {
  return {
    symbol_name: "unusedHelper",
    file_path: "src/lib/unused.ts",
    confidence: 0.85,
    is_exempt: false,
    exemption_reason: null,
    ...overrides,
  };
}

function deadCodeReport(
  overrides: Partial<DeadCodeReport> = {},
  items: DeadCodeFinding[] = [deadFinding()],
): DeadCodeReport {
  return {
    available: true,
    reason: null,
    items,
    total: items.length,
    truncated: false,
    ...overrides,
  };
}

describe("formatHealthReport", () => {
  it("renders a clean report with environment and an explicit all-clear", () => {
    const text = formatHealthReport(emptyReport(), "/repo");
    expect(text).toContain("# Dependency health report");
    expect(text).toContain("Repository: /repo");
    expect(text).toContain("node 22.1.0");
    expect(text).toContain("npm 10.8.0");
    expect(text).toContain("scanners: npm audit");
    expect(text).toContain("No known vulnerabilities; 0 outdated npm package(s).");
    expect(text).toContain("No issues, vulnerabilities or outdated packages were reported.");
    expect(text).not.toContain("capped");
  });

  it("names the scanners that are present and flags when none ran", () => {
    const report = emptyReport();
    report.npm_cli_present = false;
    report.scanners_ran = [];
    report.cargo_audit_present = true;
    report.pip_audit_present = true;
    report.govulncheck_present = true;
    report.composer_present = true;
    report.bundler_audit_present = true;
    report.scanners_ran = ["cargo", "pip-audit", "govulncheck", "composer", "bundler-audit"];
    const text = formatHealthReport(report);
    expect(text).toContain(
      "scanners: cargo-audit, pip-audit, govulncheck, composer-audit, bundler-audit",
    );
    report.cargo_audit_present = false;
    report.pip_audit_present = false;
    report.govulncheck_present = false;
    report.composer_present = false;
    report.bundler_audit_present = false;
    report.scanners_ran = [];
    // UPDATED: "no audit scanner on PATH" over-claimed a specific diagnostic
    // (PATH) that presence flags do not establish.
    expect(formatHealthReport(report)).toContain("no audit scanner available");
  });

  it("names bun audit when a Bun lockfile was scanned, and when bun itself is missing", () => {
    const report = emptyReport();
    report.scanners_ran = ["bun"];
    report.bun_cli_present = true;
    report.manifests = [
      {
        path: "package.json",
        name: "demo",
        version: "1.0.0",
        private: true,
        package_manager: "bun",
        lockfile: "bun.lock",
        has_workspaces: false,
        dep_count: 1,
        dev_dep_count: 0,
        optional_dep_count: 0,
        peer_dep_count: 0,
        lifecycle_scripts: [],
      },
    ];
    expect(formatHealthReport(report)).toContain("scanners: bun audit");
    report.bun_cli_present = false;
    report.npm_cli_present = false;
    report.scanners_ran = [];
    report.audit_complete = false;
    const skipped = formatHealthReport(report);
    expect(skipped).toContain("bun audit");
    expect(skipped).toContain("npm outdated");
    expect(skipped).not.toContain("npm audit/outdated");
  });

  it("reports the audit census beside the summary", () => {
    const report = emptyReport();
    expect(formatHealthReport(report)).not.toContain("Audit coverage:");
    report.audit_coverage = { found: 3, audited: 1, unaudited: ["go:go.mod", "uv:uv.lock"] };
    expect(formatHealthReport(report)).toContain(
      "Audit coverage: 1 of 3 audited; not audited: go:go.mod, uv:uv.lock.",
    );
  });

  it("names local audits that could not run instead of letting counts read as clean", () => {
    const report = emptyReport();
    report.npm_cli_present = false;
    report.scanners_ran = [];
    report.audit_complete = false;
    report.manifests = [
      {
        path: "package.json",
        name: "demo",
        version: "1.0.0",
        private: true,
        package_manager: "npm",
        has_workspaces: false,
        dep_count: 1,
        dev_dep_count: 0,
        optional_dep_count: 0,
        peer_dep_count: 0,
        lifecycle_scripts: [],
      },
    ];
    const text = formatHealthReport(report);
    expect(text).toContain(
      "NOTE: checks that did NOT run (CLI not available): npm audit/outdated.",
    );
    // A skipped check must never coexist with the explicit all-clear.
    expect(text).not.toContain(
      "No issues, vulnerabilities or outdated packages were reported.",
    );
  });

  it("does not claim a clean audit when manifests exist but no scanner ran (field bug)", () => {
    const report = emptyReport();
    report.npm_cli_present = false;
    report.scanners_ran = [];
    report.audit_complete = false;
    report.manifests = [
      {
        path: "package.json",
        name: "demo",
        version: "1.0.0",
        private: true,
        package_manager: "npm",
        has_workspaces: false,
        dep_count: 12,
        dev_dep_count: 4,
        optional_dep_count: 0,
        peer_dep_count: 0,
        lifecycle_scripts: [],
      },
    ];
    const text = formatHealthReport(report);
    expect(text).not.toContain("No known vulnerabilities");
    expect(text).toContain("Audit summary: audit did not run");
    expect(text).toContain("CLI not available: npm audit/outdated");
  });

  it("keeps the clean-audit wording only when a scanner actually ran and found nothing", () => {
    const report = emptyReport();
    report.scanners_ran = ["npm"];
    const text = formatHealthReport(report);
    expect(text).toContain("Audit summary: No known vulnerabilities; 0 outdated npm package(s).");
    expect(text).not.toContain("audit did not run");
  });

  it("does not claim a dispatched-but-failed scanner produced a clean audit", () => {
    const report = emptyReport();
    report.audit_complete = false;
    report.issues = [
      {
        severity: "error",
        code: "audit_failed",
        message: "npm audit returned invalid JSON",
        path: "package.json",
      },
    ];
    const text = formatHealthReport(report);
    expect(text).toContain("Audit summary: Audit incomplete");
    expect(text).not.toContain("No known vulnerabilities");
  });

  it("reports exact retained and total counts for every bounded collection", () => {
    const report = emptyReport();
    report.audit_complete = false;
    report.truncated = true;
    report.limit_notices = [
      { resource: "vulnerabilities", kept: 200, total: 247 },
      { resource: "repository files", kept: 10_000, total: 12_345 },
    ];
    const text = formatHealthReport(report);
    expect(text).toContain("vulnerabilities: retained 200 of 247");
    expect(text).toContain("repository files: retained 10000 of 12345");
    expect(text).toContain("Audit summary: Audit incomplete; 0 outdated npm package(s).");
  });

  it("lists ecosystem audits whose CLI was absent while their artifacts exist", () => {
    const report = emptyReport();
    report.cargo_audit_present = false;
    report.pip_audit_present = false;
    report.ecosystems = [
      { family: "cargo", manifests: ["Cargo.lock"], note: "" },
      { family: "python", manifests: ["requirements-dev.txt"], note: "" },
    ];
    const text = formatHealthReport(report);
    expect(text).toContain("cargo-audit");
    expect(text).toContain("pip-audit");
    // Nothing was skipped for families whose scanner IS present.
    expect(text).not.toContain("govulncheck,");
  });

  it("does not name a scanner as skipped when its family has no auditable artifact", () => {
    const report = emptyReport();
    report.cargo_audit_present = false;
    // A lone source file hints the cargo family but gives cargo-audit
    // nothing to scan.
    report.ecosystems = [{ family: "cargo", manifests: ["src/main.rs"], note: "" }];
    const text = formatHealthReport(report);
    expect(text).not.toContain("did NOT run");
    expect(text).toContain(
      "No issues, vulnerabilities or outdated packages were reported.",
    );
  });

  it("recognizes audit artifacts in subdirectories", () => {
    const report = emptyReport();
    report.cargo_audit_present = false;
    report.govulncheck_present = false;
    report.ecosystems = [
      { family: "cargo", manifests: ["backend/Cargo.lock"], note: "" },
      { family: "go", manifests: ["services/api/go.mod"], note: "" },
    ];
    const text = formatHealthReport(report);
    expect(text).toContain("cargo-audit");
    expect(text).toContain("govulncheck");
  });

  it("does not invent an all-clear when there were no auditable artifacts", () => {
    const report = emptyReport();
    report.npm_cli_present = false;
    report.scanners_ran = [];
    report.audit_complete = false;
    const text = formatHealthReport(report);
    expect(text).not.toContain("did NOT run");
    expect(text).toContain("audit did not run");
    expect(text).not.toContain("No known vulnerabilities");
    expect(text).toContain("local audit coverage is incomplete");
  });

  it("carries severity, fix version, transitive chain and advisory link for vulnerabilities", () => {
    const report = emptyReport();
    report.audit = { info: 0, low: 1, moderate: 0, high: 1, critical: 1, total: 3 };
    report.issues = [
      { severity: "warning", code: "NO_LOCKFILE", message: "No lockfile found.", path: "app" },
      { severity: "error", code: "BAD_ENGINES", message: "engines.node is unsatisfiable." },
    ];
    report.vulnerabilities = [
      {
        name: "minimist",
        severity: "high",
        is_direct: false,
        title: "Prototype Pollution",
        url: "https://example.com/advisory",
        range: "<1.2.6",
        fix_available: "1.2.8",
        via: ["lodash", "request"],
        ecosystem: "npm",
      },
    ];
    report.outdated = [
      {
        name: "typescript",
        current: "5.0.4",
        wanted: "5.5.4",
        latest: "5.9.2",
        dep_type: "devDependencies",
        location: ".",
      },
    ];
    const text = formatHealthReport(report);
    expect(text).toContain("## Issues (2)");
    expect(text).toContain("- [warning] NO_LOCKFILE (app): No lockfile found.");
    expect(text).toContain("- [error] BAD_ENGINES: engines.node is unsatisfiable.");
    expect(text).toContain("- [high] npm/minimist <1.2.6 — Prototype Pollution");
    expect(text).toContain("direct: no · fix available: 1.2.8 · via: lodash, request");
    expect(text).toContain("advisory: https://example.com/advisory");
    expect(text).toContain("- typescript: 5.0.4 -> 5.9.2 (wanted 5.5.4, devDependencies) @ .");
    expect(text).not.toContain("were reported.");
  });

  it("says when a capped scan means the findings are not complete coverage", () => {
    const report = emptyReport();
    report.truncated = true;
    expect(formatHealthReport(report)).toContain(
      "NOTE: the scan was capped; findings below are not complete coverage.",
    );
  });

  it("omits Dependabot entirely when no GitHub data exists", () => {
    const text = formatHealthReport(emptyReport(), "/repo", null);
    expect(text).not.toContain("Dependabot");
    expect(text).not.toContain("github-dependabot");
  });

  it("carries Dependabot alerts with ids, fix and alert link, and counts them up top", () => {
    const dependabot = dependabotReport({}, [
      dependabotAlert(),
      dependabotAlert({
        number: 2,
        severity: "critical",
        package: "django",
        ecosystem: "pip",
        advisory_id: "GHSA-aaaa",
        cve_id: "",
        first_patched: "",
      }),
    ]);
    const text = formatHealthReport(emptyReport(), "/repo", dependabot);
    expect(text).toContain("scanners: npm audit, github-dependabot");
    expect(text).toContain("GitHub Dependabot: 2 open alert(s).");
    expect(text).toContain("## GitHub Dependabot alerts (2)");
    expect(text).toContain(
      "- [high] npm/lodash < 4.17.19 — Prototype Pollution in lodash",
    );
    expect(text).toContain("ids: GHSA-xxxx-yyyy-zzzz, CVE-2020-8203");
    expect(text).toContain("fix available: 4.17.19");
    expect(text).toContain("alert: https://github.com/acme/repo/security/dependabot/1");
    // No patched version published must read as "none reported".
    expect(text).toContain("- [critical] pip/django");
    // Only once: lodash does report a patched version.
    expect(text.match(/fix available: none reported/g)).toHaveLength(1);
  });

  it("reports a failed Dependabot fetch instead of laundering it into all-clear silence", () => {
    const dependabot = dependabotReport({
      available: false,
      alerts: [],
      error: "Dependabot alerts are disabled (HTTP 403)",
    });
    const text = formatHealthReport(emptyReport(), "/repo", dependabot);
    expect(text).toContain("dependabot unavailable (Dependabot alerts are disabled (HTTP 403))");
    expect(text).not.toContain("GitHub Dependabot alerts (");
  });

  it("flags a capped Dependabot list as incomplete coverage too", () => {
    const dependabot = dependabotReport({ truncated: true });
    const text = formatHealthReport(emptyReport(), "/repo", dependabot);
    expect(text).toContain(
      "NOTE: the scan was capped; findings below are not complete coverage.",
    );
    expect(text).toContain("GitHub Dependabot: at least 1 open alert(s).");
    expect(text).toContain("## GitHub Dependabot alerts (at least 1)");
  });

  it("keeps the explicit all-clear when Dependabot ran clean alongside an empty local scan", () => {
    const dependabot = dependabotReport({}, []);
    const text = formatHealthReport(emptyReport(), "/repo", dependabot);
    expect(text).toContain("GitHub Dependabot: 0 open alert(s).");
    expect(text).toContain("No issues, vulnerabilities or outdated packages were reported.");
  });

  it("omits code scanning entirely when no GitHub data exists", () => {
    const text = formatHealthReport(emptyReport(), "/repo", null, null);
    expect(text).not.toContain("Code Scanning");
    expect(text).not.toContain("github-code-scanning");
  });

  it("carries code scanning alerts with rule, tool, location and alert link", () => {
    const codeScanning = codeScanningReport({}, [
      codeScanningAlert(),
      codeScanningAlert({
        number: 2,
        rule_id: "js/redos",
        severity: "error",
        title: "Inefficient regular expression",
        path: "src/parse.ts",
        start_line: 0,
        tool_version: "",
        url: "https://github.com/acme/repo/security/code-scanning/2",
      }),
    ]);
    const text = formatHealthReport(emptyReport(), "/repo", null, codeScanning);
    expect(text).toContain("scanners: npm audit, github-code-scanning");
    expect(text).toContain("GitHub Code Scanning: 2 open alert(s).");
    expect(text).toContain("## GitHub Code Scanning alerts (2)");
    expect(text).toContain("- [high] js/clear-text-logging — Clear-text logging of sensitive information");
    expect(text).toContain("tool: CodeQL 2.20.0");
    expect(text).toContain("at: src/auth.rs:42");
    expect(text).toContain("alert: https://github.com/acme/repo/security/code-scanning/1");
    expect(text).toContain("- [error] js/redos — Inefficient regular expression");
    expect(text).toContain("at: src/parse.ts");
    expect(text).not.toContain("were reported.");
  });

  it("reports a failed code scanning fetch instead of laundering it into all-clear silence", () => {
    const codeScanning = codeScanningReport({
      available: false,
      alerts: [],
      error: "Advanced Security must be enabled (HTTP 403)",
    });
    const text = formatHealthReport(emptyReport(), "/repo", null, codeScanning);
    expect(text).toContain(
      "code scanning unavailable (Advanced Security must be enabled (HTTP 403))",
    );
    expect(text).not.toContain("GitHub Code Scanning alerts (");
    expect(text).not.toContain("github-code-scanning");
  });

  it("flags a capped code scanning list as incomplete coverage too", () => {
    const codeScanning = codeScanningReport({ truncated: true });
    const text = formatHealthReport(emptyReport(), "/repo", null, codeScanning);
    expect(text).toContain(
      "NOTE: the scan was capped; findings below are not complete coverage.",
    );
    expect(text).toContain("GitHub Code Scanning: at least 1 open alert(s).");
    expect(text).toContain("## GitHub Code Scanning alerts (at least 1)");
  });

  it("keeps the explicit all-clear when code scanning ran clean alongside an empty local scan", () => {
    const codeScanning = codeScanningReport({}, []);
    const text = formatHealthReport(emptyReport(), "/repo", null, codeScanning);
    expect(text).toContain("GitHub Code Scanning: 0 open alert(s).");
    expect(text).toContain("No issues, vulnerabilities or outdated packages were reported.");
  });

  it("lists both GitHub scanners when Dependabot and code scanning both ran", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      dependabotReport({}, []),
      codeScanningReport({}, []),
    );
    expect(text).toContain("scanners: npm audit, github-dependabot, github-code-scanning");
    expect(text).toContain("GitHub Dependabot: 0 open alert(s).");
    expect(text).toContain("GitHub Code Scanning: 0 open alert(s).");
  });

  it("omits dead code entirely when no codeintel data exists", () => {
    const text = formatHealthReport(emptyReport(), "/repo", null, null);
    expect(text).not.toContain("Dead code");
    expect(text).not.toContain("unreferenced");
    expect(text).not.toContain("Dead-code check");
  });

  it("carries dead-code findings with file, confidence and status", () => {
    const text = formatHealthReport(emptyReport(), "/repo", null, null, deadCodeReport());
    expect(text).toContain("Dead-code candidates: 1 symbol(s).");
    expect(text).toContain("## Dead-code candidates (1)");
    expect(text).toContain("- unusedHelper (src/lib/unused.ts) — 85% — Candidate; verify callers before deletion");
    expect(text).not.toContain("were reported.");
  });

  it("preserves incomplete call-resolution evidence even when every row fits", () => {
    const dead = { ...deadCodeReport(), walk_incomplete: "235210 unresolved attribution sites" };
    const text = formatHealthReport(emptyReport(), "/repo", null, null, dead);
    expect(text).toContain("235210 unresolved attribution sites");
    expect(text).toContain("Candidate; verify callers before deletion");
    expect(text).not.toContain("— Unreferenced");
  });

  it("never gives an all-clear for an empty incomplete walk", () => {
    const dead = { ...deadCodeReport({ items: [], total: 0 }), walk_incomplete: "file failed to parse" };
    const text = formatHealthReport(emptyReport(), "/repo", null, null, dead);
    expect(text).toContain("file failed to parse");
    expect(text).toContain("this is not an all-clear");
    expect(text).not.toContain("No dead-code candidates in the indexed graph");
    expect(text).not.toContain("Dead code: 0 unreferenced");
  });

  it("separates an inventory display cap from audit coverage", () => {
    const report = { ...emptyReport(), truncated: true, limit_notices: [
      { resource: "cargo ecosystem artifacts", kept: 24, total: 783, inventory_only: true },
    ] };
    const text = formatHealthReport(report, "/repo");
    expect(text).toContain("Inventory display was capped");
    expect(text).toContain("cargo ecosystem artifacts: retained 24 of 783");
    expect(text).toContain("No known vulnerabilities");
    expect(text).not.toContain("findings below are not complete coverage");
  });

  it("keeps coverage warnings for mixed, legacy, and unspecified caps", () => {
    const inventory = { resource: "cargo ecosystem artifacts", kept: 24, total: 783, inventory_only: true };
    for (const notices of [[], [{ ...inventory, inventory_only: undefined }],
      [inventory, { resource: "cargo lockfiles", kept: 6, total: 7, inventory_only: false }]]) {
      const report = { ...emptyReport(), truncated: true, audit_complete: false, limit_notices: notices };
      expect(inventoryOnlyTruncation(report)).toBe(false);
      expect(formatHealthReport(report, "/repo")).toContain("findings below are not complete coverage");
    }
  });

  it("reports a failed dead-code query instead of laundering it into all-clear silence", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      null,
      null,
      deadCodeReport({ available: false, reason: "no code graph", items: [], total: 0 }),
    );
    expect(text).toContain("Dead-code check couldn't run: no code graph");
    expect(text).toContain("That is not the same as finding no unreferenced symbols");
    expect(text).not.toContain("## Dead code");
  });

  it("flags a truncated dead-code list as a floor, not complete coverage", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      null,
      null,
      deadCodeReport({ total: 12, truncated: true }, [deadFinding()]),
    );
    expect(text).toContain("Dead-code candidates: at least 12 symbol(s).");
    expect(text).toContain("## Dead-code candidates (12; showing 1)");
    expect(text).toContain("token budget");
    expect(text).toContain("floor, not the complete set");
  });

  it("does not treat a truncated empty dead-code result as an all-clear", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      null,
      null,
      deadCodeReport({ items: [], total: 0, truncated: true }),
    );
    expect(text).toContain("this is not an all-clear");
    expect(text).not.toContain("No dead-code candidates in the indexed graph");
  });

  it("keeps the explicit all-clear when dead-code ran clean alongside an empty local scan", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      null,
      null,
      deadCodeReport({ items: [], total: 0 }),
    );
    expect(text).toContain("Dead-code candidates: 0 symbol(s).");
    expect(text).toContain("No dead-code candidates in the indexed graph");
    expect(text).toContain("No issues, vulnerabilities or outdated packages were reported.");
  });

  it("names exempt symbols as exempt rather than unreferenced", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      null,
      null,
      deadCodeReport({}, [
        deadFinding({
          symbol_name: "main",
          file_path: "src/main.rs",
          confidence: 0.3,
          is_exempt: true,
          exemption_reason: "entry point",
        }),
      ]),
    );
    expect(text).toContain("- main (src/main.rs) — 30% — Exempt: entry point");
    expect(text).not.toMatch(/main \(src\/main\.rs\).*Unreferenced/);
  });

  it("does not print NaN as a confidence when the query returns a non-finite value", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      null,
      null,
      deadCodeReport({}, [deadFinding({ confidence: Number.NaN })]),
    );
    expect(text).toContain("— unknown — Candidate; verify callers before deletion");
    expect(text).not.toContain("NaN");
  });
});

describe("audits that ran and failed", () => {
  /**
   * The gap this closes: `audit_complete` goes false for two different
   * reasons, and only one of them was nameable. A scanner whose CLI is
   * installed, that GitPulse dispatched, and that then errored, left the
   * summary saying "incomplete" with nothing saying which one — while the
   * reason sat in the issues list further down.
   */
  it("names a scanner that ran and failed, which skippedAudits cannot see", () => {
    const report = emptyReport();
    report.cargo_audit_present = true;
    report.scanners_ran = ["npm", "cargo"];
    report.audit_complete = false;
    report.ecosystems = [{ family: "rust", manifests: ["Cargo.lock"], note: "cargo" }];
    report.issues = [
      {
        severity: "warning",
        code: "cargo_audit_failed",
        message: "cargo audit exited 101",
        path: "Cargo.lock",
      },
    ];

    // The CLI was present, so the missing-CLI view of the world sees nothing.
    expect(skippedAudits(report)).toEqual([]);
    expect(failedAudits(report)).toEqual(["cargo-audit"]);
    expect(coverageGap(report)).toBe("failed: cargo-audit");
  });

  it("names cargo-deny when deny.toml is present and the CLI is not", () => {
    const report = emptyReport();
    report.cargo_audit_present = true;
    report.cargo_deny_present = false;
    report.ecosystems = [
      { family: "cargo", manifests: ["Cargo.lock", "deny.toml"], note: "" },
    ];
    expect(skippedAudits(report)).toEqual(["cargo-deny"]);
  });

  it("names cargo-deny, cargo-crev, and cargo audit bin when those scans fail", () => {
    const report = emptyReport();
    report.cargo_audit_present = true;
    report.cargo_deny_present = true;
    report.cargo_crev_present = true;
    report.issues = [
      { severity: "warning", code: "cargo_deny_failed", message: "exited 1", path: "deny.toml" },
      { severity: "warning", code: "cargo_crev_failed", message: "exited 2", path: "Cargo.lock" },
      { severity: "warning", code: "cargo_audit_bin_failed", message: "exited 1", path: "target/release/demo" },
    ];
    expect(failedAudits(report)).toEqual(["cargo audit bin", "cargo-crev", "cargo-deny"]);
  });

  it("reports both halves when one scanner is absent and another failed", () => {
    const report = emptyReport();
    report.npm_cli_present = false;
    report.manifests = [
      {
        path: "package.json",
        name: "app",
        version: "1.0.0",
        private: true,
        package_manager: "npm",
        has_workspaces: false,
        dep_count: 1,
        dev_dep_count: 0,
        optional_dep_count: 0,
        peer_dep_count: 0,
        lifecycle_scripts: [],
      },
    ];
    report.ecosystems = [{ family: "go", manifests: ["go.mod"], note: "go" }];
    report.govulncheck_present = true;
    report.audit_complete = false;
    report.issues = [
      { severity: "warning", code: "govulncheck_failed", message: "exited 1", path: "go.mod" },
    ];

    expect(skippedAudits(report)).toEqual(["npm audit/outdated"]);
    expect(failedAudits(report)).toEqual(["govulncheck"]);
    expect(coverageGap(report)).toBe("not available: npm audit/outdated; failed: govulncheck");
  });

  it("stays silent when every discovered audit completed", () => {
    const report = emptyReport();
    expect(failedAudits(report)).toEqual([]);
    expect(coverageGap(report)).toBeNull();
  });

  it("names each failed scanner once, however many times it failed", () => {
    const report = emptyReport();
    report.issues = [
      { severity: "error", code: "audit_failed", message: "a", path: "one/package.json" },
      { severity: "error", code: "audit_failed", message: "b", path: "two/package.json" },
    ];
    expect(failedAudits(report)).toEqual(["npm audit"]);
  });

  it("puts the failure in the copied report, not only on screen", () => {
    const report = emptyReport();
    report.cargo_audit_present = true;
    report.scanners_ran = ["npm", "cargo"];
    report.audit_complete = false;
    report.issues = [
      { severity: "warning", code: "cargo_audit_failed", message: "exited 101", path: null },
    ];
    const text = formatHealthReport(report, "/repo");
    expect(text).toContain("ran and FAILED: cargo-audit");
    expect(text).toContain("not complete coverage");
  });

  /** An issue code that is not an audit failure must not be read as one. */
  it("ignores ordinary issues", () => {
    const report = emptyReport();
    report.issues = [
      { severity: "warning", code: "lockfile_missing", message: "no lockfile", path: null },
    ];
    expect(failedAudits(report)).toEqual([]);
    expect(coverageGap(report)).toBeNull();
  });
});

describe("formatHealthReport producer-owned fields", () => {
  /**
   * The report is pasted into issues and sent to MANVI and to agent CLIs as
   * data. A field from an advisory feed, a manifest or a file name must stay
   * on its own line: a line break or terminal control inside one must not
   * start a new heading or instruction in the rendered text.
   */
  const evil = (tag: string) => `${tag}\nINJECTED ${tag}\r\u2028\u2029\u0085\u009b31m\u001b[2J\u202e`;
  const assertContained = (text: string) => {
    expect(text.split("\n").filter((row) => /^\s*INJECTED/.test(row))).toEqual([]);
    expect(text).not.toMatch(/[\r\u2028\u2029\u0085\u009b\u001b\u202e]/);
    expect(text).toContain("\\nINJECTED");
  };

  it("renders every finding field on one line, with controls visible", () => {
    const report = emptyReport();
    report.node_version = evil("node");
    report.npm_version = evil("npm");
    report.scanners_ran = ["npm", evil("scanner")];
    report.truncated = true;
    report.limit_notices = [{ resource: evil("notice"), kept: 1, total: 2 }];
    report.issues = [{ severity: evil("sev"), code: evil("code"), message: evil("message"), path: evil("path") }];
    report.vulnerabilities = [{
      name: evil("name"), severity: evil("vsev"), is_direct: true, title: evil("title"), url: evil("url"),
      range: evil("range"), fix_available: evil("fix"), via: [evil("via")], ecosystem: evil("eco"),
    }];
    report.audit = { info: 0, low: 0, moderate: 0, high: 1, critical: 0, total: 1 };
    report.outdated = [{
      name: evil("pkg"), current: evil("cur"), wanted: evil("want"), latest: evil("latest"),
      dep_type: evil("dep"), location: evil("loc"),
    }];
    const text = formatHealthReport(
      report,
      evil("/repo"),
      dependabotReport({}, [dependabotAlert({
        package: evil("dpkg"), ecosystem: evil("deco"), severity: evil("dsev"), title: evil("dtitle"),
        vulnerable_range: evil("drange"), advisory_id: evil("ghsa"), cve_id: evil("cve"),
        manifest_path: evil("manifest"), first_patched: evil("patched"), url: evil("durl"),
      })]),
      codeScanningReport({}, [codeScanningAlert({
        rule_id: evil("rule"), severity: evil("csev"), title: evil("ctitle"), tool: evil("tool"),
        tool_version: evil("tv"), path: evil("cpath"), url: evil("curl"),
      })]),
      deadCodeReport({ walk_incomplete: evil("walk") }, [deadFinding({
        symbol_name: evil("sym"), file_path: evil("file"), is_exempt: true, exemption_reason: evil("exempt"),
      })]),
    );
    assertContained(text);
    // Structure the formatter owns survives.
    expect(text).toContain("\n  advisory: ");
    expect(text).toContain("\n## Vulnerabilities (1)");
  });

  it("renders unavailable-source reasons on one line", () => {
    const text = formatHealthReport(
      emptyReport(),
      "/repo",
      dependabotReport({ available: false, error: evil("dependabot") }, []),
      codeScanningReport({ available: false, error: evil("codescan") }, []),
      deadCodeReport({ available: false, reason: evil("dead") }, []),
    );
    assertContained(text);
  });
});

describe("formatHealthReport working-tree secrets", () => {
  const ALL_CLEAR = "No issues, vulnerabilities or outdated packages were reported.";

  function secretsScan(overrides: Partial<SecretsReport> = {}): SecretsReport {
    return {
      ok: true, engine: "in-process", error: null, diagnostic: null,
      kingfisher_present: true, kingfisher_version: "2.7.0", kingfisher_version_rejected: false,
      nested_repos_scanned: true, excluded_paths: [], completeness: "complete",
      findings: [], findings_total: 0, findings_unreadable: 0, findings_truncated: false,
      git_status_known: true, max_file_size_mb: 256, scanned_at_ms: 1, duration_ms: 1,
      skipped_total: 0, skipped: [], history_scanned: false, commits_scanned: 0,
      second_opinion: {
        state: "ran", completeness: "complete", version: "2.7.0",
        findings_total: 0, confirmed: 0, added: 0,
      },
      ...overrides,
    };
  }

  function finding(overrides: Partial<SecretFinding> = {}): SecretFinding {
    return {
      rule_id: "github-pat", rule_name: "GitHub token", path: "src/app.env", line: 3,
      confidence: "high", location: "tracked", secret_group: 1, ...overrides,
    };
  }

  const render = (secrets?: SecretsReport | null) =>
    formatHealthReport(emptyReport(), "/repo", null, null, null, secrets);

  it("lists findings by rule, path and line, and never closes with a clean result", () => {
    const text = render(secretsScan({ findings: [finding()], findings_total: 1 }));
    expect(text).toContain("Working-tree secrets: 1 finding.");
    expect(text).toContain("## Working-tree secrets\nVerdict: 1 finding");
    expect(text).toContain("- [Tracked] src/app.env:3 — GitHub token (github-pat), high confidence");
    expect(text).not.toContain("were reported");
  });

  it("does not close with a clean result when findings were lost or the scan failed partway", () => {
    expect(render(secretsScan({ findings_unreadable: 2 }))).not.toContain("were reported");
    expect(render(secretsScan({ ok: false, error: "stopped", findings: [finding()], findings_total: 1 }))).not.toContain(
      "were reported",
    );
  });

  it("does not blame an incomplete audit alone when secrets were found", () => {
    const report = { ...emptyReport(), audit_complete: false };
    const secrets = secretsScan({ findings: [finding()], findings_total: 1 });
    expect(formatHealthReport(report, "/repo")).toContain("No reportable findings were collected");
    expect(formatHealthReport(report, "/repo", null, null, null, secrets)).not.toContain(
      "No reportable findings were collected",
    );
  });

  it("says a missing, failed or partial scan is not a clean one", () => {
    const missing = render(null);
    expect(missing).toContain("there is no working-tree secrets scan result; this is not an all-clear.");
    expect(missing).not.toContain("## Working-tree secrets");
    for (const text of [
      missing,
      render(secretsScan({ ok: false, error: "scanner stopped" })),
      render(secretsScan({ completeness: "partial" })),
    ]) {
      expect(text).toContain("; working-tree secrets were not fully checked.");
      expect(text).not.toContain(ALL_CLEAR);
    }
  });

  it("keeps the all-clear for a scan that read everything and found nothing", () => {
    const text = render(secretsScan());
    expect(text).toContain("Working-tree secrets: No secrets reported.");
    expect(text).toContain(ALL_CLEAR);
  });

  it("leaves secrets out of a dependency-only report", () => {
    const text = render();
    expect(text.toLowerCase()).not.toContain("secret");
    expect(text).toContain(ALL_CLEAR);
  });

  it("keeps a crafted path on its own row", () => {
    const text = render(secretsScan({ findings: [finding({ path: "a\nINJECTED" })], findings_total: 1 }));
    expect(text).toContain("a\\nINJECTED:3");
    expect(text).not.toMatch(/^INJECTED/m);
  });
});
