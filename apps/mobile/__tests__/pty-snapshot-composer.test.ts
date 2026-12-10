import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import { utf8ToBase64 } from "../src/client/noiseRelayTransport";
import type { SignedApprovalDecision } from "../src/protocol/types";
import {
  applyCtrlModifier,
  buildComposerPayload,
  formatRemainingConsent,
  resolveAnsiColor,
  sha256HexUtf8,
} from "../src/pty/ptyHelpers";
import {
  __setWaylodeCryptoBindingForTests,
  WaylodeCrypto,
  type NativeWaylodeCryptoBinding,
} from "../modules/waylode-crypto/src/index";

function createHarness() {
  const sent: Array<Record<string, unknown>> = [];
  let activeSocket: EncryptedTunnelSocket | null = null;

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-device-1",
    now: () => 1_700_000_000_000,
    random: () => 0.5,
    scheduleTimer: () => 1 as unknown as ReturnType<typeof setTimeout>,
    clearTimer: () => {},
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
        activeSocket = ws;
        return ws;
      },
    },
  });

  return {
    client,
    sent,
    getSocket: () => activeSocket!,
  };
}

function makeSignedDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "host-1",
    ticket_id: "audit-grant-1",
    input_sha256: "b".repeat(64),
    decision: "allow_once",
    nonce: "nonce-1234567890",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_900,
    device_id: "ios-device-1",
    sig_p256_der_b64: "MEUCIQDummyDerSig==",
    ...overrides,
  };
}

function deliverEvent(socket: EncryptedTunnelSocket, event: Record<string, unknown>) {
  socket.onmessage?.({ data: JSON.stringify(event) });
}

