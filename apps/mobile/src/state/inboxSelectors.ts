import type { ControlPlaneState } from "../client/ControlPlaneClient";
import type {
  ApprovalTicket,
  HarnessKind,
  ProbeGap,
  ProbeGapKind,
  SessionSnapshot,
} from "../protocol/types";

export type InboxFilter = "all" | "approvals" | "attention" | "gaps" | HarnessKind;

export const INBOX_FILTERS: ReadonlyArray<{ id: InboxFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "approvals", label: "Approvals" },
  { id: "attention", label: "Attention" },
  { id: "gaps", label: "Gaps" },
  { id: "claude", label: "Claude" },
  { id: "antigravity", label: "Antigravity" },
  { id: "codex", label: "Codex" },
  { id: "manvi", label: "Manvi" },
];

const PROBE_GAP_PRIORITY: Record<ProbeGapKind, number> = {
  failed: 0,
  skipped: 1,
  truncated: 2,
  stale: 3,
};

function isHarnessFilter(filter: InboxFilter): filter is HarnessKind {
  return (
    filter === "claude" ||
    filter === "antigravity" ||
    filter === "codex" ||
    filter === "manvi"
  );
}

/**
 * Checks whether a session currently has a pending approval, either via its
 * synchronized `pending_approval_ids` or a matching live open ticket.
 */
export function sessionHasPendingApproval(
  session: SessionSnapshot,
  openTicketSessionIds?: ReadonlySet<string>,
): boolean {
  if (session.pending_approval_ids.length > 0) {
    return true;
  }
  if (!openTicketSessionIds || openTicketSessionIds.size === 0) {
    return false;
  }
  if (openTicketSessionIds.has(session.session_key)) {
    return true;
  }
  return (
    session.provider_session_id !== undefined &&
    openTicketSessionIds.has(session.provider_session_id)
  );
}

/**
 * Sorts pending approval tickets by ascending `expires_at` so the most urgent
 * expiring approvals always appear first.
 */
export function sortTicketsByUrgency(
  tickets: readonly ApprovalTicket[],
): ApprovalTicket[] {
  return [...tickets].sort((a, b) => {
    if (a.expires_at !== b.expires_at) {
      return a.expires_at - b.expires_at;
    }
    if (a.issued_at !== b.issued_at) {
      return a.issued_at - b.issued_at;
    }
    return a.ticket_id.localeCompare(b.ticket_id);
  });
}

/**
 * Sorts probe gaps with blocking gaps (`failed`, `skipped`) ahead of partial
 * or stale probes (`truncated`, `stale`).
 */
export function sortProbeGapsByUrgency(gaps: readonly ProbeGap[]): ProbeGap[] {
  return [...gaps].sort((a, b) => {
    const rankDiff = PROBE_GAP_PRIORITY[a.kind] - PROBE_GAP_PRIORITY[b.kind];
    if (rankDiff !== 0) {
      return rankDiff;
    }
    const labelDiff = a.label.localeCompare(b.label);
    if (labelDiff !== 0) {
      return labelDiff;
    }
    return a.id.localeCompare(b.id);
  });
}

function getSessionUrgencyTier(
  session: SessionSnapshot,
  openTicketSessionIds?: ReadonlySet<string>,
): number {
  if (
    session.presence === "waiting_approval" ||
    sessionHasPendingApproval(session, openTicketSessionIds)
  ) {
    return 0;
  }
  if (Boolean(session.attention)) {
    return 1;
  }
  if (session.presence === "running" || session.presence === "live") {
    return 2;
  }
  return 3;
}

/**
 * Sorts sessions by urgency tier (`waiting_approval`, `attention`, `running`,
 * then others) and descending `updated_at_ms` within each tier.
 */
export function sortSessionsByUrgency(
  sessions: readonly SessionSnapshot[],
  openTicketSessionIds?: ReadonlySet<string>,
): SessionSnapshot[] {
  return [...sessions].sort((a, b) => {
    const tierDiff =
      getSessionUrgencyTier(a, openTicketSessionIds) -
      getSessionUrgencyTier(b, openTicketSessionIds);
    if (tierDiff !== 0) {
      return tierDiff;
    }
    if (b.updated_at_ms !== a.updated_at_ms) {
      return b.updated_at_ms - a.updated_at_ms;
    }
    return a.session_key.localeCompare(b.session_key);
  });
}

export interface InboxViewModel {
  readonly tickets: readonly ApprovalTicket[];
  readonly gaps: readonly ProbeGap[];
  readonly sessions: readonly SessionSnapshot[];
  readonly showSessionsSection: boolean;
  readonly counts: Readonly<Record<InboxFilter, number>>;
}

/**
 * Computes filtered, urgency-sorted Inbox sections and live filter chip counts
 * from the current ControlPlaneState.
 */
