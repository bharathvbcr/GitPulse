import { describe, expect, it } from "vitest";
import { FRAME_PROBE_OSC } from "../diagnostics/frameProbe";
import { PASTE_END, PASTE_START } from "./pasteGuard";
import { adaptBroadcastPaste, filterBroadcastInput } from "./broadcastInput";

describe("filterBroadcastInput", () => {
  it("strips automated terminal replies so zero bytes fan out to sibling panes", () => {
    const replies = [
      "\x1b[I", // focus in
      "\x1b[O", // focus out
      "\x1b[1;1R", // cursor position report
      "\x1b[24;80R",
      "\x1b[?1;2c", // primary DA
      "\x1b[>0;276;0c", // secondary DA
      "\x1b[=0c", // tertiary DA
      "\x1b[?2004;1$y", // DECRPM mode report
      "\x1b]11;rgb:1e1e/1e1e/2e2e\x07", // OSC color reply (BEL)
      "\x1b]10;rgb:ffff/ffff/ffff\x1b\\", // OSC color reply (ST)
      `\x1b]${FRAME_PROBE_OSC};frames;n=12;dropped=0;fraction=0;period=16.67;p50=16.6;p95=17.1;ms=200\x07`, // frame probe (BEL)
      `\x1b]${FRAME_PROBE_OSC};frames;n=0\x1b\\`, // frame probe (ST)
      "\x1b[<0;12;5M", // SGR mouse press
      "\x1b[<0;12;5m", // SGR mouse release
      "\x1b[M !#", // X10 mouse event
      "\x1bP1$r0m\x1b\\", // DCS DECRQSS reply
      "\x1bP>|xterm.js(6.1.0)\x1b\\", // DCS XTVERSION reply
      "\x1bP1+r544e=787465726d\x1b\\", // DCS XTGETTCAP reply
    ];

    for (const reply of replies) {
      expect(filterBroadcastInput(reply), JSON.stringify(reply)).toBe("");
    }
    expect(filterBroadcastInput(replies.join(""))).toBe("");
    expect(filterBroadcastInput("")).toBe("");
  });

  it("strips interleaved replies while preserving adjacent user typing", () => {
    expect(filterBroadcastInput("\x1b[Ils -la\r")).toBe("ls -la\r");
    expect(filterBroadcastInput("echo\x1b[1;1R hi\x1b[O\r")).toBe("echo hi\r");
    expect(filterBroadcastInput(`\x1bP>|xterm\x1b\\git status\x1b]${FRAME_PROBE_OSC};frames;n=0\x07\r`)).toBe(
      "git status\r",
    );
  });

  it("preserves normal navigation keys, Ctrl sequences, Alt keys, and bracketed paste", () => {
    const userInputs = [
      "ls -la\r",
      "\x03", // Ctrl-C
      "\x04", // Ctrl-D
      "\x1a", // Ctrl-Z
      "\x1b", // Escape
      "\x7f", // Backspace
      "\x1b[A", // Up arrow
      "\x1b[B", // Down arrow
      "\x1b[C", // Right arrow
      "\x1b[D", // Left arrow
      "\x1bOA", // Application cursor Up
      "\x1b[H", // Home
      "\x1b[F", // End
      "\x1b[3~", // Delete
      "\x1b[5~", // PageUp
      "\x1b[6~", // PageDown
      "\x1b[Z", // Shift-Tab
      "\x1bb", // Alt-b
      "\x1bf", // Alt-f
      "\x1bP", // Alt-Shift-P (no ST terminator, not a DCS reply)
      `${PASTE_START}echo hello\necho world${PASTE_END}`,
    ];

    for (const input of userInputs) {
      expect(filterBroadcastInput(input), JSON.stringify(input)).toBe(input);
    }
  });
});

describe("adaptBroadcastPaste", () => {
  it("strips bracketed paste markers when target has bracketedPasteMode disabled", () => {
    const wrapped = `${PASTE_START}echo one\necho two${PASTE_END}`;
    expect(adaptBroadcastPaste(wrapped, false)).toBe("echo one\necho two");
  });

  it("preserves bracketed paste markers when target has bracketedPasteMode enabled", () => {
    const wrapped = `${PASTE_START}echo one\necho two${PASTE_END}`;
    expect(adaptBroadcastPaste(wrapped, true)).toBe(wrapped);
  });

  it("wraps unwrapped paste payloads when target has bracketedPasteMode enabled", () => {
    expect(adaptBroadcastPaste("echo one\necho two", true, true)).toBe(
      `${PASTE_START}echo one\necho two${PASTE_END}`,
    );
    expect(adaptBroadcastPaste("echo one\necho two", false, true)).toBe("echo one\necho two");
  });

  it("leaves regular typed input unchanged in both bracketed paste modes", () => {
    expect(adaptBroadcastPaste("ls -la\r", true)).toBe("ls -la\r");
    expect(adaptBroadcastPaste("ls -la\r", false)).toBe("ls -la\r");
    expect(adaptBroadcastPaste("", true, true)).toBe("");
    expect(adaptBroadcastPaste("", false)).toBe("");
  });
});
