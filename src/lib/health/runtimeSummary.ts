/**
 * Runtime (Agent & host) health verdict for the Health view.
 *
 * `summarizeHealth` in `summary.ts` intentionally stays scoped to the 7
 * repository facets. This module owns the machine-wide runtime track:
 * externally killed terminal sessions & durable session ledger recovery,
 * host load & Manvi system steward throttling, and memory-protection relief.
 *
 * It upholds the same honesty invariant as `summarizeHealth`:
 *  - `unknown` ranks above `clear` and `note`, so an unreadable or stale
 *    runtime sensor can never produce an all-clear.
 *  - `clearClaimable` is true only when every runtime facet is `clear`.
 *  - Every non-clear facet carries an explicit caveat naming why.
 */

import {
  pausedTrees,
  reliefEnding,
  reliefHeadline,
  reliefSummary,
  type ReliefOutcome,
} from "./hostRelief";
import { worstTone, type HealthFacet, type HealthTone } from "./summary";
import type { TerminalIncidentsState } from "./terminalIncidents";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import type { ManviStewardStatus } from "../steward/types";
import type { SessionLedgerStoreState } from "../terminal/sessionLedger";

export interface RuntimeHealthSummary {
  tone: HealthTone;
  headline: string;
  facets: HealthFacet[];
  caveats: string[];
  clearClaimable: boolean;
}

export interface RuntimeHealthSummaryInput {
  terminalIncidents: TerminalIncidentsState;
  sessionLedger: SessionLedgerStoreState;
  hostLoad: HostLoadStatus | null;
  hostLoadError?: string | null;
  steward: ManviStewardStatus | null;
  hostRelief: ReliefOutcome | null;
}

const RUNTIME_HEADLINE_PREFIX: Readonly<Record<HealthTone, string>> = Object.freeze({
  critical: "Action needed",
  warn: "Review",
  unknown: "Not established",
  note: "No findings, with notes",
  clear: "",
});

interface ScoredFacet {
  facet: HealthFacet;
  caveats: string[];
}

function terminalIncidentsFacet(
  state: TerminalIncidentsState,
  ledger: SessionLedgerStoreState,
): ScoredFacet {
  const id = "terminal-incidents";
  const label = "Terminal incidents";
  const tones: HealthTone[] = [];
  const caveats: string[] = [];

  const incidentCount = state.incidents.length;
  const killedSessions = state.incidents.reduce(
    (sum, incident) => sum + incident.session_ids.length,
    0,
  );
  const unreadableCount = Math.max(
    ledger.unreadable_count,
    ledger.offers.filter((offer) => offer.end_state === "unreadable").length,
  );
  const rowErrorCount = ledger.offers.filter(
    (offer) =>
      typeof offer.last_error === "string" && offer.last_error.trim().length > 0,
  ).length;
  const unreconciled = ledger.reconcile_pending === true;

  if (incidentCount > 0) {
    tones.push("critical");
    const sessionDetail =
      killedSessions > 0
        ? ` (${killedSessions} ${killedSessions === 1 ? "session" : "sessions"} ended externally)`
        : "";
    caveats.push(
      `${incidentCount} terminal ${incidentCount === 1 ? "incident" : "incidents"}${sessionDetail}.`,
    );
  }

  if (unreadableCount > 0) {
    tones.push("warn");
    caveats.push(
      `${unreadableCount} corrupt session ledger ${unreadableCount === 1 ? "row" : "rows"} couldn't be read.`,
    );
  }

  if (rowErrorCount > 0) {
    tones.push("warn");
    caveats.push(
      `${rowErrorCount} session recovery ${rowErrorCount === 1 ? "error" : "errors"} reported in the ledger.`,
    );
  }

  if (unreconciled) {
    tones.push("unknown");
    caveats.push(
      "Session ledger has not finished reconciling against live processes.",
    );
  }

  if (state.loadError && state.loadError.trim().length > 0) {
    tones.push("unknown");
    caveats.push(`Terminal incidents couldn't be read: ${state.loadError.trim()}.`);
  }

  if (ledger.error && ledger.error.trim().length > 0) {
    tones.push("unknown");
    caveats.push(`Session ledger couldn't be read: ${ledger.error.trim()}.`);
  }

  if (!state.loaded && tones.length === 0) {
    tones.push("unknown");
    caveats.push("Terminal incidents have not finished loading yet.");
  }

  const tone = tones.length > 0 ? worstTone(tones) : "clear";
  let value = "none";
  if (incidentCount > 0) {
    value =
      killedSessions > 0
        ? `${killedSessions} killed`
        : `${incidentCount} ${incidentCount === 1 ? "incident" : "incidents"}`;
  } else if (unreadableCount > 0) {
    value = `${unreadableCount} corrupt`;
  } else if (rowErrorCount > 0) {
    value = `${rowErrorCount} recovery ${rowErrorCount === 1 ? "error" : "errors"}`;
  } else if (unreconciled) {
    value = "unreconciled";
  } else if (state.loadError || ledger.error) {
    value = "unavailable";
  } else if (!state.loaded) {
    value = "checking";
  }

  return {
    facet: {
      id,
      label,
      value,
      tone,
      caveat: caveats.length > 0 ? caveats.join(" ") : undefined,
    },
    caveats,
  };
}

