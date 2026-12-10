import type { ControlPlaneState } from "../client/ControlPlaneClient";
import type {
  ApprovalTicket,
  HarnessKind,
  ProbeGap,
  ProbeGapKind,
  SessionSnapshot,
} from "../protocol/types";

export type InboxSegment = "sessions" | "approvals" | "gaps";
export type InboxFilter = "all" | "attention" | HarnessKind;

export const PROBE_GAP_FOOTNOTE = "An unread or partial probe is not a quiet workspace.";

export const INBOX_SEGMENTS: ReadonlyArray<{ id: InboxSegment; label: string }> = [
  { id: "sessions", label: "Sessions" },
  { id: "approvals", label: "Approvals" },
  { id: "gaps", label: "Gaps" },
];

export const INBOX_FILTERS: ReadonlyArray<{ id: InboxFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "attention", label: "Attention" },
  { id: "claude", label: "Claude" },
  { id: "antigravity", label: "Antigravity" },
  { id: "codex", label: "Codex" },
  { id: "manvi", label: "Manvi" },
];

export interface SegmentCounts {
  readonly sessions: number;
  readonly approvals: number;
  readonly gaps: number;
  readonly blockingGaps: number;
}

export type FilterCounts = Readonly<Record<InboxFilter, number>>;

export interface UrgencyStripModel {
  readonly text: string;
  readonly targetSegment: "approvals" | "gaps";
  readonly tone: "warning" | "danger";
  readonly approvalCount: number;
  readonly blockingGapCount: number;
}

export interface EmptyStateModel {
  readonly title: string;
  readonly subtitle: string;
  readonly showClearFilter: boolean;
  readonly showPairAction: boolean;
}

const PROBE_GAP_URGENCY_RANK: Readonly<Record<ProbeGapKind, number>> = {
  failed: 0,
  skipped: 1,
  truncated: 2,
  stale: 3,
};

/** Returns true for blocking probe gaps that prevent reliable workspace visibility. */
export function isBlockingProbeGap(gap: ProbeGap): boolean {
  return gap.kind === "failed" || gap.kind === "skipped";
}

function getSessionUrgencyRank(session: SessionSnapshot): number {
  if (session.presence === "waiting_approval" || session.pending_approval_ids.length > 0) {
    return 0;
  }
  if (Boolean(session.attention)) {
    return 1;
  }
  if (session.presence === "running") {
    return 2;
  }
  return 3;
}

/**
 * Sorts sessions by operational urgency:
 * `waiting_approval` (or pending approvals) -> `attention` -> `running` -> other,
 * then `updated_at_ms` descending so the freshest activity surfaces first.
 */
export function sortSessionsByUrgency(
  sessions: readonly SessionSnapshot[],
): SessionSnapshot[] {
  return [...sessions].sort((a, b) => {
    const rankDiff = getSessionUrgencyRank(a) - getSessionUrgencyRank(b);
    if (rankDiff !== 0) return rankDiff;
    const updatedDiff = b.updated_at_ms - a.updated_at_ms;
    if (updatedDiff !== 0) return updatedDiff;
    return a.session_key.localeCompare(b.session_key);
  });
}

/**
 * Sorts open approval tickets by ascending `expires_at` so soonest-expiring
 * hardware-signed approval requests appear first.
 */
export function sortTicketsByUrgency(
  tickets: readonly ApprovalTicket[],
): ApprovalTicket[] {
  return [...tickets].sort((a, b) => {
    const expDiff = a.expires_at - b.expires_at;
    if (expDiff !== 0) return expDiff;
    const issuedDiff = a.issued_at - b.issued_at;
    if (issuedDiff !== 0) return issuedDiff;
    return a.ticket_id.localeCompare(b.ticket_id);
  });
}

/**
 * Sorts probe gaps with blocking kinds (`failed`, `skipped`) before partial/stale gaps.
 */
export function sortProbeGapsByUrgency(gaps: readonly ProbeGap[]): ProbeGap[] {
  return [...gaps].sort((a, b) => {
    const rankDiff = PROBE_GAP_URGENCY_RANK[a.kind] - PROBE_GAP_URGENCY_RANK[b.kind];
    if (rankDiff !== 0) return rankDiff;
    const labelDiff = a.label.localeCompare(b.label);
    if (labelDiff !== 0) return labelDiff;
    return a.id.localeCompare(b.id);
  });
}

