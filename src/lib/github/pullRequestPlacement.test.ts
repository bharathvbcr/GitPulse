// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  closePinnedPullRequest,
  NOTHING_OPEN,
  pullRequestActed,
  revealPullRequest,
  settleWithList,
  togglePullRequestRow,
} from "./pullRequestPlacement";

const ask = (number: number, tab: "overview" | "conversation" | "files" = "overview") => ({ number, tab });

describe("where an open pull request is shown", () => {
  it("opens a listed number under its row, on the tab that was asked for", () => {
    const at = revealPullRequest(NOTHING_OPEN, ask(4, "files"), true);
    expect(at.row).toEqual({ number: 4, tab: "files", requested: true });
    expect(at.pin).toBeNull();
  });

  it("pins a number the list does not hold, and leaves an open row alone", () => {
    const at = revealPullRequest(togglePullRequestRow(NOTHING_OPEN, 4), ask(90), false);
    expect(at.row?.number).toBe(4);
    expect(at.pin?.number).toBe(90);
  });

  it("never shows one number twice", () => {
    const pinned = revealPullRequest(NOTHING_OPEN, ask(4), false);
    // The list has arrived with #4 in it: another link keeps the pin.
    const again = revealPullRequest(pinned, ask(4, "conversation"), true);
    expect(again.row).toBeNull();
    expect(again.pin?.tab).toBe("conversation");
    // Its row takes it over.
    const opened = togglePullRequestRow(again, 4);
    expect(opened.row?.number).toBe(4);
    expect(opened.pin).toBeNull();
    // And a row whose list was lost gives it to the pin.
    const lost = revealPullRequest(opened, ask(4), false);
    expect(lost.row).toBeNull();
    expect(lost.pin?.number).toBe(4);
  });

  it("toggles a row, one at a time", () => {
    const four = togglePullRequestRow(NOTHING_OPEN, 4);
    expect(togglePullRequestRow(four, 5).row?.number).toBe(5);
    expect(togglePullRequestRow(four, 4)).toEqual(NOTHING_OPEN);
  });

  it("closes a row that left the list, but pins one a link asked for", () => {
    const listed = [{ number: 5 }];
    expect(settleWithList(togglePullRequestRow(NOTHING_OPEN, 4), listed)).toEqual(NOTHING_OPEN);
    const asked = settleWithList(revealPullRequest(NOTHING_OPEN, ask(4, "files"), true), listed);
    expect(asked.row).toBeNull();
    expect(asked.pin).toEqual({ number: 4, tab: "files", requested: true });
  });

  it("lets a merged pull request go, however it was opened", () => {
    const asked = revealPullRequest(NOTHING_OPEN, ask(4), true);
    expect(settleWithList(pullRequestActed(asked, 4), [])).toEqual(NOTHING_OPEN);
    expect(pullRequestActed(asked, 5)).toBe(asked);
  });

  it("returns the same placement when nothing changes, so an effect can write it back", () => {
    const at = togglePullRequestRow(NOTHING_OPEN, 4);
    expect(settleWithList(at, [{ number: 4 }])).toBe(at);
    expect(closePinnedPullRequest(at)).toBe(at);
    expect(closePinnedPullRequest(revealPullRequest(at, ask(9), false)).pin).toBeNull();
  });
});
