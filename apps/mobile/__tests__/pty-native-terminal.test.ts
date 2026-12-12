import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  ControlPlaneClient,
  type ControlPlaneTransport,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import { applyCtrlModifier, PTY_ACCESSORY_KEYS } from "../src/terminal/ptyInput";
import {
  resolveTerminalColor,
  Vt100SessionController,
  type Vt100NativeEngine,
} from "../src/terminal/vt100Bridge";
import type { SignedApprovalDecision } from "../src/protocol/types";

class FakeEncryptedSocket implements EncryptedTunnelSocket {
  public sent: Record<string, unknown>[] = [];
  public onopen: (() => void) | null = null;
  public onmessage: ((event: { data: string }) => void) | null = null;
  public onclose: ((event: { code: number; reason?: string }) => void) | null = null;
  public onerror: ((event: unknown) => void) | null = null;

  sendEncryptedEvent(payload: Record<string, unknown>): void {
    this.sent.push(payload);
  }

  close(code = 1000, reason = ""): void {
    this.onclose?.({ code, reason });
  }
}

function makeFakeTransport(): {
  transport: ControlPlaneTransport;
  sockets: FakeEncryptedSocket[];
} {
  const sockets: FakeEncryptedSocket[] = [];
  const transport: ControlPlaneTransport = {
    protocol: "noise_ik_gptf_v1",
    connectEncrypted: () => {
      const sock = new FakeEncryptedSocket();
      sockets.push(sock);
      return sock;
    },
  };
  return { transport, sockets };
}

