import { describe, expect, it } from "vitest";
import { ControlPlaneClient, type EncryptedTunnelSocket } from "../src/client/ControlPlaneClient";
import type { ApprovalTicket, ProbeGap, SessionSnapshot } from "../src/protocol/types";
import {
  buildInboxFeedItems,
  computeInboxFilterCounts,
  formatTicketExpiry,
  PROBE_GAP_SECTION_SUBTITLE,
  selectFilteredInbox,
  sortProbeGapsByUrgency,
  sortSessionsByUrgency,
  sortTicketsByUrgency,
} from "../src/state/inboxSelectors";

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    session_key: "sess-default",
    repo_path: "/Users/dev/GitPulse",
    repo_label: "Waylode",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "claude",
    title: "Refactor mobile inbox",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: overrides.harness ?? "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      ungated: false,
      pty_input_enabled: false,
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

function makeTicket(overrides: Partial<ApprovalTicket> = {}): ApprovalTicket {
  return {
    ticket_id: "tkt-default",
    host_id: "host-1",
    session_id: "sess-default",
    dedup_key: `sess:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "cargo test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run cargo test",
    repo_label: "Waylode",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_600,
    ...overrides,
  };
}

function makeGap(overrides: Partial<ProbeGap> = {}): ProbeGap {
  return {
    id: "gap-default",
    repo_path: "/Users/dev/GitPulse",
    label: "Waylode",
    kind: "failed",
    reason: "Git status timed out after 5s",
    ...overrides,
  };
}

describe("inboxSelectors sorting", () => {
  it("sorts approval tickets by ascending expires_at", () => {
    const tLate = makeTicket({ ticket_id: "t-late", expires_at: 2_000 });
    const tSoon = makeTicket({ ticket_id: "t-soon", expires_at: 1_100 });
    const tMid = makeTicket({ ticket_id: "t-mid", expires_at: 1_500 });

    const sorted = sortTicketsByUrgency([tLate, tSoon, tMid]);
    expect(sorted.map((t) => t.ticket_id)).toEqual(["t-soon", "t-mid", "t-late"]);
  });

  it("sorts blocking probe gaps (failed, skipped) before non-blocking (truncated, stale)", () => {
    const stale = makeGap({ id: "g-stale", kind: "stale" });
    const truncated = makeGap({ id: "g-trunc", kind: "truncated" });
    const skipped = makeGap({ id: "g-skip", kind: "skipped" });
    const failed = makeGap({ id: "g-fail", kind: "failed" });

    const sorted = sortProbeGapsByUrgency([stale, truncated, skipped, failed]);
    expect(sorted.map((g) => g.kind)).toEqual(["failed", "skipped", "truncated", "stale"]);
  });

  it("sorts sessions by urgency tier with descending updated_at_ms tiebreaker", () => {
    const idleNew = makeSession({
      session_key: "idle-new",
      presence: "idle",
      updated_at_ms: 9_000,
    });
    const parkedOld = makeSession({
      session_key: "parked-old",
      presence: "parked",
      updated_at_ms: 1_000,
    });
    const runningOld = makeSession({
      session_key: "running-old",
      presence: "running",
      updated_at_ms: 3_000,
    });
    const runningNew = makeSession({
      session_key: "running-new",
      presence: "running",
      updated_at_ms: 5_000,
    });
    const attention = makeSession({
      session_key: "attention-1",
      presence: "running",
      attention: "Needs input",
      updated_at_ms: 2_000,
    });
    const pendingApproval = makeSession({
      session_key: "pending-approval",
      presence: "running",
      pending_approval_ids: ["tkt-1"],
      updated_at_ms: 4_000,
    });
    const waitingApproval = makeSession({
      session_key: "waiting-approval",
      presence: "waiting_approval",
      updated_at_ms: 6_000,
    });

    const sorted = sortSessionsByUrgency([
      idleNew,
      parkedOld,
      runningOld,
      runningNew,
      attention,
      pendingApproval,
      waitingApproval,
    ]);

    expect(sorted.map((s) => s.session_key)).toEqual([
      "waiting-approval",
      "pending-approval",
      "attention-1",
      "running-new",
      "running-old",
      "idle-new",
      "parked-old",
    ]);
  });
});

describe("inboxSelectors unified filtering, counts, and feed building", () => {
  const claudeApprovalSession = makeSession({
    session_key: "claude-1",
    repo_path: "/repo/waylode",
    harness: "claude",
    presence: "waiting_approval",
    pending_approval_ids: ["tkt-claude"],
    updated_at_ms: 5_000,
  });
  const codexAttentionSession = makeSession({
    session_key: "codex-1",
    repo_path: "/repo/daemon",
    harness: "codex",
    presence: "running",
    attention: "Test suite failed",
    updated_at_ms: 4_000,
  });
  const manviIdleSession = makeSession({
    session_key: "manvi-1",
    repo_path: "/repo/policy",
    harness: "manvi",
    presence: "idle",
    fully_idle: true,
    updated_at_ms: 3_000,
  });

  const claudeTicket = makeTicket({
    ticket_id: "tkt-claude",
    session_id: "claude-1",
    harness: "claude",
    cwd: "/repo/waylode",
    expires_at: 1_200,
  });
  const codexTicket = makeTicket({
    ticket_id: "tkt-codex",
    session_id: "codex-other",
    harness: "codex",
    cwd: "/repo/daemon",
    expires_at: 1_500,
  });

  const blockingGap = makeGap({
    id: "gap-blocking",
    repo_path: "/repo/waylode",
    label: "waylode",
    kind: "failed",
  });
  const staleGap = makeGap({
    id: "gap-stale",
    repo_path: "/repo/daemon",
    label: "daemon",
    kind: "stale",
  });

  const state = {
    sessions: [manviIdleSession, codexAttentionSession, claudeApprovalSession],
    openTickets: [codexTicket, claudeTicket],
    probeGaps: [staleGap, blockingGap],
  };

  it("renders only urgency-sorted probe gaps and hides sessions/approvals when Gaps filter is active", () => {
    const filtered = selectFilteredInbox(state, "gaps");
    expect(filtered.openTickets).toEqual([]);
    expect(filtered.sessions).toEqual([]);
    expect(filtered.probeGaps.map((g) => g.id)).toEqual(["gap-blocking", "gap-stale"]);

    const feed = buildInboxFeedItems(state, "gaps");
    expect(feed[0]).toEqual({ type: "filter_bar", id: "filter-bar" });
    expect(feed.filter((item) => item.type === "session")).toHaveLength(0);
    expect(feed.filter((item) => item.type === "approval")).toHaveLength(0);
    expect(feed.filter((item) => item.type === "probe_gap")).toHaveLength(2);
    expect(feed[1]).toEqual({
      type: "section_header",
      id: "section:probe_gaps",
      title: "Probe Gaps",
      count: 2,
      subtitle: PROBE_GAP_SECTION_SUBTITLE,
    });
  });

  it("scopes approvals, probe gaps, and sessions together for harness filters", () => {
    const claude = selectFilteredInbox(state, "claude");
    expect(claude.openTickets.map((t) => t.ticket_id)).toEqual(["tkt-claude"]);
    expect(claude.probeGaps.map((g) => g.id)).toEqual(["gap-blocking"]);
    expect(claude.sessions.map((s) => s.session_key)).toEqual(["claude-1"]);

    const antigravity = selectFilteredInbox(state, "antigravity");
    expect(antigravity.openTickets).toEqual([]);
    expect(antigravity.probeGaps).toEqual([]);
    expect(antigravity.sessions).toEqual([]);

    const emptyFeed = buildInboxFeedItems(state, "antigravity");
    expect(emptyFeed).toEqual([
      { type: "filter_bar", id: "filter-bar" },
      { type: "empty", id: "empty-state", filter: "antigravity", hasAnyData: true },
    ]);
  });

  it("computes exact live filter counts for every chip", () => {
    const counts = computeInboxFilterCounts(state);
    expect(counts).toEqual({
      all: 7, // 2 tickets + 2 gaps + 3 sessions
      approvals: 3, // 2 open tickets + 1 session with pending_approval_ids
      attention: 5, // 2 open tickets + 1 blocking gap + 2 attention/approval sessions
      gaps: 2, // 2 probe gaps
      claude: 3, // 1 ticket + 1 gap + 1 session
      antigravity: 0,
      codex: 3, // 1 ticket + 1 gap + 1 session
      manvi: 1, // 1 session
    });
  });

  it("keeps Approvals filter and chip counts in sync with ControlPlaneClient approval events", () => {
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-test",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted(): EncryptedTunnelSocket {
          return {
            sendEncryptedEvent() {},
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
        },
      },
    });

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [
        makeSession({
          session_key: "sess-live",
          provider_session_id: "prov-live",
          harness: "claude",
          pending_approval_ids: [],
        }),
      ],
      open_tickets: [],
      probe_gaps: [],
    });

    expect(computeInboxFilterCounts(client.getState()).approvals).toBe(0);
    expect(selectFilteredInbox(client.getState(), "approvals").sessions).toHaveLength(0);

    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 2,
      ticket: makeTicket({
        ticket_id: "tkt-live",
        session_id: "prov-live",
        harness: "claude",
      }),
    });

    expect(computeInboxFilterCounts(client.getState()).approvals).toBe(2);
    expect(
      selectFilteredInbox(client.getState(), "approvals").sessions.map((s) => s.session_key),
    ).toEqual(["sess-live"]);

    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 3,
      ticket_id: "tkt-live",
      host_id: "host-1",
      outcome: "applied",
      resolved_at: 1_700_000_100,
    });

    expect(computeInboxFilterCounts(client.getState()).approvals).toBe(0);
    expect(selectFilteredInbox(client.getState(), "approvals").sessions).toHaveLength(0);
  });

  it("formats ticket expiry countdown cleanly", () => {
    const nowMs = 1_700_000_000_000;
    expect(formatTicketExpiry(1_700_000_000, nowMs)).toBe("Expired");
    expect(formatTicketExpiry(1_700_000_045, nowMs)).toBe("Expires in 45s");
    expect(formatTicketExpiry(1_700_000_120, nowMs)).toBe("Expires in 2m");
    expect(formatTicketExpiry(1_700_003_900, nowMs)).toBe("Expires in 1h 5m");
  });
});
