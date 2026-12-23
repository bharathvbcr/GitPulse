// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createFirstCommand, EDITOR_WAIT_MS, type FirstText, marksItsPrompt, PROMPT_WAIT_MS, SAYING_EDITOR_WAIT_MS } from "./firstCommand";

describe("what a new shell is given first", () => {
  let sent: string[];
  let lost: string[];
  let editing: boolean;
  let accepts: boolean;
  const make = () => createFirstCommand({
    send: ({ text }) => { if (accepts) sent.push(text); return accepts ? null : "the terminal took no input"; },
    editing: () => editing,
    lost: ({ text }, why) => lost.push(`${text}: ${why}`),
  });
  /** A command Waylode knows, and one read from a screen. */
  const run = (text: string): FirstText => ({ text: `${text}\n`, insert: false });
  const insert = (text: string): FirstText => ({ text, insert: true });
  beforeEach(() => { vi.useFakeTimers(); sent = []; lost = []; editing = false; accepts = true; });
  afterEach(() => { vi.useRealTimers(); });

  it("waits for the prompt mark and then for the line editor", () => {
    const first = make();
    first.hold(run("ls"), "/bin/zsh");
    vi.advanceTimersByTime(1000);
    first.prompt();
    vi.advanceTimersByTime(60);
    expect(sent).toEqual([]);
    editing = true;
    vi.advanceTimersByTime(20);
    expect(sent).toEqual(["ls\n"]);
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect([sent, lost]).toEqual([["ls\n"], []]);
  });

  it("gives a shell that does not say its editor runs a moment after the mark", () => {
    const first = make();
    first.hold(run("ls"), "/bin/bash");
    vi.advanceTimersByTime(5000);
    first.prompt();
    vi.advanceTimersByTime(EDITOR_WAIT_MS - 30);
    expect(sent).toEqual([]);
    vi.advanceTimersByTime(60);
    expect(sent).toEqual(["ls\n"]);
  });

  it("does not take a question of a start file for the prompt", () => {
    // `vared` in .zshrc uses the line editor, bracketed paste and all, before the first prompt.
    const first = make();
    first.hold(run("rm it"), "/bin/zsh");
    editing = true;
    vi.advanceTimersByTime(3000);
    expect(sent).toEqual([]);
    first.typed("my answer\r");
    editing = false;
    vi.advanceTimersByTime(3000);
    expect(sent).toEqual([]);
    first.prompt();
    editing = true;
    vi.advanceTimersByTime(20);
    expect(sent).toEqual(["rm it\n"]);
  });

  it("never goes into a password question, neither on a key nor on a time limit", () => {
    const first = make();
    first.hold(run("ls"), "/bin/zsh");
    for (const key of "secret") { first.typed(key); vi.advanceTimersByTime(200); }
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect(sent).toEqual([]);
    expect(lost).toEqual(["ls\n: the shell did not show its prompt"]);
  });

  it("is not mixed with what was typed ahead of the prompt", () => {
    const first = make();
    first.hold(run("ls"), "/bin/zsh");
    first.typed("rm ");
    first.prompt();
    editing = true;
    vi.advanceTimersByTime(20);
    expect([sent, lost]).toEqual([[], ["ls\n: you were typing before the shell was ready"]]);
  });

  it("goes ahead of what the person types at the prompt, once", () => {
    const first = make();
    first.hold(run("ls"), "/bin/zsh");
    first.prompt();
    first.typed("a");
    first.typed("b");
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect(sent).toEqual(["ls\n"]);
  });

  it("gives up text read from a screen at any key before it is there, also after the prompt mark", () => {
    // bash 3.2: the mark, then a quarter of a second in which an Enter would run the text unread.
    for (const [shell, prompt] of [["/bin/bash", true], ["/bin/bash", false], ["/bin/zsh", true], ["/bin/sh", false]] as const) {
      sent = []; lost = [];
      const first = make();
      first.hold(insert("rm it"), shell);
      if (prompt) first.prompt();
      vi.advanceTimersByTime(100);
      first.typed("\r");
      first.prompt();
      editing = true;
      vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
      expect([sent, lost], shell).toEqual([[], ["rm it: you typed before it was there"]]);
      editing = false;
    }
  });

  it("waits out a command that was typed ahead", () => {
    const first = make();
    first.hold(run("make"), "/bin/zsh");
    first.typed("vim x\r");
    first.prompt();
    vi.advanceTimersByTime(20);
    first.busy();
    editing = true; // The program's own.
    vi.advanceTimersByTime(5000);
    expect(sent).toEqual([]);
    first.prompt();
    vi.advanceTimersByTime(20);
    expect(sent).toEqual(["make\n"]);
  });

  it("waits longer for a shell that does say its editor runs", () => {
    const first = make();
    first.hold(insert("ls"), "/bin/zsh");
    first.prompt();
    vi.advanceTimersByTime(SAYING_EDITOR_WAIT_MS - 100);
    expect(sent).toEqual([]);
    vi.advanceTimersByTime(200);
    expect(sent).toEqual(["ls"]);
  });

  it("goes by the line editor in a shell that has no marks, and to none that says nothing", () => {
    const first = make();
    first.hold(run("ls"), "/usr/bin/nu");
    vi.advanceTimersByTime(600);
    expect(sent).toEqual([]);
    editing = true;
    vi.advanceTimersByTime(20);
    expect(sent).toEqual(["ls\n"]);
    editing = false;
    const other = make();
    other.hold(run("ls"), "/bin/sh");
    vi.advanceTimersByTime(PROMPT_WAIT_MS + 1000);
    expect([sent.length, lost.length]).toEqual([1, 1]);
  });

  it("knows a prompt that came before the word that the shell started", () => {
    const first = make();
    first.prompt();
    editing = true;
    first.hold(run("ls"), "/bin/zsh");
    expect(sent).toEqual(["ls\n"]);
  });

  it("says so when the terminal takes no input", () => {
    accepts = false;
    const first = make();
    first.prompt();
    editing = true;
    first.hold(run("ls"), "/bin/zsh");
    expect(lost).toEqual(["ls\n: the terminal took no input"]);
  });

  it("never goes to the shell after the one it was for", () => {
    const first = make();
    first.hold(run("rm it"), "/bin/zsh");
    first.cancel();
    first.prompt();
    editing = true;
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect([sent, lost]).toEqual([[], []]);
  });

  it("knows which shells the integration is set up for", () => {
    expect(["/bin/zsh", "zsh", "/opt/homebrew/bin/fish", "/bin/bash"].every(marksItsPrompt)).toBe(true);
    expect(["/bin/sh", "/usr/bin/nu", "C:\\Program Files\\Git\\bin\\bash.exe", "/opt/zsh/run", ""].some(marksItsPrompt)).toBe(false);
  });
});
