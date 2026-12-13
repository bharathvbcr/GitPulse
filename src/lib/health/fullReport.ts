/**
 * Composite Health-page text exporters:
 * - `formatFullHealthReport`: complete diagnostic export for "Copy report",
 *   covering top-level verdict, dependencies, GitHub alerts, dead code,
 *   metadata-only working-tree secrets, terminal incidents, and host load.
 * - `formatManviHealthReport`: repository-focused remediation payload for
 *   "Fix with Manvi", pairing dependencies, GitHub alerts, dead code, and
 *   metadata-only secrets with a compact one-line host & incident status.
 *
 * Kept separate from `formatHealthReport` (`src/lib/health/report.ts`) so the
 * "Fix dependencies" coding-agent handoff stays strictly dependency-scoped and
 * compact under `AGENT_PROMPT_MAX_BYTES`.
 */
import type { CodeintelStatus } from "../codeintel/types";
import { formatSecretsScanSnapshot } from "../secrets/agentPrompt";
import type { SecretsReport } from "../secrets/types";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import { safeText } from "../terminal/agentPromptText";
import {
  admissionLine,
  execLatencyLine,
  fillRateLine,
  governorLine,
  levelLabel,
  memguardLine,
  sensorStateLabel,
} from "./hostLoad";
import { formatHealthReport } from "./report";
import {
  summarizeHealth,
  worstTone,
  type DeadCodeSummaryInput,
  type HealthSummary,
  type HealthTone,
} from "./summary";
import { describeSender, type TerminalIncidentsState } from "./terminalIncidents";
import type {
  CodeScanningReport,
  DeadCodeReport,
  DependabotReport,
  DepsHealthReport,
} from "./types";

export interface FullHealthReportInput {
  report: DepsHealthReport;
  repoPath?: string | null;
  dependabot?: DependabotReport | null;
  dependabotCheckedAt?: number | null;
  codeScanning?: CodeScanningReport | null;
  codeScanningCheckedAt?: number | null;
  codegraph?: CodeintelStatus | null;
  deadCode?: DeadCodeReport | null;
  secrets?: SecretsReport | null;
  terminalIncidents?: TerminalIncidentsState | null;
  hostLoad?: HostLoadStatus | null;
}

interface DomainVerdict {
  tone: HealthTone;
  label: string;
}

const HEADLINE_PREFIX: Readonly<Record<HealthTone, string>> = Object.freeze({
  critical: "Action needed",
  warn: "Review",
  unknown: "Not established",
  note: "No findings, with notes",
  clear: "",
});

function toDeadCodeSummary(deadCode: DeadCodeReport | null | undefined): DeadCodeSummaryInput | null {
  if (!deadCode) return null;
  const items = Array.isArray(deadCode.items) ? deadCode.items : [];
  const total =
    typeof deadCode.total === "number" && Number.isFinite(deadCode.total)
      ? Math.max(0, Math.trunc(deadCode.total))
      : 0;
  return {
    available: deadCode.available,
    reason: deadCode.reason ?? null,
    total: Math.max(total, items.length),
    shown: items.length,
    truncated: deadCode.truncated === true,
    walkIncomplete: deadCode.walk_incomplete ?? null,
  };
}

function terminalIncidentsVerdict(state: TerminalIncidentsState | null | undefined): DomainVerdict {
  if (!state) {
    return { tone: "unknown", label: "Terminal incidents not loaded" };
  }
  if (state.incidents.length > 0) {
    const count = state.incidents.length;
    return {
      tone: "warn",
      label: `Terminal incidents ${count} recorded`,
    };
  }
  if (state.loadError) {
    return { tone: "unknown", label: "Terminal incidents unavailable" };
  }
  if (!state.loaded) {
    return { tone: "unknown", label: "Terminal incidents still loading" };
  }
  return { tone: "clear", label: "Terminal incidents none" };
}

