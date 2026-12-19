// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createAttendance, MAX_BACKGROUND_SESSIONS, MAX_VISIBLE_SESSIONS } from "./attendance";

/** Runs scheduled work when the test says so, rather than on a microtask. */
function manual() {
  const queue: (() => void)[] = [];
  return {
    schedule: (run: () => void) => queue.push(run),
    run() {
      const pending = queue.splice(0);
      for (const item of pending) item();
    },
    get depth() {
      return queue.length;
    },
  };
}

function harness() {
  const sent: string[][] = [];
  const sentBackground: string[][] = [];
  const clock = manual();
  const attendance = createAttendance(async (ids, background) => {
    sent.push(ids);
    sentBackground.push(background);
  }, clock.schedule);
  return { attendance, sent, sentBackground, clock };
}

describe("terminal attendance", () => {
  it("reports the sessions on screen", async () => {
    const { attendance, sent, clock } = harness();
    attendance.report("term-1", true);
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([["term-1"]]);
  });

  it("sends one list per turn, not one per change", async () => {
    // A tab switch is two reports. Pushing each would tell the backend, for an
    // instant, that no session is visible or that two are — and it acts on it.
    const { attendance, sent, clock } = harness();
    attendance.report("term-1", true);
    attendance.report("term-1", false);
    attendance.report("term-2", true);
    expect(clock.depth).toBe(1);
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([["term-2"]]);
  });

  it("keeps both halves of a split visible", async () => {
    const { attendance, sent, clock } = harness();
    attendance.report("term-1", true);
    attendance.report("term-2", true);
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([["term-1", "term-2"]]);
  });

  it("does not repeat a list that has not changed", async () => {
    const { attendance, sent, clock } = harness();
    attendance.report("term-1", true);
    clock.run();
    await Promise.resolve();
    attendance.report("term-1", true);
    clock.run();
    await Promise.resolve();
    await attendance.flush();
    expect(sent).toEqual([["term-1"]]);
  });

  it("retries after a failed push rather than assuming it landed", async () => {
    const attempts: string[][] = [];
    let fail = true;
    const clock = manual();
    const attendance = createAttendance(async (ids) => {
      attempts.push(ids);
      if (fail) throw new Error("ipc down");
    }, clock.schedule);
    attendance.report("term-1", true);
    clock.run();
    await Promise.resolve();
    await Promise.resolve();
    expect(attempts).toEqual([["term-1"]]);
    fail = false;
    await attendance.flush();
    expect(attempts).toEqual([["term-1"], ["term-1"]]);
  });

  it("forgetting a closed tab withdraws it", async () => {
    const { attendance, sent, clock } = harness();
    attendance.report("term-1", true);
    clock.run();
    await Promise.resolve();
    attendance.forget("term-1");
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([["term-1"], []]);
  });

  it("forgetting a session it never knew changes nothing", async () => {
    const { attendance, sent, clock } = harness();
    attendance.forget("term-9");
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([]);
  });

  it("ignores a session with no backend id yet", async () => {
    // A tab reports before its PTY has been spawned. An empty id would make
    // the list wrong for every session, because an empty string matches none.
    const { attendance, sent, clock } = harness();
    attendance.report("", true);
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([]);
  });

  it("never sends more than the backend accepts", async () => {
    const { attendance, sent, clock } = harness();
    for (let index = 0; index < MAX_VISIBLE_SESSIONS * 4; index += 1) {
      attendance.report(`term-${index}`, true);
    }
    clock.run();
    await Promise.resolve();
    expect(sent[0]).toHaveLength(MAX_VISIBLE_SESSIONS);
  });
});

describe("terminal attendance, off-screen sessions", () => {
  // The host batches a hidden session's output harder than a visible one's,
  // so it has to be told which sessions are hidden. A session never reported
  // is not hidden: it is simply unknown, and stays at full rate.
  it("names a session reported off screen, and only that one", async () => {
    const { attendance, sent, sentBackground, clock } = harness();
    attendance.report("shown", true);
    attendance.report("hidden", false);
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([["shown"]]);
    expect(sentBackground).toEqual([["hidden"]]);
    expect(attendance.background()).toEqual(["hidden"]);
  });

  it("moves a session out of the background list when it comes back on screen", async () => {
    const { attendance, sent, sentBackground, clock } = harness();
    attendance.report("tab", false);
    clock.run();
    await Promise.resolve();
    attendance.report("tab", true);
    clock.run();
    await Promise.resolve();
    expect(sent).toEqual([[], ["tab"]]);
    expect(sentBackground).toEqual([["tab"], []]);
  });

  it("sends again when only the background list changed", async () => {
    // The visible list is identical in both pushes; skipping the second would
    // leave the host treating a tab that just went off screen as watched.
    const { attendance, sentBackground, clock } = harness();
    attendance.report("a", true);
    attendance.report("b", true);
    clock.run();
    await Promise.resolve();
    attendance.report("b", false);
    clock.run();
    await Promise.resolve();
    expect(sentBackground).toEqual([[], ["b"]]);
  });

  it("forgets a closed session from the background list", async () => {
    const { attendance, sentBackground, clock } = harness();
    attendance.report("gone", false);
    clock.run();
    await Promise.resolve();
    attendance.forget("gone");
    clock.run();
    await Promise.resolve();
    expect(sentBackground.at(-1)).toEqual([]);
  });

  it("never sends more background sessions than the host accepts", async () => {
    const { attendance, sentBackground, clock } = harness();
    for (let index = 0; index < MAX_BACKGROUND_SESSIONS + 20; index += 1) attendance.report(`term-${index}`, false);
    clock.run();
    await Promise.resolve();
    expect(sentBackground[0]).toHaveLength(MAX_BACKGROUND_SESSIONS);
  });
});
