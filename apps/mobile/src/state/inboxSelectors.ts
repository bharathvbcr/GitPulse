import type { ControlPlaneState } from "../client/ControlPlaneClient";
import type {
  ApprovalTicket,
  HarnessKind,
  ProbeGap,
  ProbeGapKind,
  SessionSnapshot,
} from "../protocol/types";

export type InboxFilter = "all" | "approvals" | "attention" | "gaps" | HarnessKind;

export interface InboxFilterOption {
  readonly id: InboxFilter;
  readonly label: string;
}

export const INBOX_FILTERS: ReadonlyArray<InboxFilterOption> = [
  { id: "all", label: "All" },
  { id: "approvals", label: "Approvals" },
  { id: "attention", label: "Attention" },
  { id: "gaps", label: "Gaps" },
  { id: "claude", label: "Claude" },
  { id: "antigravity", label: "Antigravity" },
  { id: "codex", label: "Codex" },
  { id: "manvi", label: "Manvi" },
];

export const PROBE_GAP_SECTION_SUBTITLE =
  "An unread or partial probe is not a quiet workspace.";

export type InboxStateSlice = Pick<
  ControlPlaneState,
  "sessions" | "openTickets" | "probeGaps"
>;

export interface FilteredInbox {
  readonly openTickets: readonly ApprovalTicket[];
  readonly probeGaps: readonly ProbeGap[];
  readonly sessions: readonly SessionSnapshot[];
}

export type InboxFeedItem =
  | { readonly type: "filter_bar"; readonly id: "filter-bar" }
  | {
      readonly type: "section_header";
      readonly id: string;
      readonly title: string;
      readonly count: number;
      readonly subtitle?: string;
    }
  | { readonly type: "approval"; readonly id: string; readonly ticket: ApprovalTicket }
  | { readonly type: "probe_gap"; readonly id: string; readonly gap: ProbeGap }
  | { readonly type: "session"; readonly id: string; readonly session: SessionSnapshot }
  | {
      readonly type: "empty";
      readonly id: "empty-state";
      readonly filter: InboxFilter;
      readonly hasAnyData: boolean;
    };

const PROBE_GAP_URGENCY: Readonly<Record<ProbeGapKind, number>> = {
  failed: 0,
  skipped: 1,
  truncated: 2,
  stale: 3,
};

export function isBlockingProbeGap(gap: ProbeGap): boolean {
  return gap.kind === "failed" || gap.kind === "skipped";
}

/**
 * Sorts pending approval tickets by soonest expiry (`expires_at` ascending)
 * so tickets closest to timing out always surface first.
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
 * Sorts probe gaps with blocking kinds (`failed`, `skipped`) ahead of
 * non-blocking kinds (`truncated`, `stale`).
 */