function hostLoadVerdict(status: HostLoadStatus | null | undefined): DomainVerdict {
  if (!status) {
    return { tone: "unknown", label: "Host load not read" };
  }
  const { sensor, governor, snapshot, procs, problems, platform } = status;
  if (
    sensor.level === "critical" ||
    governor.verdict.tier === "severe" ||
    !governor.verdict.admit
  ) {
    return {
      tone: "critical",
      label: !governor.verdict.admit
        ? `Host load launches refused (${levelLabel(sensor.level)})`
        : `Host load ${levelLabel(sensor.level)}`,
    };
  }
  if (
    sensor.level === "warn" ||
    governor.verdict.tier === "elevated" ||
    snapshot?.compressor_thrash === true ||
    procs?.memguard?.warn === true ||
    problems.length > 0
  ) {
    return {
      tone: "warn",
      label:
        sensor.level === "warn"
          ? "Host load warning"
          : snapshot?.compressor_thrash
            ? "Host load compressor thrashing"
            : procs?.memguard?.warn
              ? "Host load memguard warning"
              : problems.length > 0
                ? `Host load ${problems.length} problem(s)`
                : `Host load ${governor.verdict.tier}`,
    };
  }
  if (
    platform === "unavailable" ||
    sensor.enabled === false ||
    sensor.state !== "fresh" ||
    sensor.level === null ||
    governor.verdict.reason === "sensor_unavailable" ||
    (procs !== null && !procs.ok)
  ) {
    return {
      tone: "unknown",
      label:
        procs !== null && !procs.ok
          ? "Host load process table unreadable"
          : sensor.enabled === false
            ? "Host load sensor switched off"
            : `Host load sensor ${sensorStateLabel(sensor.state, sensor.age_ms)}`,
    };
  }
  return { tone: "clear", label: "Host load normal" };
}

function computeTopLevelVerdict(input: FullHealthReportInput): {
  summary: HealthSummary;
  incidents: DomainVerdict;
  host: DomainVerdict;
  overallTone: HealthTone;
  headline: string;
  allClear: boolean;
} {
  const summary = summarizeHealth({
    report: input.report,
    dependabot: input.dependabot ?? null,
    codeScanning: input.codeScanning ?? null,
    codegraph: input.codegraph ?? null,
    deadCode: toDeadCodeSummary(input.deadCode),
    secrets: input.secrets ?? null,
  });
  const incidents = terminalIncidentsVerdict(input.terminalIncidents);
  const host = hostLoadVerdict(input.hostLoad);
  const overallTone = worstTone([summary.tone, incidents.tone, host.tone]);
  const allClear = summary.clearClaimable && incidents.tone === "clear" && host.tone === "clear";

  const extraNonClear = [incidents, host]
    .filter((domain) => domain.tone !== "clear")
    .map((domain) => domain.label);

  let headline: string;
  if (allClear) {
    headline = "Every scan completed with no findings.";
  } else if (!summary.clearClaimable) {
    headline =
      extraNonClear.length > 0
        ? `${safeText(summary.headline)} · ${extraNonClear.map(safeText).join(" · ")}`
        : safeText(summary.headline);
  } else {
    headline = `${HEADLINE_PREFIX[overallTone]}: ${extraNonClear.map(safeText).join(" · ")}`;
  }

  return { summary, incidents, host, overallTone, headline, allClear };
}

function formatGithubFreshnessStamps(input: FullHealthReportInput): string[] {
  const stamps: string[] = [];
  if (
    input.dependabot &&
    typeof input.dependabotCheckedAt === "number" &&
    Number.isFinite(input.dependabotCheckedAt)
  ) {
    stamps.push(
      `Dependabot checked at: ${new Date(input.dependabotCheckedAt).toISOString()} (result may be cached)`,
    );
  }
  if (
    input.codeScanning &&
    typeof input.codeScanningCheckedAt === "number" &&
    Number.isFinite(input.codeScanningCheckedAt)
  ) {
    stamps.push(
      `Code scanning checked at: ${new Date(input.codeScanningCheckedAt).toISOString()} (result may be cached)`,
    );
  }
  return stamps;
}

