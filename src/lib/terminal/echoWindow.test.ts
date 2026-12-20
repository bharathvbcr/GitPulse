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
