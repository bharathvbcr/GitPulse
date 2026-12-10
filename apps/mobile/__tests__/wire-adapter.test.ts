import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import {
  adaptInboundWireEvent,
  adaptOutboundWireCommand,
  normalizeHarnessToMobile,
  normalizeHarnessToWire,
  WireAdapterError,
} from "../src/client/wireAdapter";
import { deriveCapabilityBadges } from "../src/protocol/types";

/**
 * Canonical JSON fixtures mirroring `src-tauri/crates/waylode-protocol/src/wire.rs`
 * serialization output (`#[serde(tag = "type", rename_all = "snake_case")]`,
 * `skip_serializing_if = "Vec::is_empty"` on `SessionSnapshot`).
 */
const CANONICAL_AGY_SESSION = {
  session_key: "agy:repo:1",
  repo_path: "/Users/dev/GitPulse",
  repo_label: "Waylode",
  worktree_path: "/Users/dev/GitPulse",
  branch: "main",
  harness: "agy",
  title: "Antigravity IDE Session",
  presence: "live",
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
  updated_at_ms: 1_700_000_000_000,
};

const CANONICAL_TICKET = {
  ticket_id: "tkt-wire-1",
  host_id: "host-mac-1",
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
  expires_at: 1_700_001_800,
};

const CANONICAL_SIGNED_APPROVAL_DECISION = {
  host_id: "host-mac-1",
  ticket_id: "tkt-wire-1",
  input_sha256: "a".repeat(64),
  decision: "allow_once",
  nonce: "nonce-approval-1",
  issued_at: 1_700_000_010,
  expires_at: 1_700_000_310,
  device_id: "ios-dev-1",
  sig_p256_der_b64: "MEUCIQDapprovalSig==",
};

const CANONICAL_SIGNED_STEERING_CONFIRM = {
  host_id: "host-mac-1",
  session_key: "agy:repo:1",
  request_id: "req-steer-1",
  expect_route: "queued_next_turn",
  text_sha256: "b".repeat(64),
  issued_at: 1_700_000_010,
  expires_at: 1_700_000_310,
  nonce: "nonce-steer-1",
  device_id: "ios-dev-1",
  sig_p256_der_b64: "MEUCIQDsteeringSig==",
};

describe("wireAdapter: harness normalization", () => {
  it("maps agy <-> antigravity symmetrically and preserves other harnesses", () => {
    expect(normalizeHarnessToMobile("agy")).toBe("antigravity");
    expect(normalizeHarnessToMobile("antigravity")).toBe("antigravity");
    expect(normalizeHarnessToMobile("claude")).toBe("claude");
    expect(normalizeHarnessToMobile("codex")).toBe("codex");
    expect(normalizeHarnessToMobile("manvi")).toBe("manvi");

    expect(normalizeHarnessToWire("antigravity")).toBe("agy");
    expect(normalizeHarnessToWire("agy")).toBe("agy");
    expect(normalizeHarnessToWire("claude")).toBe("claude");

    expect(() => normalizeHarnessToMobile("unknown-harness")).toThrow(WireAdapterError);
  });
});

