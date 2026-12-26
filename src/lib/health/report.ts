// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { formatAuditCounts, formatAuditCoverage } from "./format";
import { cappedSuffix, observedTotal as observedScanTotal } from "../scan/limits";
import { formatSecretsScanSnapshot } from "../secrets/agentPrompt";
import { verdict as secretsVerdict } from "../secrets/summary";
import type { SecretsReport } from "../secrets/types";
import { safeText } from "../terminal/agentPromptText";
import type {
  CodeScanningReport,
  DeadCodeFinding,
  DeadCodeReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";

function line(items: (string | undefined | null)[]): string {
  return items.filter((item) => item !== undefined && item !== null && item !== "").join(" · ");
}

function deadCodeItems(deadCode: DeadCodeReport): DeadCodeFinding[] {
  return Array.isArray(deadCode.items) ? deadCode.items : [];
}

function deadCodeObservedTotal(deadCode: DeadCodeReport, shown: number): number {
  const total =
    typeof deadCode.total === "number" && Number.isFinite(deadCode.total)
      ? Math.max(0, Math.trunc(deadCode.total))
      : 0;
  return Math.max(total, shown);
}

function formatDeadCodeConfidence(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "unknown";
  return `${(value * 100).toFixed(0)}%`;
}

export function formatDeadCodeStatus(item: DeadCodeFinding): string {
  if (!item.is_exempt) return "Candidate; verify callers before deletion";
  return item.exemption_reason ? `Exempt: ${item.exemption_reason}` : "Exempt";
}

/** Fail closed for legacy or unspecified cap provenance. */
export function inventoryOnlyTruncation(report: DepsHealthReport): boolean {
  const notices = report.limit_notices ?? [];
  return report.truncated && notices.length > 0
    && notices.every((notice) => notice.inventory_only === true);
}

/**
 * How many of a bounded collection the scan actually observed, as opposed to
 * how many survived the cap. Canonical owner for both the text report and the
 * Health view, which previously each re-derived it and could disagree.
 *
 * Thin adapter over the shared reader in `scan/limits`; the coverage report
 * asks the same question of its own notices.
 */
export function observedTotal(
  report: DepsHealthReport,
  resource: string,
  retained: number,
): number {
  return observedScanTotal(report, resource, retained);
}

/**
 * Audits whose artifacts exist but whose CLI was unavailable — a check that
 * could not run must never read as one that ran clean.
 *
 * Gated on each scanner's actual artifact (mirroring the Rust enrichers), not
 * just the ecosystem hint: a lone `.rs` file hints "cargo" without giving
 * cargo-audit anything to scan.
 */
export function skippedAudits(report: DepsHealthReport): string[] {
  const files = report.ecosystems.flatMap((eco) => eco.manifests);
  const base = (p: string) => p.slice(p.lastIndexOf("/") + 1);
  const has = (name: string) => files.some((f) => base(f) === name);
  const skipped: string[] = [];
  const lock = (name: string) => report.manifests.some((manifest) => manifest.lockfile === name);
  const bunLock = lock("bun.lock") || lock("bun.lockb");
  const npmLock = lock("package-lock.json") || lock("npm-shrinkwrap.json");
  if (!report.npm_cli_present && report.manifests.length > 0) {
    // A Bun lockfile is audited with bun. npm is only the outdated check then.
    skipped.push(bunLock && !npmLock ? "npm outdated" : "npm audit/outdated");
  }
  if (bunLock && report.bun_cli_present === false) skipped.push("bun audit");
  if (!report.cargo_audit_present && has("Cargo.lock")) skipped.push("cargo-audit");
  if (!report.cargo_deny_present && has("deny.toml")) skipped.push("cargo-deny");
  if (
    !report.pip_audit_present &&
    files.some((f) => {
      const b = base(f);
      return (b.startsWith("requirements") && b.endsWith(".txt")) || b === "constraints.txt";
    })
  ) {
    skipped.push("pip-audit");
  }
  if (!report.govulncheck_present && has("go.mod")) skipped.push("govulncheck");
  if (!report.composer_present && has("composer.lock")) skipped.push("composer audit");
  if (!report.bundler_audit_present && has("Gemfile.lock")) skipped.push("bundler-audit");
  return skipped;
}

/**
 * Issue codes the backend writes when an audit it dispatched then failed,
 * mapped to the name a reader would recognise.
 *
 * These are the same codes `audit_is_complete` treats as disqualifying in
 * `analyzer/deps.rs`, and `scripts/health-failure-codes-contract.test.ts`
 * asserts the two lists stay identical — otherwise a scanner could start
 * failing in a way that clears `audit_complete` while this map stays silent
 * about which one it was.
 */
export const AUDIT_FAILURE_LABELS: Readonly<Record<string, string>> = Object.freeze({
  audit_cwd: "audit path validation",
  audit_failed: "npm audit",
  bun_audit_failed: "bun audit",
  js_lockfile_unaudited: "JavaScript lockfile",
  cargo_audit_failed: "cargo-audit",
  cargo_deny_failed: "cargo-deny",
  cargo_crev_failed: "cargo-crev",
  cargo_audit_bin_failed: "cargo audit bin",
  cargo_auditable_unreadable: "cargo-auditable binary read",
  cargo_auditable_oversized: "cargo-auditable binary size limit",
  pip_audit_failed: "pip-audit",
  govulncheck_failed: "govulncheck",
  composer_audit_failed: "composer audit",
  bundler_audit_failed: "bundler-audit",
});

/**
 * Audits that ran and failed — as opposed to [`skippedAudits`], which covers
 * only audits that never started because their CLI was not available (missing, or it did not answer its version probe).
 *
 * Between them these are the two reasons `audit_complete` goes false with a
 * scan that otherwise looks finished, and until now the UI could name only
 * the first. A scanner that was installed, dispatched and then errored left
 * "Local audit incomplete" on screen with nothing saying which one or why,
 * while the reason sat in the issues list further down the page.
 *
 * Derived from the issues actually returned, so a capped scan may name fewer
 * failures than occurred. That is not a silent undercount: capping sets
 * `truncated` with a coverage-affecting notice, which forces `audit_complete` false and puts the cap notice on
 * screen ahead of this.
 */
export function failedAudits(report: DepsHealthReport): string[] {
  const named = new Set<string>();
  for (const issue of report.issues) {
    const label = AUDIT_FAILURE_LABELS[issue.code];
    if (label) named.add(label);
  }
  return [...named].sort();
}

/**
 * Every reason local audit coverage is incomplete, in one sentence, or null
 * when there is nothing to explain.
 *
 * Canonical owner for the Health view's one-line phrasing, so its header and
 * body cannot disagree about the same scan. The text report states the two
 * halves on separate lines instead — it has the room, and a reader pasting it
 * into an issue acts differently on "never ran" than on "ran and failed" —
 * but both sides read the same two functions, so neither can omit a reason
 * the other names.
 */
export function coverageGap(report: DepsHealthReport): string | null {
  const skipped = skippedAudits(report);
  const failed = failedAudits(report);
  const clauses: string[] = [];
  if (skipped.length > 0) clauses.push(`not available: ${skipped.join(", ")}`);
  if (failed.length > 0) clauses.push(`failed: ${failed.join(", ")}`);
  if (clauses.length === 0) return null;
  return clauses.join("; ");
}

/**
 * Renders the health report as plain markdown-ish text that survives a paste
 * into an issue, an agent prompt or a notes file: every finding keeps its
 * severity, fix version and advisory link, capped scans say so, and the
 * dead-code table the Health view shows is included rather than dropped.
 * Every producer-owned field goes through `safeText`, so a line break or
 * terminal control inside an advisory title or a path cannot start a new
 * line of the report.
 *
 * `secrets` is the working-tree secrets scan, listed by rule, path and line
 * (the scan never carries a value). `null` says there is no result to report;
 * leaving it out keeps the report to dependencies, for the dependency task's
 * prompt.
 */
export function formatHealthReport(
  report: DepsHealthReport,
  repoPath?: string | null,
  dependabot?: DependabotReport | null,
  codeScanning?: CodeScanningReport | null,
  deadCode?: DeadCodeReport | null,
  secrets?: SecretsReport | null,
): string {
  const out: string[] = [];
  out.push("# Dependency health report");
  if (repoPath) out.push(`Repository: ${safeText(repoPath)}`);

  const scannerLabels: Record<string, string> = {
    npm: "npm audit",
    bun: "bun audit",
    cargo: "cargo-audit",
    "pip-audit": "pip-audit",
    govulncheck: "govulncheck",
    composer: "composer-audit",
    "bundler-audit": "bundler-audit",
  };
  const localScanners = (report.scanners_ran ?? []).map(
    (scanner) => scannerLabels[scanner] ?? safeText(scanner),
  );
  const scanners = [
    ...localScanners,
    dependabot?.available ? "github-dependabot" : null,
    codeScanning?.available ? "github-code-scanning" : null,
  ].filter(Boolean);
  out.push(
    line([
      report.node_version ? `node ${safeText(report.node_version)}` : undefined,
      report.npm_version ? `npm ${safeText(report.npm_version)}` : undefined,
      scanners.length ? `scanners: ${scanners.join(", ")}` : "no audit scanner available",
      dependabot && !dependabot.available && dependabot.error
        ? `dependabot unavailable (${safeText(dependabot.error)})`
        : undefined,
      codeScanning && !codeScanning.available && codeScanning.error
        ? `code scanning unavailable (${safeText(codeScanning.error)})`
        : undefined,
    ]),
  );
  const skipped = skippedAudits(report);
  const auditsRan = (report.scanners_ran ?? []).length > 0;
  const auditComplete = report.audit_complete === true;
  const outdatedTotal = observedTotal(report, "outdated npm packages", report.outdated.length);
  const auditSummary = auditsRan || auditComplete
    ? formatAuditCounts(report.audit, { complete: auditComplete, ran: auditsRan })
    : `audit did not run${skipped.length > 0 ? ` (CLI not available: ${skipped.join(", ")})` : ""}`;
  out.push(`Audit summary: ${auditSummary}; ${outdatedTotal} outdated npm package(s).`);
  const coverageLine = formatAuditCoverage(report.audit_coverage);
  if (coverageLine) out.push(`Audit coverage: ${coverageLine}.`);
  if (skipped.length > 0) {
    out.push(
      `NOTE: checks that did NOT run (CLI not available): ${skipped.join(", ")}. The counts above are not complete coverage.`,
    );
  }
  // A scanner that was installed, dispatched and then errored is the other
  // way coverage goes short, and the report named only the first. Its own
  // line rather than a clause on the one above: "did not run" and "ran and
  // failed" are different facts and a reader acts on them differently.
  const failed = failedAudits(report);
  if (failed.length > 0) {
    out.push(
      `NOTE: checks that ran and FAILED: ${failed.join(", ")}. The counts above are not complete coverage.`,
    );
  }
  if (dependabot?.available) {
    out.push(
      `GitHub Dependabot: ${dependabot.truncated ? "at least " : ""}${dependabot.alerts.length} open alert(s).`,
    );
  }
  if (codeScanning?.available) {
    out.push(
      `GitHub Code Scanning: ${codeScanning.truncated ? "at least " : ""}${codeScanning.alerts.length} open alert(s).`,
    );
  }
  for (const [label, github] of [
    ["Dependabot", dependabot],
    ["Code Scanning", codeScanning],
  ] as const) {
    const missing = github?.available ? (github.partial_tiers ?? []).map(safeText) : [];
    if (missing.length > 0) {
      out.push(
        `NOTE: GitHub ${label} couldn't read the ${missing.join(", ")} severity; its alerts below are incomplete, not all-clear.`,
      );
    }
  }
  const secretsRead = secrets ? secretsVerdict(secrets) : null;
  if (secretsRead) {
    out.push(`Working-tree secrets: ${safeText(secretsRead.title)}.`);
  } else if (secrets === null) {
    out.push("NOTE: there is no working-tree secrets scan result; this is not an all-clear.");
  }
  const deadItems = deadCode ? deadCodeItems(deadCode) : [];
  const deadTotal = deadCode ? deadCodeObservedTotal(deadCode, deadItems.length) : 0;
  const incompleteWalk = deadCode?.available ? deadCode.walk_incomplete?.trim() : null;
  if (deadCode && !deadCode.available) {
    out.push(
      `Dead-code check couldn't run${deadCode.reason ? `: ${safeText(deadCode.reason)}` : ""}. That is not the same as finding no unreferenced symbols.`,
    );
  } else if (deadCode?.available && deadItems.length === 0 && deadCode.truncated) {
    out.push(
      "The dead-symbol query stopped at its token budget before returning anything; this is not an all-clear.",
    );
  } else if (deadCode?.available && deadItems.length === 0 && !incompleteWalk) {
    out.push("Dead-code candidates: 0 symbol(s).");
  } else if (deadCode?.available) {
    out.push(
      `Dead-code candidates: ${deadCode.truncated ? "at least " : ""}${deadTotal} symbol(s).`,
    );
  }
  if (incompleteWalk) {
    out.push(`NOTE: dead-code analysis is incomplete: ${safeText(incompleteWalk)}. Missing callers can produce false positives; this is not an all-clear.`);
  }
  if (inventoryOnlyTruncation(report)) {
    out.push("NOTE: Inventory display was capped; audit target coverage is reported separately above.");
  }
  if ((report.truncated && !inventoryOnlyTruncation(report)) || dependabot?.truncated || codeScanning?.truncated) {
    out.push("NOTE: the scan was capped; findings below are not complete coverage.");
  }
  for (const notice of report.limit_notices ?? []) {
    out.push(`- ${safeText(notice.resource)}: retained ${notice.kept} of ${notice.total}`);
  }

  if (report.issues.length > 0) {
    const issueTotal = observedTotal(report, "health issues", report.issues.length);
    out.push("", `## Issues (${issueTotal}${cappedSuffix(issueTotal, report.issues.length)})`);
    for (const issue of report.issues) {
      out.push(
        `- [${safeText(issue.severity)}] ${safeText(issue.code)}${issue.path ? ` (${safeText(issue.path)})` : ""}: ${safeText(issue.message)}`,
      );
    }
  }

  if (report.vulnerabilities.length > 0) {
    out.push("", `## Vulnerabilities (${report.audit.total}${cappedSuffix(report.audit.total, report.vulnerabilities.length)})`);
    for (const vuln of report.vulnerabilities) {
      out.push(
        `- [${safeText(vuln.severity)}] ${safeText(vuln.ecosystem)}/${safeText(vuln.name)}${vuln.range ? ` ${safeText(vuln.range)}` : ""} — ${safeText(vuln.title)}`,
      );
      out.push(
        `  direct: ${vuln.is_direct ? "yes" : "no"} · fix available: ${safeText(vuln.fix_available) || "none reported"}${
          vuln.via.length ? ` · via: ${vuln.via.map(safeText).join(", ")}` : ""
        }${vuln.url ? `\n  advisory: ${safeText(vuln.url)}` : ""}`,
      );
    }
  }

  if (dependabot?.available && dependabot.alerts.length > 0) {
    out.push("", `## GitHub Dependabot alerts (${dependabot.truncated ? "at least " : ""}${dependabot.alerts.length})`);
    for (const alert of dependabot.alerts) {
      const ids = [alert.advisory_id, alert.cve_id].filter(Boolean).map(safeText).join(", ");
      out.push(
        `- [${safeText(alert.severity)}] ${safeText(alert.ecosystem)}/${safeText(alert.package)}${alert.vulnerable_range ? ` ${safeText(alert.vulnerable_range)}` : ""} — ${safeText(alert.title)}`,
      );
      out.push(
        line([
          ids ? `ids: ${ids}` : undefined,
          alert.manifest_path ? `manifest: ${safeText(alert.manifest_path)}` : undefined,
          alert.first_patched
            ? `fix available: ${safeText(alert.first_patched)}`
            : "fix available: none reported",
          alert.url ? `alert: ${safeText(alert.url)}` : undefined,
        ]),
      );
    }
  }

  if (codeScanning?.available && codeScanning.alerts.length > 0) {
    out.push(
      "",
      `## GitHub Code Scanning alerts (${codeScanning.truncated ? "at least " : ""}${codeScanning.alerts.length})`,
    );
    for (const alert of codeScanning.alerts) {
      const rule = safeText(alert.rule_id || alert.rule_name || "rule");
      const location =
        alert.path && alert.start_line > 0
          ? `${safeText(alert.path)}:${alert.start_line}`
          : safeText(alert.path);
      const tool = alert.tool
        ? `${safeText(alert.tool)}${alert.tool_version ? ` ${safeText(alert.tool_version)}` : ""}`
        : undefined;
      out.push(`- [${safeText(alert.severity)}] ${rule} — ${safeText(alert.title)}`);
      out.push(
        line([
          tool ? `tool: ${tool}` : undefined,
          location ? `at: ${location}` : undefined,
          alert.url ? `alert: ${safeText(alert.url)}` : undefined,
        ]),
      );
    }
  }

  if (report.outdated.length > 0) {
    out.push("", `## Outdated npm packages (${outdatedTotal}${cappedSuffix(outdatedTotal, report.outdated.length)})`);
    for (const pkg of report.outdated) {
      out.push(
        `- ${safeText(pkg.name)}: ${safeText(pkg.current)} -> ${safeText(pkg.latest)} (wanted ${safeText(pkg.wanted)}, ${safeText(pkg.dep_type) || "dep"})${
          pkg.location ? ` @ ${safeText(pkg.location)}` : ""
        }`,
      );
    }
  }

  if (deadCode?.available && deadItems.length === 0 && !deadCode.truncated && !incompleteWalk) {
    out.push("", "No dead-code candidates in the indexed graph.");
  } else if (deadCode?.available && deadItems.length > 0) {
    if (deadCode.truncated) {
      out.push(
        "",
        "NOTE: the dead-symbol query stopped at its token budget, so this list is a floor, not the complete set.",
      );
    }
    out.push(
      "",
      `## Dead-code candidates (${deadTotal}${cappedSuffix(deadTotal, deadItems.length)})`,
    );
    for (const item of deadItems) {
      if (!item || typeof item !== "object") continue;
      const name = safeText(item.symbol_name || "(unnamed)");
      const file = item.file_path ? ` (${safeText(item.file_path)})` : "";
      out.push(
        `- ${name}${file} — ${formatDeadCodeConfidence(item.confidence)} — ${safeText(formatDeadCodeStatus(item))}`,
      );
    }
  }

  if (secrets) {
    out.push("", "## Working-tree secrets", formatSecretsScanSnapshot(secrets));
  }

  const nothingReported =
    report.issues.length === 0 &&
    report.vulnerabilities.length === 0 &&
    report.outdated.length === 0 &&
    (!dependabot?.available || dependabot.alerts.length === 0) &&
    (!codeScanning?.available || codeScanning.alerts.length === 0) &&
    deadItems.length === 0 &&
    secretsRead?.tone !== "danger";
  if (nothingReported && skipped.length === 0 && auditComplete) {
    // A secrets scan that is missing, failed or partial found nothing, which
    // is not the same as there being nothing: the closing line says so.
    const secretsUnsettled = secrets === null || secretsRead?.tone === "warn";
    out.push(
      "",
      `No issues, vulnerabilities or outdated packages were reported${
        secretsUnsettled ? "; working-tree secrets were not fully checked" : ""
      }.`,
    );
  } else if (nothingReported && !auditComplete) {
    out.push("", "No reportable findings were collected; local audit coverage is incomplete.");
  }

  return out.join("\n");
}