export function sessionNeedsAttention(session: SessionSnapshot): boolean {
  return (
    Boolean(session.attention) ||
    session.pending_approval_ids.length > 0 ||
    session.presence === "waiting_approval"
  );
}

/** Filters and urgency-sorts sessions for the `Sessions` segment. */
export function filterSessions(
  sessions: readonly SessionSnapshot[],
  filter: InboxFilter,
): SessionSnapshot[] {
  const matched =
    filter === "all"
      ? sessions
      : filter === "attention"
        ? sessions.filter(sessionNeedsAttention)
        : sessions.filter((s) => s.harness === filter);
  return sortSessionsByUrgency(matched);
}

/** Filters and urgency-sorts open approval tickets for the `Approvals` segment. */
export function filterTickets(
  tickets: readonly ApprovalTicket[],
  filter: InboxFilter,
): ApprovalTicket[] {
  const matched =
    filter === "all" || filter === "attention"
      ? tickets
      : tickets.filter((t) => t.harness === filter);
  return sortTicketsByUrgency(matched);
}

function probeGapMatchesHarness(
  gap: ProbeGap,
  harness: HarnessKind,
  harnessesByRepoPath: ReadonlyMap<string, ReadonlySet<HarnessKind>>,
): boolean {
  const repoHarnesses = harnessesByRepoPath.get(gap.repo_path);
  if (repoHarnesses?.has(harness)) {
    return true;
  }
  const needle = harness.toLowerCase();
  return (
    gap.label.toLowerCase().includes(needle) ||
    gap.reason.toLowerCase().includes(needle)
  );
}

function buildHarnessesByRepoPath(
  sessions: readonly SessionSnapshot[],
): Map<string, Set<HarnessKind>> {
  const map = new Map<string, Set<HarnessKind>>();
  for (const session of sessions) {
    let set = map.get(session.repo_path);
    if (!set) {
      set = new Set<HarnessKind>();
      map.set(session.repo_path, set);
    }
    set.add(session.harness);
  }
  return map;
}

/** Filters and urgency-sorts probe gaps for the `Gaps` segment. */
export function filterProbeGaps(
  gaps: readonly ProbeGap[],
  sessions: readonly SessionSnapshot[],
  filter: InboxFilter,
): ProbeGap[] {
  if (filter === "all") {
    return sortProbeGapsByUrgency(gaps);
  }
  if (filter === "attention") {
    return sortProbeGapsByUrgency(gaps.filter(isBlockingProbeGap));
  }
  const harnessesByRepoPath = buildHarnessesByRepoPath(sessions);
  return sortProbeGapsByUrgency(
    gaps.filter((gap) => probeGapMatchesHarness(gap, filter, harnessesByRepoPath)),
  );
}

/** Computes live badge counts for the three top-level Inbox segments. */
export function getSegmentCounts(
  state: Pick<ControlPlaneState, "sessions" | "openTickets" | "probeGaps">,
): SegmentCounts {
  let blockingGaps = 0;
  for (const gap of state.probeGaps) {
    if (isBlockingProbeGap(gap)) {
      blockingGaps += 1;
    }
  }
  return {
    sessions: state.sessions.length,
    approvals: state.openTickets.length,
    gaps: state.probeGaps.length,
    blockingGaps,
  };
}

/** Computes live counts for every secondary filter pill in the active segment. */
export function getFilterCounts(
  state: Pick<ControlPlaneState, "sessions" | "openTickets" | "probeGaps">,
  segment: InboxSegment,
): FilterCounts {
  const counts: Record<InboxFilter, number> = {
    all: 0,
    attention: 0,
    claude: 0,
    antigravity: 0,
    codex: 0,
    manvi: 0,
  };

  if (segment === "sessions") {
    counts.all = state.sessions.length;
    for (const s of state.sessions) {
      if (sessionNeedsAttention(s)) counts.attention += 1;
      counts[s.harness] += 1;
    }
    return counts;
  }

  if (segment === "approvals") {
    counts.all = state.openTickets.length;
    counts.attention = state.openTickets.length;
    for (const t of state.openTickets) {
      counts[t.harness] += 1;
    }
    return counts;
  }

  // Gaps segment
  counts.all = state.probeGaps.length;
  const harnessesByRepoPath = buildHarnessesByRepoPath(state.sessions);
  const harnesses: readonly HarnessKind[] = ["claude", "antigravity", "codex", "manvi"];
  for (const gap of state.probeGaps) {
    if (isBlockingProbeGap(gap)) counts.attention += 1;
    for (const harness of harnesses) {
      if (probeGapMatchesHarness(gap, harness, harnessesByRepoPath)) {
        counts[harness] += 1;
      }
    }
  }
  return counts;
}

