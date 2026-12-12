import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import {
  handleComposerChange,
  handleComposerSubmit,
  handleSpecialKeyPress,
  toControlByte,
} from "../src/components/ptyKeyboard";
import {
  decodeBase64ToBytes,
  decodeBase64ToUtf8,
  encodeBytesToBase64,
  encodeUtf8ToBase64,
} from "../src/pty/base64";
import {
  buildQuarantinedXtermHtml,
  QUARANTINED_PTY_CSP,
  XTERM_SCROLLBACK_LIMIT,
} from "../src/pty/xtermHtml";

function createTestClient(nowMs = 1_700_000_500_000) {
  const sent: Array<Record<string, unknown>> = [];
  let activeSocket: EncryptedTunnelSocket | null = null;

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-dev-1",
    now: () => nowMs,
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

  client.connect();
  activeSocket!.onopen?.();
  sent.length = 0;

  return { client, sent };
}

describe("Binary UTF-8 base64 codec (no Latin-1 atob corruption)", () => {
  it("round-trips ANSI colors, box-drawing, CJK, and 4-byte emoji losslessly", () => {
    const sample = "\x1b[1;32m✓ Build passed\x1b[0m │ 日本語 🚀 \x1b[38;5;208m256-color\x1b[0m\r\n";
    const b64 = encodeUtf8ToBase64(sample);
    const bytes = decodeBase64ToBytes(b64);

    expect(bytes).toBeInstanceOf(Uint8Array);
    expect(bytes).toEqual(new TextEncoder().encode(sample));
    expect(decodeBase64ToUtf8(b64)).toBe(sample);
  });

  it("preserves exact raw bytes when a multi-byte UTF-8 glyph is split across two chunks", () => {
    const fullBytes = new TextEncoder().encode("┌─🚀─┐");
    // Split right in the middle of the 4-byte UTF-8 rocket emoji
    const chunkA = fullBytes.slice(0, 8);
    const chunkB = fullBytes.slice(8);

    const decodedA = decodeBase64ToBytes(encodeBytesToBase64(chunkA));
    const decodedB = decodeBase64ToBytes(encodeBytesToBase64(chunkB));

    const reassembled = new Uint8Array(decodedA.length + decodedB.length);
    reassembled.set(decodedA, 0);
    reassembled.set(decodedB, decodedA.length);

    expect(new TextDecoder("utf-8", { fatal: true }).decode(reassembled)).toBe("┌─🚀─┐");
  });
});

describe("PtyAccessoryBar keyboard modifier & composer logic", () => {
  it("converts Ctrl + letter into control bytes 0x01..0x1A and resets Ctrl toggle", () => {
    expect(toControlByte("a")).toBe("\x01");
    expect(toControlByte("c")).toBe("\x03");
    expect(toControlByte("d")).toBe("\x04");
    expect(toControlByte("D")).toBe("\x04");
    expect(toControlByte("z")).toBe("\x1a");
    expect(toControlByte("1")).toBeNull();

    // Tapping Ctrl followed by 'd' sends 0x04 and disarms Ctrl
    const ctrlD = handleComposerChange({
      enabled: true,
      previousDraft: "",
      nextText: "d",
      ctrlArmed: true,
    });
    expect(ctrlD.sequence).toBe("\x04");
    expect(ctrlD.nextCtrlArmed).toBe(false);
    expect(ctrlD.nextDraft).toBe("");
  });

  it("sends \\r on Enter and UTF-8 bytes on composer submit when unlocked", () => {
    const enterRes = handleSpecialKeyPress({
      enabled: true,
      seq: "\r",
      draft: "",
    });
    expect(enterRes.sequence).toBe("\r");
    expect(enterRes.nextCtrlArmed).toBe(false);

    const typed = handleComposerChange({
      enabled: true,
      previousDraft: "",
      nextText: "echo 你好 🚀",
      ctrlArmed: false,
    });
    expect(typed.sequence).toBeNull();
    expect(typed.nextDraft).toBe("echo 你好 🚀");

    const submitted = handleComposerSubmit({
      enabled: true,
      draft: typed.nextDraft,
      ctrlArmed: false,
    });
    expect(submitted.sequence).toBe("echo 你好 🚀\r");
    expect(submitted.nextDraft).toBe("");
    expect(decodeBase64ToUtf8(encodeUtf8ToBase64(submitted.sequence!))).toBe("echo 你好 🚀\r");
  });

  it("does nothing when locked (read-only)", () => {
    expect(
      handleComposerChange({
        enabled: false,
        previousDraft: "",
        nextText: "rm -rf /",
        ctrlArmed: false,
      }).sequence,
    ).toBeNull();

    expect(
      handleComposerSubmit({
        enabled: false,
        draft: "ls",
        ctrlArmed: false,
      }).sequence,
    ).toBeNull();

    expect(
      handleSpecialKeyPress({
        enabled: false,
        seq: "\r",
        draft: "",
      }).sequence,
    ).toBeNull();
  });
});

