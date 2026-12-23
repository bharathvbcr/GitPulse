// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createFirstCommand, EDITOR_WAIT_MS, PROMPT_WAIT_MS } from "./firstCommand";

describe("a new shell's first command", () => {
  let sent: string[];
  let editing: boolean;
  const make = () => createFirstCommand({ send: (command) => sent.push(command), editing: () => editing });
  beforeEach(() => { vi.useFakeTimers(); sent = []; editing = false; });
  afterEach(() => { vi.useRealTimers(); });

  it("waits for the prompt and then for the line editor, not only for the mark", () => {
    const first = make();
    first.hold("ls\n");
    vi.advanceTimersByTime(1000);
    first.prompt();
    vi.advanceTimersByTime(60);
    expect(sent).toEqual([]);
    editing = true;
    vi.advanceTimersByTime(20);
    expect(sent).toEqual(["ls\n"]);
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect(sent).toEqual(["ls\n"]);
  });

  it("goes a moment after the mark to a shell that does not say its editor runs", () => {
    const first = make();
    first.hold("ls\n");
    first.prompt();
    vi.advanceTimersByTime(EDITOR_WAIT_MS - 30);
    expect(sent).toEqual([]);
    vi.advanceTimersByTime(60);
    expect(sent).toEqual(["ls\n"]);
  });

  it("goes to a shell without the marks as soon as its line editor runs", () => {
    const first = make();
    first.hold("ls\n");
    vi.advanceTimersByTime(600);
    expect(sent).toEqual([]);
    editing = true;
    vi.advanceTimersByTime(20);
    expect(sent).toEqual(["ls\n"]);
  });

  it("goes after the limit to a shell that says nothing at all", () => {
    const first = make();
    first.hold("ls\n");
    vi.advanceTimersByTime(PROMPT_WAIT_MS - 100);
    expect(sent).toEqual([]);
    vi.advanceTimersByTime(200);
    expect(sent).toEqual(["ls\n"]);
  });

  it("knows a prompt that came before the word that the shell started", () => {
    const first = make();
    first.prompt();
    editing = true;
    first.hold("ls\n");
    expect(sent).toEqual(["ls\n"]);
  });

  it("goes ahead of what the person types, once", () => {
    const first = make();
    first.hold("ls\n");
    first.flush();
    first.flush();
    first.prompt();
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect(sent).toEqual(["ls\n"]);
  });

  it("never goes to the shell after the one it was for", () => {
    const first = make();
    first.hold("rm it\n");
    first.cancel();
    first.prompt();
    vi.advanceTimersByTime(PROMPT_WAIT_MS * 2);
    expect(sent).toEqual([]);
    first.cancel();
    first.hold("ls\n");
    vi.advanceTimersByTime(EDITOR_WAIT_MS * 2);
    expect(sent).toEqual([]);
  });
});