function formatSecretsSection(secrets: SecretsReport | null | undefined): string[] {
  const out = ["## Working-tree secrets"];
  if (!secrets) {
    out.push("Working-tree secrets have not been scanned yet; this is not an all-clear.");
    return out;
  }
  out.push(formatSecretsScanSnapshot(secrets));
  return out;
}

function formatTerminalIncidentsSection(
  state: TerminalIncidentsState | null | undefined,
): string[] {
  const out = ["## Terminal incidents"];
  if (!state) {
    out.push("Terminal incidents have not been loaded yet; this is not an all-clear.");
    return out;
  }
  if (state.loadError) {
    out.push(`Error: ${safeText(state.loadError)}`);
  }
  if (state.incidents.length > 0) {
    out.push(`Recorded incidents (${state.incidents.length}):`);
    for (const incident of state.incidents) {
      const when = Number.isFinite(incident.at_ms)
        ? new Date(incident.at_ms).toISOString()
        : "unknown time";
      const note =
        incident.sender && incident.sender_note
          ? ` (${safeText(incident.sender_note)})`
          : "";
      out.push(
        `- ${incident.session_ids.length} session(s) ended by ${safeText(incident.signal)} at ${when} — sender: ${safeText(describeSender(incident))}${note}`,
      );
    }
  } else if (!state.loaded && !state.loadError) {
    out.push("Terminal incidents are still loading; this is not an all-clear.");
  } else if (!state.loadError) {
    out.push("No terminal sessions ended from outside since Waylode started.");
  }
  return out;
}

function formatHostLoadSection(status: HostLoadStatus | null | undefined): string[] {
  const out = ["## Host load"];
  if (!status) {
    out.push("Host load has not been read yet; this is not an all-clear.");
    return out;
  }
  const { sensor, governor, snapshot, procs, problems } = status;
  out.push(
    `Memory pressure: ${levelLabel(sensor.level)} · sensor: ${sensorStateLabel(sensor.state, sensor.age_ms)}${
      sensor.enabled === false ? " · switched off in Settings" : ""
    }`,
  );
  if (sensor.reason) {
    out.push(`Sensor note: ${safeText(sensor.reason)}`);
  }
  out.push(`Governor: ${safeText(governorLine(governor))}`);
  out.push(`Admission: ${safeText(admissionLine(governor))}`);
  out.push(safeText(execLatencyLine(governor)));
  const fill = fillRateLine(snapshot, governor.disk_fill);
  if (fill) {
    out.push(safeText(fill));
  }
  if (snapshot?.compressor_thrash) {
    out.push("Memory compressor: thrashing");
  }
  if (procs) {
    if (!procs.ok) {
      out.push(
        `Process table: couldn't read${procs.error ? ` (${safeText(procs.error)})` : ""}; sessions and memory use are unknown.`,
      );
    }
    out.push(`Memguard: ${safeText(memguardLine(procs.memguard))}`);
    for (const warning of procs.memguard.warnings) {
      out.push(`- Memguard warning: ${safeText(warning)}`);
    }
  }
  for (const problem of problems) {
    out.push(`- Problem: ${safeText(problem)}`);
  }
  return out;
}