function hostLoadFacet(
  status: HostLoadStatus | null,
  hostLoadError: string | null | undefined,
  steward: ManviStewardStatus | null,
): ScoredFacet {
  const id = "host-load";
  const label = "Host load";
  const tones: HealthTone[] = [];
  const caveats: string[] = [];

  const stewardThrottled = steward?.critical_throttle_active === true;
  if (stewardThrottled) {
    tones.push("critical");
    const count = steward.throttled_count;
    caveats.push(
      count > 0
        ? `Manvi steward critical slowdown is active (${count} agent ${count === 1 ? "worker" : "workers"} throttled).`
        : "Manvi steward critical slowdown is active.",
    );
  }

  if (hostLoadError && hostLoadError.trim().length > 0) {
    tones.push("unknown");
    caveats.push(`Host load couldn't be read: ${hostLoadError.trim()}.`);
  }

  if (!status) {
    if (!hostLoadError) {
      tones.push("unknown");
      caveats.push("Host load status has not been read yet.");
    }
    const tone = worstTone(tones);
    const value = stewardThrottled
      ? "throttled"
      : hostLoadError
        ? "unavailable"
        : "not checked";
    return {
      facet: {
        id,
        label,
        value,
        tone,
        caveat: caveats.join(" "),
      },
      caveats,
    };
  }

  const { sensor, governor, procs, snapshot } = status;
  const { verdict } = governor;
  const sensorDisabled = sensor.enabled === false;
  const sensorUnavailable =
    status.platform === "unavailable" ||
    sensor.state === "dead" ||
    sensor.state === "stale_old" ||
    verdict.reason === "sensor_unavailable";
  const sensorStaleRecent = sensor.state === "stale_recent";

  if (sensorDisabled) {
    tones.push("unknown");
    caveats.push("Host load sampling is switched off in Settings.");
  } else if (sensorUnavailable) {
    tones.push("unknown");
    caveats.push(
      sensor.reason?.trim() ||
        "Host load sensor is unavailable or stale; memory pressure is unknown.",
    );
  } else if (sensorStaleRecent) {
    tones.push("unknown");
    caveats.push("Host load sensor is stale; readings may be out of date.");
  }

  const pressure = status.pressure !== "unavailable" ? status.pressure : sensor.level;
  if (pressure === "critical") {
    tones.push("critical");
    caveats.push("Kernel memory pressure is critical.");
  } else if (pressure === "warn") {
    tones.push("warn");
    caveats.push("Kernel memory pressure is at warning level.");
  } else if (status.pressure === "unavailable" && !sensorDisabled && !sensorUnavailable) {
    tones.push("unknown");
    caveats.push("Memory pressure reading is unavailable.");
  }

  if (!verdict.admit) {
    tones.push("critical");
    caveats.push(
      verdict.message?.trim()
        ? `Governor is refusing new launches: ${verdict.message.trim()}.`
        : "Governor is refusing new launches.",
    );
  } else if (verdict.tier === "severe") {
    tones.push("critical");
    caveats.push(
      verdict.binding
        ? `Host load is severe (${verdict.binding.replaceAll("_", " ")}).`
        : "Host load tier is severe.",
    );
  } else if (verdict.tier === "elevated" || verdict.shed.background || verdict.shed.reactive) {
    tones.push("warn");
    caveats.push(
      verdict.message?.trim()
        ? `Host load is elevated: ${verdict.message.trim()}.`
        : "Host load is elevated and shedding background work.",
    );
  }

  if (snapshot?.compressor_thrash) {
    tones.push("warn");
    caveats.push("Memory compressor is thrashing.");
  }

  if (governor.disk_fill?.tier === "severe") {
    tones.push("critical");
    caveats.push(
      `Disk fill rate is severe (about ${Math.max(0, Math.round(governor.disk_fill.eta_min))} min to floor).`,
    );
  } else if (governor.disk_fill?.tier === "elevated") {
    tones.push("warn");
    caveats.push(
      `Disk fill rate is elevated (about ${Math.max(0, Math.round(governor.disk_fill.eta_min))} min to floor).`,
    );
  }

  if (procs && !procs.ok) {
    tones.push("unknown");
    caveats.push(
      procs.error?.trim()
        ? `Couldn't read the process table: ${procs.error.trim()}.`
        : "Couldn't read the process table; sessions and memory use are unknown.",
    );
  }

  const memguardWarn = Boolean(procs?.memguard.warn || snapshot?.memguard_warn);
  if (memguardWarn) {
    tones.push("warn");
    const warnings = procs?.memguard.warnings.filter((w) => w.trim().length > 0) ?? [];
    caveats.push(
      warnings.length > 0 ? warnings.join(" ") : "Memguard reported a warning.",
    );
  }

  const orphanCount = procs ? procs.orphans.length : (snapshot?.orphans ?? 0);
  if (orphanCount > 0) {
    tones.push("warn");
    caveats.push(
      `${orphanCount} orphaned CPU-busy ${orphanCount === 1 ? "process" : "processes"} detected.`,
    );
  }

  for (const problem of status.problems ?? []) {
    const trimmed = problem.trim();
    if (trimmed.length > 0) {
      tones.push("warn");
      caveats.push(trimmed);
    }
  }

  const tone = tones.length > 0 ? worstTone(tones) : "clear";
  let value = "normal";
  if (tone === "critical") {
    if (!verdict.admit) value = "refusing";
    else if (pressure === "critical") value = "critical";
    else if (stewardThrottled) value = "throttled";
    else if (governor.disk_fill?.tier === "severe") value = "disk filling";
    else value = "severe";
  } else if (tone === "warn") {
    if (pressure === "warn") value = "pressure warn";
    else if (verdict.tier === "elevated") value = "elevated";
    else if (governor.disk_fill?.tier === "elevated") value = "disk filling";
    else if (snapshot?.compressor_thrash) value = "thrashing";
    else if (orphanCount > 0) value = `${orphanCount} ${orphanCount === 1 ? "orphan" : "orphans"}`;
    else if (memguardWarn) value = "memguard warn";
    else value = "warning";
  } else if (tone === "unknown") {
    if (sensorDisabled) value = "switched off";
    else if (procs && !procs.ok) value = "procs unreadable";
    else if (sensorStaleRecent || sensor.state === "stale_old") value = "stale";
    else value = "unavailable";
  }

  return {
    facet: {
      id,
      label,
      value,
      tone,
      caveat: caveats.length > 0 ? caveats.join(" ") : undefined,
    },
    caveats,
  };
}

