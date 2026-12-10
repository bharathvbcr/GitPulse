import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  MAX_PTY_SESSION_BUFFER_CHUNKS,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  applyCtrlModifier,
  PTY_ACCESSORY_KEYS,
  resolveAccessorySequence,
} from "../src/pty/ptyInputHelpers";
import {
  buildQuarantinedPtyHtml,
  DEFAULT_MOBILE_PTY_SCROLLBACK,
  parsePtyWebViewMessage,
  STRICT_OFFLINE_PTY_CSP,
} from "../src/pty/xtermWebViewHtml";

function createTestClient() {
  const sent: Array<Record<string, unknown>> = [];
  let activeSocket: EncryptedTunnelSocket | null = null;

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-dev-1",
    now: () => 1_700_000_000_000,
    random: () => 0.5,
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

  return { client, sent, getSocket: () => activeSocket! };
}

describe("Bundled offline xterm.js WebView HTML", () => {
  it("enforces strict offline CSP with zero external URLs and bundles xterm + fit + unicode11", () => {
    const html = buildQuarantinedPtyHtml();

    expect(html).toContain(`content="${STRICT_OFFLINE_PTY_CSP}"`);
    expect(html).toContain("default-src 'none'");
    // Zero external script/stylesheet/font network references
    expect(html).not.toMatch(/<script[^>]+src=/i);
    expect(html).not.toMatch(/<link[^>]+href=/i);
    expect(html).not.toContain("<pre id=\"term\"");

    // Bundles @xterm/xterm, FitAddon, Unicode11Addon, bounded scrollback, and Uint8Array decoding
    expect(html).toContain("new window.Terminal(");
    expect(html).toContain(`scrollback: ${DEFAULT_MOBILE_PTY_SCROLLBACK}`);
    expect(html).toContain("new window.FitAddon.FitAddon()");
    expect(html).toContain("new window.Unicode11Addon.Unicode11Addon()");
    expect(html).toContain("term.unicode.activeVersion = '11'");
    expect(html).toContain("new Uint8Array(");
    expect(html).toContain("window.__waylodeWriteBase64");
    expect(html).toContain("window.__waylodeReset");
  });

  it("parses valid ready/resize messages and rejects malformed payloads", () => {
    expect(parsePtyWebViewMessage(JSON.stringify({ type: "ready", rows: 32, cols: 88 }))).toEqual({
      type: "ready",
      rows: 32,
      cols: 88,
    });
    expect(parsePtyWebViewMessage(JSON.stringify({ type: "resize", rows: 40, cols: 96 }))).toEqual({
      type: "resize",
      rows: 40,
      cols: 96,
    });
    expect(parsePtyWebViewMessage("{not-json")).toBeNull();
    expect(parsePtyWebViewMessage(JSON.stringify({ type: "ready", rows: 0, cols: 80 }))).toBeNull();
    expect(parsePtyWebViewMessage(JSON.stringify({ type: "other", rows: 24, cols: 80 }))).toBeNull();
  });
});

describe("PtyAccessoryBar Ctrl modifier and Enter key", () => {
  it("maps a..z / A..Z to ASCII control bytes 0x01..0x1a", () => {
    expect(applyCtrlModifier("a")).toBe("\x01");
    expect(applyCtrlModifier("A")).toBe("\x01");
    expect(applyCtrlModifier("c")).toBe("\x03");
    expect(applyCtrlModifier("d")).toBe("\x04");
    expect(applyCtrlModifier("D")).toBe("\x04");
    expect(applyCtrlModifier("l")).toBe("\x0c");
    expect(applyCtrlModifier("z")).toBe("\x1a");
    expect(applyCtrlModifier("Z")).toBe("\x1a");
    expect(applyCtrlModifier("ab")).toBeNull();
    expect(applyCtrlModifier("")).toBeNull();
    expect(applyCtrlModifier("😀")).toBeNull();
  });

  it("includes Enter (\\r) key and resolves armed Ctrl sequences", () => {
    const enterKey = PTY_ACCESSORY_KEYS.find((k) => k.label === "Enter");
    expect(enterKey).toBeDefined();
    expect(enterKey?.seq).toBe("\r");
    expect(resolveAccessorySequence(enterKey!, false)).toBe("\r");
    expect(resolveAccessorySequence({ label: "d", seq: "d" }, true)).toBe("\x04");
    expect(resolveAccessorySequence({ label: "d", seq: "d" }, false)).toBe("d");
  });
});