function formatCompactHostAndIncidentStatus(
  hostLoad: HostLoadStatus | null | undefined,
  terminalIncidents: TerminalIncidentsState | null | undefined,
): string {
  let hostPart: string;
  if (!hostLoad) {
    hostPart = "host load not read";
  } else {
    const { sensor, governor, snapshot, procs, problems } = hostLoad;
    const notes: string[] = [];
    if (!governor.verdict.admit) {
      notes.push(`launches refused: ${safeText(governor.verdict.message)}`);
    } else if (governor.verdict.tier !== "clear") {
      notes.push(`governor ${governor.verdict.tier}`);
    }
    if (snapshot?.compressor_thrash) notes.push("compressor thrashing");
    if (procs && !procs.ok) notes.push("process table unreadable");
    if (procs?.memguard?.warn) notes.push("memguard warning");
    if (problems.length > 0) notes.push(`${problems.length} host problem(s)`);
    if (sensor.enabled === false) notes.push("sensor switched off");
    else if (sensor.state !== "fresh") {
      notes.push(`sensor ${sensorStateLabel(sensor.state, sensor.age_ms)}`);
    }
    hostPart =
      notes.length > 0
        ? `host load ${levelLabel(sensor.level)} (${notes.join("; ")})`
        : `host load ${levelLabel(sensor.level)} (sensor ${sensorStateLabel(sensor.state, sensor.age_ms)})`;
  }

  let incidentPart: string;
  if (!terminalIncidents) {
    incidentPart = "terminal incidents not loaded";
  } else if (terminalIncidents.loadError && terminalIncidents.incidents.length > 0) {
    incidentPart = `${terminalIncidents.incidents.length} terminal incident(s) recorded; error: ${safeText(terminalIncidents.loadError)}`;
  } else if (terminalIncidents.loadError) {
    incidentPart = `terminal incidents unavailable (${safeText(terminalIncidents.loadError)})`;
  } else if (terminalIncidents.incidents.length > 0) {
    incidentPart = `${terminalIncidents.incidents.length} terminal incident(s) recorded`;
  } else if (!terminalIncidents.loaded) {
    incidentPart = "terminal incidents still loading";
  } else {
    incidentPart = "0 terminal incidents";
  }

  return `Host & terminal status: ${hostPart}; ${incidentPart}.`;
}

/**
 * Full-page Health export for "Copy report": top-level Health verdict,
 * dependency/GitHub/dead-code findings, value-safe working-tree secrets,
 * terminal incidents, and host load readings.
 */
export function formatFullHealthReport(input: FullHealthReportInput): string {
  const verdict = computeTopLevelVerdict(input);
  const out: string[] = ["# Health report"];
  if (input.repoPath) out.push(`Repository: ${safeText(input.repoPath)}`);
  out.push(`Verdict: ${verdict.headline}`);

  const depsReport = formatHealthReport(
    input.report,
    input.repoPath,
    input.dependabot,
    input.codeScanning,
    input.deadCode,
    { omitConclusion: true },
  );
  out.push("", depsReport);
  const stamps = formatGithubFreshnessStamps(input);
  if (stamps.length > 0) out.push(...stamps);

  out.push("", ...formatSecretsSection(input.secrets));
  out.push("", ...formatTerminalIncidentsSection(input.terminalIncidents));
  out.push("", ...formatHostLoadSection(input.hostLoad));

  if (verdict.allClear) {
    out.push("", "All checked health domains completed with no findings.");
  }

  return out.join("\n");
}

/**
 * Repository-focused composite payload for "Fix with Manvi": top-level verdict,
 * dependency/GitHub/dead-code findings, metadata-only working-tree secrets, and
 * a compact one-line host load and terminal incident status summary.
 */
export function formatManviHealthReport(input: FullHealthReportInput): string {
  const verdict = computeTopLevelVerdict(input);
  const out: string[] = ["# Health report"];
  if (input.repoPath) out.push(`Repository: ${safeText(input.repoPath)}`);
  out.push(`Verdict: ${verdict.headline}`);

  const depsReport = formatHealthReport(
    input.report,
    input.repoPath,
    input.dependabot,
    input.codeScanning,
    input.deadCode,
    { omitConclusion: true },
  );
  out.push("", depsReport);
  const stamps = formatGithubFreshnessStamps(input);
  if (stamps.length > 0) out.push(...stamps);

  out.push("", ...formatSecretsSection(input.secrets));
  out.push(
    "",
    formatCompactHostAndIncidentStatus(input.hostLoad, input.terminalIncidents),
  );

  if (verdict.allClear) {
    out.push("", "All checked health domains completed with no findings.");
  }

  return out.join("\n");
}
