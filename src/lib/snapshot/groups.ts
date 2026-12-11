import type { RiskFlag, SecretScan, Severity } from "./types";

/** Most severe first: the order the review reads in. */
export const SEVERITY_ORDER: readonly Severity[] = ["critical", "high", "medium", "low"];

export interface SeverityGroup {
  severity: Severity;
  flags: RiskFlag[];
}

/**
 * The risk list as one group per severity that has any flag, most severe first.
 * A severity with no flags has no group: an empty heading reads as a verdict.
 */
export function groupBySeverity(flags: readonly RiskFlag[]): SeverityGroup[] {
  return SEVERITY_ORDER.map((severity) => ({
    severity,
    flags: flags.filter((flag) => flag.severity === severity),
  })).filter((group) => group.flags.length > 0);
}

/**
 * What the secret scan says, in words that keep a scan that did not run (or did
 * not finish) from reading as a clean one.
 */
export function secretsHeadline(scan: SecretScan): { tone: "clean" | "found" | "unverified"; text: string } {
  switch (scan.status) {
    case "scanned":
      return scan.findings.length === 0
        ? { tone: "clean", text: "No credentials found in the added lines." }
        : { tone: "found", text: `${scan.findings.length} possible credential(s) in the added lines.` };
    case "partial":
      return {
        tone: scan.findings.length > 0 ? "found" : "unverified",
        text: `Only part of the change was scanned (${scan.reason}). ${scan.findings.length} possible credential(s) found so far.`,
      };
    case "not_scanned":
      return { tone: "unverified", text: `Not scanned for secrets: ${scan.reason}.` };
  }
}

export function shortOid(oid: string): string {
  return oid.slice(0, 12);
}