describe("Quarantined offline xterm.js WebView HTML", () => {
  it("enforces strict offline CSP, 2000-line scrollback cap, binary writes, and zero external URLs", () => {
    const html = buildQuarantinedXtermHtml();

    expect(html).toContain(QUARANTINED_PTY_CSP);
    expect(html).toContain("default-src 'none'");
    expect(html).toContain(`scrollback: ${XTERM_SCROLLBACK_LIMIT}`);
    expect(XTERM_SCROLLBACK_LIMIT).toBe(2000);
    expect(html).toContain("window.__waylodeWriteSnapshot");
    expect(html).toContain("window.__waylodeWriteChunk");
    expect(html).toContain("decodeBase64ToBytes");
    expect(html).toContain("Jump to bottom");
    expect(html).not.toMatch(/<script[^>]+src=/i);
    expect(html).not.toMatch(/<link[^>]+href=/i);
  });
});

describe("Wire schema parity across ControlPlaneClient and NoiseRelayTransport", () => {
  it("decodes pty_output.data_b64, handles pty_snapshot, and sends consent_grant_id on pty_input", () => {
    const now = 1_700_000_500_000;
    const { client, sent } = createTestClient(now);

    const snapshots: Array<{ key: string; data_b64: string; truncated: boolean }> = [];
    const outputs: Array<{ key: string; data_b64: string }> = [];

    client.subscribePtySnapshot((key, snap) => {
      snapshots.push({ key, data_b64: snap.data_b64, truncated: snap.truncated });
    });
    client.subscribePtyOutput((key, data_b64) => {
      outputs.push({ key, data_b64 });
    });

    client.subscribePtySession("term-42", 65536);
    expect(sent).toContainEqual({
      type: "pty_subscribe",
      session_key: "term-42",
      max_snapshot_bytes: 65536,
    });

    client.applyEvent({
      type: "pty_snapshot",
      session_key: "term-42",
      data_b64: encodeUtf8ToBase64("initial scrollback\r\n"),
      truncated: true,
      cols: 100,
      rows: 30,
    });
    expect(snapshots).toHaveLength(1);
    expect(decodeBase64ToUtf8(snapshots[0].data_b64)).toBe("initial scrollback\r\n");
    expect(snapshots[0].truncated).toBe(true);

    client.applyEvent({
      type: "pty_output",
      session_key: "term-42",
      chunk_seq: 1,
      data_b64: encodeUtf8ToBase64("\x1b[36mhello\x1b[0m"),
    });
    expect(outputs).toHaveLength(1);
    expect(decodeBase64ToUtf8(outputs[0].data_b64)).toBe("\x1b[36mhello\x1b[0m");

    // Read-only viewer MUST NOT emit pty_resize
    expect(client.sendPtyResize("term-42", 80, 24, null)).toBe(false);
    expect(sent.some((m) => m.type === "pty_resize")).toBe(false);

    // pty_input is refused for a session the host has not reported, so the
    // session is in the inbox before the grant arrives.
    client.applyEvent({
      type: "session_delta",
      host_epoch: 1,
      seq: 1,
      session: {
        session_key: "term-42",
        repo_path: "/Users/dev/repo",
        repo_label: "repo",
        worktree_path: "/Users/dev/repo",
        branch: "main",
        harness: "claude",
        title: "Terminal session",
        presence: "idle",
        fully_idle: true,
        capabilities: {
          harness: "claude",
          approval_channel: "native_only",
          supports_remote_approval: false,
          supports_active_steering: true,
          supports_idle_wake: false,
          ungated: true,
          queued_steering_ttl_sec: 7200,
          pty_input_enabled: true,
        },
        active_subagents: [],
        pending_approval_ids: [],
        updated_at_ms: 1_700_000_000_000,
      },
    });

    // Grant Desktop consent and unlock session
    client.applyEvent({
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 2,
      grant: {
        session_key: "term-42",
        host_id: "host-1",
        device_id: "ios-dev-1",
        scope: "pty.input",
        granted_at_ms: now - 5_000,
        expires_at_ms: now + 60_000,
        audit_id: "ptyc_grant_42",
        consent_grant_id: "ptyc_grant_42",
      },
    });

    client.unlockPtySession("term-42", {
      host_id: "host-1",
      ticket_id: "ptyc_grant_42",
      input_sha256: "a".repeat(64),
      decision: "allow_once",
      nonce: "nonce-unlock-1",
      issued_at: Math.floor(now / 1000) - 5,
      expires_at: Math.floor(now / 1000) + 60,
      device_id: "ios-dev-1",
      sig_p256_der_b64: "MEUCIQ==",
    });
    expect(sent).toContainEqual(
      expect.objectContaining({
        type: "pty_unlock_session",
        session_key: "term-42",
        consent_grant_id: "ptyc_grant_42",
      }),
    );

    // Sending pty_input uses canonical `consent_grant_id` and `data_b64`
    client.sendPtyInput("term-42", encodeUtf8ToBase64("\r"), now - 1_000);
    const inputFrame = sent.find((m) => m.type === "pty_input");
    expect(inputFrame).toEqual({
      type: "pty_input",
      session_key: "term-42",
      consent_grant_id: "ptyc_grant_42",
      data_b64: encodeUtf8ToBase64("\r"),
    });
    expect(inputFrame).not.toHaveProperty("audit_id");

    // Unlocked session MAY send pty_resize
    expect(client.sendPtyResize("term-42", 80, 24, now - 1_000)).toBe(true);
    expect(sent).toContainEqual({
      type: "pty_resize",
      session_key: "term-42",
      consent_grant_id: "ptyc_grant_42",
      cols: 80,
      rows: 24,
    });
  });

  it("classifies all PTY outbound frames under FrameClass::Pty in noiseRelayTransport", async () => {
    const rawSent: string[] = [];
    const fakeWs: RawCarrierSocketLike = {
      send(data: string) {
        rawSent.push(data);
      },
      close() {},
      onopen: null,
      onmessage: null,
      onclose: null,
      onerror: null,
    };

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 1,
      getPairedHost: () => ({
        hostId: "host-1",
        remoteCertJson: "{}",
      }),
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        json: async () => ({
          version: 1,
          issued_at: 1_700_000_000,
          expires_at: 1_700_003_600,
          revoked_device_ids: [],
          identity_sig_b64: "sig==",
        }),
      }),
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": "1700000000000",
            "X-GitPulse-Signature": "sig",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "sess-noise", handshake_init_b64: "bXNnMQ==" };
        },
        async tunnelHandshakeComplete() {
          return { session_id: "sess-noise", handshake_hash_b64: "aGFzaA==" };
        },
        async tunnelEncrypt(_id, pt) {
          return pt;
        },
        async tunnelDecrypt(_id, ct) {
          return ct;
        },
        async tunnelClose() {},
      },
      createRawSocket: () => fakeWs,
    });

    const waitForCondition = async (predicate: () => boolean, label: string) => {
      for (let i = 0; i < 100; i += 1) {
        if (predicate()) return;
        await new Promise((r) => setImmediate(r));
      }
      throw new Error(`Timed out waiting for ${label}`);
    };

    const tunnel = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    let opened = false;
    tunnel.onopen = () => {
      opened = true;
    };
    await waitForCondition(() => fakeWs.onopen !== null, "raw socket onopen");
    fakeWs.onopen?.();
    await waitForCondition(() => rawSent.length >= 1, "noise_ik_init frame");
    // Complete Noise IK handshake
    fakeWs.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "host-1:1",
        handshake_resp_b64: "bXNnMg==",
      }),
    });
    await waitForCondition(() => opened, "encrypted tunnel open");
    rawSent.length = 0;

    const ptyTypes = [
      "pty_subscribe",
      "pty_snapshot",
      "pty_output",
      "pty_unlock_session",
      "pty_input",
      "pty_resize",
    ];
    for (const type of ptyTypes) {
      tunnel.sendEncryptedEvent({ type, session_key: "term-1" });
    }
    await waitForCondition(() => rawSent.length >= ptyTypes.length, "all outbound PTY frames");

    expect(rawSent).toHaveLength(ptyTypes.length);
    for (const raw of rawSent) {
      const outer = JSON.parse(raw) as { class: string; ttl_sec: number };
      expect(outer.class).toBe("pty");
      expect(outer.ttl_sec).toBe(0);
    }
  });
});
