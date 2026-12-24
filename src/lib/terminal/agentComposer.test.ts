// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  COMPOSER_MAX_BYTES,
  COMPOSER_PASTE_SETTLE_MS,
  composerHold,
  composerKeyAction,
  composerLabel,
  composerProblem,
  normalizeComposed,
  submitComposedPrompt,
  type ComposerDeps,
} from "./agentComposer";

/** DevType's terminal words (AXContextChecker.terminalTitleWords). */
const DEVTYPE_TERMINAL_WORDS = ["terminal", "terminals", "console", "shell", "powershell", "xterm", "pty", "tty", "repl", "bash", "zsh", "fish"];

function recorder(overrides: Partial<ComposerDeps> = {}) {
  const calls: string[] = [];
  const deps: ComposerDeps = {
    hold: () => null,
    insert: (text) => { calls.push(`insert:${text}`); return null; },
    submit: () => { calls.push("submit"); return null; },
    wait: async (ms) => { calls.push(`wait:${ms}`); },
    ...overrides,
  };
  return { deps, calls };
}

describe("a paste that did not go in", () => {
  it("is not followed by Return", async () => {
    const { deps, calls } = recorder({ inserted: async () => "refused" });
    await expect(submitComposedPrompt("one\ntwo", deps)).resolves.toEqual({ ok: false, inserted: false, reason: "refused" });
    expect(calls).not.toContain("submit");
    const fine = recorder({ inserted: async () => null });
    await expect(submitComposedPrompt("one\ntwo", fine.deps)).resolves.toEqual({ ok: true });
  });
});

describe("composerLabel", () => {
  it("names the agent and no word DevType reads as a terminal", () => {
    for (const agent of ["Claude", "Codex", "Manvi", "Grok", "Antigravity"]) {
      const tokens = composerLabel(agent).toLowerCase().split(/[^a-z0-9]+/);
      expect(tokens.filter((token) => DEVTYPE_TERMINAL_WORDS.includes(token))).toEqual([]);
      expect(composerLabel(agent)).toContain(agent);
    }
  });
});

describe("normalizeComposed", () => {
  it("turns CR and CRLF into LF and drops trailing breaks only", () => {
    expect(normalizeComposed("a\r\nb\rc\n\n")).toBe("a\nb\nc");
    expect(normalizeComposed("\n  lead")).toBe("\n  lead");
    expect(normalizeComposed("")).toBe("");
  });
});

describe("composerProblem", () => {
  it("refuses empty and whitespace-only text", () => {
    expect(composerProblem("")).toMatch(/Write a prompt/);
    expect(composerProblem(" \n\t\r\n")).toMatch(/Write a prompt/);
  });

  it("counts UTF-8 bytes, not characters, at the ceiling", () => {
    expect(composerProblem("a".repeat(COMPOSER_MAX_BYTES))).toBeNull();
    expect(composerProblem("a".repeat(COMPOSER_MAX_BYTES + 1))).toMatch(/limit/);
    // 3 bytes each: a character count would pass this.
    expect(composerProblem("€".repeat(Math.floor(COMPOSER_MAX_BYTES / 3) + 1))).toMatch(/limit/);
  });

  it("does not count trailing breaks it will drop", () => {
    expect(composerProblem("a".repeat(COMPOSER_MAX_BYTES) + "\n\n")).toBeNull();
  });
});

describe("composerKeyAction", () => {
  it("sends on Return and on ⌘/Ctrl+Return", () => {
    expect(composerKeyAction({ key: "Enter" })).toBe("send");
    expect(composerKeyAction({ key: "Enter", metaKey: true })).toBe("send");
    expect(composerKeyAction({ key: "Enter", ctrlKey: true })).toBe("send");
  });

  it("keeps the newline for Shift and Option/Alt", () => {
    expect(composerKeyAction({ key: "Enter", shiftKey: true })).toBeNull();
    expect(composerKeyAction({ key: "Enter", altKey: true })).toBeNull();
  });

  it("never acts while an input method is composing", () => {
    expect(composerKeyAction({ key: "Enter", isComposing: true })).toBeNull();
    expect(composerKeyAction({ key: "Enter", keyCode: 229 })).toBeNull();
    expect(composerKeyAction({ key: "Escape", isComposing: true })).toBeNull();
  });

  it("leaves on Escape and ignores other keys", () => {
    expect(composerKeyAction({ key: "Escape" })).toBe("leave");
    expect(composerKeyAction({ key: "a" })).toBeNull();
  });
});

describe("composerHold", () => {
  it("holds while the agent asks a question, by hook or by OSC status", () => {
    expect(composerHold("Claude", { blocking: true, oscBlocked: false })).toMatch(/^Claude is waiting for an answer in the terminal/);
    expect(composerHold("Codex", { blocking: false, oscBlocked: true })).toMatch(/^Codex is waiting/);
  });

  it("lets the ordinary prompt through", () => {
    expect(composerHold("Claude", { blocking: false, oscBlocked: false })).toBeNull();
  });
});

describe("submitComposedPrompt", () => {
  it("types nothing while a question is open", async () => {
    const { deps, calls } = recorder({ hold: () => "asking" });
    await expect(submitComposedPrompt("1", deps)).resolves.toEqual({ ok: false, inserted: false, reason: "asking" });
    expect(calls).toEqual([]);
  });

  it("does not press Return when a question opened during the settle", async () => {
    let asks = 0;
    const { deps, calls } = recorder({ hold: () => (asks++ === 0 ? null : "asking") });
    const outcome = await submitComposedPrompt("yes", deps);
    expect(outcome).toMatchObject({ ok: false, inserted: true });
    expect(calls).toEqual(["insert:yes", `wait:${COMPOSER_PASTE_SETTLE_MS}`]);
  });

  it("inserts, settles, then submits, in that order", async () => {
    const { deps, calls } = recorder();
    await expect(submitComposedPrompt("fix the test\r\n", deps)).resolves.toEqual({ ok: true });
    expect(calls).toEqual(["insert:fix the test", `wait:${COMPOSER_PASTE_SETTLE_MS}`, "submit"]);
  });

  it("keeps inner line breaks for the bracketed paste", async () => {
    const { deps, calls } = recorder();
    await submitComposedPrompt("one\r\ntwo", deps);
    expect(calls[0]).toBe("insert:one\ntwo");
  });

  it("touches nothing for a refused prompt", async () => {
    const { deps, calls } = recorder();
    const outcome = await submitComposedPrompt("   ", deps);
    expect(outcome).toMatchObject({ ok: false, inserted: false });
    expect(calls).toEqual([]);
  });

  it("does not submit when the session refused the text", async () => {
    const { deps, calls } = recorder({ insert: () => "That session has ended." });
    const outcome = await submitComposedPrompt("hello", deps);
    expect(outcome).toEqual({ ok: false, inserted: false, reason: "That session has ended." });
    expect(calls).toEqual([]);
  });

  it("says the text went in when only the submit failed", async () => {
    const { deps } = recorder({ submit: () => "That session has ended." });
    const outcome = await submitComposedPrompt("hello", deps);
    expect(outcome).toMatchObject({ ok: false, inserted: true });
    if (!outcome.ok) expect(outcome.reason).toMatch(/not submitted: That session has ended\./);
  });
});
