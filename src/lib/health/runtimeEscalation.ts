/**
 * View-model for the compact above-the-fold runtime escalation strip
 * (`RuntimeEscalationBanner.svelte`).
 *
 * Pure so every escalation state — paused builds, steward throttling, killed
 * terminal sessions, reopenable ledger offers, unverified runtime telemetry,
 * and calm silence — is unit-tested independently of the DOM.
 */
import { pausedTrees, type ReliefOutcome } from "./hostRelief";
import { healthSectionDomId } from "./sections";
import {
  worstTone,
  type HealthFacet,
  type HealthSummary,
  type HealthTone,
} from "./summary";
import { reopenableOffers, topLevelOffers, type SessionLedgerOffer } from "../terminal/sessionLedger";
import type { TerminalIncident } from "../terminal/incident";
import type { HostLoadStatus } from "../stores/hostLoadStore";
import type { ManviStewardStatus } from "../steward/types";

export type RuntimeSectionId = "host-load" | "terminal-incidents";
export type RuntimeRecoveryAction = "resume-all" | "reopen-all";

export interface RuntimeEscalationModel {
  tone: HealthTone;
  targetSection: RuntimeSectionId;
  jumpLabel: string;
  headline: string;
  affectedLabel: string | null;
  secondaryLabel: string | null;
  primaryAction: RuntimeRecoveryAction | null;
  primaryActionLabel: string | null;
}

export interface RuntimeEscalationInput {
  summary: HealthSummary;
  incidents: readonly TerminalIncident[];
  ledgerOffers: readonly SessionLedgerOffer[];
  hostLoad: HostLoadStatus | null;
  relief: ReliefOutcome | null;
  steward: ManviStewardStatus | null;
}

const TONE_PRIORITY: Readonly<Record<HealthTone, number>> = Object.freeze({
  clear: 0,
  note: 1,
  unknown: 2,
  warn: 3,
  critical: 4,
});

/** Whether a runtime facet tone warrants surfacing the escalation banner. */
export function isEscalatedTone(tone: HealthTone | undefined): boolean {
  return tone === "critical" || tone === "warn" || tone === "unknown";
}

function pausedBuildCount(relief: ReliefOutcome | null): number {
  if (!relief || (relief.state !== "fresh" && relief.state !== "stale")) return 0;
  return pausedTrees(relief.status).length;
}

function hostLoadHeadline(
  facet: HealthFacet,
  hostLoad: HostLoadStatus | null,
  relief: ReliefOutcome | null,
  steward: ManviStewardStatus | null,
): { headline: string; affectedLabel: string | null } {
  const paused = pausedBuildCount(relief);
  if (paused > 0) {
    const stale = relief?.state === "stale" ? " (supervisor stale)" : "";
    return {
      headline: `Memory protection paused ${paused} ${paused === 1 ? "build" : "builds"}${stale}`,
      affectedLabel: `${paused} paused`,
    };
  }
  if (steward?.critical_throttle_active) {
    const count = steward.throttled_count;
    return {
      headline:
        count > 0
          ? `Manvi steward throttled ${count} agent ${count === 1 ? "worker" : "workers"}`
          : "Manvi steward critical slowdown active",
      affectedLabel: count > 0 ? `${count} throttled` : null,
    };
  }
  if (relief?.state === "unreadable") {
    return {
      headline: "Memory protection status couldn't be read",
      affectedLabel: "unverified",
    };
  }
  if (relief?.state === "stale") {
    return {
      headline: "Memory protection status is stale",
      affectedLabel: "unverified",
    };
  }
  if (hostLoad && !hostLoad.governor.verdict.admit) {
    return {
      headline: "Host load governor is refusing new runs",
      affectedLabel: hostLoad.governor.verdict.binding?.replaceAll("_", " ") ?? null,
    };
  }
  if (hostLoad?.sensor.level === "critical") {
    return {
      headline: "Kernel memory pressure is critical",
      affectedLabel: "critical",
    };
  }
  if (hostLoad?.procs?.orphans.length) {
    const count = hostLoad.procs.orphans.length;
    return {
      headline: `${count} orphaned CPU-busy ${count === 1 ? "process" : "processes"} in worktrees`,
      affectedLabel: `${count} ${count === 1 ? "orphan" : "orphans"}`,
    };
  }
  return {
    headline: `Host load: ${facet.value}`,
    affectedLabel: null,
  };
}