describe("ControlPlaneClient PTY attach/resize/unlock and bounded ring buffer", () => {
  it("retains bounded per-session ring buffer and resends pty_attach on reconnect and cursor_gap", () => {
    const { client, sent, getSocket } = createTestClient();
    const resets: string[] = [];
    client.subscribePtyReset((key) => resets.push(key));

    client.attachPty("claude:repo:1", 34, 82, 65536);
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "claude:repo:1",
      rows: 34,
      cols: 82,
      max_history_bytes: 65536,
    });

    // Resize updates remembered dimensions
    sent.length = 0;
    client.resizePty("claude:repo:1", 40, 90);
    expect(sent).toContainEqual({
      type: "pty_resize",
      session_key: "claude:repo:1",
      rows: 40,
      cols: 90,
    });

    // Bounded ring buffer retains chunks and drops oldest past MAX_PTY_SESSION_BUFFER_CHUNKS
    for (let i = 0; i < MAX_PTY_SESSION_BUFFER_CHUNKS + 5; i += 1) {
      client.applyEvent({
        type: "pty_output",
        host_epoch: 1,
        seq: i + 1,
        session_key: "claude:repo:1",
        chunk_b64: Buffer.from(`line-${i}\n`, "utf8").toString("base64"),
      });
    }
    const buffered = client.getBufferedPtyOutput("claude:repo:1");
    expect(buffered).toHaveLength(MAX_PTY_SESSION_BUFFER_CHUNKS);
    expect(Buffer.from(buffered[0]!, "base64").toString("utf8")).toBe("line-5\n");

    // cursor_gap clears stale buffer, notifies reset listeners, and resends pty_attach with updated dims
    sent.length = 0;
    client.applyEvent({
      type: "cursor_gap",
      current_epoch: 2,
      oldest_available_seq: 100,
      latest_seq: 120,
    });
    expect(resets).toEqual(["claude:repo:1"]);
    expect(client.getBufferedPtyOutput("claude:repo:1")).toHaveLength(0);
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "claude:repo:1",
      rows: 40,
      cols: 90,
      max_history_bytes: 65536,
    });

    // Reconnect (socket.onopen) also resends pty_attach with current rows & cols
    sent.length = 0;
    getSocket().onopen?.();
    expect(sent).toContainEqual({
      type: "pty_attach",
      session_key: "claude:repo:1",
      rows: 40,
      cols: 90,
      max_history_bytes: 65536,
    });

    // Detach sends pty_detach and releases buffer
    sent.length = 0;
    client.detachPty("claude:repo:1");
    expect(sent).toContainEqual({
      type: "pty_detach",
      session_key: "claude:repo:1",
    });
    expect(client.getBufferedPtyOutput("claude:repo:1")).toHaveLength(0);
  });

  it("validates SignedApprovalDecision and sends pty_input_unlock", () => {
    const { client, sent } = createTestClient();
    const stepUp = {
      host_id: "host-1",
      ticket_id: "ptyc_8f3a",
      input_sha256: "b".repeat(64),
      decision: "allow_once" as const,
      nonce: "unlock-nonce-1",
      issued_at: 1_700_000_000,
      expires_at: 1_700_000_900,
      device_id: "ios-dev-1",
      sig_p256_der_b64: "MEUCIQDunlockp256==",
    };

    client.unlockPtyInput("claude:repo:1", "ptyc_8f3a", stepUp);
    expect(sent).toContainEqual({
      type: "pty_input_unlock",
      session_key: "claude:repo:1",
      consent_grant_id: "ptyc_8f3a",
      step_up: stepUp,
    });

    expect(() =>
      client.unlockPtyInput("claude:repo:1", "ptyc_8f3a", {
        ...stepUp,
        // @ts-expect-error — verifying Opus P0-4 runtime guard rejects forbidden fields
        updatedInput: { hacked: true },
      }),
    ).toThrow(/Opus P0-4|Forbidden/i);
  });
});
