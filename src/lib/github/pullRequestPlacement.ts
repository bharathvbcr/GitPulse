// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Where the Remote panel shows an open pull request: under its row, or in a
 * card pinned above the list for a number the list does not hold (merged,
 * closed, past the listing's cap, or the list not read yet or failed).
 *
 * One rule everywhere: a number is open in one place at most. Two details of
 * one pull request would share its review draft and could both merge it.
 */

import type { PullRequestTab } from "./pullRequestFocus";

export interface OpenDetail {
  readonly number: number;
  /** The tab it was opened on. */
  readonly tab: PullRequestTab;
  /** Set when a link elsewhere in the app asked for it, rather than its row. */
  readonly requested: boolean;
}

export interface PullRequestPlacement {
  readonly row: OpenDetail | null;
  readonly pin: OpenDetail | null;
}

export const NOTHING_OPEN: PullRequestPlacement = { row: null, pin: null };

/** `listed` is false while there is no list to be in. A pin that is up stays where it is. */
export function revealPullRequest(
  at: PullRequestPlacement,
  request: { readonly number: number; readonly tab: PullRequestTab },
  listed: boolean,
): PullRequestPlacement {
  const detail: OpenDetail = { number: request.number, tab: request.tab, requested: true };
  if (at.pin?.number === request.number) return { ...at, pin: detail };
  if (listed) return { ...at, row: detail };
  return { row: at.row?.number === request.number ? null : at.row, pin: detail };
}

/** The row's own control. Opening a row takes the number over from the pin. */
export function togglePullRequestRow(at: PullRequestPlacement, number: number): PullRequestPlacement {
  if (at.row?.number === number) return { ...at, row: null };
  return {
    row: { number, tab: "overview", requested: false },
    pin: at.pin?.number === number ? null : at.pin,
  };
}

export function closePinnedPullRequest(at: PullRequestPlacement): PullRequestPlacement {
  return at.pin ? { ...at, pin: null } : at;
}

/** An action on it went through (a merge): it may now leave the list for good. */
export function pullRequestActed(at: PullRequestPlacement, number: number): PullRequestPlacement {
  if (at.row?.number !== number || !at.row.requested) return at;
  return { ...at, row: { ...at.row, requested: false } };
}

/**
 * After a list was read. A row that left it closes its detail, except one a
 * link asked for: the list it was found in was an older read, and closing it
 * would answer the click with nothing. That one moves to the pin.
 */
export function settleWithList(
  at: PullRequestPlacement,
  listed: readonly { readonly number: number }[],
): PullRequestPlacement {
  const row = at.row;
  if (!row || listed.some((pr) => pr.number === row.number)) return at;
  return { row: null, pin: row.requested ? row : at.pin };
}
