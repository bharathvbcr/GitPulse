import { describe, expect, it, vi } from "vitest";
import { FORWARD_FLUSH_MS } from "../diagnostics/forward";
import { createResizeLog, terminalResizeLog } from "./resizeLog";
import {
  installResizeLogForwarding,
  markTerminalFlicker,
  RESIZE_LOG_SOURCE,
} from "./resizeLogDiagnostics";

describe("Mark terminal flicker", () => {
  it("stamps the marker and copies the recent log", async () => {
    const log = createResizeLog({ now: () => 10 });
    log.resize({
      sessionId: "s1",
      cause: "swap",
      from: null,
      to: { cols: 90, rows: 30 },
      renderer: "dom",
    });
    const copy = vi.fn(async (_text: string) => true);
    const result = await markTerminalFlicker({ log, copy });
    expect(result.copied).toBe(true);
    expect(copy).toHaveBeenCalledWith(expect.stringContaining("cause=swap"));
    expect(copy.mock.calls[0]![0]).toContain("FLICKER");
  });

  it("still returns the report when the clipboard refuses", async () => {
    const log = createResizeLog({ now: () => 10 });
    const result = await markTerminalFlicker({ log, copy: async () => false });
    expect(result.copied).toBe(false);
    expect(result.report).toContain("FLICKER");
  });
});

describe("forwarding to the app log", () => {
  it("is inert where there is no backend", () => {
    const send = vi.fn(async () => undefined);
    const stop = installResizeLogForwarding({ enabled: false, send });
    terminalResizeLog.resize({
      sessionId: "x",
      cause: "unknown",
      from: null,
      to: { cols: 1, rows: 1 },
      renderer: "dom",
    });
    stop();
    expect(send).not.toHaveBeenCalled();
  });

  it("sends one info line per resize, and nothing after uninstall", async () => {
    vi.useFakeTimers();
    try {
      const send = vi.fn(async () => undefined);
      const stop = installResizeLogForwarding({ enabled: true, send, now: () => 42 });
      terminalResizeLog.resize({
        sessionId: "s9",
        cause: "font",
        from: null,
        to: { cols: 100, rows: 30 },
        renderer: "webgl",
      });
      await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS + 1);
      expect(send).toHaveBeenCalledTimes(1);
      expect(send).toHaveBeenCalledWith([
        {
          level: "info",
          source: RESIZE_LOG_SOURCE,
          message: expect.stringMatching(
            /^term@\d+ resize s9 cause=font - -> 100x30 renderer=webgl$/,
          ),
          at_ms: 42,
        },
      ]);
      stop();
      terminalResizeLog.resize({
        sessionId: "s10",
        cause: "font",
        from: null,
        to: { cols: 100, rows: 30 },
        renderer: "webgl",
      });
      await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS + 1);
      expect(send).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
