import { describe, expect, it } from "vitest";
import {
  computeReconnectDelayMs,
  ControlPlaneClient,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  RESYNC_TIMEOUT_MS,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  assertSecureRelayUrl,
  base64ToUtf8,
  createNoiseRelayTransport,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import {
  attachControlPlaneLifecycleListeners,
  type AppStateStatusLike,
  type NetworkConnectivitySnapshot,
} from "../src/state/ControlPlaneContext";
import { createMemoryRevocationVersionStore } from "../src/client/revocationStore";

/**
 * Test-only SRL verifier: echoes the pushed version so `revocation_list_update`
 * handling (queued behind native verification) can be exercised without the
 * native `waylode-crypto` binding.
 */
const passThroughRevocationVerifier = {
  verifyRevocationList: async (params: { revocations_json: string }) =>
    (JSON.parse(params.revocations_json) as { version: number }).version,
};
import type { ApprovalTicket, SessionSnapshot } from "../src/protocol/types";

function makeTicket(id: string): ApprovalTicket {
  return {
    ticket_id: id,
    host_id: "host-1",
    session_id: "cc-sess-1",
    dedup_key: `cc-sess-1:${"a".repeat(64)}`,
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "cargo test" },
    cwd: "/Users/dev/GitPulse",
    input_sha256: "a".repeat(64),
    summary: "Run cargo test",
    repo_label: "Waylode",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
  };
}

