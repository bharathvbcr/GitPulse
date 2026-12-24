// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { isTerminalReplyOnly } from "./sessionActivity";

describe("what opens the echo window of the output write queue", () => {
  it("treats mouse, focus and cursor-position reports as xterm's own replies, not typing", () => {
    expect(isTerminalReplyOnly("\x1b[<0;10;5M")).toBe(true);
    expect(isTerminalReplyOnly("\x1b[<0;10;5m")).toBe(true);
    expect(isTerminalReplyOnly("\x1b[I")).toBe(true);
    expect(isTerminalReplyOnly("\x1b[O")).toBe(true);
    expect(isTerminalReplyOnly("\x1b[12;40R")).toBe(true);
    expect(isTerminalReplyOnly("")).toBe(true);
  });

  it("knows the replies to what a shell asks at its start, alone and in a row", () => {
    const replies = [
      "\x1bP>|xterm.js(6.1.0)\x1b\\", "\x1bP1+r696e646e=1b5b\x1b\\", "\x1bP0+r\x1b\\", "\x1bP1$r0m\x1b\\",
      "\x1b[0n", "\x1b[?997;1n", "\x1b[?12;40R", "\x1b[?0u", "\x1b[8;24;80t", "\x1b[?1;2c", "\x1b[>0;276;0c", "\x1b[?2026;2$y",
      "\x1b]11;rgb:1414/1a1a/2929\x1b\\",
    ];
    for (const reply of replies) expect(isTerminalReplyOnly(reply), JSON.stringify(reply)).toBe(true);
    expect(isTerminalReplyOnly(replies.join(""))).toBe(true);
    for (const typed of [`${replies[0]}a`, "\x1b", "\x1bP", "\x1b[3~", "\x1b[97;5u", "\x1b[200~\x1b[0n\x1b[201~", "\x1bOP"]) expect(isTerminalReplyOnly(typed), JSON.stringify(typed)).toBe(false);
  });

  it("treats keys as typing", () => {
    expect(isTerminalReplyOnly("a")).toBe(false);
    expect(isTerminalReplyOnly("\r")).toBe(false);
    expect(isTerminalReplyOnly("\x1b[A")).toBe(false);
  });

  it("is what TerminalSession.svelte checks before it stamps lastKeystrokeAt", () => {
    const source = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../components/TerminalSession.svelte"),
      "utf8",
    );
    expect(source).toContain("if (!isTerminalReplyOnly(data)) lastKeystrokeAt = performance.now();");
    expect(source).not.toContain("if (data) lastKeystrokeAt");
  });
});
