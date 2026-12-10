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
import { admissionLine, diskFillLine, governorLine } from "./hostLoad";
import {
  pausedTrees,
  reliefEnding,
  reliefHeadline,
  reliefSummary,
  type ReliefOutcome,
} from "./hostRelief";
import { coverageGap, inventoryOnlyTruncation, observedTotal } from "./report";
import type {
  CodeScanningReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";
import type { CodeintelStatus } from "../codeintel/types";
import { verdict as secretsVerdict } from "../secrets/summary";
import type { SecretsReport } from "../secrets/types";
import type { ManviStewardStatus } from "../steward/types";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import type { TerminalIncident } from "../terminal/incident";
import {
  LEDGER_UNRECONCILED_TEXT,
  type SessionLedgerStoreState,
} from "../terminal/sessionLedger";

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
export type HealthFacetGroup = "repository" | "runtime";

export interface HealthFacet {
  id: string;
  label: string;
  /** Short enough to sit in a chip: "1 high", "0 open", "not checked". */
  value: string;
  tone: HealthTone;
  /** Which row of the summary card this facet belongs to. Defaults to `"repository"`. */
  group?: HealthFacetGroup;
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

/** Terminal incident feed state from `terminalIncidentsStore`. */
export interface TerminalIncidentsSummaryInput {
  incidents: readonly TerminalIncident[];
  loaded: boolean;
  error: string | null;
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
  /** Live terminal incidents feed; absent or unloaded reads as unknown. */
  terminalIncidents?: TerminalIncidentsSummaryInput | null;
  /** Durable session recovery ledger; absent, errored, or unreconciled reads as unknown. */
  sessionLedger?: SessionLedgerStoreState | null;
  /** Host-load sampler & governor status; absent, stale, or unavailable reads as unknown. */
  hostLoad?: HostLoadStatus | null;
  /** Periodic Manvi system steward status (critical throttling). */
  steward?: ManviStewardStatus | null;
  /** Memory-protection supervisor outcome; null, stale, or unreadable reads as unknown. */
  hostRelief?: ReliefOutcome | null;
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

function combineRuntimeFacet(
  id: string,
  label: string,
  clearValue: string,
  signals: readonly RuntimeSignal[],
): HealthFacet {
  if (signals.length === 0) {
    return { id, label, value: clearValue, tone: "clear", group: "runtime" };
  }
  const tone = worstTone(signals.map((signal) => signal.tone));
  const primary = signals.find((signal) => signal.tone === tone) ?? signals[0];
  return {
    id,
    label,
    value: primary.value,
    tone,
    group: "runtime",
    caveat: signals.map((signal) => signal.caveat).join(" "),
  };
}

function terminalIncidentsFacet(
  terminalIncidents: TerminalIncidentsSummaryInput | null | undefined,
  sessionLedger: SessionLedgerStoreState | null | undefined,
): HealthFacet {
  const id = "terminal-incidents";
  const label = "Terminal incidents";
  const signals: RuntimeSignal[] = [];

  if (!terminalIncidents) {
    signals.push({
      tone: "unknown",
      value: "not checked",
      caveat: "Terminal incidents have not been loaded yet.",
    });
  } else {
    if (terminalIncidents.incidents.length > 0) {
      const count = terminalIncidents.incidents.length;
      const sessions = terminalIncidents.incidents.reduce(
        (sum, incident) => sum + incident.session_ids.length,
        0,
      );
      signals.push({
        tone: "critical",
        value: `${count} ${count === 1 ? "incident" : "incidents"}`,
        caveat: `${count} terminal ${count === 1 ? "incident" : "incidents"} recorded (${sessions} ${sessions === 1 ? "session" : "sessions"} ended from outside Waylode).`,
      });
    }
    if (terminalIncidents.error) {
      signals.push({
        tone: "unknown",
        value: "unavailable",
        caveat: terminalIncidents.error,
      });
    } else if (!terminalIncidents.loaded) {
      signals.push({
        tone: "unknown",
        value: "loading",
        caveat: "Terminal incidents are still loading.",
      });
    }
  }

  if (!sessionLedger) {
    signals.push({
      tone: "unknown",
      value: "not checked",
      caveat: "The terminal session recovery ledger has not been loaded yet.",
    });
  } else {
    const unreadableCount = Math.max(
      sessionLedger.unreadable_count,
      sessionLedger.offers.filter((offer) => offer.end_state === "unreadable").length,
    );
    if (unreadableCount > 0) {
      signals.push({
        tone: "warn",
        value: `${unreadableCount} unreadable`,
        caveat: `${unreadableCount} corrupt, unreadable session ledger ${unreadableCount === 1 ? "row" : "rows"} couldn't be read.`,
      });
    }
    const nonUnreadableOffers = sessionLedger.offers.filter(
      (offer) => offer.end_state !== "unreadable",
    );
    if (nonUnreadableOffers.length > 0) {
      const reopenable = nonUnreadableOffers.filter((offer) => offer.resumable).length;
      const value =
        reopenable > 0
          ? `${reopenable} to reopen`
          : `${nonUnreadableOffers.length} to review`;
      signals.push({
        tone: "warn",
        value,
        caveat:
          reopenable > 0
            ? `${reopenable} interrupted terminal ${reopenable === 1 ? "session" : "sessions"} can be reopened from the recovery ledger.`
            : `${nonUnreadableOffers.length} ended terminal ${nonUnreadableOffers.length === 1 ? "session" : "sessions"} remain in the recovery ledger.`,
      });
    }
    if (sessionLedger.error) {
      signals.push({
        tone: "unknown",
        value: "unavailable",
        caveat: `Terminal session ledger error: ${sessionLedger.error}.`,
      });
    }
    if (sessionLedger.reconcile_pending === true) {
      signals.push({
        tone: "unknown",
        value: "reconciling",
        caveat: LEDGER_UNRECONCILED_TEXT,
      });
    }
  }

  return combineRuntimeFacet(id, label, "none", signals);
}

function hostLoadFacet(
  hostLoad: HostLoadStatus | null | undefined,
  steward: ManviStewardStatus | null | undefined,
  hostRelief: ReliefOutcome | null | undefined,
): HealthFacet {
  const id = "host-load";
  const label = "Host & agents";
  const signals: RuntimeSignal[] = [];

  if (!hostLoad) {
    signals.push({
      tone: "unknown",
      value: "not checked",
      caveat: "Host load status has not been read yet.",
    });
  } else {
    const { sensor, governor, snapshot, procs } = hostLoad;
    const { verdict } = governor;

    if (
      hostLoad.platform === "unavailable" ||
      hostLoad.role === "unsupported" ||
      hostLoad.role === "not_sampling"
    ) {
      signals.push({
        tone: "unknown",
        value: "unavailable",
        caveat: sensor.reason?.trim() || "No host-load sensor is sampling on this machine.",
      });
    } else if (sensor.enabled === false || verdict.reason === "switched_off") {
      signals.push({
        tone: "unknown",
        value: "switched off",
        caveat: "Host-load monitoring is switched off in Settings.",
      });
    } else if (
      sensor.state === "dead" ||
      sensor.state === "stale_old" ||
      verdict.reason === "sensor_unavailable" ||
      sensor.level === null
    ) {
      signals.push({
        tone: "unknown",
        value: sensor.state === "dead" ? "no sampler" : "sensor stale",
        caveat:
          sensor.reason?.trim() ||
          (verdict.reason === "sensor_unavailable" && verdict.message
            ? `Host-load sensor unavailable: ${verdict.message}.`
            : "The host-load sensor is stale or unavailable, so host load is unknown."),
      });
    }

    if (sensor.level === "critical" || hostLoad.pressure === "critical") {
      signals.push({
        tone: "critical",
        value: "critical pressure",
        caveat: "Memory pressure on this machine is critical.",
      });
    } else if (sensor.level === "warn" || hostLoad.pressure === "warn") {
      signals.push({
        tone: "warn",
        value: "memory warning",
        caveat: "Memory pressure on this machine is at warning level.",
      });
    }

    if (!verdict.admit) {
      const overridden = governor.override_remaining_s !== null;
      signals.push({
        tone: overridden ? "warn" : "critical",
        value: overridden ? "refusal overridden" : "refusing launches",
        caveat: admissionLine(governor),
      });
    } else if (verdict.tier === "severe") {
      signals.push({
        tone: "critical",
        value: "severe load",
        caveat: governorLine(governor),
      });
    } else if (
      verdict.tier === "elevated" ||
      verdict.shed.background ||
      verdict.shed.reactive
    ) {
      signals.push({
        tone: "warn",
        value: verdict.shed.background || verdict.shed.reactive ? "shedding load" : "elevated load",
        caveat: governorLine(governor),
      });
    }

    if (governor.disk_fill?.tier === "severe") {
      signals.push({
        tone: "critical",
        value: "disk filling",
        caveat: diskFillLine(governor.disk_fill),
      });
    } else if (governor.disk_fill?.tier === "elevated") {
      signals.push({
        tone: "warn",
        value: "disk filling",
        caveat: diskFillLine(governor.disk_fill),
      });
    }

    if (snapshot?.compressor_thrash) {
      signals.push({
        tone: "warn",
        value: "compressor thrashing",
        caveat: "The memory compressor is thrashing.",
      });
    }

    if (procs && !procs.ok) {
      signals.push({
        tone: "unknown",
        value: "process table error",
        caveat: procs.error?.trim()
          ? `Couldn't read the process table: ${procs.error.trim()}.`
          : "Couldn't read the process table; running sessions and memory use are unknown.",
      });
    }

    const memguardWarnings = procs?.memguard.warnings ?? [];
    if (procs?.memguard.warn || memguardWarnings.length > 0 || snapshot?.memguard_warn) {
      signals.push({
        tone: "warn",
        value: "memguard warning",
        caveat:
          memguardWarnings.length > 0
            ? memguardWarnings.join(" ")
            : "Memguard reported a warning.",
      });
    }

    const orphanCount = procs ? procs.orphans.length : (snapshot?.orphans ?? 0);
    if (orphanCount > 0) {
      signals.push({
        tone: "warn",
        value: `${orphanCount} ${orphanCount === 1 ? "orphan" : "orphans"}`,
        caveat: `${orphanCount} orphaned ${orphanCount === 1 ? "process" : "processes"} detected in git worktrees.`,
      });
    }

    if (hostLoad.problems.length > 0) {
      signals.push({
        tone: "warn",
        value: "sampler warning",
        caveat: hostLoad.problems.join(" "),
      });
    }
  }

  if (steward?.critical_throttle_active) {
    const throttled = steward.throttled_count;
    signals.push({
      tone: "critical",
      value: throttled > 0 ? `${throttled} throttled` : "steward throttling",
      caveat: `Manvi steward critical slowdown is active (${throttled} agent worker ${throttled === 1 ? "process" : "processes"} throttled).`,
    });
  }

  if (hostRelief === null || hostRelief === undefined) {
    signals.push({
      tone: "unknown",
      value: "relief unknown",
      caveat: "Memory protection status has not been read yet.",
    });
  } else if (hostRelief.state === "unreadable") {
    signals.push({
      tone: "unknown",
      value: "relief unreadable",
      caveat: reliefHeadline(hostRelief),
    });
  } else if (hostRelief.state === "stale") {
    const paused = pausedTrees(hostRelief.status).length;
    if (paused > 0) {
      signals.push({
        tone: "critical",
        value: `${paused} paused`,
        caveat: reliefHeadline(hostRelief),
      });
    } else {
      signals.push({
        tone: "unknown",
        value: "relief stale",
        caveat: reliefHeadline(hostRelief),
      });
    }
  } else if (hostRelief.state === "fresh") {
    const status = hostRelief.status;
    const summary = reliefSummary(status);
    const ending = reliefEnding(status).length;
    if (summary.paused > 0) {
      signals.push({
        tone: "critical",
        value: `${summary.paused} paused`,
        caveat: reliefHeadline(hostRelief),
      });
    } else if (ending > 0) {
      signals.push({
        tone: "critical",
        value: `${ending} ending`,
        caveat: reliefHeadline(hostRelief),
      });
    } else if (summary.slowed > 0) {
      signals.push({
        tone: "warn",
        value: `${summary.slowed} slowed`,
        caveat: reliefHeadline(hostRelief),
      });
    } else if (
      summary.offers.length > 0 ||
      summary.wouldPause.length > 0 ||
      summary.wouldSlow > 0 ||
      !summary.idle
    ) {
      signals.push({
        tone: "warn",
        value: summary.failedToAct ? "relief failure" : "relief active",
        caveat: reliefHeadline(hostRelief),
      });
    }
    if (status.failures.length > 0 && !summary.failedToAct) {
      signals.push({
        tone: "warn",
        value: "relief failure",
        caveat: `Memory protection couldn't pause or resume ${status.failures.length} process(es).`,
      });
    }
  }

  return combineRuntimeFacet(id, label, "calm", signals);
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
    sessionLedger,
    hostLoad,
    steward,
    hostRelief,
  } = input;

  const facets: HealthFacet[] = [
    { ...vulnerabilityFacet(report), group: "repository" },
    { ...githubFacet("dependabot", "Dependabot", dependabot), group: "repository" },
    { ...githubFacet("code-scanning", "Code scanning", codeScanning), group: "repository" },
    { ...secretsFacet(secrets), group: "repository" },
    { ...issuesFacet(report), group: "repository" },
    { ...outdatedFacet(report), group: "repository" },
    { ...deadCodeFacet(codegraph, deadCode), group: "repository" },
    terminalIncidentsFacet(terminalIncidents, sessionLedger),
    hostLoadFacet(hostLoad, steward, hostRelief),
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