function makeAntigravityIdleSession(): SessionSnapshot {
  return {
    session_key: "agy:repo:1",
    repo_path: "/Users/dev/GitPulse",
    repo_label: "Waylode",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "agy",
    title: "Antigravity IDE Session",
    presence: "idle",
    fully_idle: true,
    capabilities: {
      harness: "agy",
      approval_channel: "native_only",
      supports_remote_approval: false,
      supports_active_steering: true,
      supports_idle_wake: false,
      ungated: true,
      queued_steering_ttl_sec: 7200,
      pty_input_enabled: false,
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: 1_700_000_000_000,
  };
}

function createHarness() {
  const sent: Array<Record<string, unknown>> = [];
  const urls: string[] = [];
  let activeSocket: EncryptedTunnelSocket | null = null;
  let scheduledTimers: Array<{ fn: () => void; ms: number }> = [];

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    ...passThroughRevocationVerifier,
    revocationVersionStore: createMemoryRevocationVersionStore(),
    now: () => 1_700_000_000_000,
    random: () => 0.5,
    scheduleTimer: (fn, ms) => {
      scheduledTimers.push({ fn, ms });
      return scheduledTimers.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer: () => {
      scheduledTimers = [];
    },
    transport: {
      protocol: "noise_ik_gptf_v1",
      connectEncrypted(url) {
        urls.push(url);
        const ws: EncryptedTunnelSocket = {
          sendEncryptedEvent(payload) {
            sent.push(payload);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        activeSocket = ws;
        return ws;
      },
    },
  });

  return {
    client,
    sent,
    urls,
    getSocket: () => activeSocket!,
    getTimers: () => scheduledTimers,
  };
}

describe("ControlPlaneClient state machine", () => {
  it("handles cursor_gap by requesting snapshot_resync_req and replacing state on inbox_snapshot", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();

    // Initial connect requests snapshot
    expect(sent.some((m) => m.type === "snapshot_resync_req")).toBe(true);
    sent.length = 0;

    // Seed a stale ticket
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 5,
      ticket: makeTicket("tkt-stale"),
    });
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-stale"]);

    // Relay reports cursor_gap with new host epoch -> resets lastSeq, closes old tunnel,
    // re-handshakes immediately with zero backoff, and requests fresh inbox_snapshot on open
    client.applyEvent({
      type: "cursor_gap",
      current_epoch: 2,
      oldest_available_seq: 40,
      latest_seq: 55,
    });

    expect(client.getState().resyncing).toBe(true);
    expect(client.getState().hostEpoch).toBe(2);
    expect(client.getState().lastSeq).toBe(0);
    expect(client.getState().banners[0]?.kind).toBe("cursor_gap");

    // New socket opens for epoch 2 and requests snapshot_resync_req at (2, 0)
    getSocket().onopen?.();
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "snapshot_resync_req",
        request_id: expect.stringMatching(/^resync-/),
        after_epoch: 2,
        after_seq: 0,
      }),
    );

    // Authoritative host inbox_snapshot arrives with current open ticket
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 2,
      seq: 55,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [makeTicket("tkt-fresh")],
      probe_gaps: [],
    });

    expect(client.getState().resyncing).toBe(false);
    expect(client.getState().lastSeq).toBe(55);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-fresh"]);
  });

  it("emits a not_applied banner when an approval decision arrives late (Opus P0-1)", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 10,
      ticket: makeTicket("tkt-late"),
    });

    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 11,
      ticket_id: "tkt-late",
      host_id: "host-1",
      outcome: "not_applied",
      reason: "User returned to desktop keyboard; prompt released to native terminal.",
      resolved_at: 1_700_000_050,
    });

    expect(client.getState().openTickets).toHaveLength(0);
    const banner = client.getState().banners[0];
    expect(banner?.kind).toBe("not_applied");
    expect(banner?.ticket_id).toBe("tkt-late");
    expect(banner?.message).toContain("User returned to desktop");
  });

  it("supports 2-step preview -> confirm steering and surfaces steering_expired for idle Antigravity", async () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [],
      probe_gaps: [],
    });

    const previewPromise = client.previewSteering({
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      text: "Check failing test",
    });
    expect(client.getState().pendingMutations["preview:req-agy-1"]?.status).toBe("pending_host");
    client.applyEvent({
      type: "steering_preview_resp",
      payload: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        delivery_mode: "queued_next_turn",
        queued_ttl_sec: 7200,
      },
    });
    const preview = await previewPromise;
    expect(preview.expect_route).toBe("queued_next_turn");
    expect(preview.delivery_mode).toBe("queued_next_turn");
    expect(preview.queued_ttl_sec).toBe(7200);
    expect(client.getState().pendingMutations["preview:req-agy-1"]?.status).toBe("host_confirmed");

    const confirmPromise = client.confirmSteering({
      request_id: preview.request_id,
      session_key: preview.session_key,
      expect_route: preview.expect_route,
      text: "Check failing test",
      signed: {
        host_id: "host-1",
        session_key: preview.session_key,
        request_id: preview.request_id,
        expect_route: preview.expect_route,
        text_sha256: "e".repeat(64),
        issued_at: 1_700_000_000,
        expires_at: 1_700_000_300,
        nonce: "nonce-agy-1",
        device_id: "ios-device-1",
        sig_p256_der_b64: "MEUCIQDagy==",
      },
    });
    expect(client.getState().pendingMutations["confirm:req-agy-1"]?.status).toBe("pending_host");
    client.applyEvent({
      type: "steering_confirm_resp",
      payload: {
        request_id: "req-agy-1",
        session_key: "agy:repo:1",
        status: "queued",
        route_used: "queued_next_turn",
        expires_at: 1_700_007_200,
        reason: "Queued (next turn) — 2h TTL.",
      },
    });
    const confirm = await confirmPromise;
    expect(confirm.status).toBe("queued");
    expect(client.getState().pendingMutations["confirm:req-agy-1"]?.status).toBe("host_confirmed");
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "steering_confirm_req",
        request_id: "req-agy-1",
        expect_route: "queued_next_turn",
        signed: expect.objectContaining({
          text_sha256: "e".repeat(64),
          device_id: "ios-device-1",
        }),
      }),
    );

    // Rejects unsigned or mismatched steering confirm (Opus #23 P1)
    await expect(
      client.confirmSteering({
        request_id: "req-unsigned",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        text: "Injected text",
        signed: undefined as unknown as Parameters<ControlPlaneClient["confirmSteering"]>[0]["signed"],
      }),
    ).rejects.toThrow(/Opus #23 P1/i);

    client.applyEvent({
      type: "steering_expired",
      host_epoch: 1,
      seq: 2,
      request_id: "req-agy-1",
      session_key: "agy:repo:1",
      harness: "agy",
      message: "Queued steering message expired after 2h TTL without a new turn.",
    });

    expect(client.getState().banners[0]?.kind).toBe("steering_expired");
    expect(client.getState().banners[0]?.session_key).toBe("agy:repo:1");
  });

  it("evicts state and stops reconnecting immediately on close code 4003", () => {
    const { client, getSocket, getTimers } = createHarness();
    client.connect();
    getSocket().onopen?.();
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 1,
      ticket: makeTicket("tkt-1"),
    });

    getSocket().onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "device_revoked" });

    expect(client.getState().connectionState).toBe("revoked");
    expect(client.getState().openTickets).toHaveLength(0);
    expect(getTimers()).toHaveLength(0);
    expect(client.getState().banners[0]?.kind).toBe("revoked");
  });

  it("bounds jittered reconnect backoff strictly inside [250ms, 15000ms]", () => {
    for (let attempt = 0; attempt < 20; attempt++) {
      for (const r of [0, 0.25, 0.5, 0.99, 1]) {
        const delay = computeReconnectDelayMs(attempt, () => r);
        expect(delay).toBeGreaterThanOrEqual(RECONNECT_MIN_MS);
        expect(delay).toBeLessThanOrEqual(RECONNECT_MAX_MS);
      }
    }
  });

  it("updates lastSyncedAtMs on every authoritative host event", async () => {
    let clock = 1_700_000_000_000;
    const sent: Array<Record<string, unknown>> = [];
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      ...passThroughRevocationVerifier,
      revocationVersionStore: createMemoryRevocationVersionStore(),
      now: () => clock,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => ({
          sendEncryptedEvent: (p) => sent.push(p),
          close: () => {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        }),
      },
    });

    expect(client.getState().lastSyncedAtMs).toBeNull();

    clock = 1_700_000_001_000;
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
      paired_devices: [
        {
          device_id: "other-dev",
          name: "iPad",
          kind: "mobile",
          hardware_backed: true,
          expires_at: 1_800_000_000,
          revoked: false,
        },
      ],
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_001_000);

    clock = 1_700_000_002_000;
    client.applyEvent({
      type: "session_delta",
      host_epoch: 1,
      seq: 2,
      session: makeAntigravityIdleSession(),
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_002_000);

    clock = 1_700_000_003_000;
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 3,
      ticket: makeTicket("tkt-sync-1"),
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_003_000);

    clock = 1_700_000_004_000;
    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 4,
      ticket_id: "tkt-sync-1",
      host_id: "host-1",
      outcome: "applied",
      resolved_at: 1_700_000_004,
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_004_000);

    clock = 1_700_000_005_000;
    client.applyEvent({
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 5,
      grant: {
        session_key: "agy:repo:1",
        host_id: "host-1",
        device_id: "ios-device-1",
        scope: "pty.input",
        granted_at_ms: clock,
        expires_at_ms: clock + 60_000,
        audit_id: "aud-1",
      },
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_005_000);

    clock = 1_700_000_006_000;
    client.applyEvent({
      type: "pty_consent_revoked",
      host_epoch: 1,
      seq: 6,
      session_key: "agy:repo:1",
      reason: "Desktop ended consent",
    });
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_006_000);

    clock = 1_700_000_007_000;
    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 2,
        issued_at: 1_700_000_007,
        expires_at: 1_800_000_000,
        revoked_device_ids: ["other-dev"],
        identity_sig_b64: "sig==",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_007_000);
    expect(client.getState().pairedDevices[0]?.revoked).toBe(true);
  });

  it("ignores requestInboxSnapshot offline and clears resyncing when resync timeout expires", () => {
    const { client, sent, getSocket, getTimers } = createHarness();

    // Disconnected (tunnel is null) -> no-op, never stuck resyncing
    client.requestInboxSnapshot();
    expect(client.getState().resyncing).toBe(false);
    expect(sent).toHaveLength(0);

    // Connecting (before onopen) -> no-op
    client.connect();
    expect(client.getState().connectionState).toBe("connecting");
    client.requestInboxSnapshot();
    expect(client.getState().resyncing).toBe(false);
    expect(sent).toHaveLength(0);

    // Connected -> sends snapshot_resync_req and sets resyncing: true with timeout
    getSocket().onopen?.();
    expect(client.getState().resyncing).toBe(true);
    expect(sent).toHaveLength(1);
    // A connected tunnel arms its keepalive beside the resync deadline.
    const resyncTimers = getTimers().filter((t) => t.ms === RESYNC_TIMEOUT_MS);
    expect(resyncTimers).toHaveLength(1);
    expect(getTimers()).toHaveLength(2);

    // Simulate resync timeout expiring without an inbox_snapshot
    const timeoutCallback = resyncTimers[0]!.fn;
    timeoutCallback();
    expect(client.getState().resyncing).toBe(false);
  });

  it("evicts all cached collections and resets lastSyncedAtMs on 4003 close and self-revocation", async () => {
    const { client, getSocket, getTimers } = createHarness();
    client.connect();
    getSocket().onopen?.();
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 2,
      seq: 10,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [makeTicket("tkt-1")],
      probe_gaps: [
        {
          id: "gap-1",
          repo_path: "/repo",
          label: "Git status",
          kind: "stale",
          reason: "Timed out",
        },
      ],
      pty_grants: [
        {
          session_key: "agy:repo:1",
          host_id: "host-1",
          device_id: "ios-device-1",
          scope: "pty.input",
          granted_at_ms: 1_700_000_000_000,
          expires_at_ms: 1_700_000_060_000,
          audit_id: "aud-1",
        },
      ],
      paired_devices: [
        {
          device_id: "ios-device-1",
          name: "iPhone",
          kind: "mobile",
          hardware_backed: true,
          expires_at: 1_800_000_000,
          revoked: false,
        },
      ],
    });

    expect(client.getState().lastSyncedAtMs).toBe(1_700_000_000_000);
    expect(client.getState().sessions).toHaveLength(1);
    expect(client.getState().probeGaps).toHaveLength(1);
    expect(client.getState().pairedDevices).toHaveLength(1);
    expect(Object.keys(client.getState().ptyGrants)).toHaveLength(1);

    // Close 4003 evicts everything
    getSocket().onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "device_revoked" });
    const after4003 = client.getState();
    expect(after4003.connectionState).toBe("revoked");
    expect(after4003.lastSyncedAtMs).toBeNull();
    expect(after4003.sessions).toEqual([]);
    expect(after4003.openTickets).toEqual([]);
    expect(after4003.probeGaps).toEqual([]);
    expect(after4003.ptyGrants).toEqual({});
    expect(after4003.pairedDevices).toEqual([]);
    expect(getTimers()).toHaveLength(0);

    // Self-revocation via revocation_list_update also evicts everything
    const harness2 = createHarness();
    harness2.client.connect();
    harness2.getSocket().onopen?.();
    harness2.client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [makeTicket("tkt-2")],
      probe_gaps: [
        { id: "gap-2", repo_path: "/r", label: "L", kind: "failed", reason: "err" },
      ],
      paired_devices: [
        {
          device_id: "ios-device-1",
          name: "iPhone",
          kind: "mobile",
          hardware_backed: true,
          expires_at: 1_800_000_000,
          revoked: false,
        },
      ],
    });
    harness2.client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 3,
        issued_at: 1_700_000_000,
        expires_at: 1_800_000_000,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "sig==",
      },
    });
    await harness2.client.flushPendingRevocationChecks();
    const afterSelfRevoke = harness2.client.getState();
    expect(afterSelfRevoke.connectionState).toBe("revoked");
    expect(afterSelfRevoke.lastSyncedAtMs).toBeNull();
    expect(afterSelfRevoke.sessions).toEqual([]);
    expect(afterSelfRevoke.openTickets).toEqual([]);
    expect(afterSelfRevoke.probeGaps).toEqual([]);
    expect(afterSelfRevoke.ptyGrants).toEqual({});
    expect(afterSelfRevoke.pairedDevices).toEqual([]);
  });

  it("replaces ptyGrants and pairedDevices with empty defaults when omitted from inbox_snapshot", () => {
    const { client } = createHarness();

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [],
      probe_gaps: [],
      pty_grants: [
        {
          session_key: "agy:repo:1",
          host_id: "host-1",
          device_id: "ios-device-1",
          scope: "pty.input",
          granted_at_ms: 1_700_000_000_000,
          expires_at_ms: 1_700_000_060_000,
          audit_id: "aud-stale",
        },
      ],
      paired_devices: [
        {
          device_id: "stale-dev",
          name: "Old Phone",
          kind: "mobile",
          hardware_backed: true,
          expires_at: 1_800_000_000,
          revoked: false,
        },
      ],
    });
    expect(Object.keys(client.getState().ptyGrants)).toEqual(["agy:repo:1"]);
    expect(client.getState().pairedDevices).toHaveLength(1);

    // Partial snapshot omits pty_grants and paired_devices -> must clear stale records
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 2,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });
    expect(client.getState().ptyGrants).toEqual({});
    expect(client.getState().pairedDevices).toEqual([]);
  });

  it("blocks sendPtyInput when disconnected or when session is not in state.sessions", () => {
    const { client, sent, getSocket } = createHarness();
    const now = 1_700_000_000_000;
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_tickets: [],
      probe_gaps: [],
      pty_grants: [
        {
          session_key: "agy:repo:1",
          host_id: "host-1",
          device_id: "ios-device-1",
          scope: "pty.input",
          granted_at_ms: now - 1000,
          expires_at_ms: now + 60_000,
          audit_id: "aud-live",
        },
      ],
    });

    // Connected + active session -> allowed
    expect(() => client.sendPtyInput("agy:repo:1", "YQ==", now)).not.toThrow();
    expect(sent.some((m) => m.type === "pty_input")).toBe(true);

    // Disconnected -> blocked even with valid grant & biometric
    client.disconnect();
    expect(() => client.sendPtyInput("agy:repo:1", "Yg==", now)).toThrow(/Opus P0-7/i);

    // Reconnected, but session removed from snapshot -> blocked
    client.connect();
    getSocket().onopen?.();
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 2,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
      pty_grants: [
        {
          session_key: "agy:repo:1",
          host_id: "host-1",
          device_id: "ios-device-1",
          scope: "pty.input",
          granted_at_ms: now - 1000,
          expires_at_ms: now + 60_000,
          audit_id: "aud-live",
        },
      ],
    });
    expect(() => client.sendPtyInput("agy:repo:1", "Yw==", now)).toThrow(/Opus P0-7/i);
  });

  it("fetches on-demand bounded diffs via session_diff_req / session_diff_resp", async () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    const diffPromise = client.requestSessionDiff({
      request_id: "diff-req-1",
      session_key: "agy:repo:1",
      file_path: "src/main.rs",
      staged: false,
      page_offset: 0,
    });

    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "session_diff_req",
        req: expect.objectContaining({
          request_id: "diff-req-1",
          session_key: "agy:repo:1",
          file_path: "src/main.rs",
          staged: false,
          page_offset: 0,
        }),
      }),
    );

    client.applyEvent({
      type: "session_diff_resp",
      resp: {
        request_id: "diff-req-1",
        session_key: "agy:repo:1",
        files: [
          {
            path: "src/main.rs",
            additions: 1,
            deletions: 1,
            unified_diff: "@@ -1,1 +1,1 @@\n-old\n+new\n",
          },
        ],
        total_files: 3,
        page_offset: 0,
        has_more: true,
        truncated: false,
      },
    });

    const resp = await diffPromise;
    expect(resp.files).toHaveLength(1);
    expect(resp.files[0]?.path).toBe("src/main.rs");
    expect(resp.has_more).toBe(true);
    expect(resp.total_files).toBe(3);
  });

  it("sends hardware-signed agent_lifecycle_req, updates session presence, and rejects invalid signatures", async () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [
        {
          ...makeAntigravityIdleSession(),
          session_key: "codex:repo:1",
          harness: "codex",
          presence: "running",
          fully_idle: false,
        },
      ],
      open_tickets: [],
      probe_gaps: [],
    });

    const lifecyclePromise = client.sendAgentLifecycle({
      request_id: "life-req-1",
      session_key: "codex:repo:1",
      action: "stop",
      signed: {
        host_id: "host-1",
        session_key: "codex:repo:1",
        request_id: "life-req-1",
        action: "stop",
        issued_at: 1_700_000_000,
        expires_at: 1_700_000_300,
        nonce: "nonce-life-1",
        device_id: "ios-device-1",
        sig_p256_der_b64: "MEUCIQDlife==",
      },
    });

    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "agent_lifecycle_req",
        req: expect.objectContaining({
          request_id: "life-req-1",
          session_key: "codex:repo:1",
          action: "stop",
        }),
      }),
    );

    client.applyEvent({
      type: "agent_lifecycle_resp",
      resp: {
        request_id: "life-req-1",
        session_key: "codex:repo:1",
        action: "stop",
        status: "applied",
        presence: "stopped",
        fully_idle: true,
        updated_at_ms: 1_700_000_050_000,
      },
    });

    const resp = await lifecyclePromise;
    expect(resp.status).toBe("applied");
    const updatedSession = client.getState().sessions.find((s) => s.session_key === "codex:repo:1");
    expect(updatedSession?.presence).toBe("stopped");
    expect(updatedSession?.fully_idle).toBe(true);

    // Rejects mismatched signed action
    await expect(
      client.sendAgentLifecycle({
        request_id: "life-req-2",
        session_key: "codex:repo:1",
        action: "resume",
        signed: {
          host_id: "host-1",
          session_key: "codex:repo:1",
          request_id: "life-req-2",
          action: "stop",
          issued_at: 1_700_000_000,
          expires_at: 1_700_000_300,
          nonce: "nonce-life-2",
          device_id: "ios-device-1",
          sig_p256_der_b64: "MEUCIQDlife==",
        },
      }),
    ).rejects.toThrow(/do not match SignedAgentLifecycle/i);
  });

  it("synchronizes session.pending_approval_ids on approval_created and approval_resolved across session_key and provider_session_id", () => {
    const { client } = createHarness();
    const claudeByKey: SessionSnapshot = {
      ...makeAntigravityIdleSession(),
      session_key: "cc-sess-1",
      harness: "claude",
      presence: "running",
      fully_idle: false,
      pending_approval_ids: [],
    };
    const codexByProvider: SessionSnapshot = {
      ...makeAntigravityIdleSession(),
      session_key: "codex:repo:42",
      provider_session_id: "prov-codex-99",
      harness: "codex",
      presence: "running",
      fully_idle: false,
      pending_approval_ids: [],
    };

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 10,
      sessions: [claudeByKey, codexByProvider],
      open_tickets: [],
      probe_gaps: [],
    });

    // Ticket matching session_key
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 11,
      ticket: makeTicket("tkt-key-1"),
    });
    // Re-delivery of same ticket must not duplicate pending_approval_ids
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 12,
      ticket: makeTicket("tkt-key-1"),
    });
    // Ticket matching provider_session_id
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 13,
      ticket: {
        ...makeTicket("tkt-prov-1"),
        session_id: "prov-codex-99",
        harness: "codex",
      },
    });

    const afterCreate = client.getState().sessions;
    expect(afterCreate.find((s) => s.session_key === "cc-sess-1")?.pending_approval_ids).toEqual([
      "tkt-key-1",
    ]);
    expect(
      afterCreate.find((s) => s.session_key === "codex:repo:42")?.pending_approval_ids,
    ).toEqual(["tkt-prov-1"]);

    // Resolve first ticket -> removed from matching session only
    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 14,
      ticket_id: "tkt-key-1",
      host_id: "host-1",
      outcome: "applied",
      resolved_at: 1_700_000_100,
    });

    const afterResolveOne = client.getState().sessions;
    expect(
      afterResolveOne.find((s) => s.session_key === "cc-sess-1")?.pending_approval_ids,
    ).toEqual([]);
    expect(
      afterResolveOne.find((s) => s.session_key === "codex:repo:42")?.pending_approval_ids,
    ).toEqual(["tkt-prov-1"]);

    // Resolve second ticket -> removed from provider_session_id-matched session
    client.applyEvent({
      type: "approval_resolved",
      host_epoch: 1,
      seq: 15,
      ticket_id: "tkt-prov-1",
      host_id: "host-1",
      outcome: "expired",
      resolved_at: 1_700_000_200,
    });

    expect(
      client
        .getState()
        .sessions.find((s) => s.session_key === "codex:repo:42")?.pending_approval_ids,
    ).toEqual([]);
  });
});