function hostReliefFacet(outcome: ReliefOutcome | null): ScoredFacet {
  const id = "host-relief";
  const label = "Memory protection";

  if (!outcome) {
    const caveat = "Memory protection status has not been read yet.";
    return {
      facet: { id, label, value: "checking", tone: "unknown", caveat },
      caveats: [caveat],
    };
  }

  if (outcome.state === "absent") {
    return {
      facet: { id, label, value: "idle", tone: "clear" },
      caveats: [],
    };
  }

  if (outcome.state === "unreadable") {
    const reason = outcome.reason?.trim() || "reason not reported";
    const caveat = `Memory protection status couldn't be read: ${reason}.`;
    return {
      facet: { id, label, value: "unreadable", tone: "unknown", caveat },
      caveats: [caveat],
    };
  }

  const tones: HealthTone[] = [];
  const caveats: string[] = [];
  const { status } = outcome;
  const summary = reliefSummary(status);
  const pausedCount = pausedTrees(status).length;
  const endingCount = reliefEnding(status).length;

  if (outcome.state === "stale") {
    tones.push("unknown");
    caveats.push(reliefHeadline(outcome));
  }

  if (pausedCount > 0) {
    tones.push("critical");
    if (outcome.state === "fresh") {
      caveats.push(reliefHeadline(outcome));
    } else {
      caveats.push(
        `${pausedCount} build or test ${pausedCount === 1 ? "tree was" : "trees were"} last reported paused.`,
      );
    }
  } else if (endingCount > 0) {
    tones.push("critical");
    if (outcome.state === "fresh") {
      caveats.push(reliefHeadline(outcome));
    } else {
      caveats.push(
        `${endingCount} build or test ${endingCount === 1 ? "tree was" : "trees were"} asked to end and not yet confirmed gone.`,
      );
    }
  }

  if (summary.failedToAct) {
    tones.push("critical");
    caveats.push(
      `Memory protection tried to act and failed on ${status.failures.length} process(es).`,
    );
  } else if (status.failures.length > 0) {
    tones.push("warn");
    caveats.push(
      `Memory protection couldn't pause or resume ${status.failures.length} process(es).`,
    );
  }

  if (status.cap_hits > 0) {
    tones.push("warn");
    caveats.push(
      `Memory protection hit its 10-minute pause limit ${status.cap_hits} ${status.cap_hits === 1 ? "time" : "times"} while memory was still tight.`,
    );
  }

  if (summary.slowed > 0) {
    tones.push("warn");
    caveats.push(
      `${summary.slowed} agent ${summary.slowed === 1 ? "process is" : "processes are"} slowed by memory protection.`,
    );
  }

  if (
    pausedCount === 0 &&
    endingCount === 0 &&
    summary.slowed === 0 &&
    !summary.failedToAct &&
    (summary.offers.length > 0 ||
      summary.wouldPause.length > 0 ||
      summary.wouldSlow > 0 ||
      !summary.idle)
  ) {
    tones.push("warn");
    if (outcome.state === "fresh") {
      caveats.push(reliefHeadline(outcome));
    } else {
      caveats.push("Memory protection was engaged on its last update.");
    }
  }

  const tone = tones.length > 0 ? worstTone(tones) : "clear";
  let value = "idle";
  if (outcome.state === "stale") {
    value = pausedCount > 0 ? `${pausedCount} paused, stale` : "stale";
  } else if (pausedCount > 0) {
    value = `${pausedCount} paused`;
  } else if (endingCount > 0) {
    value = `${endingCount} ending`;
  } else if (summary.failedToAct) {
    value = "action failed";
  } else if (summary.slowed > 0) {
    value = `${summary.slowed} slowed`;
  } else if (status.failures.length > 0) {
    value = `${status.failures.length} ${status.failures.length === 1 ? "failure" : "failures"}`;
  } else if (status.cap_hits > 0) {
    value = `${status.cap_hits} cap ${status.cap_hits === 1 ? "hit" : "hits"}`;
  } else if (summary.offers.length > 0) {
    value = `${summary.offers.length} offered`;
  } else if (summary.wouldPause.length > 0 || summary.wouldSlow > 0) {
    value = "advising";
  } else if (!summary.idle) {
    value = "engaged";
  }

  return {
    facet: {
      id,
      label,
      value,
      tone,
      caveat: caveats.length > 0 ? caveats.join(" ") : undefined,
    },
    caveats,
  };
}

/**
 * Derive the machine-wide Agent & host verdict from live runtime stores.
 *
 * Pure so unit tests can exercise every terminal, host load, steward, and
 * memory-protection state without mounting Tauri IPC.
 */
export function summarizeRuntimeHealth(
  input: RuntimeHealthSummaryInput,
): RuntimeHealthSummary {
  const scored: ScoredFacet[] = [
    terminalIncidentsFacet(input.terminalIncidents, input.sessionLedger),
    hostLoadFacet(input.hostLoad, input.hostLoadError, input.steward),
    hostReliefFacet(input.hostRelief),
  ];

  const facets = scored.map((entry) => entry.facet);
  const tone = worstTone(facets.map((facet) => facet.tone));
  const caveats = scored.flatMap((entry) => entry.caveats);

  const worstFacets = facets.filter((facet) => facet.tone === tone);
  const list = worstFacets
    .map((facet) => `${facet.label} ${facet.value}`)
    .join(" · ");

  const headline =
    tone === "clear"
      ? "Agent and host checks are clear."
      : `${RUNTIME_HEADLINE_PREFIX[tone]}: ${list}`;

  return {
    tone,
    headline,
    facets,
    caveats,
    clearClaimable: tone === "clear",
  };
}
