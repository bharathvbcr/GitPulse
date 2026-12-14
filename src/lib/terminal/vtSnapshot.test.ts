import { describe, expect, it } from "vitest";
import {
  SNAPSHOT_FLAG_BOLD,
  SNAPSHOT_FLAG_ITALIC,
  SNAPSHOT_FLAG_UNDERCURL,
  hydrateTerminalFromSnapshot,
  serializeSnapshotToAnsi,
  type HydratableTerminal,
  type VtSnapshot,
} from "./vtSnapshot";

function makeSnapshot(overrides: Partial<VtSnapshot> = {}): VtSnapshot {
  return {
    applied_offset: 1024,
    rows: 24,
    cols: 80,
    scrollback_len: 1,
    lines: [
      { runs: [{ text: "scrollback line" }] },
      { runs: [{ text: "visible prompt$ " }] },
    ],
    cursor: { row: 1, col: 16, visible: true, shape: "beam", blinking: true },
    modes: {
      alt_screen: false,
      app_cursor: false,
      app_keypad: false,
      bracketed_paste: true,
      line_wrap: true,
    },
    ...overrides,
  };
}

describe("vtSnapshot hydration adapter", () => {
  it("serializes scrollback, visible lines, SGR attributes, hyperlinks, palette, title, modes, and cursor", () => {
    const snap = makeSnapshot({
      title: "waylode-shell",
      palette: [
        { index: 1, r: 0xff, g: 0x10, b: 0x20 },
        { index: 256, r: 0xee, g: 0xee, b: 0xee },
        { index: 257, r: 0x11, g: 0x12, b: 0x13 },
      ],
      lines: [
        { runs: [{ text: "old scrollback" }] },
        {
          runs: [
            {
              text: "styled",
              fg: { k: "rgb", r: 10, g: 20, b: 30 },
              bg: { k: "indexed", idx: 235 },
              ul: { k: "named", idx: 1 },
              flags: SNAPSHOT_FLAG_BOLD | SNAPSHOT_FLAG_ITALIC | SNAPSHOT_FLAG_UNDERCURL,
              link: "https://example.com/docs",
            },
            { text: " plain" },
          ],
        },
      ],
      modes: {
        alt_screen: false,
        app_cursor: true,
        bracketed_paste: true,
        sgr_mouse: true,
        mouse_click: true,
        focus_in_out: true,
        line_wrap: true,
        kitty_keyboard: 1,
      },
    });

    const ansi = serializeSnapshotToAnsi(snap);
    expect(ansi).toContain("\x1b]4;1;rgb:ff/10/20\x1b\\");
    expect(ansi).toContain("\x1b]10;rgb:ee/ee/ee\x1b\\");
    expect(ansi).toContain("\x1b]11;rgb:11/12/13\x1b\\");
    expect(ansi).toContain("\x1b]0;waylode-shell\x1b\\");
    expect(ansi).toContain("\x1b]8;;https://example.com/docs\x1b\\");
    expect(ansi).toContain("\x1b[1;3;4:3;38;2;10;20;30;48;5;235;58:5:1mstyled\x1b[0m");
    expect(ansi).toContain("old scrollback\r\n");
    expect(ansi).toContain(" plain");
    expect(ansi).toContain("\x1b[?1h");
    expect(ansi).toContain("\x1b[?2004h");
    expect(ansi).toContain("\x1b[?1000h");
    expect(ansi).toContain("\x1b[?1006h");
    expect(ansi).toContain("\x1b[?1004h");
    expect(ansi).toContain("\x1b[>1u");
    // Cursor at row 1, col 16 -> 1-indexed CUP 2;17H, blinking beam (5 q), visible (?25h).
    expect(ansi).toContain("\x1b[2;17H");
    expect(ansi).toContain("\x1b[5 q");
    expect(ansi.endsWith("\x1b[?25h")).toBe(true);
  });

  it("enters alt screen when modes.alt_screen is true and omits CRLF on wrapped rows", () => {
    const snap = makeSnapshot({
      scrollback_len: 0,
      lines: [
        { wrapped: true, runs: [{ text: "AAAA" }] },
        { wrapped: false, runs: [{ text: "BBBB" }] },
      ],
      modes: { alt_screen: true, line_wrap: false },
      cursor: { row: 0, col: 0, visible: false, shape: "hidden" },
    });

    const ansi = serializeSnapshotToAnsi(snap);
    expect(ansi).toContain("\x1b[?1049h\x1b[H");
    expect(ansi).toContain("AAAABBBB");
    expect(ansi).not.toContain("AAAA\r\nBBBB");
    expect(ansi).toContain("\x1b[?7l");
    expect(ansi.endsWith("\x1b[?25l")).toBe(true);
  });

  it("hydrates terminal via reset() then write() strictly before subsequent live writes", () => {
    const events: string[] = [];
    const fakeTerm: HydratableTerminal = {
      reset() {
        events.push("reset");
      },
      write(data) {
        events.push(`write:${typeof data === "string" ? data : "bytes"}`);
      },
    };

    const hydrated = hydrateTerminalFromSnapshot(fakeTerm, makeSnapshot());
    expect(hydrated).toBe(true);
    // Simulate live output arriving after output.bind()
    fakeTerm.write("live-delta");

    expect(events[0]).toBe("reset");
    expect(events[1]).toContain("visible prompt$ ");
    expect(events[2]).toBe("write:live-delta");
  });

  it("returns false when term or snapshot is null/undefined", () => {
    const fakeTerm: HydratableTerminal = {
      reset() {},
      write() {},
    };
    expect(hydrateTerminalFromSnapshot(null, makeSnapshot())).toBe(false);
    expect(hydrateTerminalFromSnapshot(fakeTerm, null)).toBe(false);
    expect(hydrateTerminalFromSnapshot(fakeTerm, undefined)).toBe(false);
  });
});