describe("C1: Fail-closed Noise IK E2EE + Ed25519 signing + HTTPS/WSS enforcement", () => {
  const validRevocationsResp = {
    version: 1,
    issued_at: 1_700_000_000,
    expires_at: 1_900_000_000,
    revoked_device_ids: ["revoked-dev-1"],
    identity_sig_b64: "ed25519RevocationSig==",
  };

  it("enforces non-loopback https:// / wss:// only and allows http:// / ws:// strictly for loopback", () => {
    expect(() => assertSecureRelayUrl("https://relay.gitpulse.dev")).not.toThrow();
    expect(() => assertSecureRelayUrl("wss://relay.gitpulse.dev/v1/tunnel/ws")).not.toThrow();
    expect(() => assertSecureRelayUrl("http://127.0.0.1:8080")).not.toThrow();
    expect(() => assertSecureRelayUrl("ws://127.0.0.1:8080/v1/tunnel/ws")).not.toThrow();
    expect(() => assertSecureRelayUrl("http://localhost:8080")).not.toThrow();
    expect(() => assertSecureRelayUrl("ws://localhost:8080/v1/tunnel/ws")).not.toThrow();
    expect(() => assertSecureRelayUrl("http://[::1]:8080")).not.toThrow();
    expect(() => assertSecureRelayUrl("ws://[::1]:8080/v1/tunnel/ws")).not.toThrow();

    for (const bad of [
      "ws://relay.gitpulse.dev/v1/tunnel/ws",
      "http://relay.gitpulse.dev",
      "ws://192.168.1.10:8080/v1/tunnel/ws",
      "http://127.0.0.2:8080",
      "ws://evil.localhost:8080/v1/tunnel/ws",
      "ftp://relay.gitpulse.dev",
      "",
    ]) {
      expect(() => assertSecureRelayUrl(bad)).toThrow(/SECURITY VIOLATION/i);
    }
  });

  it("completes 2-step Noise IK bound to <host_id>:<host_epoch>, signs WS/HTTP with Ed25519, encrypts OuterFrames, and rejects plaintext", async () => {
    const capturedHeaders: Array<Record<string, string>> = [];
    const capturedUrls: string[] = [];
    const fetchedHeaders: Array<Record<string, string>> = [];
    const rawSent: string[] = [];
    const tunnelCalls: string[] = [];
    let rawSocket: RawCarrierSocketLike | null = null;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 7,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        hostLabel: "Mac Studio",
        relayUrl: "wss://relay.gitpulse.dev",
        remoteCertJson: '{"version":2,"device_id":"mac-studio-1"}',
        deviceCertJson: '{"version":2,"device_id":"ios-dev-42"}',
      }),
      fetchImpl: async (_url, init) => {
        fetchedHeaders.push(init.headers);
        return {
          ok: true,
          status: 200,
          async json() {
            return validRevocationsResp;
          },
        };
      },
      createRawSocket: (url, headers) => {
        capturedUrls.push(url);
        capturedHeaders.push(headers);
        const sock: RawCarrierSocketLike = {
          send(data) {
            rawSent.push(data);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        rawSocket = sock;
        return sock;
      },
      crypto: {
        async signRelayRequest(method, requestUri) {
          tunnelCalls.push(`sign:${method}:${requestUri}`);
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "ed25519SigB64==",
          };
        },
        async tunnelInitiatorNew(params) {
          tunnelCalls.push(`init:${params.stream_id}:${params.host_epoch}`);
          expect(params.stream_id).toBe("mac-studio-1:7");
          expect(params.host_epoch).toBe(7);
          return { session_id: "noise-sess-99", handshake_init_b64: "noiseInitPayload==" };
        },
        async tunnelHandshakeComplete(sessionId, msg2B64) {
          tunnelCalls.push(`complete:${sessionId}:${msg2B64}`);
          return { session_id: sessionId, handshake_hash_b64: "hashB64==" };
        },
        async tunnelEncrypt(sessionId, plaintextB64) {
          tunnelCalls.push(`enc:${sessionId}`);
          return `enc(${plaintextB64})`;
        },
        async tunnelDecrypt(sessionId, ciphertextB64) {
          tunnelCalls.push(`dec:${sessionId}`);
          return ciphertextB64.replace(/^enc\(/, "").replace(/\)$/, "");
        },
        async tunnelClose(sessionId) {
          tunnelCalls.push(`close:${sessionId}`);
        },
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-42",
      transport,
    });
    client.connect();

    await new Promise((r) => setTimeout(r, 15));
    expect(capturedUrls[0]).toBe(
      "wss://relay.gitpulse.dev/v1/tunnel/ws?role=client&after_epoch=0&after_seq=0",
    );
    expect(capturedHeaders[0]).toMatchObject({
      "X-GitPulse-Device": "ios-dev-42",
      "X-GitPulse-Signature": "ed25519SigB64==",
    });

    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(fetchedHeaders[0]).toMatchObject({
      "X-GitPulse-Device": "ios-dev-42",
      "X-GitPulse-Signature": "ed25519SigB64==",
    });
    expect(tunnelCalls).toContain("init:mac-studio-1:7:7");
    expect(client.getState().connectionState).toBe("connecting");

    const initFrame = JSON.parse(rawSent[0]!) as Record<string, unknown>;
    expect(initFrame.type).toBe("noise_ik_init");
    expect(initFrame.stream_id).toBe("mac-studio-1:7");
    expect(initFrame.handshake_init_b64).toBe("noiseInitPayload==");

    // Queued send before handshake completion must NOT emit plaintext JSON
    client.requestInboxSnapshot();
    await new Promise((r) => setTimeout(r, 10));
    expect(rawSent).toHaveLength(1);

    // Complete Noise IK handshake
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:7",
        handshake_resp_b64: "noiseRespMsg2==",
      }),
    });
    await new Promise((r) => setTimeout(r, 20));
    expect(tunnelCalls).toContain("complete:noise-sess-99:noiseRespMsg2==");
    expect(client.getState().connectionState).toBe("connected");
    // Outbound frames are strictly encrypted GPTF v1 OuterFrames (never raw JSON)
    expect(rawSent.length).toBeGreaterThanOrEqual(2);
    for (const wireFrameRaw of rawSent.slice(1)) {
      expect(wireFrameRaw).not.toContain("snapshot_resync_req");
      const outer = JSON.parse(wireFrameRaw) as Record<string, unknown>;
      expect(outer.v).toBe(1);
      expect(outer.stream_id).toBe("mac-studio-1:7");
      expect(String(outer.ciphertext_b64)).toMatch(/^enc\(/);
    }

    // Plaintext inbound control event must be rejected (never applied to state)
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "approval_created",
        host_epoch: 7,
        seq: 1,
        ticket: makeTicket("forged-plaintext"),
      }),
    });
    await new Promise((r) => setTimeout(r, 10));
    expect(client.getState().openTickets).toHaveLength(0);

    // Encrypted OuterFrame with mismatched stream_id must also be rejected
    const badStreamPlain = JSON.stringify({
      type: "approval_created",
      host_epoch: 7,
      seq: 1,
      ticket: makeTicket("wrong-stream"),
    });
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "other:1",
        stream_id: "mac-studio-1:99",
        seq: 1,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 60,
        class: "approval",
        ciphertext_b64: `enc(${utf8ToBase64(badStreamPlain)})`,
      }),
    });
    await new Promise((r) => setTimeout(r, 10));
    expect(client.getState().openTickets).toHaveLength(0);

    // Valid encrypted OuterFrame decrypts & updates state
    const validPlain = JSON.stringify({
      type: "approval_created",
      host_epoch: 7,
      seq: 2,
      ticket: makeTicket("tkt-e2ee-ok"),
    });
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "mac-studio-1:7:2",
        stream_id: "mac-studio-1:7",
        seq: 2,
        from_device: "mac-studio-1",
        to_devices: ["ios-dev-42"],
        ttl_sec: 60,
        class: "approval",
        ciphertext_b64: `enc(${utf8ToBase64(validPlain)})`,
      }),
    });
    await new Promise((r) => setTimeout(r, 15));
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-e2ee-ok"]);
    expect(base64ToUtf8("dGVzdA==")).toBe("test");
  });

  it("fails closed when transport is plaintext, native crypto is unavailable, or signing fails", async () => {
    expect(
      () =>
        new ControlPlaneClient({
          relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
          deviceId: "ios-dev-1",
          transport: {
            connect: () => {
              throw new Error("plaintext");
            },
          } as unknown as ConstructorParameters<typeof ControlPlaneClient>[0]["transport"],
        }),
    ).toThrow(/SECURITY VIOLATION/i);

    expect(
      () =>
        new ControlPlaneClient({
          relayWsBaseUrl: "ws://relay.gitpulse.dev/v1/tunnel/ws",
          deviceId: "ios-dev-1",
          transport: createNoiseRelayTransport({
            relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
            getDeviceId: () => "ios-dev-1",
            getPairedHost: () => null,
            getHostEpoch: () => 0,
          }),
        }),
    ).toThrow(/SECURITY VIOLATION/i);

    let rawSocketOpened = false;
    const brokenCryptoTransport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "mac-1",
        remoteCertJson: '{"version":2}',
      }),
      createRawSocket: () => {
        rawSocketOpened = true;
        throw new Error("must not open raw socket when native crypto fails");
      },
      // No mock crypto injected -> WaylodeCrypto native module is unavailable in Node/Vitest -> fails closed!
    });

    const closeReasons: string[] = [];
    const sock = brokenCryptoTransport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onclose = (ev) => closeReasons.push(ev.reason ?? "");
    sock.sendEncryptedEvent({ type: "ping", ts_ms: 1 });
    await new Promise((r) => setTimeout(r, 20));
    expect(rawSocketOpened).toBe(false);
    expect(closeReasons[0]).toBe("relay_auth_sign_failed");
  });

  it("persists per-account min_revocation_version and rejects SRL rollbacks during Noise IK setup", async () => {
    const versionStore = createMemoryRevocationVersionStore({ "acct-alice": 4 });
    const observedMinVersions: number[] = [];
    let servedVersion = 5;
    let rawSocket: RawCarrierSocketLike | null = null;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 3,
      getAccountKey: () => "acct-alice",
      revocationVersionStore: versionStore,
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        accountId: "acct-alice",
        remoteCertJson: '{"version":2,"device_id":"mac-studio-1"}',
      }),
      now: () => 1_700_000_000_000,
      createRawSocket: () => {
        rawSocket = {
          send() {},
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        return rawSocket;
      },
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return {
            version: servedVersion,
            issued_at: 1_699_999_900,
            expires_at: 1_700_003_600,
            revoked_device_ids: [],
            identity_sig_b64: "valid-sig==",
          };
        },
      }),
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew(params) {
          observedMinVersions.push(params.min_revocation_version);
          return { session_id: "sess-1", handshake_init_b64: "msg1==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return pt;
        },
        async tunnelDecrypt(_s, ct) {
          return ct;
        },
        async tunnelClose() {},
      },
    });

    // First connection: stored floor is 4, server serves v5 -> passes 4 (not 5!) and advances floor to 5.
    const sock1 = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 20));
    expect(observedMinVersions).toEqual([4]);
    expect(await versionStore.getMinVersion("acct-alice")).toBe(5);
    sock1.close();

    // Second connection: relay attempts SRL rollback to v4 (< persisted floor 5) -> fails closed!
    servedVersion = 4;
    const closeReasons: string[] = [];
    const sock2 = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock2.onclose = (ev) => closeReasons.push(ev.reason ?? "");
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 20));
    expect(closeReasons).toContain("noise_ik_handshake_failed");
    expect(observedMinVersions).toEqual([4]);
    expect(await versionStore.getMinVersion("acct-alice")).toBe(5);
  });

  it("rejects unsigned, expired, or rolled-back revocation_list_update pushes and accepts verified ones", async () => {
    const versionStore = createMemoryRevocationVersionStore({ "acct-alice": 3 });
    const verifiedCalls: Array<{ min: number; now: number }> = [];

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      accountKey: "acct-alice",
      revocationVersionStore: versionStore,
      now: () => 1_700_000_000_000,
      verifyRevocationList: async (params) => {
        verifiedCalls.push({ min: params.min_revocation_version, now: params.now_sec });
        const parsed = JSON.parse(params.revocations_json) as {
          version: number;
          expires_at: number;
          identity_sig_b64: string;
        };
        if (parsed.identity_sig_b64 !== "valid-ed25519-sig") {
          throw new Error("invalid signature");
        }
        if (params.now_sec >= parsed.expires_at) {
          throw new Error("expired");
        }
        if (parsed.version < params.min_revocation_version) {
          throw new Error("rollback");
        }
        return parsed.version;
      },
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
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

    client.connect();

    // 1. Unsigned / empty signature push MUST be rejected (does not revoke self).
    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 4,
        issued_at: 1_699_999_900,
        expires_at: 1_700_003_600,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().connectionState).not.toBe("revoked");
    expect(await versionStore.getMinVersion("acct-alice")).toBe(3);

    // 2. Forged signature push MUST be rejected by verifyRevocationList.
    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 4,
        issued_at: 1_699_999_900,
        expires_at: 1_700_003_600,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "forged-sig",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().connectionState).not.toBe("revoked");
    expect(await versionStore.getMinVersion("acct-alice")).toBe(3);

    // 3. Rolled-back version (v2 < floor 3) MUST be rejected.
    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 2,
        issued_at: 1_699_999_900,
        expires_at: 1_700_003_600,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "valid-ed25519-sig",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().connectionState).not.toBe("revoked");

    // 4. Expired SRL push MUST be rejected.
    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 4,
        issued_at: 1_699_990_000,
        expires_at: 1_699_999_000,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "valid-ed25519-sig",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().connectionState).not.toBe("revoked");

    // 5. Validly signed, unexpired, monotonic v5 push revokes this device and advances floor to 5.
    client.applyEvent({
      type: "revocation_list_update",
      revocation_list: {
        version: 5,
        issued_at: 1_699_999_900,
        expires_at: 1_700_003_600,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "valid-ed25519-sig",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().connectionState).toBe("revoked");
    expect(await versionStore.getMinVersion("acct-alice")).toBe(5);
    expect(verifiedCalls.length).toBeGreaterThanOrEqual(2);
  });
});

