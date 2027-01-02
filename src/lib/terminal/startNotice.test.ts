// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BLANK_NOTICE_MS, BLANK_RECHECK_MS, SETTINGS_NOTICE_MS, createStartWatch, screenIsBlank, startNoticeText,
  type ScreenLines, type StartNotice,
} from "./startNotice";

const lines = (...text: Array<string | undefined>): ScreenLines => ({
  baseY: 0,
  length: text.length,
  getLine: (index) => (text[index] === undefined ? undefined : { translateToString: () => text[index]! }),
});

describe("an empty screen", () => {
  it("is one with no visible text on any line", () => {
    expect(screenIsBlank(lines())).toBe(true);
    expect(screenIsBlank(lines("", "   ", "\t"))).toBe(true);
    expect(screenIsBlank(lines("", "", "me@mac repo % "))).toBe(false);
  });

  it("is not claimed while a line has not been read", () => {
    expect(screenIsBlank(lines("", undefined))).toBeNull();
    expect(screenIsBlank(lines(undefined, "$ "))).toBe(false);
  });

  it("does not count history as something on the screen", () => {
    expect(screenIsBlank({ ...lines("old output", "", ""), baseY: 1 })).toBe(true);
  });
});

describe("what a launch says while the pane is blank", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  function watch(initial: boolean | null = true) {
    const seen: Array<StartNotice | null> = [];
    const logged: number[] = [];
    const screen = { blank: initial };
    const start = createStartWatch({
      blank: () => screen.blank,
      onNotice: (notice) => seen.push(notice),
      onBlank: (received) => logged.push(received),
    });
    return { start, seen, logged, screen };
  }

  it("names a settings read that is slow, and says nothing of a quick one", () => {
    const slow = watch();
    slow.start.waiting();
    vi.advanceTimersByTime(SETTINGS_NOTICE_MS);
    expect(slow.seen).toEqual(["settings"]);
    slow.start.starting();
    expect(slow.seen).toEqual(["settings", null]);

    const quick = watch();
    quick.start.waiting();
    vi.advanceTimersByTime(SETTINGS_NOTICE_MS - 1);
    quick.start.starting();
    vi.advanceTimersByTime(60_000);
    expect(quick.seen).toEqual([]);
  });

  it("calls a running session blank, once, and takes it back when text appears", () => {
    const { start, seen, logged, screen } = watch();
    start.running();
    vi.advanceTimersByTime(BLANK_NOTICE_MS - 1);
    expect(seen).toEqual([]);
    vi.advanceTimersByTime(1 + 5 * BLANK_RECHECK_MS);
    expect(seen).toEqual(["blank"]);
    expect(logged).toEqual([0]);
    screen.blank = false;
    vi.advanceTimersByTime(BLANK_RECHECK_MS);
    expect(seen).toEqual(["blank", null]);
    expect(vi.getTimerCount()).toBe(0);
  });

  // The transcripts of the shells closed on 2026-12-25 all hold a prompt, so
  // "no output arrived" would have missed any of them that looked blank.
  it("still calls it blank when output arrived but none of it is on the screen", () => {
    const { start, seen, logged } = watch();
    start.running();
    start.output(300);
    start.output(7);
    vi.advanceTimersByTime(BLANK_NOTICE_MS);
    expect(seen).toEqual(["blank"]);
    expect(logged).toEqual([307]);
  });

  it("never calls a screen blank after it has shown text", () => {
    const { start, seen, screen } = watch(false);
    start.running();
    vi.advanceTimersByTime(BLANK_NOTICE_MS);
    screen.blank = true;
    vi.advanceTimersByTime(60_000);
    expect(seen).toEqual([]);
  });

  it("does not call a missing screen an empty one, and keeps looking", () => {
    const { start, seen, screen } = watch(null);
    start.running();
    vi.advanceTimersByTime(BLANK_NOTICE_MS + BLANK_RECHECK_MS);
    expect(seen).toEqual([]);
    screen.blank = true;
    vi.advanceTimersByTime(BLANK_RECHECK_MS);
    expect(seen).toEqual(["blank"]);
  });

  it("stops for good when the session ends or the view goes, and starts afresh on a restart", () => {
    const { start, seen, logged } = watch();
    start.running();
    start.output(5);
    vi.advanceTimersByTime(BLANK_NOTICE_MS);
    start.stop();
    vi.advanceTimersByTime(60_000);
    expect(seen).toEqual(["blank", null]);
    expect(vi.getTimerCount()).toBe(0);
    start.starting();
    start.running();
    vi.advanceTimersByTime(BLANK_NOTICE_MS);
    expect(seen).toEqual(["blank", null, "blank"]);
    expect(logged).toEqual([5, 0]);
  });

  // A session taken over after a reload starts a new watch, and it may have
  // printed for hours before its screen was cleared.
  it("says nothing about what the session showed before", () => {
    expect(startNoticeText("blank", "Shell")).not.toMatch(/\b(shown|yet|never)\b/);
  });

  it("names the program in both notices", () => {
    expect(startNoticeText("settings", "Claude")).toBe("Reading your agent settings before starting Claude…");
    expect(startNoticeText("blank", "Shell")).toBe("Shell is running, but its screen is empty.");
  });
});

describe("the terminal view", () => {
  const components = join(dirname(fileURLToPath(import.meta.url)), "../components");
  const session = readFileSync(join(components, "TerminalSession.svelte"), "utf8");
  const panel = readFileSync(join(components, "TerminalPanel.svelte"), "utf8");

  // The same read sets the session limit: a shell that did not wait took its slot
  // under the built-in one, and was refused where the saved limit is higher.
  it("reads the agent settings before any launch takes a session, a plain shell's too, and says when that is slow", () => {
    const launch = session.slice(session.indexOf("startWatch.waiting();"));
    expect(launch).toMatch(/^startWatch\.waiting\(\);\s+void Promise\.allSettled\(\[loadAgentDefaults\(\)\]\)\s+\.then\(/);
    expect(launch.indexOf("void spawnPty();")).toBeGreaterThan(launch.indexOf(".finally("));
    expect(session).not.toContain('if (launcher !== "shell") startWatch.waiting();');
  });

  it("shows the notice in the status row and to a screen reader", () => {
    expect(session.includes("data-terminal-start-notice")).toBe(true);
    expect(session.slice(session.indexOf("const statusAnnouncement"))).toMatch(/^[^;]*startNoticeLabel/);
  });

  it("says so in a pane whose session is not connected, and asks about it as such", () => {
    // `includes`, so a failure does not print the whole component.
    expect(panel.includes('data-testid="terminal-not-connected"')).toBe(true);
    expect(panel.includes("?? CONTEXT_NOT_CONNECTED, tabLabel(tab), agent, ending)")).toBe(true);
  });
});
