import { afterEach, describe, expect, it } from "vitest";
import {
  __setWaylodeCryptoBindingForTests,
  assertValidSignedSessionStop,
  WaylodeCrypto,
  type NativeWaylodeCryptoBinding,
  type SignedSessionStop,
} from "@waylode/crypto";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  formatNanoUsd,
  formatTokenCount,
  getBreakerBadge,
  getCapProgress,
  getRemoteStopAvailability,
  totalSessionTokens,
} from "../src/protocol/spend";
import type { SessionSnapshot, SessionSpendSnapshot } from "../src/protocol/types";

function makeSignedStop(overrides: Partial<SignedSessionStop> = {}): SignedSessionStop {
  return {
    host_id: "host-mac-1",
    session_key: "codex:repo:1",
    request_id: "stop-req-1",
    mode: "interrupt_turn",
    nonce: "nonce-stop-1",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_120,
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDdummySignatureBase64==",
    ...overrides,
  };
}

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    session_key: "codex:repo:1",
    host_id: "host-mac-1",
    repo_path: "/Users/dev/GitPulse",
    repo_label: "Waylode",
    worktree_path: "/Users/dev/GitPulse",
    branch: "main",
    harness: "codex",
    title: "Codex Worker",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "codex",
      approval_channel: "codex_app_server",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      ungated: false,
      pty_input_enabled: false,
      supports_remote_stop: true,
      stop_channel: "codex_turn_interrupt",
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

function createClientHarness() {
  const sent: Array<Record<string, unknown>> = [];
  let socket: EncryptedTunnelSocket | null = null;

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    now: () => 1_700_000_000_000,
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
        socket = ws;
        return ws;
      },
    },
  });

  client.connect();
  socket!.onopen?.();
  sent.length = 0;

  return { client, sent };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("Spend formatting, circuit-breaker badges, and stop availability", () => {
  it("formats nano-USD, token counts, and cap progress cleanly", () => {
    expect(formatNanoUsd(0)).toBe("$0.00");
    expect(formatNanoUsd(5_000_000)).toBe("$0.0050");
    expect(formatNanoUsd(1_250_000_000)).toBe("$1.25");

    expect(formatTokenCount(0)).toBe("0");
    expect(formatTokenCount(420)).toBe("420");
    expect(formatTokenCount(12_400)).toBe("12.4K");
    expect(formatTokenCount(2_500_000)).toBe("2.5M");

    expect(getCapProgress(2_500_000_000, 5_000_000_000)).toBe(0.5);
    expect(getCapProgress(9_000_000_000, 5_000_000_000)).toBe(1);
    expect(getCapProgress(1_000_000_000, undefined)).toBeNull();
  });

  it("derives honest breaker badges for ok, warning, tripped_session, and tripped_daily", () => {
    const base: SessionSpendSnapshot = {
      cost_nano_usd: 1_000_000_000,
      input_tokens: 10_000,
      output_tokens: 2_000,
      cache_read_tokens: 3_000,
      cache_creation_tokens: 500,
      daily_cost_nano_usd: 3_000_000_000,
      daily_cap_nano_usd: 25_000_000_000,
      session_cap_nano_usd: 5_000_000_000,
      breaker_state: "ok",
    };
    expect(totalSessionTokens(base)).toBe(15_500);
    expect(getBreakerBadge(base).tone).toBe("success");
    expect(getBreakerBadge({ ...base, breaker_state: "warning" }).tone).toBe("warning");
    expect(getBreakerBadge({ ...base, breaker_state: "tripped_session" }).shortLabel).toBe(
      "CAP TRIPPED",
    );
    expect(getBreakerBadge({ ...base, breaker_state: "tripped_daily" }).shortLabel).toBe(
      "DAILY CAP",
    );
  });

  it("marks observe-only and legacy sessions without supports_remote_stop as unsupported", () => {
    const legacySession = makeSession({
      capabilities: {
        harness: "antigravity",
        approval_channel: "native_only",
        supports_remote_approval: false,
        supports_active_steering: true,
        supports_idle_wake: false,
        ungated: true,
        pty_input_enabled: false,
      },
      spend: undefined,
    });
    const avail = getRemoteStopAvailability(legacySession);
    expect(avail.supported).toBe(false);
    expect(avail.reason).toContain("ungated");

    const codexAvail = getRemoteStopAvailability(makeSession());
    expect(codexAvail.supported).toBe(true);
    expect(codexAvail.channelLabel).toBe("Codex Turn Interrupt");
  });
});