/** Formats a compact relative expiry label for an approval ticket timestamp (Unix seconds). */
export function formatTicketExpiry(expiresAtSec: number, nowSec: number): string {
  const remaining = expiresAtSec - nowSec;
  if (remaining <= 0) return "expired";
  if (remaining < 60) return "expiring in <1m";
  if (remaining < 3600) return `expiring in ${Math.ceil(remaining / 60)}m`;
  return `expiring in ${Math.round(remaining / 3600)}h`;
}

/**
 * Builds the one-line pinned urgency strip shown on the `Sessions` segment
 * whenever pending approvals or blocking probe gaps exist.
 */
export function getUrgencyStripModel(
  openTickets: readonly ApprovalTicket[],
  probeGaps: readonly ProbeGap[],
  nowSec: number = Math.floor(Date.now() / 1000),
): UrgencyStripModel | null {
  const sortedTickets = sortTicketsByUrgency(openTickets);
  const blockingGapCount = probeGaps.filter(isBlockingProbeGap).length;
  const approvalCount = sortedTickets.length;

  if (approvalCount === 0 && blockingGapCount === 0) {
    return null;
  }

  const parts: string[] = [];
  if (approvalCount > 0) {
    const earliest = sortedTickets[0];
    const expiryLabel = formatTicketExpiry(earliest.expires_at, nowSec);
    parts.push(
      `${approvalCount} ${approvalCount === 1 ? "approval" : "approvals"} (${expiryLabel})`,
    );
  }
  if (blockingGapCount > 0) {
    parts.push(
      `${blockingGapCount} blocking ${blockingGapCount === 1 ? "gap" : "gaps"}`,
    );
  }

  return {
    text: parts.join(" • "),
    targetSegment: approvalCount > 0 ? "approvals" : "gaps",
    tone: approvalCount > 0 ? "warning" : "danger",
    approvalCount,
    blockingGapCount,
  };
}

function getFilterLabel(filter: InboxFilter): string {
  return INBOX_FILTERS.find((f) => f.id === filter)?.label ?? filter;
}

function getSegmentNoun(segment: InboxSegment): string {
  switch (segment) {
    case "sessions":
      return "sessions";
    case "approvals":
      return "approvals";
    case "gaps":
      return "probe gaps";
  }
}

/**
 * Computes contextual empty-state copy so paired users with a zero-match filter
 * get a `Clear filter` action rather than desktop pairing instructions.
 */
export function getEmptyStateModel(params: {
  segment: InboxSegment;
  filter: InboxFilter;
  segmentTotal: number;
  isPairedOrConnected: boolean;
}): EmptyStateModel {
  const { segment, filter, segmentTotal, isPairedOrConnected } = params;
  const segmentNoun = getSegmentNoun(segment);

  if (filter !== "all") {
    const filterLabel = getFilterLabel(filter);
    return {
      title: `No ${segmentNoun} match "${filterLabel}"`,
      subtitle:
        segmentTotal > 0
          ? `There ${segmentTotal === 1 ? "is" : "are"} ${segmentTotal} ${segmentNoun} in this tab under other filters.`
          : `No ${segmentNoun} are currently active for ${filterLabel}.`,
      showClearFilter: true,
      showPairAction: false,
    };
  }

  if (!isPairedOrConnected) {
    return {
      title: `No ${segmentNoun} yet`,
      subtitle:
        "Pair a desktop running `wayloded --relay` (Geek / Squad / Enterprise) to view live Claude, Antigravity, Codex, and Manvi sessions.",
      showClearFilter: false,
      showPairAction: true,
    };
  }

  switch (segment) {
    case "sessions":
      return {
        title: "No active sessions",
        subtitle:
          "Active Claude, Antigravity, Codex, and Manvi sessions from your paired desktop will appear here.",
        showClearFilter: false,
        showPairAction: false,
      };
    case "approvals":
      return {
        title: "No pending approvals",
        subtitle:
          "Hardware-signed approval requests will appear here when an agent awaits confirmation.",
        showClearFilter: false,
        showPairAction: false,
      };
    case "gaps":
      return {
        title: "No probe gaps",
        subtitle: "All workspace probes are up to date.",
        showClearFilter: false,
        showPairAction: false,
      };
  }
}