describe("wireAdapter: canonical wire.rs -> mobile inbound translation", () => {
  it("translates inbox_snapshot (open_approvals -> open_tickets, probe_gaps: [], agy -> antigravity) and drives Antigravity badges + idle steering preview", async () => {
    const canonicalInboxSnapshot = {
      type: "inbox_snapshot",
      host_id: "host-mac-1",
      host_epoch: 3,
      seq: 42,
      sessions: [CANONICAL_AGY_SESSION],
      open_approvals: [CANONICAL_TICKET],
      generated_at_ms: 1_700_000_000_123,
    };

    const adapted = adaptInboundWireEvent(canonicalInboxSnapshot, {
      hostEpoch: 3,
      seq: 42,
    });
    expect(adapted.type).toBe("inbox_snapshot");
    if (adapted.type !== "inbox_snapshot") throw new Error("unexpected type");

    expect(adapted.host_epoch).toBe(3);
    expect(adapted.seq).toBe(42);
    expect(adapted.probe_gaps).toEqual([]);
    expect(adapted.open_tickets).toHaveLength(1);
    expect(adapted.open_tickets[0]?.ticket_id).toBe("tkt-wire-1");

    const session = adapted.sessions[0]!;
    expect(session.harness).toBe("antigravity");
    expect(session.capabilities.harness).toBe("antigravity");
    expect(session.host_id).toBe("host-mac-1");
    expect(session.active_subagents).toEqual([]);
    expect(session.pending_approval_ids).toEqual([]);

    // Antigravity capability badges render honestly
    const badges = deriveCapabilityBadges(session);
    expect(badges.map((b) => b.label)).toEqual([
      "Ungated / Native Only",
      "Queued — Next Turn",
    ]);
    expect(badges[0]?.detail).toContain("Antigravity tool calls are NOT gated");

    // ControlPlaneClient applies without throwing and computes idle Antigravity queued_next_turn preview
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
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
          }) as EncryptedTunnelSocket,
      },
    });
    client.applyEvent(adapted);
    expect(client.getState().sessions.filter((s) => s.harness === "antigravity")).toHaveLength(1);
    expect(client.getState().openTickets).toHaveLength(1);
    expect(client.getState().probeGaps).toEqual([]);
    expect(client.getState().hostEpoch).toBe(3);
    expect(client.getState().lastSeq).toBe(42);

    const preview = await client.previewSteering({
      request_id: "req-agy-preview",
      session_key: "agy:repo:1",
      text: "Check build status",
    });
    expect(preview.expect_route).toBe("queued_next_turn");
    expect(preview.delivery_mode).toBe("queued_next_turn");
    expect(preview.queued_ttl_sec).toBe(7200);
  });

  it("attaches verified OuterFrame epoch/seq to session_delta, approval_created, approval_resolved, and steering_expired without cursor corruption", () => {
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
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
          }) as EncryptedTunnelSocket,
      },
    });

    const delta = adaptInboundWireEvent(
      {
        type: "session_delta",
        host_id: "host-mac-1",
        session: CANONICAL_AGY_SESSION,
      },
      { hostEpoch: 5, seq: 10 },
    );
    client.applyEvent(delta);
    expect(client.getState().hostEpoch).toBe(5);
    expect(client.getState().lastSeq).toBe(10);
    expect(client.getState().sessions[0]?.harness).toBe("antigravity");

    const created = adaptInboundWireEvent(
      {
        type: "approval_created",
        ticket: CANONICAL_TICKET,
      },
      { hostEpoch: 5, seq: 11 },
    );
    client.applyEvent(created);
    expect(client.getState().hostEpoch).toBe(5);
    expect(client.getState().lastSeq).toBe(11);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-wire-1"]);

    const resolved = adaptInboundWireEvent(
      {
        type: "approval_resolved",
        resolved: {
          ticket_id: "tkt-wire-1",
          host_id: "host-mac-1",
          outcome: "not_applied",
          reason: "user_returned_to_desk",
          resolved_at: 1_700_000_050,
        },
      },
      { hostEpoch: 5, seq: 12 },
    );
    client.applyEvent(resolved);
    expect(client.getState().hostEpoch).toBe(5);
    expect(client.getState().lastSeq).toBe(12);
    expect(client.getState().openTickets).toHaveLength(0);
    expect(client.getState().banners[0]?.kind).toBe("not_applied");
    expect(client.getState().banners[0]?.ticket_id).toBe("tkt-wire-1");

    const expired = adaptInboundWireEvent(
      {
        type: "steering_expired",
        request_id: "req-steer-1",
        session_key: "agy:repo:1",
        expired_at: 1_700_007_200,
      },
      { hostEpoch: 5, seq: 13 },
    );
    client.applyEvent(expired);
    expect(client.getState().hostEpoch).toBe(5);
    expect(client.getState().lastSeq).toBe(13);
    expect(Number.isNaN(client.getState().lastSeq)).toBe(false);
    expect(client.getState().banners[0]?.kind).toBe("steering_expired");
    expect(client.getState().banners[0]?.session_key).toBe("agy:repo:1");
  });

  it("translates pty_output (data_b64 -> chunk_b64) and revocation_list_update (list -> revocation_list)", () => {
    const pty = adaptInboundWireEvent(
      {
        type: "pty_output",
        session_key: "claude:repo:1",
        chunk_seq: 9,
        data_b64: utf8ToBase64("hello\r\n"),
      },
      { hostEpoch: 4, seq: 20 },
    );
    expect(pty).toEqual({
      type: "pty_output",
      host_epoch: 4,
      seq: 20,
      session_key: "claude:repo:1",
      chunk_b64: utf8ToBase64("hello\r\n"),
    });

    const revUpdate = adaptInboundWireEvent(
      {
        type: "revocation_list_update",
        list: {
          version: 4,
          issued_at: 1_700_000_000,
          expires_at: 1_700_003_600,
          revoked_device_ids: ["ios-revoked-1"],
          identity_sig_b64: "ed25519Sig==",
        },
      },
      { hostEpoch: 4, seq: 21 },
    );
    expect(revUpdate).toEqual({
      type: "revocation_list_update",
      revocation_list: {
        version: 4,
        issued_at: 1_700_000_000,
        expires_at: 1_700_003_600,
        revoked_device_ids: ["ios-revoked-1"],
        identity_sig_b64: "ed25519Sig==",
      },
    });
  });

  it("fails closed when required canonical fields are missing or types are unknown", () => {
    // Missing open_approvals (legacy open_tickets must not silently pass)
    expect(() =>
      adaptInboundWireEvent(
        {
          type: "inbox_snapshot",
          host_id: "host-1",
          host_epoch: 1,
          seq: 1,
          sessions: [],
          open_tickets: [],
          generated_at_ms: 1_700_000_000_000,
        },
        { hostEpoch: 1, seq: 1 },
      ),
    ).toThrow(WireAdapterError);

    // Missing resolved wrapper on approval_resolved
    expect(() =>
      adaptInboundWireEvent(
        {
          type: "approval_resolved",
          ticket_id: "tkt-1",
          host_id: "host-1",
          outcome: "applied",
          resolved_at: 1_700_000_000,
        },
        { hostEpoch: 1, seq: 2 },
      ),
    ).toThrow(WireAdapterError);

    // Missing security-critical identity_sig_b64 on revocation_list_update
    expect(() =>
      adaptInboundWireEvent(
        {
          type: "revocation_list_update",
          list: {
            version: 1,
            issued_at: 1_700_000_000,
            expires_at: 1_700_003_600,
            revoked_device_ids: [],
            identity_sig_b64: "",
          },
        },
        { hostEpoch: 1, seq: 3 },
      ),
    ).toThrow(WireAdapterError);

    // Missing input_sha256 on approval_created
    expect(() =>
      adaptInboundWireEvent(
        {
          type: "approval_created",
          ticket: { ...CANONICAL_TICKET, input_sha256: "" },
        },
        { hostEpoch: 1, seq: 4 },
      ),
    ).toThrow(WireAdapterError);

    // Unknown event type
    expect(() =>
      adaptInboundWireEvent({ type: "device_revoke_req", device_id: "x" }, { hostEpoch: 1, seq: 5 }),
    ).toThrow(WireAdapterError);
  });
});