export function sortProbeGapsByUrgency(gaps: readonly ProbeGap[]): ProbeGap[] {
  return [...gaps].sort((a, b) => {
    const rankDiff = PROBE_GAP_URGENCY[a.kind] - PROBE_GAP_URGENCY[b.kind];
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

function sessionUrgencyTier(session: SessionSnapshot): number {
  if (
    session.presence === "waiting_approval" ||
    session.pending_approval_ids.length > 0
  ) {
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
 * Sorts sessions by urgency tier (`waiting_approval` / pending approvals ->
 * `attention` -> `running` -> `idle` / `parked`) with most-recently-updated
 * (`updated_at_ms` descending) as tiebreaker.
 */
export function sortSessionsByUrgency(
  sessions: readonly SessionSnapshot[],
): SessionSnapshot[] {
  return [...sessions].sort((a, b) => {
    const tierDiff = sessionUrgencyTier(a) - sessionUrgencyTier(b);
    if (tierDiff !== 0) {
      return tierDiff;
    }
    if (a.updated_at_ms !== b.updated_at_ms) {
      return b.updated_at_ms - a.updated_at_ms;
    }
    return a.session_key.localeCompare(b.session_key);
  });
}

/**
 * Applies unified filtering and urgency sorting across `openTickets`,
 * `probeGaps`, and `sessions` for the active Inbox filter chip.
 */
export function selectFilteredInbox(
  state: InboxStateSlice,
  filter: InboxFilter,
): FilteredInbox {
  if (filter === "all") {
    return {
      openTickets: sortTicketsByUrgency(state.openTickets),
      probeGaps: sortProbeGapsByUrgency(state.probeGaps),
      sessions: sortSessionsByUrgency(state.sessions),
    };
  }

  if (filter === "gaps") {
    return {
      openTickets: [],
      probeGaps: sortProbeGapsByUrgency(state.probeGaps),
      sessions: [],
    };
  }

  if (filter === "approvals") {
    return {
      openTickets: sortTicketsByUrgency(state.openTickets),
      probeGaps: [],
      sessions: sortSessionsByUrgency(
        state.sessions.filter((s) => s.pending_approval_ids.length > 0),
      ),
    };
  }

  if (filter === "attention") {
    return {
      openTickets: sortTicketsByUrgency(state.openTickets),
      probeGaps: sortProbeGapsByUrgency(state.probeGaps.filter(isBlockingProbeGap)),
      sessions: sortSessionsByUrgency(
        state.sessions.filter(
          (s) =>
            Boolean(s.attention) ||
            s.pending_approval_ids.length > 0 ||
            s.presence === "waiting_approval",
        ),
      ),
    };
  }

  // Harness filter: scope approvals, probe gaps (by repo_path), and sessions together.
  const harnessTickets = state.openTickets.filter((t) => t.harness === filter);
  const harnessSessions = state.sessions.filter((s) => s.harness === filter);
  const harnessRepos = new Set<string>();
  for (const s of harnessSessions) {
    harnessRepos.add(s.repo_path);
  }
  for (const t of harnessTickets) {
    harnessRepos.add(t.cwd);
  }
  const harnessGaps = state.probeGaps.filter((g) => harnessRepos.has(g.repo_path));

  return {
    openTickets: sortTicketsByUrgency(harnessTickets),
    probeGaps: sortProbeGapsByUrgency(harnessGaps),
    sessions: sortSessionsByUrgency(harnessSessions),
  };
}

/**
 * Computes exact live item counts for every Inbox filter chip so each badge
 * matches the exact number of cards rendered when that chip is selected.
 */
export function computeInboxFilterCounts(
  state: InboxStateSlice,
): Record<InboxFilter, number> {
  const counts = {} as Record<InboxFilter, number>;
  for (const option of INBOX_FILTERS) {
    const filtered = selectFilteredInbox(state, option.id);
    counts[option.id] =
      filtered.openTickets.length +
      filtered.probeGaps.length +
      filtered.sessions.length;
  }
  return counts;
}

/**
 * Builds the flattened, typed list backing the Inbox `FlashList`.
 * Index `0` is always the `filter_bar` row so `stickyHeaderIndices={[0]}`
 * pins the horizontal filter chips below the scrolling connection header.
 */
export function buildInboxFeedItems(
  state: InboxStateSlice,
  filter: InboxFilter,
): InboxFeedItem[] {
  const items: InboxFeedItem[] = [{ type: "filter_bar", id: "filter-bar" }];
  const filtered = selectFilteredInbox(state, filter);

  if (filtered.openTickets.length > 0) {
    items.push({
      type: "section_header",
      id: "section:approvals",
      title: "Pending Approvals",
      count: filtered.openTickets.length,
    });
    for (const ticket of filtered.openTickets) {
      items.push({
        type: "approval",
        id: `approval:${ticket.ticket_id}`,
        ticket,
      });
    }
  }

  if (filtered.probeGaps.length > 0) {
    items.push({
      type: "section_header",
      id: "section:probe_gaps",
      title: "Probe Gaps",
      count: filtered.probeGaps.length,
      subtitle: PROBE_GAP_SECTION_SUBTITLE,
    });
    for (const gap of filtered.probeGaps) {
      items.push({
        type: "probe_gap",
        id: `gap:${gap.id}`,
        gap,
      });
    }
  }

  if (filtered.sessions.length > 0) {
    items.push({
      type: "section_header",
      id: "section:sessions",
      title: "Active Sessions",
      count: filtered.sessions.length,
    });
    for (const session of filtered.sessions) {
      items.push({
        type: "session",
        id: `session:${session.session_key}`,
        session,
      });
    }
  }

  const totalMatches =
    filtered.openTickets.length +
    filtered.probeGaps.length +
    filtered.sessions.length;

  if (totalMatches === 0) {
    const hasAnyData =
      state.openTickets.length > 0 ||
      state.probeGaps.length > 0 ||
      state.sessions.length > 0;
    items.push({
      type: "empty",
      id: "empty-state",
      filter,
      hasAnyData,
    });
  }

  return items;
}

/**
 * Formats an approval ticket's remaining lifetime as a compact label
 * (e.g. `Expires in 2m`, `Expires in 45s`, `Expired`).
 */
export function formatTicketExpiry(expiresAtSec: number, nowMs: number = Date.now()): string {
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

export function getFilterLabel(filter: InboxFilter): string {
  return INBOX_FILTERS.find((f) => f.id === filter)?.label ?? filter;
}
