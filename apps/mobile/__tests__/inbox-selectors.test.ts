import { describe, expect, it } from "vitest";
import type { ApprovalTicket, ProbeGap, SessionSnapshot } from "../src/protocol/types";
import {
  filterProbeGaps,
  filterSessions,
  filterTickets,
  formatTicketExpiry,
  getEmptyStateModel,
  getFilterCounts,
  getSegmentCounts,
  getUrgencyStripModel,
  isBlockingProbeGap,
  sortProbeGapsByUrgency,
  sortSessionsByUrgency,
  sortTicketsByUrgency,
} from "../src/state/inboxSelectors";

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  const harness = overrides.harness ?? "claude";
  return {
    session_key: "sess-default",
    repo_path: "/Users/dev/GitPulse",
    repo_label: "Waylode",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness,
    title: "Refactor mobile inbox",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness,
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
    ticket_id: "tkt-1",
    host_id: "host-1",
    session_id: "sess-1",
    dedup_key: `sess-1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "bun test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run tests",
    repo_label: "Waylode",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_300,
    ...overrides,
  };
}

function makeGap(overrides: Partial<ProbeGap> = {}): ProbeGap {
  return {
    id: "gap-1",
    repo_path: "/Users/dev/GitPulse",
    label: "Waylode",
    kind: "failed",
    reason: "Probe failed to read worktree state",
    ...overrides,
  };
}

describe("inboxSelectors urgency sorting", () => {
  it("sorts sessions by waiting_approval, attention, running, other, then updated_at_ms descending", () => {
    const idleNew = makeSession({
      session_key: "idle-new",
      presence: "idle",
      updated_at_ms: 9_000,
    });
    const runningOld = makeSession({
      session_key: "running-old",
      presence: "running",
      updated_at_ms: 4_000,
    });
    const runningNew = makeSession({
      session_key: "running-new",
      presence: "running",
      updated_at_ms: 8_000,
    });
    const attentionSess = makeSession({
      session_key: "attention-1",
      presence: "running",
      attention: "Needs clarification",
      updated_at_ms: 2_000,
    });
    const waitingExplicit = makeSession({
      session_key: "waiting-explicit",
      presence: "waiting_approval",
      updated_at_ms: 1_000,
    });
    const waitingViaPendingId = makeSession({
      session_key: "waiting-pending-id",
      presence: "running",
      pending_approval_ids: ["tkt-42"],
      updated_at_ms: 5_000,
    });

    const sorted = sortSessionsByUrgency([
      idleNew,
      runningOld,
      attentionSess,
      waitingExplicit,
      runningNew,
      waitingViaPendingId,
    ]);

    expect(sorted.map((s) => s.session_key)).toEqual([
      "waiting-pending-id",
      "waiting-explicit",
      "attention-1",
      "running-new",
      "running-old",
      "idle-new",
    ]);
  });

  it("sorts open approval tickets by ascending expires_at", () => {
    const later = makeTicket({ ticket_id: "tkt-later", expires_at: 1_700_000_900 });
    const earliest = makeTicket({ ticket_id: "tkt-earliest", expires_at: 1_700_000_120 });
    const middle = makeTicket({ ticket_id: "tkt-middle", expires_at: 1_700_000_400 });

    const sorted = sortTicketsByUrgency([later, earliest, middle]);
    expect(sorted.map((t) => t.ticket_id)).toEqual([
      "tkt-earliest",
      "tkt-middle",
      "tkt-later",
    ]);
  });

  it("sorts probe gaps with blocking kinds (failed, skipped) before truncated and stale", () => {
    const stale = makeGap({ id: "g-stale", kind: "stale", label: "A-repo" });
    const truncated = makeGap({ id: "g-trunc", kind: "truncated", label: "B-repo" });
    const skipped = makeGap({ id: "g-skip", kind: "skipped", label: "C-repo" });
    const failed = makeGap({ id: "g-fail", kind: "failed", label: "D-repo" });

    expect(isBlockingProbeGap(failed)).toBe(true);
    expect(isBlockingProbeGap(skipped)).toBe(true);
    expect(isBlockingProbeGap(truncated)).toBe(false);
    expect(isBlockingProbeGap(stale)).toBe(false);

    const sorted = sortProbeGapsByUrgency([stale, truncated, skipped, failed]);
    expect(sorted.map((g) => g.id)).toEqual(["g-fail", "g-skip", "g-trunc", "g-stale"]);
  });
});

describe("inboxSelectors filtering and counts", () => {
  const sessions = [
    makeSession({
      session_key: "s-claude-1",
      repo_path: "/repo/a",
      harness: "claude",
      presence: "waiting_approval",
      pending_approval_ids: ["t1"],
    }),
    makeSession({
      session_key: "s-codex-1",
      repo_path: "/repo/b",
      harness: "codex",
      presence: "running",
      attention: "Check failing test",
    }),
    makeSession({
      session_key: "s-agy-1",
      repo_path: "/repo/c",
      harness: "antigravity",
      presence: "idle",
    }),
    makeSession({
      session_key: "s-manvi-1",
      repo_path: "/repo/d",
      harness: "manvi",
      presence: "running",
    }),
  ];

  const openTickets = [
    makeTicket({ ticket_id: "t1", harness: "claude", expires_at: 1_700_000_120 }),
    makeTicket({ ticket_id: "t2", harness: "codex", expires_at: 1_700_000_240 }),
  ];

  const probeGaps = [
    makeGap({ id: "g1", repo_path: "/repo/a", kind: "failed", label: "Repo A" }),
    makeGap({ id: "g2", repo_path: "/repo/c", kind: "stale", label: "Repo C" }),
  ];

  const state = { sessions, openTickets, probeGaps };

  it("computes live segment counts and per-segment filter counts", () => {
    expect(getSegmentCounts(state)).toEqual({
      sessions: 4,
      approvals: 2,
      gaps: 2,
      blockingGaps: 1,
    });

    expect(getFilterCounts(state, "sessions")).toEqual({
      all: 4,
      attention: 2,
      claude: 1,
      antigravity: 1,
      codex: 1,
      manvi: 1,
    });

    expect(getFilterCounts(state, "approvals")).toEqual({
      all: 2,
      attention: 2,
      claude: 1,
      antigravity: 0,
      codex: 1,
      manvi: 0,
    });

    expect(getFilterCounts(state, "gaps")).toEqual({
      all: 2,
      attention: 1,
      claude: 1,
      antigravity: 1,
      codex: 0,
      manvi: 0,
    });
  });

  it("filters sessions, tickets, and probe gaps cleanly by harness and attention", () => {
    expect(filterSessions(sessions, "attention").map((s) => s.session_key)).toEqual([
      "s-claude-1",
      "s-codex-1",
    ]);
    expect(filterSessions(sessions, "manvi").map((s) => s.session_key)).toEqual(["s-manvi-1"]);

    expect(filterTickets(openTickets, "codex").map((t) => t.ticket_id)).toEqual(["t2"]);
    expect(filterTickets(openTickets, "manvi")).toEqual([]);

    expect(filterProbeGaps(probeGaps, sessions, "attention").map((g) => g.id)).toEqual(["g1"]);
    expect(filterProbeGaps(probeGaps, sessions, "claude").map((g) => g.id)).toEqual(["g1"]);
    expect(filterProbeGaps(probeGaps, sessions, "codex")).toEqual([]);
  });
});

describe("inboxSelectors urgency strip and empty states", () => {
  it("returns null when no approvals and no blocking gaps exist", () => {
    const staleOnly = [makeGap({ kind: "stale" })];
    expect(getUrgencyStripModel([], staleOnly, 1_700_000_000)).toBeNull();
  });

  it("summarizes approvals with earliest expiry and blocking gaps, targeting approvals first", () => {
    const tickets = [
      makeTicket({ ticket_id: "t-later", expires_at: 1_700_000_600 }),
      makeTicket({ ticket_id: "t-soon", expires_at: 1_700_000_120 }),
    ];
    const gaps = [makeGap({ kind: "failed" }), makeGap({ kind: "stale" })];

    const strip = getUrgencyStripModel(tickets, gaps, 1_700_000_000);
    expect(strip).toEqual({
      text: "2 approvals (expiring in 2m) • 1 blocking gap",
      targetSegment: "approvals",
      tone: "warning",
      approvalCount: 2,
      blockingGapCount: 1,
    });
  });

  it("targets gaps segment with danger tone when only blocking gaps exist", () => {
    const gaps = [makeGap({ id: "g1", kind: "failed" }), makeGap({ id: "g2", kind: "skipped" })];
    const strip = getUrgencyStripModel([], gaps, 1_700_000_000);
    expect(strip).toEqual({
      text: "2 blocking gaps",
      targetSegment: "gaps",
      tone: "danger",
      approvalCount: 0,
      blockingGapCount: 2,
    });
  });

  it("formats ticket expiry thresholds cleanly", () => {
    expect(formatTicketExpiry(100, 100)).toBe("expired");
    expect(formatTicketExpiry(145, 100)).toBe("expiring in <1m");
    expect(formatTicketExpiry(220, 100)).toBe("expiring in 2m");
    expect(formatTicketExpiry(7300, 100)).toBe("expiring in 2h");
  });

  it("shows Clear filter for zero-match filters and reserves desktop pairing copy for unpaired/disconnected states", () => {
    const zeroMatchFilter = getEmptyStateModel({
      segment: "approvals",
      filter: "codex",
      segmentTotal: 2,
      isPairedOrConnected: true,
    });
    expect(zeroMatchFilter.title).toBe('No approvals match "Codex"');
    expect(zeroMatchFilter.showClearFilter).toBe(true);
    expect(zeroMatchFilter.showPairAction).toBe(false);
    expect(zeroMatchFilter.subtitle).not.toContain("wayloded --relay");

    const pairedEmpty = getEmptyStateModel({
      segment: "sessions",
      filter: "all",
      segmentTotal: 0,
      isPairedOrConnected: true,
    });
    expect(pairedEmpty.showClearFilter).toBe(false);
    expect(pairedEmpty.showPairAction).toBe(false);
    expect(pairedEmpty.subtitle).not.toContain("wayloded --relay");

    const unpairedEmpty = getEmptyStateModel({
      segment: "sessions",
      filter: "all",
      segmentTotal: 0,
      isPairedOrConnected: false,
    });
    expect(unpairedEmpty.showClearFilter).toBe(false);
    expect(unpairedEmpty.showPairAction).toBe(true);
    expect(unpairedEmpty.subtitle).toContain("wayloded --relay");
  });
});