describe("wireAdapter: mobile -> canonical wire.rs outbound translation", () => {
  it("translates snapshot_resync_req, steering_confirm_req, pty_input, and preserves P-256 signed payloads untouched", () => {
    const resync = adaptOutboundWireCommand(
      {
        type: "snapshot_resync_req",
        after_epoch: 3,
        after_seq: 42,
      },
      { generateRequestId: () => "resync-fixed-1" },
    );
    expect(resync).toEqual({
      type: "snapshot_resync_req",
      request_id: "resync-fixed-1",
    });

    const steerConfirm = adaptOutboundWireCommand({
      type: "steering_confirm_req",
      request_id: "req-steer-1",
      session_key: "agy:repo:1",
      expect_route: "queued_next_turn",
      text: "Check failing test",
      confirm_token: "tok-1",
      signed: CANONICAL_SIGNED_STEERING_CONFIRM,
    });
    expect(steerConfirm).toEqual({
      type: "steering_confirm_req",
      req: {
        request_id: "req-steer-1",
        session_key: "agy:repo:1",
        expect_route: "queued_next_turn",
        text: "Check failing test",
        confirm_token: "tok-1",
        signed: CANONICAL_SIGNED_STEERING_CONFIRM,
      },
    });
    // Reference & byte-for-byte identity of SignedSteeringConfirm
    expect((steerConfirm.req as Record<string, unknown>).signed).toBe(
      CANONICAL_SIGNED_STEERING_CONFIRM,
    );

    const ptyInput = adaptOutboundWireCommand({
      type: "pty_input",
      session_key: "claude:repo:1",
      audit_id: "grant-audit-99",
      data_b64: utf8ToBase64("ls\n"),
    });
    expect(ptyInput).toEqual({
      type: "pty_input",
      session_key: "claude:repo:1",
      consent_grant_id: "grant-audit-99",
      data_b64: utf8ToBase64("ls\n"),
    });
    expect("audit_id" in ptyInput).toBe(false);

    const approval = adaptOutboundWireCommand({
      type: "approval_decide",
      decision: CANONICAL_SIGNED_APPROVAL_DECISION,
    });
    expect(approval).toEqual({
      type: "approval_decide",
      decision: CANONICAL_SIGNED_APPROVAL_DECISION,
    });
    expect(approval.decision).toBe(CANONICAL_SIGNED_APPROVAL_DECISION);
  });

  it("rejects nonexistent device_revoke_req outbound command", () => {
    expect(() =>
      adaptOutboundWireCommand({
        type: "device_revoke_req",
        device_id: "ios-dev-2",
      }),
    ).toThrow(WireAdapterError);
  });
});