function terminalHeadline(
  facet: HealthFacet,
  incidents: readonly TerminalIncident[],
  ledgerOffers: readonly SessionLedgerOffer[],
): { headline: string; affectedLabel: string | null } {
  const reopenable = reopenableOffers(topLevelOffers(ledgerOffers)).length;
  const killedSessions = incidents.reduce((sum, item) => sum + item.session_ids.length, 0);
  const unreadable = ledgerOffers.filter((offer) => offer.end_state === "unreadable").length;

  if (incidents.length > 0 && reopenable > 0) {
    return {
      headline: `${killedSessions || incidents.length} terminal ${(killedSessions || incidents.length) === 1 ? "session" : "sessions"} killed outside Waylode`,
      affectedLabel: `${reopenable} reopenable`,
    };
  }
  if (incidents.length > 0) {
    const count = killedSessions || incidents.length;
    return {
      headline: `${count} terminal ${count === 1 ? "session" : "sessions"} killed outside Waylode`,
      affectedLabel: `${incidents.length} ${incidents.length === 1 ? "incident" : "incidents"}`,
    };
  }
  if (reopenable > 0) {
    return {
      headline: `${reopenable} interrupted agent ${reopenable === 1 ? "session" : "sessions"} ready to reopen`,
      affectedLabel: `${reopenable} reopenable`,
    };
  }
  if (unreadable > 0) {
    return {
      headline: `${unreadable} corrupt session ledger ${unreadable === 1 ? "entry" : "entries"}`,
      affectedLabel: `${unreadable} unreadable`,
    };
  }
  return {
    headline: `Terminal incidents: ${facet.value}`,
    affectedLabel: null,
  };
}

/**
 * Returns the compact escalation banner model when either `terminal-incidents`
 * or `host-load` is in `warn`, `critical`, or `unknown` tone, or `null` when
 * both runtime facets are calm.
 */
export function buildRuntimeEscalation(
  input: RuntimeEscalationInput,
): RuntimeEscalationModel | null {
  const hostFacet = input.summary.facets.find((facet) => facet.id === "host-load");
  const termFacet = input.summary.facets.find((facet) => facet.id === "terminal-incidents");

  const hostActive = Boolean(hostFacet && isEscalatedTone(hostFacet.tone));
  const termActive = Boolean(termFacet && isEscalatedTone(termFacet.tone));
  if (!hostActive && !termActive) return null;

  const paused = pausedBuildCount(input.relief);
  const canResumeAll = paused > 0 || input.relief?.state === "unreadable";
  const reopenableCount = reopenableOffers(topLevelOffers(input.ledgerOffers)).length;

  let targetSection: RuntimeSectionId;
  if (hostActive && !termActive) {
    targetSection = "host-load";
  } else if (termActive && !hostActive) {
    targetSection = "terminal-incidents";
  } else {
    const hostRank = TONE_PRIORITY[hostFacet!.tone];
    const termRank = TONE_PRIORITY[termFacet!.tone];
    if (hostRank > termRank) targetSection = "host-load";
    else if (termRank > hostRank) targetSection = "terminal-incidents";
    else targetSection = canResumeAll ? "host-load" : "terminal-incidents";
  }

  const tone = worstTone(
    [
      hostActive ? hostFacet!.tone : "clear",
      termActive ? termFacet!.tone : "clear",
    ],
  );

  const primary =
    targetSection === "host-load"
      ? hostLoadHeadline(hostFacet!, input.hostLoad, input.relief, input.steward)
      : terminalHeadline(termFacet!, input.incidents, input.ledgerOffers);

  const secondaryLabel =
    hostActive && termActive
      ? targetSection === "host-load"
        ? `Terminal incidents: ${termFacet!.value}`
        : `Host load: ${hostFacet!.value}`
      : null;

  let primaryAction: RuntimeRecoveryAction | null = null;
  let primaryActionLabel: string | null = null;
  if (targetSection === "host-load" && canResumeAll) {
    primaryAction = "resume-all";
    primaryActionLabel = "Resume all";
  } else if (targetSection === "terminal-incidents" && reopenableCount > 0) {
    primaryAction = "reopen-all";
    primaryActionLabel = "Reopen all";
  } else if (canResumeAll) {
    primaryAction = "resume-all";
    primaryActionLabel = "Resume all";
  } else if (reopenableCount > 0) {
    primaryAction = "reopen-all";
    primaryActionLabel = "Reopen all";
  }

  return {
    tone,
    targetSection,
    jumpLabel: targetSection === "host-load" ? "Inspect Host load" : "Jump to Terminal incidents",
    headline: primary.headline,
    affectedLabel: primary.affectedLabel,
    secondaryLabel,
    primaryAction,
    primaryActionLabel,
  };
}

/** Scrolls smoothly to a catalog Health section and moves keyboard focus to it. */
export function jumpToHealthSection(id: string): void {
  const target = document.getElementById(healthSectionDomId(id));
  if (!target) return;
  target.scrollIntoView({ behavior: "smooth", block: "start" });
  target.focus({ preventScroll: true });
}