describe("SignedSessionStop security invariants", () => {
  it("accepts a valid SignedSessionStop and rejects unknown fields, invalid modes, or bad timestamps", () => {
    const valid = makeSignedStop();
    expect(() => assertValidSignedSessionStop(valid)).not.toThrow();

    expect(() =>
      assertValidSignedSessionStop({ ...valid, pty_input: "rm -rf /" }),
    ).toThrow(/deny_unknown_fields/);

    expect(() =>
      assertValidSignedSessionStop({ ...valid, mode: "kill_all" }),
    ).toThrow(/Invalid SessionStopMode/);

    expect(() =>
      assertValidSignedSessionStop({ ...valid, expires_at: valid.issued_at }),
    ).toThrow(/expires_at must be after issued_at/);
  });

  it("presentStopConfirmSheet enforces metadata parity and fails closed on spoofing", async () => {
    const baseBinding: Partial<NativeWaylodeCryptoBinding> = {
      presentStopConfirmSheet: async (req) => ({
        status: "signed",
        signed_stop: makeSignedStop({
          host_id: req.host_id,
          session_key: req.session_key,
          request_id: req.request_id,
          mode: req.mode,
        }),
      }),
    };

    __setWaylodeCryptoBindingForTests(baseBinding as NativeWaylodeCryptoBinding);
    const ok = await WaylodeCrypto.presentStopConfirmSheet({
      host_id: "host-mac-1",
      session_key: "codex:repo:1",
      request_id: "stop-req-1",
      mode: "stop_session",
      repo_label: "Waylode",
      session_title: "Codex Worker",
      harness_label: "codex",
    });
    expect(ok.status).toBe("signed");
    expect(ok.signed_stop?.mode).toBe("stop_session");

    // Spoofed mode escalation from native bridge must fail closed.
    const spoofedBinding: Partial<NativeWaylodeCryptoBinding> = {
      presentStopConfirmSheet: async (req) => ({
        status: "signed",
        signed_stop: makeSignedStop({
          host_id: req.host_id,
          session_key: req.session_key,
          request_id: req.request_id,
          mode: "stop_session",
        }),
      }),
    };
    __setWaylodeCryptoBindingForTests(spoofedBinding as NativeWaylodeCryptoBinding);

    await expect(
      WaylodeCrypto.presentStopConfirmSheet({
        host_id: "host-mac-1",
        session_key: "codex:repo:1",
        request_id: "stop-req-1",
        mode: "interrupt_turn",
        repo_label: "Waylode",
        session_title: "Codex Worker",
        harness_label: "codex",
      }),
    ).rejects.toThrow(/metadata does not match/);
  });
});

describe("ControlPlaneClient spend deltas and signed session stops", () => {
  it("handles legacy SessionSnapshot without spend and sends signed session_stop_req with zero open tickets", () => {
    const { client, sent } = createClientHarness();

    const legacy = makeSession({ spend: undefined });
    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [legacy],
      open_tickets: [],
      probe_gaps: [],
    });
    expect(client.getState().sessions).toHaveLength(1);
    expect(client.getState().openTickets).toHaveLength(0);
    expect(Object.keys(client.getState().ptyGrants)).toHaveLength(0);

    // Standalone signed stop works with zero open approval tickets and no pty.input grant.
    const signed = makeSignedStop({ mode: "stop_session", request_id: "stop-42" });
    client.requestSessionStop({
      request_id: "stop-42",
      session_key: "codex:repo:1",
      mode: "stop_session",
      signed,
    });
    expect(sent).toContainEqual({
      type: "session_stop_req",
      req: {
        request_id: "stop-42",
        session_key: "codex:repo:1",
        mode: "stop_session",
        signed,
      },
    });

    // Mismatched request_id fails closed before sending.
    expect(() =>
      client.requestSessionStop({
        request_id: "stop-other",
        session_key: "codex:repo:1",
        mode: "stop_session",
        signed,
      }),
    ).toThrow(/do not match SignedSessionStop/);

    // Receiving session_stop_ack updates lastStopAcks and pushes a banner.
    client.applyEvent({
      type: "session_stop_ack",
      host_epoch: 1,
      seq: 2,
      ack: {
        request_id: "stop-42",
        session_key: "codex:repo:1",
        mode: "stop_session",
        outcome: "stopped",
        resolved_at: 1_700_000_010,
      },
    });
    expect(client.getState().lastStopAcks["codex:repo:1"]?.outcome).toBe("stopped");
    expect(client.getState().banners[0]?.kind).toBe("session_stop");
    expect(client.getState().banners[0]?.session_key).toBe("codex:repo:1");
  });

  it("emits a spend_breaker warning banner linking to the session when a breaker trips", () => {
    const { client } = createClientHarness();

    const okSpend: SessionSpendSnapshot = {
      cost_nano_usd: 1_000_000_000,
      input_tokens: 50_000,
      output_tokens: 5_000,
      daily_cost_nano_usd: 1_000_000_000,
      daily_cap_nano_usd: 25_000_000_000,
      session_cap_nano_usd: 5_000_000_000,
      breaker_state: "ok",
    };

    client.applyEvent({
      type: "session_delta",
      host_epoch: 1,
      seq: 1,
      session: makeSession({ spend: okSpend }),
    });
    expect(client.getState().banners.filter((b) => b.kind === "spend_breaker")).toHaveLength(0);

    // Transition to tripped_session pushes a warning banner linked to the session.
    client.applyEvent({
      type: "session_delta",
      host_epoch: 1,
      seq: 2,
      session: makeSession({
        spend: {
          ...okSpend,
          cost_nano_usd: 5_200_000_000,
          breaker_state: "tripped_session",
          breaker_reason: "Session reached the $5.00 per-session runaway cap.",
        },
      }),
    });
    const breakerBanners = client
      .getState()
      .banners.filter((b) => b.kind === "spend_breaker");
    expect(breakerBanners).toHaveLength(1);
    expect(breakerBanners[0]?.severity).toBe("warning");
    expect(breakerBanners[0]?.session_key).toBe("codex:repo:1");

    // Repeated delta in the same tripped state does not spam duplicate banners.
    client.applyEvent({
      type: "session_delta",
      host_epoch: 1,
      seq: 3,
      session: makeSession({
        spend: {
          ...okSpend,
          cost_nano_usd: 5_400_000_000,
          breaker_state: "tripped_session",
        },
      }),
    });
    expect(client.getState().banners.filter((b) => b.kind === "spend_breaker")).toHaveLength(1);
  });
});
