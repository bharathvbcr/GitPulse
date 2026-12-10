/**
 * The Health view's at-a-glance verdict.
 *
 * The panel used to have none. A reader landed on a scroll that opened with a
 * paragraph about GitHub CLI permissions, then an inventory of package
 * manifests, and only then the one high-severity vulnerability — roughly a
 * thousand pixels down. The header tried to compensate by cramming five
 * `truncate` spans into one flex row, which is why it rendered as
 * "58 outd… · Dependabot 0 … · Code scanning unav…": the summary was
 * unreadable at exactly the moment it mattered.
 *
 * This is the single owner of that verdict. The header chip, the summary card
 * and the jump chips all read it, so the three cannot disagree about the same
 * scan — the failure mode that produced two different truncation stories in
 * the old header and body.
 *
 * ## The honesty invariant
 *
 * A check that could not run must never look like one that ran and passed.
 * That is mechanical here rather than a matter of wording:
 *
 *  - `unknown` is its own tone, ranked above `clear` and above `note`, so a
 *    facet nobody could establish can never be summed away into an all-clear.
 *  - `clearClaimable` is true only when *every* facet is `clear`. A caller
 *    that wants to render a green all-clear has exactly one boolean to read,
 *    and it is false the moment anything is unestablished.
 *  - Every non-clear facet carries a `caveat` naming *why*, drawn from the
 *    scanner's own reported reason. Nothing here invents a cause it was not
 *    told; an unavailable report with no reason says "reason not reported".
 */