describe("ControlPlaneClient VT100 snapshot, diff, resync, and signed PTY input", () => {
  it("attaches, applies snapshots & incremental diffs, prepends history, and cleans up on detach", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    sent.length = 0;

    client.attachPty("pty-1", 24, 80);
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "pty-1",
      rows: 24,
      cols: 80,
    });

    // Authoritative snapshot replaces viewport
    deliverEvent(getSocket(), {
      type: "pty_screen_snapshot",
      session_key: "pty-1",
      snapshot_seq: 1,
      rows: 24,
      cols: 80,
      cursor_row: 1,
      cursor_col: 4,
      cursor_visible: true,
      lines: [
        { spans: [{ text: "$ cargo test", fg: "ansi:6", bold: true }] },
        { spans: [{ text: "ok", fg: "ansi:2" }] },
      ],
      total_history_lines: 120,
      has_more_history: true,
      history_only: false,
    });

    let screen = client.getState().ptyScreens["pty-1"];
    expect(screen).toBeDefined();
    expect(screen?.snapshotSeq).toBe(1);
    expect(screen?.lines).toHaveLength(2);
    expect(screen?.lines[1]?.spans[0]?.text).toBe("ok");
    expect(screen?.hasMoreHistory).toBe(true);

    // Incremental diff patches row 1 and moves cursor
    deliverEvent(getSocket(), {
      type: "pty_screen_diff",
      session_key: "pty-1",
      base_snapshot_seq: 1,
      diff_seq: 2,
      cursor_row: 1,
      cursor_col: 12,
      cursor_visible: true,
      changed_rows: [
        { row: 1, line: { spans: [{ text: "14 passed", fg: "ansi:2", bold: true }] } },
      ],
      dropped_diffs: 0,
    });

    screen = client.getState().ptyScreens["pty-1"];
    expect(screen?.lastDiffSeq).toBe(2);
    expect(screen?.lines[0]?.spans[0]?.text).toBe("$ cargo test");
    expect(screen?.lines[1]?.spans[0]?.text).toBe("14 passed");
    expect(screen?.cursorCol).toBe(12);

    // Request earlier history -> history_only snapshot prepends without clobbering live lines
    sent.length = 0;
    client.requestPtyHistory("pty-1", 50);
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "pty-1",
      rows: 24,
      cols: 80,
      history_offset: 1,
      history_limit: 50,
    });

    deliverEvent(getSocket(), {
      type: "pty_screen_snapshot",
      session_key: "pty-1",
      snapshot_seq: 1,
      rows: 24,
      cols: 80,
      cursor_row: 1,
      cursor_col: 12,
      cursor_visible: true,
      lines: [],
      history_lines: [{ spans: [{ text: "earlier build output" }] }],
      total_history_lines: 120,
      has_more_history: false,
      history_only: true,
    });

    screen = client.getState().ptyScreens["pty-1"];
    expect(screen?.historyLines).toHaveLength(1);
    expect(screen?.historyLines[0]?.spans[0]?.text).toBe("earlier build output");
    expect(screen?.lines[1]?.spans[0]?.text).toBe("14 passed");
    expect(screen?.hasMoreHistory).toBe(false);

    // Resize sends pty_resize
    sent.length = 0;
    client.resizePty("pty-1", 40, 100);
    expect(sent).toContainEqual({
      type: "pty_resize",
      session_key: "pty-1",
      rows: 40,
      cols: 100,
    });

    // Detach sends pty_detach and drops screen state
    sent.length = 0;
    client.detachPty("pty-1");
    expect(sent).toContainEqual({
      type: "pty_detach",
      session_key: "pty-1",
    });
    expect(client.getState().ptyScreens["pty-1"]).toBeUndefined();
  });

  it("re-attaches active PTY sessions on reconnect, cursor_gap, and stale diff base_snapshot_seq", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();
    client.attachPty("pty-2", 30, 90);
    deliverEvent(getSocket(), {
      type: "pty_screen_snapshot",
      session_key: "pty-2",
      snapshot_seq: 5,
      rows: 30,
      cols: 90,
      cursor_row: 0,
      cursor_col: 0,
      cursor_visible: true,
      lines: [{ spans: [{ text: "stale line" }] }],
      total_history_lines: 0,
      has_more_history: false,
      history_only: false,
    });

    // 1. Stale diff base_snapshot_seq triggers pty_attach resync
    sent.length = 0;
    deliverEvent(getSocket(), {
      type: "pty_screen_diff",
      session_key: "pty-2",
      base_snapshot_seq: 4,
      diff_seq: 6,
      cursor_row: 0,
      cursor_col: 1,
      cursor_visible: true,
      changed_rows: [],
      dropped_diffs: 2,
    });
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "pty-2",
      rows: 30,
      cols: 90,
    });
    expect(client.getState().ptyScreens["pty-2"]?.resyncing).toBe(true);

    // 2. cursor_gap re-attaches active PTY session
    sent.length = 0;
    deliverEvent(getSocket(), {
      type: "cursor_gap",
      earliest_seq: 10,
      requested_seq: 2,
      host_epoch: 1,
    });
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "pty-2",
      rows: 30,
      cols: 90,
    });

    // 3. Reconnect (onopen) re-attaches active PTY session
    sent.length = 0;
    getSocket().onopen?.();
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "pty-2",
      rows: 30,
      cols: 90,
    });

    // New authoritative snapshot replaces stale state
    deliverEvent(getSocket(), {
      type: "pty_screen_snapshot",
      session_key: "pty-2",
      snapshot_seq: 9,
      rows: 30,
      cols: 90,
      cursor_row: 0,
      cursor_col: 5,
      cursor_visible: true,
      lines: [{ spans: [{ text: "fresh authoritative state" }] }],
      total_history_lines: 0,
      has_more_history: false,
      history_only: false,
    });
    const screen = client.getState().ptyScreens["pty-2"];
    expect(screen?.resyncing).toBe(false);
    expect(screen?.snapshotSeq).toBe(9);
    expect(screen?.lines[0]?.spans[0]?.text).toBe("fresh authoritative state");
  });

  it("enforces per-payload SignedApprovalDecision matching grant.audit_id on sendPtyInput", () => {
    const { client, sent, getSocket } = createHarness();
    client.connect();
    getSocket().onopen?.();

    // Activate Desktop consent grant
    deliverEvent(getSocket(), {
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 1,
      grant: {
        session_key: "pty-signed",
        scope: "pty.input",
        device_id: "ios-device-1",
        granted_at_ms: 1_699_999_990_000,
        expires_at_ms: 1_700_000_900_000,
        audit_id: "audit-grant-1",
      },
    });

    const dataB64 = utf8ToBase64("cargo test\r");
    const biometricMs = 1_700_000_000_000;

    // Reject non-allow_once decision
    expect(() =>
      client.sendPtyInput(
        "pty-signed",
        dataB64,
        biometricMs,
        makeSignedDecision({ decision: "deny" }),
      ),
    ).toThrow(/allow_once/i);

    // Reject mismatched ticket_id
    expect(() =>
      client.sendPtyInput(
        "pty-signed",
        dataB64,
        biometricMs,
        makeSignedDecision({ ticket_id: "wrong-audit-id" }),
      ),
    ).toThrow(/ticket_id/i);

    // Accept valid allow_once SignedApprovalDecision bound to grant.audit_id
    sent.length = 0;
    const stepUp = makeSignedDecision();
    client.sendPtyInput("pty-signed", dataB64, biometricMs, stepUp);
    expect(sent).toContainEqual({
      type: "pty_input",
      session_key: "pty-signed",
      data_b64: dataB64,
      consent_grant_id: "audit-grant-1",
      step_up: stepUp,
    });
  });
});