describe("Native VT100 PTY Terminal & Accessory Bar", () => {
  it("transforms Ctrl-armed characters and CSI arrows into control codes and includes Enter", () => {
    expect(applyCtrlModifier("c")).toBe("\x03");
    expect(applyCtrlModifier("C")).toBe("\x03");
    expect(applyCtrlModifier("d")).toBe("\x04");
    expect(applyCtrlModifier("l")).toBe("\x0c");
    expect(applyCtrlModifier("z")).toBe("\x1a");
    expect(applyCtrlModifier("[")).toBe("\x1b");
    expect(applyCtrlModifier(" ")).toBe("\x00");
    expect(applyCtrlModifier("?")).toBe("\x7f");
    expect(applyCtrlModifier("\x1b[A")).toBe("\x1b[1;5A");
    expect(applyCtrlModifier("\x1b[B")).toBe("\x1b[1;5B");
    expect(applyCtrlModifier("\x1b[C")).toBe("\x1b[1;5C");
    expect(applyCtrlModifier("\x1b[D")).toBe("\x1b[1;5D");
    expect(applyCtrlModifier("1")).toBeNull();
    expect(applyCtrlModifier("ab")).toBeNull();

    const enterKey = PTY_ACCESSORY_KEYS.find((k) => k.label === "Enter");
    expect(enterKey).toBeDefined();
    expect(enterKey?.seq).toBe("\r");
  });

  it("wires pty_attach on mount, reconnect, and cursor_gap, plus resize, unlock, detach, and data_b64 output", () => {
    const { transport, sockets } = makeFakeTransport();
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "mob-1",
      transport,
      scheduleTimer: (fn) => {
        fn();
        return 1 as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: () => {},
    });

    client.connect();
    const firstSock = sockets[0]!;
    firstSock.onopen?.();

    // Mount attach
    client.attachPty("sess-pty-1", 30, 100, 32768);
    expect(firstSock.sent).toContainEqual({
      type: "pty_attach",
      session_key: "sess-pty-1",
      rows: 30,
      cols: 100,
      replay_bytes: 32768,
    });

    // Resize updates stored dimensions
    client.resizePty("sess-pty-1", 40, 120);
    expect(firstSock.sent).toContainEqual({
      type: "pty_resize",
      session_key: "sess-pty-1",
      rows: 40,
      cols: 120,
    });

    // cursor_gap triggers re-attach with latest dimensions
    const beforeGap = firstSock.sent.length;
    client.applyEvent({
      type: "cursor_gap",
      current_epoch: 2,
      oldest_available_seq: 50,
      latest_seq: 100,
    });
    const afterGap = firstSock.sent.slice(beforeGap);
    expect(afterGap).toContainEqual({
      type: "pty_attach",
      session_key: "sess-pty-1",
      rows: 40,
      cols: 120,
      replay_bytes: 32768,
    });

    // Reconnect re-attaches active PTY session on open
    firstSock.onclose?.({ code: 1006, reason: "network_drop" });
    const secondSock = sockets[1]!;
    secondSock.onopen?.();
    expect(secondSock.sent).toContainEqual({
      type: "pty_attach",
      session_key: "sess-pty-1",
      rows: 40,
      cols: 120,
      replay_bytes: 32768,
    });

    // Single-unlock frame
    const signedUnlock: SignedApprovalDecision = {
      host_id: "host-1",
      ticket_id: "pty-unlock:sess-pty-1:audit-1",
      input_sha256: "a".repeat(64),
      decision: "allow_once",
      nonce: "nonce-1",
      issued_at: 1_700_000_000,
      expires_at: 1_700_000_600,
      device_id: "mob-1",
      sig_p256_der_b64: "c2ln",
    };
    client.unlockPtyInput("sess-pty-1", "audit-1", signedUnlock);
    expect(secondSock.sent).toContainEqual({
      type: "pty_input_unlock",
      session_key: "sess-pty-1",
      consent_grant_id: "audit-1",
      step_up: signedUnlock,
    });

    // Inbound pty_output supports both wire.rs `data_b64` and legacy `chunk_b64`
    const received: string[] = [];
    const unsub = client.subscribePtyOutput((key, payload) => {
      if (key === "sess-pty-1") received.push(payload);
    });
    client.applyEvent({
      type: "pty_output",
      session_key: "sess-pty-1",
      chunk_seq: 1,
      data_b64: "aGVsbG8=",
    });
    client.applyEvent({
      type: "pty_output",
      host_epoch: 2,
      seq: 101,
      session_key: "sess-pty-1",
      chunk_b64: "d29ybGQ=",
    });
    expect(received).toEqual(["aGVsbG8=", "d29ybGQ="]);
    unsub();

    // Detach stops re-attaching
    client.detachPty("sess-pty-1");
    expect(secondSock.sent).toContainEqual({
      type: "pty_detach",
      session_key: "sess-pty-1",
    });
  });

  it("buffers pre-mount chunks with zero drops and throttles burst snapshots in Vt100SessionController", async () => {
    let clock = 1000;
    const pendingTimers: Array<{ id: number; fn: () => void; ms: number }> = [];
    let nextTimerId = 1;

    const feedSpy = vi.fn(async (_handle: string, _dataB64: string) => {});
    const snapshotSpy = vi.fn(async () => ({
      rows: 24,
      cols: 80,
      scrollback_len: 0,
      alternate_screen: false,
      cursor: { row: 0, col: 5, visible: true },
      visible_rows: [
        {
          index: 0,
          wrapped: false,
          spans: [
            {
              text: "ready",
              fg: { kind: "idx" as const, idx: 2 },
              bg: { kind: "default" as const },
              bold: true,
              italic: false,
              underline: false,
              dim: false,
              inverse: false,
            },
          ],
        },
      ],
    }));

    const engine: Vt100NativeEngine = {
      createSession: async () => "h-1",
      feedBytes: feedSpy,
      resize: async () => {},
      snapshotVisibleRows: snapshotSpy,
      snapshotScrollback: async () => [],
      closeSession: async () => {},
    };

    const controller = new Vt100SessionController({
      engine,
      throttleMs: 33,
      now: () => clock,
      scheduleTimer: (fn, ms) => {
        const id = nextTimerId++;
        pendingTimers.push({ id, fn, ms });
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        const idx = pendingTimers.findIndex((t) => t.id === (id as unknown as number));
        if (idx >= 0) pendingTimers.splice(idx, 1);
      },
    });

    // Feed chunks BEFORE start() resolves — must be buffered and never dropped.
    controller.feedBase64(Buffer.from("chunk-1\n").toString("base64"));
    controller.feedBase64(Buffer.from("chunk-2\n").toString("base64"));

    await controller.start();
    // Feed 5 rapid burst chunks within the same throttle window
    for (let i = 0; i < 5; i += 1) {
      controller.feedBase64(Buffer.from(`burst-${i}\n`).toString("base64"));
    }

    await controller.flushNow();
    expect(feedSpy).toHaveBeenCalledTimes(7);
    // Burst coalesced into bounded snapshots rather than 1 per chunk
    expect(snapshotSpy.mock.calls.length).toBeLessThanOrEqual(2);
    expect(controller.getSnapshot().visibleRows[0]?.spans[0]?.text).toBe("ready");

    // Color resolution check
    expect(resolveTerminalColor({ kind: "default" }, "#d9e3fd")).toBe("#d9e3fd");
    expect(resolveTerminalColor({ kind: "idx", idx: 2 }, "#d9e3fd")).toBe("#4ade80");
    expect(resolveTerminalColor({ kind: "rgb", r: 142, g: 213, b: 255 }, "#d9e3fd")).toBe(
      "#8ed5ff",
    );

    await controller.dispose();
  });

  it("removes react-native-webview completely from apps/mobile/app/pty/[sessionKey].tsx", () => {
    const ptyScreenPath = resolve(__dirname, "../app/pty/[sessionKey].tsx");
    const source = readFileSync(ptyScreenPath, "utf8");
    expect(source).not.toContain("react-native-webview");
    expect(source).not.toContain("<WebView");
    expect(source).toContain("NativeTerminalView");
    expect(source).toContain("Vt100SessionController");
    expect(source).toContain("TextInput");
  });
});
