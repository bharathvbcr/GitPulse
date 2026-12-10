import { describe, expect, it } from "vitest";
import { ControlPlaneClient, type EncryptedTunnelSocket } from "../src/client/ControlPlaneClient";
import {
  formatTicketExpiry,
  getInboxEmptyState,
  selectInboxView,
  sortProbeGapsByUrgency,
  sortSessionsByUrgency,
  sortTicketsByUrgency,
} from "../src/state/inboxSelectors";
import type { ApprovalTicket, ProbeGap, SessionSnapshot } from "../src/protocol/types";

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    session_key: "claude:repo:1",
    repo_path: "/Users/dev/GitPulse",
    repo_label: "Waylode",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "claude",
    title: "Refactor mobile inbox",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: false,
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
    session_id: "claude:repo:1",
    dedup_key: `claude:repo:1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "cargo test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run cargo test",
    repo_label: "Waylode",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_300,
    ...overrides,
  };
}

function makeGap(overrides: Partial<ProbeGap> = {}): ProbeGap {
  return {
    id: "gap-1",
    repo_path: "/Users/dev/api-gateway",
    label: "api-gateway",
    kind: "failed",
    reason: "Git status timed out after 5s",
    ...overrides,
  };
}

describe("inboxSelectors sorting", () => {
  it("sorts openTickets by ascending expires_at", () => {
    const tLate = makeTicket({ ticket_id: "t-late", expires_at: 1_700_000_900 });
    const tUrgent = makeTicket({ ticket_id: "t-urgent", expires_at: 1_700_000_100 });
    const tMid = makeTicket({ ticket_id: "t-mid", expires_at: 1_700_000_500 });

    const sorted = sortTicketsByUrgency([tLate, tUrgent, tMid]);
    expect(sorted.map((t) => t.ticket_id)).toEqual(["t-urgent", "t-mid", "t-late"]);
  });

  it("sorts probeGaps with failed and skipped ahead of truncated and stale", () => {
    const stale = makeGap({ id: "g-stale", kind: "stale", label: "a-repo" });
    const truncated = makeGap({ id: "g-trunc", kind: "truncated", label: "b-repo" });
    const skipped = makeGap({ id: "g-skip", kind: "skipped", label: "c-repo" });
    const failed = makeGap({ id: "g-fail", kind: "failed", label: "z-repo" });

    const sorted = sortProbeGapsByUrgency([stale, truncated, skipped, failed]);
    expect(sorted.map((g) => g.kind)).toEqual(["failed", "skipped", "truncated", "stale"]);
  });

  it("sorts sessions by waiting_approval, attention, running, then descending updated_at_ms", () => {
    const idleNew = makeSession({
      session_key: "s-idle-new",
      presence: "idle",
      updated_at_ms: 5000,
    });
    const runningOld = makeSession({
      session_key: "s-run-old",
      presence: "running",
      updated_at_ms: 2000,
    });
    const runningNew = makeSession({
      session_key: "s-run-new",
      presence: "running",
      updated_at_ms: 4000,
    });
    const attention = makeSession({
      session_key: "s-attn",
      presence: "idle",
      attention: "needs-you",
      updated_at_ms: 1000,
    });
    const waiting = makeSession({
      session_key: "s-wait",
      presence: "waiting_approval",
      pending_approval_ids: ["tkt-1"],
      updated_at_ms: 500,
    });

    const sorted = sortSessionsByUrgency([
      idleNew,
      runningOld,
      runningNew,
      attention,
      waiting,
    ]);
    expect(sorted.map((s) => s.session_key)).toEqual([
      "s-wait",
      "s-attn",
      "s-run-new",
      "s-run-old",
      "s-idle-new",
    ]);
  });
});

describe("selectInboxView filtering and live counts", () => {
  const sClaudeWait = makeSession({
    session_key: "claude:1",
    harness: "claude",
    presence: "waiting_approval",
    pending_approval_ids: ["t-claude"],
    updated_at_ms: 3000,
  });
  const sCodexRun = makeSession({
    session_key: "codex:1",
    harness: "codex",
    presence: "running",
    attention: "needs-you",
    updated_at_ms: 4000,
  });
  const sManviIdle = makeSession({
    session_key: "manvi:1",
    harness: "manvi",
    presence: "idle",
    updated_at_ms: 5000,
  });

  const tClaude = makeTicket({
    ticket_id: "t-claude",
    session_id: "claude:1",
    harness: "claude",
    expires_at: 1_700_000_200,
  });
  const tCodex = makeTicket({
    ticket_id: "t-codex",
    session_id: "codex:1",
    harness: "codex",
    expires_at: 1_700_000_100,
  });

  const gStale = makeGap({ id: "g-stale", kind: "stale" });
  const gFailed = makeGap({ id: "g-failed", kind: "failed" });

  const baseState = {
    sessions: [sManviIdle, sCodexRun, sClaudeWait],
    openTickets: [tClaude, tCodex],
    probeGaps: [gStale, gFailed],
  };

  it("hides sessions and tickets when Gaps filter is active and returns sorted gaps", () => {
    const view = selectInboxView(baseState, "gaps");
    expect(view.showSessionsSection).toBe(false);
    expect(view.sessions).toHaveLength(0);
    expect(view.tickets).toHaveLength(0);
    expect(view.gaps.map((g) => g.id)).toEqual(["g-failed", "g-stale"]);
    expect(view.counts).toEqual({
      all: 3,
      approvals: 2,
      attention: 2,
      gaps: 2,
      claude: 1,
      antigravity: 0,
      codex: 1,
      manvi: 1,
    });
  });

  it("filters approvals and sessions together on harness chips", () => {
    const claudeView = selectInboxView(baseState, "claude");
    expect(claudeView.showSessionsSection).toBe(true);
    expect(claudeView.tickets.map((t) => t.ticket_id)).toEqual(["t-claude"]);
    expect(claudeView.sessions.map((s) => s.session_key)).toEqual(["claude:1"]);
    expect(claudeView.gaps).toHaveLength(0);

    const manviView = selectInboxView(baseState, "manvi");
    expect(manviView.tickets).toHaveLength(0);
    expect(manviView.sessions.map((s) => s.session_key)).toEqual(["manvi:1"]);
  });

  it("reflects live approval_created and approval_resolved events in Approvals filter and counts", () => {
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () =>
          ({
            sendEncryptedEvent() {},
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          }) satisfies EncryptedTunnelSocket,
      },
    });

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [
        makeSession({
          session_key: "claude:live",
          provider_session_id: "cc-live-1",
          pending_approval_ids: [],
        }),
      ],
      open_tickets: [],
      probe_gaps: [],
    });

    expect(selectInboxView(client.getState(), "approvals").counts.approvals).toBe(0);
    expect(selectInboxView(client.getState(), "approvals").sessions).toHaveLength(0);

    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 2,
      ticket: makeTicket({ ticket_id: "tkt-live", session_id: "cc-live-1" }),
    });

    const afterCreate = selectInboxView(client.getState(), "approvals");
    expect(afterCreate.counts.approvals).toBe(1);
    expect(afterCreate.tickets.map((t) => t.ticket_id)).toEqual(["tkt-live"]);
    expect(afterCreate.sessions.map((s) => s.session_key)).toEqual(["claude:live"]);

    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 3,
      ticket_id: "tkt-live",
      host_id: "host-1",
      outcome: "applied",
      applied_decision: "allow_once",
      resolved_at: 1_700_000_050,
    });

    const afterResolve = selectInboxView(client.getState(), "approvals");
    expect(afterResolve.counts.approvals).toBe(0);
    expect(afterResolve.tickets).toHaveLength(0);
    expect(afterResolve.sessions).toHaveLength(0);
  });
});

describe("getInboxEmptyState and formatTicketExpiry", () => {
  it("shows filter-specific message and Clear filter button when sessions exist or relay is connected", () => {
    const emptyCodex = getInboxEmptyState(
      {
        connectionState: "connected",
        sessions: [makeSession({ harness: "claude" })],
        openTickets: [],
        probeGaps: [],
      },
      "codex",
    );
    expect(emptyCodex.showClearFilter).toBe(true);
    expect(emptyCodex.title).toBe("No Codex sessions");
    expect(emptyCodex.subtitle).not.toContain("wayloded --relay");

    const emptyGaps = getInboxEmptyState(
      {
        connectionState: "connected",
        sessions: [],
        openTickets: [],
        probeGaps: [],
      },
      "gaps",
    );
    expect(emptyGaps.showClearFilter).toBe(true);
    expect(emptyGaps.title).toBe("No probe gaps");
  });

  it("shows desktop pairing prompt only when unfiltered and disconnected with no sessions", () => {
    const disconnectedAll = getInboxEmptyState(
      {
        connectionState: "disconnected",
        sessions: [],
        openTickets: [],
        probeGaps: [],
      },
      "all",
    );
    expect(disconnectedAll.showClearFilter).toBe(false);
    expect(disconnectedAll.subtitle).toContain("wayloded --relay");
  });

  it("formats ticket expiry concisely", () => {
    const nowMs = 1_700_000_000_000;
    expect(formatTicketExpiry(1_699_999_990, nowMs)).toBe("Expired");
    expect(formatTicketExpiry(1_700_000_045, nowMs)).toBe("Expires in 45s");
    expect(formatTicketExpiry(1_700_000_120, nowMs)).toBe("Expires in 2m");
  });
});