function createFakeTimerRegistry() {
  let nextId = 1;
  const active = new Map<number, { fn: () => void; ms: number }>();
  return {
    scheduleTimer(fn: () => void, ms: number): ReturnType<typeof setTimeout> {
      const id = nextId++;
      active.set(id, { fn, ms });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimer(id: ReturnType<typeof setTimeout>): void {
      active.delete(id as unknown as number);
    },
    list(): Array<{ id: number; fn: () => void; ms: number }> {
      return [...active.entries()].map(([id, entry]) => ({ id, ...entry }));
    },
    fireByDelay(ms: number): boolean {
      for (const [id, entry] of active.entries()) {
        if (entry.ms === ms) {
          active.delete(id);
          entry.fn();
          return true;
        }
      }
      return false;
    },
    fireAll(): number {
      const entries = [...active.entries()];
      active.clear();
      for (const [, entry] of entries) {
        entry.fn();
      }
      return entries.length;
    },
  };
}

describe("Transport watchdog, lifecycle hooks, socket guards, and epoch re-handshake", () => {
  const validRevocationsResp = {
    version: 1,
    issued_at: 1_700_000_000,
    expires_at: 1_900_000_000,
    revoked_device_ids: [],
    identity_sig_b64: "ed25519RevocationSig==",
  };

  it("closes prior socket on overlapping connect(), ignores delayed callbacks from first socket, and schedules at most one reconnect timer", () => {
    const timers = createFakeTimerRegistry();
    const sockets: Array<EncryptedTunnelSocket & { closedWith: Array<{ code?: number; reason?: string }> }> = [];

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      now: () => 1_700_000_000_000,
      random: () => 0.5,
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          const closedWith: Array<{ code?: number; reason?: string }> = [];
          const ws: EncryptedTunnelSocket & { closedWith: Array<{ code?: number; reason?: string }> } = {
            closedWith,
            sendEncryptedEvent() {},
            close(code, reason) {
              closedWith.push({ code, reason });
            },
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          sockets.push(ws);
          return ws;
        },
      },
    });

    client.connect();
    const first = sockets[0]!;
    client.connect();
    const second = sockets[1]!;

    expect(first.closedWith).toEqual([{ code: 1000, reason: "reconnect_superseded" }]);
    expect(second.closedWith).toHaveLength(0);

    // Delayed callbacks on the first socket must be ignored completely.
    first.onopen?.();
    expect(client.getState().connectionState).toBe("connecting");
    first.onclose?.({ code: 1006, reason: "late_drop" });
    expect(client.getState().connectionState).toBe("connecting");
    expect(timers.list()).toHaveLength(0);

    // Closing the active second socket schedules exactly one reconnect timer.
    second.onclose?.({ code: 1006, reason: "network_drop" });
    expect(client.getState().connectionState).toBe("disconnected");
    expect(timers.list()).toHaveLength(1);
    const delay = timers.list()[0]!.ms;
    expect(delay).toBeGreaterThanOrEqual(RECONNECT_MIN_MS);
    expect(delay).toBeLessThanOrEqual(RECONNECT_MAX_MS);
  });

  it("resets lastSeq on delta event epoch increase and ignores stale lower-epoch deltas", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 42,
      ticket: makeTicket("tkt-e1"),
    });
    expect(client.getState().hostEpoch).toBe(1);
    expect(client.getState().lastSeq).toBe(42);

    // Higher host_epoch must reset lastSeq to the new event's seq (not max(42, 3)).
    client.applyEvent({
      type: "approval_created",
      host_epoch: 2,
      seq: 3,
      ticket: makeTicket("tkt-e2"),
    });
    expect(client.getState().hostEpoch).toBe(2);
    expect(client.getState().lastSeq).toBe(3);

    // Stale lower-epoch delta must not regress epoch or bump lastSeq.
    client.applyEvent({
      type: "approval_created",
      host_epoch: 1,
      seq: 99,
      ticket: makeTicket("tkt-stale-epoch"),
    });
    expect(client.getState().hostEpoch).toBe(2);
    expect(client.getState().lastSeq).toBe(3);
    expect(client.getState().openTickets.some((t) => t.ticket_id === "tkt-stale-epoch")).toBe(false);
  });

  it("re-handshakes Noise IK with <host_id>:<current_epoch> and resets lastSeq to 0 on cold-start cursor_gap (0 -> 1)", async () => {
    const timers = createFakeTimerRegistry();
    const rawSockets: Array<RawCarrierSocketLike & { sent: string[]; closed: boolean }> = [];
    const initStreamIds: string[] = [];
    const closedSessions: string[] = [];
    let currentEpoch = 0;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => currentEpoch,
      getPairedHost: () => ({
        hostId: "mac-host-1",
        remoteCertJson: '{"version":2,"device_id":"mac-host-1"}',
      }),
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return validRevocationsResp;
        },
      }),
      createRawSocket: () => {
        const sent: string[] = [];
        const sock: RawCarrierSocketLike & { sent: string[]; closed: boolean } = {
          sent,
          closed: false,
          send(data) {
            sent.push(data);
          },
          close() {
            sock.closed = true;
          },
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        rawSockets.push(sock);
        return sock;
      },
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew(params) {
          initStreamIds.push(params.stream_id);
          return {
            session_id: `sess-${params.host_epoch}`,
            handshake_init_b64: `init-e${params.host_epoch}==`,
          };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_sessionId, ptB64) {
          return `enc(${ptB64})`;
        },
        async tunnelDecrypt(_sessionId, ctB64) {
          return ctB64.replace(/^enc\(/, "").replace(/\)$/, "");
        },
        async tunnelClose(sessionId) {
          closedSessions.push(sessionId);
        },
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      transport,
    });
    client.subscribe((next) => {
      currentEpoch = next.hostEpoch;
    });

    // Cold-start connects at hostEpoch 0.
    client.connect();
    await new Promise((r) => setTimeout(r, 10));
    const firstRaw = rawSockets[0]!;
    firstRaw.onopen?.();
    await new Promise((r) => setTimeout(r, 10));
    expect(initStreamIds).toEqual(["mac-host-1:0"]);

    // Relay delivers cursor_gap reporting host is at epoch 1.
    firstRaw.onmessage?.({
      data: JSON.stringify({
        type: "cursor_gap",
        current_epoch: 1,
        oldest_available_seq: 1,
        latest_seq: 12,
      }),
    });
    await new Promise((r) => setTimeout(r, 15));

    // Old socket & Noise session are closed; immediate reconnect (no backoff timer) opens epoch 1.
    expect(firstRaw.closed).toBe(true);
    expect(closedSessions).toContain("sess-0");
    expect(client.getState().hostEpoch).toBe(1);
    expect(client.getState().lastSeq).toBe(0);
    expect(rawSockets).toHaveLength(2);

    const secondRaw = rawSockets[1]!;
    secondRaw.onopen?.();
    await new Promise((r) => setTimeout(r, 15));
    expect(initStreamIds).toEqual(["mac-host-1:0", "mac-host-1:1"]);
    const initFrame = JSON.parse(secondRaw.sent[0]!) as Record<string, unknown>;
    expect(initFrame.type).toBe("noise_ik_init");
    expect(initFrame.stream_id).toBe("mac-host-1:1");
  });

  it("enforces handshake timeout when /v1/identity/revocations stalls or noise_ik_resp is withheld and schedules reconnect backoff", async () => {
    const timers = createFakeTimerRegistry();
    const rawSockets: Array<RawCarrierSocketLike & { closedWith: Array<{ code?: number; reason?: string }> }> = [];
    let stallRevocations = true;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "mac-host-1",
        remoteCertJson: '{"version":2,"device_id":"mac-host-1"}',
      }),
      handshakeTimeoutMs: 5_000,
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      fetchImpl: async () => {
        if (stallRevocations) {
          return await new Promise<never>(() => {});
        }
        return {
          ok: true,
          status: 200,
          async json() {
            return validRevocationsResp;
          },
        };
      },
      createRawSocket: () => {
        const closedWith: Array<{ code?: number; reason?: string }> = [];
        const sock: RawCarrierSocketLike & { closedWith: Array<{ code?: number; reason?: string }> } = {
          closedWith,
          send() {},
          close(code, reason) {
            closedWith.push({ code, reason });
          },
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        rawSockets.push(sock);
        return sock;
      },
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "sess-timeout", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_s, pt) {
          return pt;
        },
        async tunnelDecrypt(_s, ct) {
          return ct;
        },
        async tunnelClose() {},
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      random: () => 0.5,
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      transport,
    });

    // Case 1: /v1/identity/revocations stalls forever.
    client.connect();
    await new Promise((r) => setTimeout(r, 10));
    rawSockets[0]!.onopen?.();
    expect(timers.fireByDelay(5_000)).toBe(true);
    expect(rawSockets[0]!.closedWith).toEqual([{ code: 1008, reason: "noise_ik_handshake_timeout" }]);
    expect(client.getState().connectionState).toBe("disconnected");
    // Reconnect timer was scheduled with bounded backoff.
    expect(timers.list()).toHaveLength(1);
    expect(timers.list()[0]!.ms).toBeGreaterThanOrEqual(RECONNECT_MIN_MS);

    // Case 2: revocations succeeds, but peer withholds noise_ik_resp.
    stallRevocations = false;
    timers.fireAll(); // fire reconnect timer
    await new Promise((r) => setTimeout(r, 10));
    rawSockets[1]!.onopen?.();
    await new Promise((r) => setTimeout(r, 10));
    expect(timers.fireByDelay(5_000)).toBe(true);
    expect(rawSockets[1]!.closedWith).toEqual([{ code: 1008, reason: "noise_ik_handshake_timeout" }]);
    expect(client.getState().connectionState).toBe("disconnected");
    expect(timers.list()).toHaveLength(1);
  });

  it("sends encrypted ping keepalives, stays healthy on pong, replies to inbound ping, and closes + reconnects on silence", () => {
    const timers = createFakeTimerRegistry();
    const sent: Array<Record<string, unknown>> = [];
    const sockets: Array<EncryptedTunnelSocket & { closedWith: Array<{ code?: number; reason?: string }> }> = [];
    let clock = 1_700_000_000_000;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      now: () => clock,
      random: () => 0.5,
      // Not the resync deadline (RESYNC_TIMEOUT_MS): the fake registry fires
      // by delay, and a connect arms both.
      heartbeatIntervalMs: 12_000,
      livenessTimeoutMs: 4_000,
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          const closedWith: Array<{ code?: number; reason?: string }> = [];
          const ws: EncryptedTunnelSocket & { closedWith: Array<{ code?: number; reason?: string }> } = {
            closedWith,
            sendEncryptedEvent(payload) {
              sent.push(payload);
            },
            close(code, reason) {
              closedWith.push({ code, reason });
            },
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          sockets.push(ws);
          return ws;
        },
      },
    });

    client.connect();
    const first = sockets[0]!;
    first.onopen?.();
    sent.length = 0;

    // Inbound ping gets an encrypted pong reply.
    first.onmessage?.({ data: JSON.stringify({ type: "ping", ts_ms: 12345 }) });
    expect(sent).toContainEqual({ type: "pong", ts_ms: 12345 });
    sent.length = 0;

    // Idle interval fires -> client sends encrypted ping and arms liveness deadline.
    clock += 12_000;
    expect(timers.fireByDelay(12_000)).toBe(true);
    expect(sent).toContainEqual({ type: "ping", ts_ms: clock });

    // Answering with pong cancels liveness timeout and keeps the socket healthy.
    clock += 1_000;
    first.onmessage?.({ data: JSON.stringify({ type: "pong", ts_ms: clock - 1_000 }) });
    expect(first.closedWith).toHaveLength(0);
    expect(client.getState().connectionState).toBe("connected");
    expect(timers.fireByDelay(4_000)).toBe(false);

    // Next idle interval fires ping, but peer stays completely silent -> watchdog closes and schedules reconnect.
    clock += 12_000;
    expect(timers.fireByDelay(12_000)).toBe(true);
    clock += 4_000;
    expect(timers.fireByDelay(4_000)).toBe(true);

    expect(first.closedWith).toEqual([{ code: 4000, reason: "heartbeat_timeout" }]);
    expect(client.getState().connectionState).toBe("disconnected");
    expect(timers.list()).toHaveLength(1);
    expect(timers.list()[0]!.ms).toBeGreaterThanOrEqual(RECONNECT_MIN_MS);
  });

  it("recovers tunnel on AppState active resume and network interface change, and does nothing when revoked", () => {
    const timers = createFakeTimerRegistry();
    const sent: Array<Record<string, unknown>> = [];
    const sockets: EncryptedTunnelSocket[] = [];
    let clock = 1_700_000_000_000;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      now: () => clock,
      random: () => 0.5,
      heartbeatIntervalMs: 15_000,
      livenessTimeoutMs: 5_000,
      scheduleTimer: timers.scheduleTimer,
      clearTimer: timers.clearTimer,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          const ws: EncryptedTunnelSocket = {
            sendEncryptedEvent(payload) {
              sent.push(payload);
            },
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          sockets.push(ws);
          return ws;
        },
      },
    });

    let appStateCb: ((next: AppStateStatusLike) => void) | null = null;
    let netCb: ((snapshot: NetworkConnectivitySnapshot) => void) | null = null;
    let appStateRemoved = false;
    let netRemoved = false;

    const detach = attachControlPlaneLifecycleListeners({
      client,
      appStateModule: {
        currentState: "background",
        addEventListener(_type, cb) {
          appStateCb = cb;
          return {
            remove() {
              appStateRemoved = true;
            },
          };
        },
      },
      networkListener: (cb) => {
        netCb = cb;
        return () => {
          netRemoved = true;
        };
      },
    });

    // 1. Disconnected client resumes to foreground -> immediately connects.
    appStateCb!("active");
    expect(sockets).toHaveLength(1);
    sockets[0]!.onopen?.();
    sent.length = 0;

    // 2. Background -> active while connected -> probes liveness with immediate ping.
    appStateCb!("background");
    clock += 3_000;
    appStateCb!("active");
    expect(sent).toContainEqual({ type: "ping", ts_ms: clock });

    // 3. Network interface handoff (wifi -> cellular) -> recycles socket immediately.
    netCb!({ isConnected: true, isInternetReachable: true, type: "wifi" });
    const countBeforeHandoff = sockets.length;
    netCb!({ isConnected: true, isInternetReachable: true, type: "cellular" });
    expect(sockets.length).toBe(countBeforeHandoff + 1);

    // 4. After revocation (close 4003), neither AppState nor network changes reconnect.
    sockets[sockets.length - 1]!.onclose?.({
      code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
      reason: "device_revoked",
    });
    expect(client.getState().connectionState).toBe("revoked");
    const countWhenRevoked = sockets.length;

    appStateCb!("background");
    appStateCb!("active");
    netCb!({ isConnected: false, isInternetReachable: false, type: "none" });
    netCb!({ isConnected: true, isInternetReachable: true, type: "wifi" });
    expect(sockets.length).toBe(countWhenRevoked);
    expect(client.getState().connectionState).toBe("revoked");

    detach();
    expect(appStateRemoved).toBe(true);
    expect(netRemoved).toBe(true);
  });
});

