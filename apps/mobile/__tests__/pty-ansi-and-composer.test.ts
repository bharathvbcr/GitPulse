import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  __setWaylodeCryptoBindingForTests,
  type NativeWaylodeCryptoBinding,
  type SignedApprovalDecision,
} from "../modules/waylode-crypto/src/index";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
  type PtyTranscriptResponse,
} from "../src/client/ControlPlaneClient";
import {
  MAX_PTY_LINE_BYTES,
  MAX_PTY_LINES,
  PtyAnsiRingBuffer,
} from "../src/pty/ansiParser";
import {
  applyCtrlPrefix,
  buildStagedCommandPayload,
  encodeBytesToBase64,
  encodeUtf8ToBase64,
  PTY_QUICK_SIGNALS,
  sha256Hex,
  signPtyInputPayload,
} from "../src/pty/ptyComposer";
import type { PtyConsentGrant } from "../src/protocol/types";
import { colors } from "../src/theme/tokens";

const MOBILE_ROOT = path.resolve(__dirname, "..");

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("PtyAnsiRingBuffer: streaming UTF-8, ANSI SGR/CSI parsing, and bounded memory", () => {
  it("decodes multi-byte UTF-8 sequences split across base64 chunks cleanly", () => {
    const ring = new PtyAnsiRingBuffer();
    const raw = Buffer.from("Build 🚀 café 日本語 ok\n", "utf8");

    // Split right through the 4-byte emoji (🚀 = F0 9F 9A 80) and 3-byte CJK chars.
    const chunk1 = raw.subarray(0, 8); // ends mid-emoji
    const chunk2 = raw.subarray(8, 17); // ends mid-CJK
    const chunk3 = raw.subarray(17);

    ring.appendBase64(chunk1.toString("base64"));
    ring.appendBase64(chunk2.toString("base64"));
    const lines = ring.appendBase64(chunk3.toString("base64"));

    expect(lines.map((l) => l.plainText)).toEqual(["Build 🚀 café 日本語 ok"]);
  });

  it("parses SGR colors/styles into theme-aligned spans and strips unsupported CSI/OSC sequences", () => {
    const ring = new PtyAnsiRingBuffer();
    // Includes OSC title, cursor hide/move CSI, bold green, dim, 256-color, RGB, and reset.
    const vt =
      "\x1b]0;waylode-shell\x07" +
      "\x1b[?25l\x1b[2J\x1b[H" +
      "\x1b[1;32mPASS\x1b[0m " +
      "\x1b[2mdim\x1b[22m " +
      "\x1b[38;2;255;16;32mrgb\x1b[39m " +
      "\x1b[38;5;196m256\x1b[0m\r\n";

    // Also split mid-CSI across two chunks to verify pendingEscape buffering.
    const splitAt = vt.indexOf("1;32m") + 2;
    ring.appendBase64(encodeUtf8ToBase64(vt.slice(0, splitAt)));
    const lines = ring.appendBase64(encodeUtf8ToBase64(vt.slice(splitAt)));

    expect(lines).toHaveLength(1);
    const line = lines[0]!;
    expect(line.plainText).toBe("PASS dim rgb 256");
    expect(line.plainText).not.toContain("\x1b");

    expect(line.spans[0]).toEqual({
      text: "PASS",
      style: { bold: true, fg: colors.success },
    });
    expect(line.spans[2]).toEqual({
      text: "dim",
      style: { dim: true },
    });
    expect(line.spans[4]).toEqual({
      text: "rgb",
      style: { fg: "#ff1020" },
    });
    expect(line.spans[6]?.text).toBe("256");
    expect(line.spans[6]?.style.fg).toMatch(/^#[0-9a-f]{6}$/i);
  });

  it("handles standalone carriage return overwrites without duplicating progress lines", () => {
    const ring = new PtyAnsiRingBuffer();
    ring.appendBase64(encodeUtf8ToBase64("Compiling 10%\rCompiling 100%\nDone\n"));
    const lines = ring.getLines();
    expect(lines.map((l) => l.plainText)).toEqual(["Compiling 100%", "Done"]);
  });

  it("evicts oldest lines at 2,000-line ring cap and truncates individual lines at 4 KiB", () => {
    const ring = new PtyAnsiRingBuffer();
    const totalLines = MAX_PTY_LINES + 250;
    const bulk: string[] = [];
    for (let i = 1; i <= totalLines; i += 1) {
      bulk.push(`line-${i}\n`);
    }
    ring.appendBase64(encodeUtf8ToBase64(bulk.join("")));
    const lines = ring.getLines();

    expect(lines).toHaveLength(MAX_PTY_LINES);
    expect(lines[0]!.plainText).toBe("line-251");
    expect(lines[lines.length - 1]!.plainText).toBe(`line-${totalLines}`);

    // 4 KiB per-line cap
    ring.reset();
    const oversized = "x".repeat(MAX_PTY_LINE_BYTES + 1024) + "\n";
    const capped = ring.appendBase64(encodeUtf8ToBase64(oversized));
    expect(capped).toHaveLength(1);
    expect(capped[0]!.plainText.length).toBe(MAX_PTY_LINE_BYTES);
    expect(capped[0]!.truncated).toBe(true);
  });
});

describe("Staged PTY command composer & hardware P-256 signed pty_input", () => {
  it("converts Ctrl prefix characters into single-byte control signals and appends Enter to commands", () => {
    expect(applyCtrlPrefix("c")).toBe("\x03");
    expect(applyCtrlPrefix("C")).toBe("\x03");
    expect(applyCtrlPrefix("d")).toBe("\x04");
    expect(applyCtrlPrefix("z")).toBe("\x1a");
    expect(applyCtrlPrefix("[")).toBe("\x1b");
    expect(applyCtrlPrefix("ab")).toBeNull();

    expect(PTY_QUICK_SIGNALS.map((s) => s.label)).toEqual([
      "Esc",
      "Tab",
      "Enter",
      "Ctrl-C",
      "Ctrl-D",
    ]);

    expect(buildStagedCommandPayload({ draft: "cargo test", ctrlArmed: false })).toEqual({
      payload: "cargo test\r",
      description: "cargo test",
    });

    expect(buildStagedCommandPayload({ draft: "c", ctrlArmed: true })).toEqual({
      payload: "\x03",
      description: "Ctrl-C",
    });
  });

  it("matches Node crypto SHA-256 hex digest exactly", () => {
    const sample = new TextEncoder().encode("cargo test --lib\r");
    const expected = crypto.createHash("sha256").update(sample).digest("hex");
    expect(sha256Hex(sample)).toBe(expected);
  });

  it("signs pty_input with P-256, aligns wire fields (consent_grant_id, data_b64, step_up), and hydrates transcripts", async () => {
    const nowMs = Date.now();
    const grant: PtyConsentGrant = {
      session_key: "term-1",
      host_id: "host-mac-1",
      device_id: "ios-dev-1",
      scope: "pty.input",
      granted_at_ms: nowMs - 5_000,
      expires_at_ms: nowMs + 120_000,
      audit_id: "ptyc_0123456789abcdef0123456789abcdef",
    };

    const mockBinding: Pick<NativeWaylodeCryptoBinding, "presentApprovalSheet"> = {
      async presentApprovalSheet(req) {
        const decision: SignedApprovalDecision = {
          host_id: req.host_id,
          ticket_id: req.ticket_id,
          input_sha256: req.expected_input_sha256,
          decision: "allow_once",
          nonce: "pty-nonce-42",
          issued_at: Math.floor(nowMs / 1000),
          expires_at: req.expires_at,
          device_id: "ios-dev-1",
          sig_p256_der_b64: "MEUCIQDptyStepUpSig==",
        };
        return {
          status: "signed",
          computed_input_sha256: req.expected_input_sha256,
          signed_decision: decision,
        };
      },
    };
    __setWaylodeCryptoBindingForTests(mockBinding as unknown as NativeWaylodeCryptoBinding);

    const sent: Array<Record<string, unknown>> = [];
    const mockWs: EncryptedTunnelSocket = {
      sendEncryptedEvent(payload) {
        sent.push(payload);
      },
      close() {},
      onopen: null,
      onmessage: null,
      onclose: null,
      onerror: null,
    };

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      now: () => nowMs,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => mockWs,
      },
    });
    client.connect();

    // 1. Transcript request + response hydration
    const transcripts: PtyTranscriptResponse[] = [];
    client.subscribePtyTranscript((resp) => transcripts.push(resp));
    const reqId = client.requestPtyTranscript("term-1", 65_536, true);
    expect(sent).toContainEqual({
      type: "pty_transcript_req",
      request_id: reqId,
      session_key: "term-1",
      max_bytes: 65_536,
      redact: true,
    });

    client.applyEvent({
      type: "pty_transcript_resp",
      request_id: reqId,
      session_key: "term-1",
      data_b64: encodeUtf8ToBase64("\x1b[32mready\x1b[0m\n"),
      truncated: false,
      redacted: true,
    });
    expect(transcripts).toHaveLength(1);
    expect(transcripts[0]?.data_b64).toBe(encodeUtf8ToBase64("\x1b[32mready\x1b[0m\n"));

    // 2. Live pty_output reads data_b64 + chunk_seq
    const receivedChunks: Array<{ key: string; dataB64: string; chunkSeq: number }> = [];
    client.subscribePtyOutput((key, dataB64, chunkSeq) => {
      receivedChunks.push({ key, dataB64, chunkSeq });
    });
    const liveB64 = encodeBytesToBase64(new TextEncoder().encode("live output\n"));
    client.applyEvent({
      type: "pty_output",
      session_key: "term-1",
      chunk_seq: 7,
      data_b64: liveB64,
    });
    expect(receivedChunks).toEqual([{ key: "term-1", dataB64: liveB64, chunkSeq: 7 }]);

    // 3. Grant Desktop consent & sign staged command with hardware P-256
    client.applyEvent({
      type: "pty_consent_granted",
      host_epoch: 1,
      seq: 1,
      grant,
    });

    const signed = await signPtyInputPayload({
      grant,
      sessionKey: "term-1",
      payload: "ls -la\r",
      description: "ls -la",
    });
    expect(signed.status).toBe("signed");
    expect(signed.dataB64).toBe(encodeUtf8ToBase64("ls -la\r"));
    expect(signed.stepUp?.ticket_id).toBe(grant.audit_id);

    // Fails closed if biometric step-up is missing
    expect(() =>
      client.sendPtyInput("term-1", signed.dataB64!, null, signed.stepUp!),
    ).toThrow(/Opus P0-7/i);

    // Fails closed if payload hash does not match signed step_up
    expect(() =>
      client.sendPtyInput(
        "term-1",
        encodeUtf8ToBase64("rm -rf /\r"),
        nowMs - 1_000,
        signed.stepUp!,
      ),
    ).toThrow(/input_sha256/i);

    // Succeeds when unlocked and signature matches
    sent.length = 0;
    client.sendPtyInput("term-1", signed.dataB64!, nowMs - 1_000, signed.stepUp!);
    expect(sent).toEqual([
      {
        type: "pty_input",
        session_key: "term-1",
        consent_grant_id: grant.audit_id,
        data_b64: signed.dataB64,
        step_up: signed.stepUp,
      },
    ]);
  });

  it("PTY screen does not import or mount react-native-webview and uses @shopify/flash-list", () => {
    const ptyScreenSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/pty/[sessionKey].tsx"),
      "utf8",
    );
    expect(ptyScreenSrc).not.toContain("react-native-webview");
    expect(ptyScreenSrc).not.toContain("QUARANTINED_PTY_HTML");
    expect(ptyScreenSrc).toContain("@shopify/flash-list");
    expect(ptyScreenSrc).toContain("FlashList");
  });
});