import { formatAuditCounts, formatAuditCoverage, normalizeSeverity } from "./format";
import { coverageGap, inventoryOnlyTruncation, observedTotal } from "./report";
import {
  pausedTrees,
  reliefEnding,
  reliefHeadline,
  reliefSummary,
  type ReliefOutcome,
} from "./hostRelief";
import {
  LEDGER_UNRECONCILED_TEXT,
  reopenableOffers,
  topLevelOffers,
  type SessionLedgerOffer,
} from "../terminal/sessionLedger";
import type { TerminalIncident } from "../terminal/incident";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import type { ManviStewardStatus } from "../steward/types";
import type {
  CodeScanningReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";
import type { CodeintelStatus } from "../codeintel/types";
import { verdict as secretsVerdict } from "../secrets/summary";
import type { SecretsReport } from "../secrets/types";

/**
 * How a facet reads, worst last.
 *
 * `note` is deliberately between `clear` and `unknown`: 58 outdated packages
 * is real information and must not render as an all-clear, but it is less
 * urgent than a scanner whose result nobody has.
 */
export type HealthTone = "clear" | "note" | "unknown" | "warn" | "critical";

const TONE_RANK: Readonly<Record<HealthTone, number>> = Object.freeze({
  clear: 0,
  note: 1,
  unknown: 2,
  warn: 3,
  critical: 4,
});

/** Worst tone in a set; `clear` only when every input was clear. */
export function worstTone(tones: Iterable<HealthTone>): HealthTone {
  let worst: HealthTone = "clear";
  for (const tone of tones) {
    if (TONE_RANK[tone] > TONE_RANK[worst]) worst = tone;
  }
  return worst;
}

/**
 * One line of the verdict, and one jump target.
 *
 * `id` is a section id from `HEALTH_SECTIONS`, so a facet chip can scroll to
 * the section it summarises and the two lists cannot drift apart.
 */
export interface HealthFacet {
  id: string;
  label: string;
  /** Short enough to sit in a chip: "1 high", "0 open", "not checked". */
  value: string;
  tone: HealthTone;
  /** Why this is not an all-clear. Absent only when the tone is `clear`. */
  caveat?: string;
}

export interface HealthSummary {
  tone: HealthTone;
  headline: string;
  facets: HealthFacet[];
  /**
   * Every reason this scan is not a complete all-clear, in facet order and
   * then scan-wide. Rendered verbatim; never summarised into a count.
   */
  caveats: string[];
  /**
   * True only when every facet is `clear`. The one boolean a caller may use
   * to render an all-clear.
   */
  clearClaimable: boolean;
}

/** What the panel knows about the dead-code query, in the query's own terms. */
export interface DeadCodeSummaryInput {
  available: boolean;
  reason: string | null;
  total: number;
  shown: number;
  truncated: boolean;
  walkIncomplete: string | null;
}

/** What the panel knows about terminal incidents and durable session recovery offers. */
export interface TerminalIncidentsSummaryInput {
  incidents: readonly TerminalIncident[];
  ledgerOffers: readonly SessionLedgerOffer[];
  ledgerUnreconciled?: boolean;
  loadError?: string | null;
  ledgerError?: string | null;
  loaded?: boolean;
  recoveryErrorCount?: number;
}

/** What the panel knows about host load, memory protection, and the Manvi system steward. */
export interface HostLoadSummaryInput {
  status: HostLoadStatus | null;
  relief: ReliefOutcome | null;
  steward: ManviStewardStatus | null;
  loadError?: string | null;
}

export interface HealthSummaryInput {
  report: DepsHealthReport;
  dependabot: DependabotReport | null;
  codeScanning: CodeScanningReport | null;
  codegraph: CodeintelStatus | null;
  deadCode: DeadCodeSummaryInput | null;
  /**
   * The working-tree secrets scan on screen. Null until one has been shown,
   * which reads as "not scanned", never as no secrets.
   */
  secrets: SecretsReport | null;
  /** Live terminal incident and session ledger state; omitted only by repository-only callers. */
  terminalIncidents?: TerminalIncidentsSummaryInput;
  /** Live host load, memory protection, and steward state; omitted only by repository-only callers. */
  hostLoad?: HostLoadSummaryInput;
}

/** Advisory severity, as a tone. Shares `normalizeSeverity` with the badges. */
export function severityTone(severity: string): HealthTone {
  switch (normalizeSeverity(severity)) {
    case "critical":
    case "high":
      return "critical";
    case "moderate":
    case "low":
      return "warn";
    default:
      return "note";
  }
}

/**
 * Health-issue severity, as a tone.
 *
 * `HealthIssue.severity` is a free string from the scanner ("error",
 * "warning", "info"), not an advisory rank, which is why it does not go
 * through `normalizeSeverity`: that one maps "error" to "high", and an
 * `error`-level lint finding is not a high-severity vulnerability.
 */
export function issueTone(severity: string): HealthTone {
  const key = severity.trim().toLowerCase();
  if (key === "error" || key === "critical") return "critical";
  if (key === "warning" || key === "warn") return "warn";
  return "note";
}

/** Tone of the audit's own counts, ignoring whether the audit was complete. */
function auditFindingTone(report: DepsHealthReport): HealthTone {
  const audit = report.audit;
  if ((audit.critical ?? 0) > 0 || (audit.high ?? 0) > 0) return "critical";
  // Anything counted but not in a clear-cut bucket is still a finding: an
  // unranked pip-audit result must not fall through to `clear`.
  if (audit.total > 0) return "warn";
  return "clear";
}

function vulnerabilityFacet(report: DepsHealthReport): HealthFacet {
  const id = "vulnerabilities";
  const label = "Vulnerabilities";
  const gap = coverageGap(report);
  const ran = (report.scanners_ran ?? []).length > 0;
  const complete = report.audit_complete === true;
  const census = formatAuditCoverage(report.audit_coverage);

  if (!ran) {
    return {
      id,
      label,
      value: "did not run",
      tone: "unknown",
      caveat: `No local audit ran${gap ? ` (${gap})` : ""}, so no finding count exists.${census ? ` ${census}.` : ""}`,
    };
  }

  const found = auditFindingTone(report);
  const counts =
    report.audit.total === 0 ? "none found" : formatAuditCounts(report.audit);

  if (!complete) {
    return {
      id,
      label,
      value: `${counts}, partial`,
      tone: worstTone([found, "unknown"]),
      caveat: `The local audit did not cover every discovered target${gap ? ` (${gap})` : ""}; these counts are a floor.${census ? ` ${census}.` : ""}`,
    };
  }

  return {
    id,
    label,
    value: counts,
    tone: found,
    caveat:
      found === "clear"
        ? undefined
        : `${counts} reported by the completed local audit.`,
  };
}

/**
 * Dependabot and code scanning, which have the same five-state contract:
 * never fetched, fetched and failed, fetched with no CLI, clear, or alerts.
 *
 * One function rather than two because the two reports carry the same fields
 * and the panel previously derived them in two hand-written copies that had
 * already drifted once.
 */
function githubFacet(
  id: string,
  label: string,
  report: DependabotReport | CodeScanningReport | null,
): HealthFacet {
  if (!report) {
    return {
      id,
      label,
      value: "not checked",
      tone: "unknown",
      caveat: `${label} alerts have not been fetched for this repository.`,
    };
  }
  if (!report.available) {
    const why =
      report.error?.trim() || report.unavailable_reason || "reason not reported";
    return {
      id,
      label,
      value: "unavailable",
      tone: "unknown",
      caveat: `${label} couldn't be checked: ${why}.`,
    };
  }
  const missing = report.partial_tiers ?? [];
  if (report.alerts.length === 0) {
    // A result missing severity tiers has not shown that nothing is open.
    if (missing.length > 0) {
      return {
        id,
        label,
        value: "incomplete",
        tone: "unknown",
        caveat: `${label} alerts couldn't be read for the ${missing.join(", ")} severity: none are shown, which is not the same as none being open.`,
      };
    }
    return { id, label, value: "0 open", tone: "clear" };
  }
  const tone = worstTone(report.alerts.map((alert) => severityTone(alert.severity)));
  return {
    id,
    label,
    value: `${report.alerts.length}${report.truncated ? "+" : ""} open`,
    tone,
    caveat:
      missing.length > 0
        ? `The ${missing.join(", ")} severity of ${label.toLowerCase()} alerts couldn't be read; ${report.alerts.length} are shown and more may be open.`
        : report.truncated
          ? `Only the first ${report.alerts.length} ${label.toLowerCase()} alerts were returned; more remain.`
          : `${report.alerts.length} open ${label.toLowerCase()} alerts.`,
  };
}

/**
 * The secrets scan, read through the Secrets section's own verdict so the
 * chip and the section cannot disagree. Only that verdict's `ok` — a scan
 * that succeeded, read every input, lost no rows and found nothing — is
 * clear; a partial, unverified, unavailable or uncorroborated scan is unknown, and any
 * finding is critical: a credential in the working tree is one commit from
 * history, and rotating it is the fix.
 */
function secretsFacet(report: SecretsReport | null): HealthFacet {
  const id = "secrets";
  const label = "Secrets";
  if (!report) {
    return {
      id,
      label,
      value: "not scanned",
      tone: "unknown",
      caveat: "The working tree has not been scanned for secrets yet.",
    };
  }
  const shown = secretsVerdict(report);
  if (shown.tone === "ok") return { id, label, value: "none", tone: "clear" };
  // One engine found nothing and the second opinion has not corroborated it:
  // not a finding, and not clear either.
  if (shown.tone === "neutral") {
    return {
      id,
      label,
      value: "none matched",
      tone: "unknown",
      caveat: `${shown.title}. ${shown.detail}`.trim(),
    };
  }
  if (report.findings_total > 0) {
    const floor = report.findings_truncated || report.findings_unreadable > 0 || !report.ok;
    return {
      id,
      label,
      value: `${report.findings_total}${floor ? "+" : ""} found`,
      tone: "critical",
      caveat: `${shown.title}. ${shown.detail}`.trim(),
    };
  }
  return {
    id,
    label,
    value: report.ok ? "incomplete" : "unavailable",
    tone: "unknown",
    caveat: `${shown.title}. ${shown.detail}`.trim(),
  };
}

function issuesFacet(report: DepsHealthReport): HealthFacet {
  const id = "issues";
  const label = "Issues";
  const total = observedTotal(report, "health issues", report.issues.length);
  if (total === 0) return { id, label, value: "none", tone: "clear" };
  const tone = worstTone(report.issues.map((issue) => issueTone(issue.severity)));
  const capped = total > report.issues.length;
  return {
    id,
    label,
    value: `${total}${capped ? `, ${report.issues.length} shown` : ""}`,
    tone,
    caveat: capped
      ? `${total} repository issues were found; only ${report.issues.length} fitted the display cap.`
      : `${total} repository ${total === 1 ? "issue" : "issues"} reported.`,
  };
}

function outdatedFacet(report: DepsHealthReport): HealthFacet {
  const id = "outdated";
  const label = "Outdated";
  if (!report.npm_cli_present) {
    return {
      id,
      label,
      value: "needs npm",
      tone: "unknown",
      caveat: "Outdated-package checks need npm on PATH; none ran.",
    };
  }
  const total = observedTotal(report, "outdated npm packages", report.outdated.length);
  if (total === 0) return { id, label, value: "none", tone: "clear" };
  return {
    id,
    label,
    value: `${total} behind`,
    tone: "note",
    caveat: `${total} npm ${total === 1 ? "package is" : "packages are"} behind their latest release.`,
  };
}

function deadCodeFacet(
  codegraph: CodeintelStatus | null,
  deadCode: DeadCodeSummaryInput | null,
): HealthFacet {
  const id = "dead-code";
  const label = "Dead code";
  if (!codegraph || !codegraph.available) {
    return {
      id,
      label,
      value: "no code map",
      tone: "unknown",
      caveat: `Dead-code detection has no code map to read${
        codegraph?.reason ? `: ${codegraph.reason}` : ""
      }.`,
    };
  }
  if (!deadCode || !deadCode.available) {
    return {
      id,
      label,
      value: "did not run",
      tone: "unknown",
      caveat: `The dead-code query did not run${
        deadCode?.reason ? `: ${deadCode.reason}` : ""
      }; that is not the same as finding nothing.`,
    };
  }
  if (deadCode.walkIncomplete) {
    return {
      id,
      label,
      value: `${deadCode.total} candidates, partial`,
      tone: "unknown",
      caveat: `Dead-code analysis is incomplete: ${deadCode.walkIncomplete}. Missing callers produce false positives.`,
    };
  }
  if (deadCode.truncated) {
    return {
      id,
      label,
      value: `${deadCode.total}+ candidates`,
      tone: "unknown",
      caveat:
        "The dead-symbol query stopped at its token budget, so its result is a floor and not an all-clear.",
    };
  }
  if (deadCode.total === 0) return { id, label, value: "none", tone: "clear" };
  return {
    id,
    label,
    value: `${deadCode.total} candidates`,
    tone: "note",
    caveat: `${deadCode.total} unreferenced ${
      deadCode.total === 1 ? "symbol" : "symbols"
    } in the indexed graph.`,
  };
}

interface RuntimeSignal {
  tone: HealthTone;
  value: string;
  caveat: string;
}

function pickWorstSignal(signals: readonly RuntimeSignal[]): RuntimeSignal | null {
  let best: RuntimeSignal | null = null;
  for (const signal of signals) {
    if (!best || TONE_RANK[signal.tone] > TONE_RANK[best.tone]) {
      best = signal;
    }
  }
  return best;
}

function terminalIncidentsFacet(input?: TerminalIncidentsSummaryInput): HealthFacet {
  const id = "terminal-incidents";
  const label = "Terminal incidents";
  if (!input) {
    return { id, label, value: "none", tone: "clear" };
  }

  const signals: RuntimeSignal[] = [];
  const incidentCount = input.incidents.length;
  const killedSessions = input.incidents.reduce(
    (sum, incident) => sum + incident.session_ids.length,
    0,
  );
  const topLevel = topLevelOffers(input.ledgerOffers);
  const reopenableCount = reopenableOffers(topLevel).length;
  const unreadableCount = input.ledgerOffers.filter((offer) => offer.end_state === "unreadable").length;
  const rowErrorCount = Math.max(
    input.ledgerOffers.filter((offer) => Boolean(offer.last_error)).length,
    input.recoveryErrorCount ?? 0,
  );
  const interruptedCount = input.ledgerOffers.length - unreadableCount;

  if (incidentCount > 0) {
    const sessionPart =
      killedSessions > 0
        ? `${killedSessions} ${killedSessions === 1 ? "terminal session was" : "terminal sessions were"} ended from outside Waylode`
        : `${incidentCount} external terminal ${incidentCount === 1 ? "incident" : "incidents"} recorded`;
    signals.push({
      tone: "critical",
      value: killedSessions > 0 ? `${killedSessions} killed` : `${incidentCount} killed`,
      caveat: `${sessionPart}.`,
    });
  }

  if (unreadableCount > 0) {
    signals.push({
      tone: "critical",
      value: `${unreadableCount} corrupt`,
      caveat: `${unreadableCount} unreadable session ledger ${unreadableCount === 1 ? "entry" : "entries"} couldn't be recovered.`,
    });
  }

  if (reopenableCount > 0) {
    signals.push({
      tone: "warn",
      value: `${reopenableCount} to reopen`,
      caveat: `${reopenableCount} interrupted agent ${reopenableCount === 1 ? "session is" : "sessions are"} waiting to be reopened.`,
    });
  } else if (interruptedCount > 0) {
    signals.push({
      tone: "warn",
      value: `${interruptedCount} interrupted`,
      caveat: `${interruptedCount} interrupted terminal ${interruptedCount === 1 ? "session was" : "sessions were"} recorded in the ledger.`,
    });
  }

  if (rowErrorCount > 0) {
    signals.push({
      tone: "warn",
      value: `${rowErrorCount} failed`,
      caveat: `${rowErrorCount} session recovery ${rowErrorCount === 1 ? "attempt" : "attempts"} reported an error.`,
    });
  }

  if (input.loadError) {
    signals.push({
      tone: "unknown",
      value: "unavailable",
      caveat: input.loadError,
    });
  }

  if (input.ledgerError) {
    signals.push({
      tone: "unknown",
      value: "ledger unavailable",
      caveat: `Session ledger couldn't be read: ${input.ledgerError}.`,
    });
  }

  if (input.ledgerUnreconciled) {
    signals.push({
      tone: "unknown",
      value: "unreconciled",
      caveat: LEDGER_UNRECONCILED_TEXT,
    });
  }

  if (input.loaded === false && signals.length === 0) {
    return {
      id,
      label,
      value: "checking",
      tone: "unknown",
      caveat: "Terminal incidents have not been read yet.",
    };
  }

  const worst = pickWorstSignal(signals);
  if (!worst) {
    return { id, label, value: "none", tone: "clear" };
  }

  const combinedCaveat = signals.map((s) => s.caveat).join(" ");
  return {
    id,
    label,
    value: worst.value,
    tone: worst.tone,
    caveat: combinedCaveat,
  };
}

function hostLoadFacet(input?: HostLoadSummaryInput): HealthFacet {
  const id = "host-load";
  const label = "Host load";
  if (!input) {
    return { id, label, value: "calm", tone: "clear" };
  }

  const { status, relief, steward, loadError } = input;
  const signals: RuntimeSignal[] = [];

  // 1. Memory protection supervisor (`HostReliefPanel`)
  if (relief) {
    if (relief.state === "unreadable") {
      signals.push({
        tone: "unknown",
        value: "relief unreadable",
        caveat: reliefHeadline(relief),
      });
    } else if (relief.state === "stale") {
      const paused = pausedTrees(relief.status).length;
      signals.push({
        tone: paused > 0 ? "critical" : "unknown",
        value: paused > 0 ? `${paused} paused (stale)` : "relief stale",
        caveat: reliefHeadline(relief),
      });
    } else if (relief.state === "fresh") {
      const rs = reliefSummary(relief.status);
      const ending = reliefEnding(relief.status).length;
      if (rs.paused > 0) {
        signals.push({
          tone: "critical",
          value: `${rs.paused} paused`,
          caveat: reliefHeadline(relief),
        });
      }
      if (rs.failedToAct || (!rs.idle && relief.status.failures.length > 0)) {
        signals.push({
          tone: "critical",
          value: "relief failed",
          caveat: reliefHeadline(relief),
        });
      }
      if (ending > 0) {
        signals.push({
          tone: "warn",
          value: `${ending} ending`,
          caveat: reliefHeadline(relief),
        });
      }
      if (rs.slowed > 0) {
        signals.push({
          tone: "warn",
          value: `${rs.slowed} slowed`,
          caveat: reliefHeadline(relief),
        });
      }
      if (relief.status.cap_hits > 0) {
        signals.push({
          tone: "warn",
          value: "pause cap hit",
          caveat: `Memory protection reached its 10-minute pause limit ${relief.status.cap_hits} time(s).`,
        });
      }
      if (
        rs.paused === 0 &&
        ending === 0 &&
        rs.slowed === 0 &&
        !rs.failedToAct &&
        (rs.offers.length > 0 || rs.wouldPause.length > 0 || rs.wouldSlow > 0 || !rs.idle)
      ) {
        signals.push({
          tone: "warn",
          value: "memory tight",
          caveat: reliefHeadline(relief),
        });
      }
    }
  }

  // 2. Manvi system steward throttling
  if (steward?.critical_throttle_active) {
    const count = steward.throttled_count;
    signals.push({
      tone: "critical",
      value: count > 0 ? `${count} throttled` : "throttled",
      caveat: `Manvi system steward critical slowdown active (${count} agent worker ${count === 1 ? "process" : "processes"} throttled).`,
    });
  }

  // 3. Host load sampler, governor, memguard, orphans, and process table
  if (loadError) {
    signals.push({
      tone: "unknown",
      value: "unavailable",
      caveat: `Host load couldn't be read: ${loadError}.`,
    });
  } else if (!status) {
    signals.push({
      tone: "unknown",
      value: "not checked",
      caveat: "Host load status has not been read yet.",
    });
  } else {
    const verdict = status.governor.verdict;
    if (status.sensor.level === "critical") {
      signals.push({
        tone: "critical",
        value: "memory critical",
        caveat: "Kernel memory pressure is critical.",
      });
    }
    if (!verdict.admit) {
      signals.push({
        tone: "critical",
        value: "launches refused",
        caveat: `Host load governor is refusing new runs: ${verdict.message}.`,
      });
    } else if (verdict.tier === "severe") {
      signals.push({
        tone: "critical",
        value: "severe load",
        caveat: `Host load governor tier is severe: ${verdict.message}.`,
      });
    }
    if (status.governor.disk_fill?.tier === "severe") {
      signals.push({
        tone: "critical",
        value: "disk filling",
        caveat: "Free disk space is projected to reach the severe floor.",
      });
    }
    if (status.sensor.level === "warn") {
      signals.push({
        tone: "warn",
        value: "memory warning",
        caveat: "Kernel memory pressure is at warning level.",
      });
    }
    if (verdict.admit && (verdict.tier === "elevated" || verdict.shed.background || verdict.shed.reactive)) {
      signals.push({
        tone: "warn",
        value: "elevated load",
        caveat: `Host load governor is shedding work: ${verdict.message}.`,
      });
    }
    if (status.governor.disk_fill?.tier === "elevated") {
      signals.push({
        tone: "warn",
        value: "disk filling",
        caveat: "Free disk space is filling at an elevated rate.",
      });
    }
    if (status.snapshot?.compressor_thrash) {
      signals.push({
        tone: "warn",
        value: "thrashing",
        caveat: "The memory compressor is thrashing.",
      });
    }
    if (status.procs) {
      if (!status.procs.ok) {
        signals.push({
          tone: "unknown",
          value: "procs unreadable",
          caveat: `Couldn't read the process table${status.procs.error ? `: ${status.procs.error}` : ""}.`,
        });
      }
      if (status.procs.memguard.warn || status.procs.memguard.warnings.length > 0) {
        signals.push({
          tone: "warn",
          value: "memguard warning",
          caveat: status.procs.memguard.warnings[0] ?? "Memguard reported a warning.",
        });
      }
      if (status.procs.orphans.length > 0) {
        const count = status.procs.orphans.length;
        signals.push({
          tone: "warn",
          value: `${count} ${count === 1 ? "orphan" : "orphans"}`,
          caveat: `${count} orphaned CPU-busy ${count === 1 ? "process" : "processes"} detected in worktrees.`,
        });
      }
    }
    if (status.problems.length > 0) {
      signals.push({
        tone: "warn",
        value: "sampler issue",
        caveat: status.problems[0],
      });
    }
    const sensorEnabled = status.sensor.enabled !== false && status.platform !== "unavailable";
    if (sensorEnabled && (status.sensor.state === "dead" || status.sensor.state === "stale_old")) {
      signals.push({
        tone: "unknown",
        value: "sensor stale",
        caveat: status.sensor.reason ?? "Host load sensor is stale or not sampling.",
      });
    } else if (verdict.reason === "sensor_unavailable") {
      signals.push({
        tone: "unknown",
        value: "sensor unavailable",
        caveat: `Host load sensor couldn't be read: ${verdict.message}.`,
      });
    } else if (status.sensor.reason) {
      signals.push({
        tone: "unknown",
        value: "sensor warning",
        caveat: status.sensor.reason,
      });
    }
  }

  const worst = pickWorstSignal(signals);
  if (!worst) {
    return { id, label, value: "calm", tone: "clear" };
  }

  const combinedCaveat = signals.map((s) => s.caveat).join(" ");
  return {
    id,
    label,
    value: worst.value,
    tone: worst.tone,
    caveat: combinedCaveat,
  };
}

const HEADLINE_PREFIX: Readonly<Record<HealthTone, string>> = Object.freeze({
  critical: "Action needed",
  warn: "Review",
  unknown: "Not established",
  note: "No findings, with notes",
  clear: "",
});

/**
 * Derive the whole verdict from one scan.
 *
 * Pure, and deliberately the only place that decides what "healthy" means:
 * the header chip, the summary card and the jump chips all render this, so a
 * reader cannot be told two different things about one scan.
 */
export function summarizeHealth(input: HealthSummaryInput): HealthSummary {
  const {
    report,
    dependabot,
    codeScanning,
    codegraph,
    deadCode,
    secrets,
    terminalIncidents,
    hostLoad,
  } = input;

  const facets: HealthFacet[] = [
    vulnerabilityFacet(report),
    githubFacet("dependabot", "Dependabot", dependabot),
    githubFacet("code-scanning", "Code scanning", codeScanning),
    secretsFacet(secrets),
    issuesFacet(report),
    outdatedFacet(report),
    deadCodeFacet(codegraph, deadCode),
    terminalIncidentsFacet(terminalIncidents),
    hostLoadFacet(hostLoad),
  ];

  const tone = worstTone(facets.map((facet) => facet.tone));

  const caveats = facets
    .filter((facet) => facet.tone !== "clear" && facet.caveat)
    .map((facet) => facet.caveat!);

  // Scan-wide truncation is not any one facet's: `cap_report` can drop rows
  // from several sections at once, and the notices name the resource.
  //
  // The panel used to head this with "audit target coverage is reported
  // separately above" — and "above" was the header summary string, which was
  // being truncated mid-word at the time. A cross-reference to something the
  // reader cannot see is worse than none, so this names the facet instead.
  if (report.truncated) {
    caveats.push(
      inventoryOnlyTruncation(report)
        ? "Inventory display was capped. Audit target coverage is stated by the Vulnerabilities facet, not by these counts."
        : "The scan was capped; some findings may be omitted.",
    );
  }
  for (const notice of report.limit_notices ?? []) {
    caveats.push(`${notice.resource}: retained ${notice.kept} of ${notice.total}`);
  }

  const worstFacets = facets.filter((facet) => facet.tone === tone);
  const list = worstFacets
    .map((facet) => `${facet.label} ${facet.value}`)
    .join(" · ");

  const headline =
    tone === "clear"
      ? "Every scan completed with no findings."
      : `${HEADLINE_PREFIX[tone]}: ${list}`;

  return {
    tone,
    headline,
    facets,
    caveats,
    clearClaimable: tone === "clear",
  };
}