describe("ControlPlaneClient canonical wire.rs field names", () => {
  it("reads open_approvals and tolerates a missing probe_gaps on inbox_snapshot", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "inbox_snapshot",
      host_id: "host-1",
      host_epoch: 1,
      seq: 1,
      sessions: [makeAntigravityIdleSession()],
      open_approvals: [makeTicket("t-wire")],
      generated_at_ms: 1_700_000_000_000,
    });
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["t-wire"]);
    expect(client.getState().probeGaps).toEqual([]);
  });

  it("applies revocation_list_update carrying the canonical `list` field", async () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "revocation_list_update",
      list: {
        version: 7,
        issued_at: 1_700_000_007,
        expires_at: 1_800_000_000,
        revoked_device_ids: ["ios-device-1"],
        identity_sig_b64: "sig==",
      },
    });
    await client.flushPendingRevocationChecks();
    expect(client.getState().connectionState).toBe("revoked");
  });

  it("builds a steering_expired banner from wire `expired_at` when no message is sent", () => {
    const { client } = createHarness();
    client.applyEvent({
      type: "steering_expired",
      host_epoch: 0,
      seq: 1,
      request_id: "steer-1",
      session_key: "agy:repo:1",
      expired_at: 1_700_007_200,
    });
    const banner = client.getState().banners[0];
    expect(banner?.kind).toBe("steering_expired");
    expect(banner?.message).toContain("steer-1");
  });

  it("sends a request_id on snapshot_resync_req", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;
    client.requestInboxSnapshot();
    const frame = sent.find((m) => m.type === "snapshot_resync_req");
    expect(typeof frame?.request_id).toBe("string");
    expect(String(frame?.request_id).length).toBeGreaterThan(0);
  });

  it("serializes inbound tunnelDecrypt calls so frames are delivered in arrival order", async () => {
    let rawSocket: RawCarrierSocketLike | null = null;
    let activeDecrypts = 0;
    let maxConcurrentDecrypts = 0;
    const decryptOrder: string[] = [];
    const deliveredMessages: string[] = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-42",
      getHostEpoch: () => 7,
      getAccountKey: () => "acct-serial",
      revocationVersionStore: createMemoryRevocationVersionStore(),
      getPairedHost: () => ({
        hostId: "mac-studio-1",
        accountId: "acct-serial",
        remoteCertJson: '{"version":2,"device_id":"mac-studio-1"}',
      }),
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return {
            version: 12,
            issued_at: 1_700_000_000,
            expires_at: 1_700_086_400,
            revoked_device_ids: [],
            identity_sig_b64: "sigV12==",
          };
        },
      }),
      createRawSocket: () => {
        const sock: RawCarrierSocketLike = {
          send() {},
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        rawSocket = sock;
        return sock;
      },
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-42",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "ed25519SigB64==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "noise-sess-serial", handshake_init_b64: "init==" };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_sessionId, plaintextB64) {
          return `enc(${plaintextB64})`;
        },
        async tunnelDecrypt(_sessionId, ciphertextB64) {
          activeDecrypts += 1;
          if (activeDecrypts > maxConcurrentDecrypts) {
            maxConcurrentDecrypts = activeDecrypts;
          }
          const inner = ciphertextB64.replace(/^enc\(/, "").replace(/\)$/, "");
          const decoded = base64ToUtf8(inner);
          const seq = (JSON.parse(decoded) as { seq: number }).seq;
          // Delay seq 1 longer than seq 2 so unserialized calls would overlap and invert order.
          await new Promise((r) => setTimeout(r, seq === 1 ? 30 : 5));
          decryptOrder.push(`seq:${seq}`);
          activeDecrypts -= 1;
          return inner;
        },
        async tunnelClose() {},
      },
    });

    const sock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onmessage = (ev) => deliveredMessages.push(ev.data);
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    rawSocket!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "mac-studio-1:7",
        handshake_resp_b64: "resp==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));

    for (const seq of [1, 2, 3]) {
      const plain = JSON.stringify({ type: "serial_probe", seq });
      rawSocket!.onmessage?.({
        data: JSON.stringify({
          v: 1,
          frame_id: `mac-studio-1:7:${seq}`,
          stream_id: "mac-studio-1:7",
          seq,
          from_device: "mac-studio-1",
          to_devices: ["ios-dev-42"],
          ttl_sec: 60,
          class: "control",
          ciphertext_b64: `enc(${utf8ToBase64(plain)})`,
        }),
      });
    }
    await new Promise((r) => setTimeout(r, 80));
    expect(maxConcurrentDecrypts).toBe(1);
    expect(decryptOrder).toEqual(["seq:1", "seq:2", "seq:3"]);
    expect(deliveredMessages.map((m) => (JSON.parse(m) as { seq: number }).seq)).toEqual([
      1, 2, 3,
    ]);
    sock.close();
  });
});