describe("revokeDevice REST authentication & removal of device_revoke_req", () => {
  it("sends signed DELETE /v1/devices/{id} via createNoiseRelayTransport.revokeDevice and never emits device_revoke_req", async () => {
    const fetchCalls: Array<{ url: string; method: string; headers: Record<string, string> }> = [];
    const rawSent: string[] = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 2,
      getPairedHost: () => ({
        hostId: "host-mac-1",
        remoteCertJson: '{"version":2}',
      }),
      fetchImpl: async (url, init) => {
        fetchCalls.push({ url, method: init.method, headers: init.headers });
        return {
          ok: true,
          status: 204,
          async json() {
            throw new Error("204 has no body");
          },
        };
      },
      createRawSocket: () =>
        ({
          send(data: string) {
            rawSent.push(data);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        }) as RawCarrierSocketLike,
      crypto: {
        async signRelayRequest(method, requestUri) {
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": `sig:${method}:${requestUri}`,
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "s1", handshake_init_b64: "m1==" };
        },
        async tunnelHandshakeComplete() {
          return { session_id: "s1", handshake_hash_b64: "h1==" };
        },
        async tunnelEncrypt(_id, pt) {
          return `enc(${pt})`;
        },
        async tunnelDecrypt(_id, ct) {
          return ct.replace(/^enc\(/, "").replace(/\)$/, "");
        },
        async tunnelClose() {},
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport,
    });

    await client.revokeDevice("ios/dev 2");

    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0]?.method).toBe("DELETE");
    expect(fetchCalls[0]?.url).toBe("https://relay.gitpulse.dev/v1/devices/ios%2Fdev%202");
    expect(fetchCalls[0]?.headers["X-GitPulse-Signature"]).toBe(
      "sig:DELETE:/v1/devices/ios%2Fdev%202",
    );
    expect(rawSent).toHaveLength(0);
  });

  it("fails closed in ControlPlaneClient.revokeDevice when transport omits revokeDevice (never sends device_revoke_req)", async () => {
    const sent: Array<Record<string, unknown>> = [];
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () =>
          ({
            sendEncryptedEvent(payload) {
              sent.push(payload);
            },
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          }) as EncryptedTunnelSocket,
      },
    });
    client.connect();

    await expect(client.revokeDevice("ios-dev-2")).rejects.toThrow(/DELETE \/v1\/devices/);
    expect(sent.some((m) => m.type === "device_revoke_req")).toBe(false);
  });

  it("serializes inbound tunnelDecrypt so out-of-order decrypt completions preserve arrival order", async () => {
    let rawSocket: {
      onopen: (() => void) | null;
      onmessage: ((ev: { data: string }) => void) | null;
      onclose: ((ev?: { code?: number; reason?: string }) => void) | null;
      onerror: ((err: unknown) => void) | null;
      send: (data: string) => void;
      close: () => void;
    } | null = null;

    let releaseFirstDecrypt: (() => void) | null = null;
    const firstDecryptGate = new Promise<void>((resolve) => {
      releaseFirstDecrypt = resolve;
    });

    const delivered: Array<{ type: string; seq?: number }> = [];
    const transport = createNoiseRelayTransport({
      relayBaseUrl: "https://relay.gitpulse.dev",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 7,
      getPairedHost: () => ({
        hostId: "host-mac-1",
        remoteCertJson: '{"device_id":"host-mac-1"}',
      }),
      fetchImpl: async () =>
        ({
          ok: true,
          status: 200,
          json: async () => ({
            version: 1,
            issued_at: 100,
            expires_at: 200,
            revoked_device_ids: [],
            identity_sig_b64: "sig",
          }),
        }) as unknown as Response,
      createRawSocket: () => {
        rawSocket = {
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
          send: () => {},
          close: () => {},
        };
        return rawSocket;
      },
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "s-order", handshake_init_b64: "m1==" };
        },
        async tunnelHandshakeComplete() {
          return { session_id: "s-order", handshake_hash_b64: "h1==" };
        },
        async tunnelEncrypt(_id, pt) {
          return pt;
        },
        async tunnelDecrypt(_id, ct) {
          if (ct.startsWith("slow:")) {
            await firstDecryptGate;
            return ct.slice("slow:".length);
          }
          return ct.slice("fast:".length);
        },
        async tunnelClose() {},
      },
    });

    const sock = transport.connectEncrypted("/v1/tunnel/ws?after_epoch=7&after_seq=0");
    sock.onmessage = (ev) => {
      const parsed = JSON.parse(ev.data) as { type: string; seq?: number };
      delivered.push({ type: parsed.type, seq: parsed.seq });
    };

    // Wait for async start() to bind socket and trigger onopen.
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    // Complete Noise IK handshake with GPTF v1 OuterFrame msg2.
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "host-mac-1:7:hs2",
        stream_id: "host-mac-1:7",
        seq: 0,
        from_device: "host-mac-1",
        to_devices: ["ios-dev-1"],
        ttl_sec: 30,
        class: "control",
        ciphertext_b64: "m2==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));

    const frame1Plain = Buffer.from(
      JSON.stringify({
        type: "approval_created",
        ticket: CANONICAL_TICKET,
      }),
      "utf8",
    ).toString("base64");
    const frame2Plain = Buffer.from(
      JSON.stringify({
        type: "approval_resolved",
        resolved: {
          ticket_id: "tkt-1",
          host_id: "host-mac-1",
          outcome: "applied",
          resolved_at: 1700000100,
        },
      }),
      "utf8",
    ).toString("base64");

    // Frame 1 is delayed in decrypt; Frame 2 decrypts immediately.
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "host-mac-1:7:1",
        stream_id: "host-mac-1:7",
        seq: 1,
        from_device: "host-mac-1",
        to_devices: ["ios-dev-1"],
        ttl_sec: 120,
        class: "approval",
        ciphertext_b64: `slow:${frame1Plain}`,
      }),
    });
    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        frame_id: "host-mac-1:7:2",
        stream_id: "host-mac-1:7",
        seq: 2,
        from_device: "host-mac-1",
        to_devices: ["ios-dev-1"],
        ttl_sec: 120,
        class: "approval",
        ciphertext_b64: `fast:${frame2Plain}`,
      }),
    });

    await new Promise((r) => setTimeout(r, 15));
    // Frame 2 must NOT have been delivered ahead of Frame 1.
    expect(delivered).toHaveLength(0);

    releaseFirstDecrypt!();
    await new Promise((r) => setTimeout(r, 15));

    expect(delivered).toEqual([
      { type: "approval_created", seq: 1 },
      { type: "approval_resolved", seq: 2 },
    ]);
  });
});