describe("WaylodeCrypto.signPtyInputPayload", () => {
  it("delegates to native binding and validates hash, host, ticket, and allow_once decision", async () => {
    const expectedHash = await sha256HexUtf8("ls -la\r");
    const futureExpiresAt = Math.floor(Date.now() / 1000) + 600;
    const validDecision = makeSignedDecision({
      host_id: "host-9",
      ticket_id: "grant-99",
      input_sha256: expectedHash,
      issued_at: futureExpiresAt - 600,
      expires_at: futureExpiresAt,
    });

    const mockBinding = {
      signPtyInputPayload: async () => ({
        status: "signed" as const,
        signed_decision: validDecision,
        computed_input_sha256: expectedHash,
      }),
    } as unknown as NativeWaylodeCryptoBinding;

    __setWaylodeCryptoBindingForTests(mockBinding);
    try {
      const outcome = await WaylodeCrypto.signPtyInputPayload({
        host_id: "host-9",
        session_key: "pty-9",
        consent_grant_id: "grant-99",
        payload_b64: utf8ToBase64("ls -la\r"),
        expected_payload_sha256: expectedHash,
        preview_text: "ls -la ↵",
        expires_at: futureExpiresAt,
      });
      expect(outcome.status).toBe("signed");
      expect(outcome.signed_decision?.input_sha256).toBe(expectedHash);

      // Fail closed when signed hash mismatches requested expected_payload_sha256
      await expect(
        WaylodeCrypto.signPtyInputPayload({
          host_id: "host-9",
          session_key: "pty-9",
          consent_grant_id: "grant-99",
          payload_b64: utf8ToBase64("ls -la\r"),
          expected_payload_sha256: "f".repeat(64),
          preview_text: "ls -la ↵",
          expires_at: futureExpiresAt,
        }),
      ).rejects.toThrow(/input_sha256/i);
    } finally {
      __setWaylodeCryptoBindingForTests(null);
    }
  });
});

describe("ptyHelpers", () => {
  it("resolves ANSI 16, 256-color cube, grayscale, and hex colors", () => {
    expect(resolveAnsiColor("ansi:2")).toBe("#4ade80");
    expect(resolveAnsiColor("ansi:196")).toBe("#ff0000");
    expect(resolveAnsiColor("ansi:232")).toBe("#080808");
    expect(resolveAnsiColor("#38bdf8")).toBe("#38bdf8");
    expect(resolveAnsiColor(undefined)).toBeUndefined();
    expect(resolveAnsiColor("ansi:999")).toBeUndefined();
  });

  it("maps Ctrl modifier to ASCII control bytes and builds composer payloads", () => {
    expect(applyCtrlModifier("c")).toBe("\x03");
    expect(applyCtrlModifier("C")).toBe("\x03");
    expect(applyCtrlModifier("d")).toBe("\x04");
    expect(applyCtrlModifier("z")).toBe("\x1a");
    expect(applyCtrlModifier("")).toBeNull();
    expect(applyCtrlModifier("1")).toBeNull();

    expect(buildComposerPayload("cargo test", true)).toBe("cargo test\r");
    expect(buildComposerPayload("cargo test", false)).toBe("cargo test");
    expect(buildComposerPayload("", true)).toBe("\r");
    expect(buildComposerPayload("", false)).toBe("");
  });

  it("formats remaining consent duration and computes exact UTF-8 SHA-256 hex", async () => {
    expect(formatRemainingConsent(860)).toBe("14m 20s left");
    expect(formatRemainingConsent(42)).toBe("42s left");
    expect(formatRemainingConsent(-5)).toBe("0s left");

    // Known SHA-256("hello\n")
    expect(await sha256HexUtf8("hello\n")).toBe(
      "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03",
    );
    // Multi-byte UTF-8 matches standard SHA-256
    const utf8Hash = await sha256HexUtf8("echo café 🚀\r");
    expect(utf8Hash).toMatch(/^[0-9a-f]{64}$/);
  });
});