export function selectInboxView(
  state: Pick<ControlPlaneState, "sessions" | "openTickets" | "probeGaps">,
  filter: InboxFilter,
): InboxViewModel {
  const openTicketSessionIds = new Set(state.openTickets.map((t) => t.session_id));

  const sortedAllTickets = sortTicketsByUrgency(state.openTickets);
  const sortedAllGaps = sortProbeGapsByUrgency(state.probeGaps);
  const sortedAllSessions = sortSessionsByUrgency(
    state.sessions,
    openTicketSessionIds,
  );

  const approvalSessions = sortedAllSessions.filter((s) =>
    sessionHasPendingApproval(s, openTicketSessionIds),
  );
  const attentionSessions = sortedAllSessions.filter(
    (s) => Boolean(s.attention) || sessionHasPendingApproval(s, openTicketSessionIds),
  );

  const counts: Record<InboxFilter, number> = {
    all: sortedAllSessions.length,
    approvals: Math.max(sortedAllTickets.length, approvalSessions.length),
    attention: attentionSessions.length,
    gaps: sortedAllGaps.length,
    claude: sortedAllSessions.filter((s) => s.harness === "claude").length,
    antigravity: sortedAllSessions.filter((s) => s.harness === "antigravity").length,
    codex: sortedAllSessions.filter((s) => s.harness === "codex").length,
    manvi: sortedAllSessions.filter((s) => s.harness === "manvi").length,
  };

  if (filter === "gaps") {
    return {
      tickets: [],
      gaps: sortedAllGaps,
      sessions: [],
      showSessionsSection: false,
      counts,
    };
  }

  if (filter === "approvals") {
    return {
      tickets: sortedAllTickets,
      gaps: [],
      sessions: approvalSessions,
      showSessionsSection: true,
      counts,
    };
  }

  if (filter === "attention") {
    return {
      tickets: sortedAllTickets,
      gaps: [],
      sessions: attentionSessions,
      showSessionsSection: true,
      counts,
    };
  }

  if (isHarnessFilter(filter)) {
    return {
      tickets: sortedAllTickets.filter((t) => t.harness === filter),
      gaps: [],
      sessions: sortedAllSessions.filter((s) => s.harness === filter),
      showSessionsSection: true,
      counts,
    };
  }

  return {
    tickets: sortedAllTickets,
    gaps: sortedAllGaps,
    sessions: sortedAllSessions,
    showSessionsSection: true,
    counts,
  };
}

export interface InboxEmptyState {
  readonly title: string;
  readonly subtitle: string;
  readonly showClearFilter: boolean;
}

/**
 * Returns an honest empty-state message for the active filter. Shows a
 * filter-specific message with a `Clear filter` action when a filter is active
 * and sessions exist or the relay is connected, rather than a misleading
 * desktop pairing prompt.
 */
export function getInboxEmptyState(
  state: Pick<
    ControlPlaneState,
    "connectionState" | "sessions" | "openTickets" | "probeGaps"
  >,
  filter: InboxFilter,
): InboxEmptyState {
  const hasDataOrConnected =
    state.sessions.length > 0 ||
    state.openTickets.length > 0 ||
    state.probeGaps.length > 0 ||
    state.connectionState === "connected";

  if (filter !== "all" && hasDataOrConnected) {
    if (filter === "gaps") {
      return {
        title: "No probe gaps",
        subtitle: "All workspace probes are currently healthy.",
        showClearFilter: true,
      };
    }
    if (filter === "approvals") {
      return {
        title: "No sessions awaiting approval",
        subtitle:
          "Pending approval requests will appear here when an agent pauses for sign-off.",
        showClearFilter: true,
      };
    }
    if (filter === "attention") {
      return {
        title: "No sessions need attention",
        subtitle: "All active sessions are running or idle without alerts.",
        showClearFilter: true,
      };
    }
    const label = INBOX_FILTERS.find((f) => f.id === filter)?.label ?? filter;
    return {
      title: `No ${label} sessions`,
      subtitle: `No active ${label} sessions match this filter right now.`,
      showClearFilter: true,
    };
  }

  if (filter !== "all") {
    const label = INBOX_FILTERS.find((f) => f.id === filter)?.label ?? filter;
    return {
      title: `No items match "${label}"`,
      subtitle:
        "Clear the active filter or pair a desktop running `wayloded --relay` to view live sessions.",
      showClearFilter: true,
    };
  }

  if (state.connectionState === "connected") {
    return {
      title: "No active sessions",
      subtitle:
        "Relay is connected. Start a Claude, Antigravity, Codex, or Manvi session on your paired desktop to see it here.",
      showClearFilter: false,
    };
  }

  return {
    title: "No active sessions",
    subtitle:
      "Pair a desktop running `wayloded --relay` (Geek / Squad / Enterprise) to view live Claude, Antigravity, Codex, and Manvi sessions.",
    showClearFilter: false,
  };
}

/**
 * Formats a ticket's `expires_at` (Unix seconds) into a compact countdown
 * string for approval cards.
 */
export function formatTicketExpiry(
  expiresAtSec: number,
  nowMs: number = Date.now(),
): string {
  const remainingSec = Math.floor(expiresAtSec - nowMs / 1000);
  if (remainingSec <= 0) {
    return "Expired";
  }
  if (remainingSec < 60) {
    return `Expires in ${remainingSec}s`;
  }
  const minutes = Math.ceil(remainingSec / 60);
  if (minutes < 60) {
    return `Expires in ${minutes}m`;
  }
  const hours = Math.floor(minutes / 60);
  const remMin = minutes % 60;
  return remMin > 0 ? `Expires in ${hours}h ${remMin}m` : `Expires in ${hours}h`;
}
