// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";

/**
 * A one-shot "open this file *here*" request, handed from whoever names a
 * location to whichever viewer ends up showing that file.
 *
 * Terminal output is full of `src/lib/a.ts:12:5`, and selecting the file is
 * only half of following that reference. The line cannot travel on the
 * repository session, though: that is persisted state describing which file is
 * open, and "scroll to line 12" is a navigation intent that must not survive a
 * restart and must not replay when the file is reopened for another reason.
 *
 * So it travels here instead, following the same shape as
 * `terminal/consoleLaunches.ts` — a bounded pending slot with an explicit
 * `consume`, rather than a flag someone has to remember to clear.
 *
 * Three rules keep a stale request from acting on the wrong thing:
 *  - `consume` only yields a request that names the file asking for it, so a
 *    viewer showing something else cannot swallow it.
 *  - A newer request replaces an older one; there is never a queue to drain.
 *  - A request nobody collected expires, because the alternative is one
 *    firing much later when the same file is opened for an unrelated reason.
 */
export interface RevealRequest {
  /** Repository-relative POSIX path, exactly as the viewer knows the file. */
  path: string;
  /** 1-based line to reveal. */
  line: number;
  /** 1-based column, carried for display; viewers may ignore it. */
  column: number | null;
  /** When the request was made, for expiry. */
  at: number;
  /**
   * Which viewer the request is for. `null` is the Code page, where every
   * caller that selects a file through `repoStore` means it to land. A pane
   * that holds a file of its own (a terminal file pane) names itself, so a
   * request for the Code page cannot move that pane, nor the pane's own
   * go-to-line move the Code page, when both show a file of the same path.
   */
  scope: string | null;
}

/** Longest path this will carry, matching the linkifier's own path bound. */
export const MAX_REVEAL_PATH = 1024;

/**
 * Largest line number worth honouring. Well past any file a viewer will
 * render, and small enough that a parsed run of digits cannot arrive as
 * something absurd; viewers clamp to the real line count regardless.
 */
export const MAX_REVEAL_LINE = 10_000_000;

/**
 * How long a request stays collectable. Long enough to survive the file read
 * and the view switch that follow the click, short enough that it cannot be
 * mistaken for a request made by the next thing the user does.
 */
export const REVEAL_TTL_MS = 30_000;

const pending = writable<RevealRequest | null>(null);

/** Subscribe-only view, for anything that wants to observe without consuming. */
export const revealRequest = { subscribe: pending.subscribe };

/**
 * Records where to land in `path`. Returns false when the request is not
 * usable, rather than throwing: the caller is a click handler on untrusted
 * terminal text, and an unusable reference should open the file plainly, not
 * raise.
 */
export function requestReveal(
  path: string,
  line: number | null,
  column: number | null = null,
  now: number = Date.now(),
  scope: string | null = null,
): boolean {
  if (!path || path.length > MAX_REVEAL_PATH) return false;
  if (line === null) return false;
  if (!Number.isInteger(line) || line < 1 || line > MAX_REVEAL_LINE) return false;
  const usableColumn =
    column !== null && Number.isInteger(column) && column >= 1 ? column : null;
  pending.set({ path, line, column: usableColumn, at: now, scope });
  return true;
}

/** True when `request` names `path` in the viewer `scope` identifies. Expiry is `consumeReveal`'s to judge. */
export function revealIsFor(
  request: RevealRequest | null | undefined,
  path: string,
  scope: string | null = null,
): request is RevealRequest {
  return Boolean(request) && request!.path === path && (request!.scope ?? null) === scope;
}

/**
 * Takes the pending request if it names `path` in this viewer's `scope` and has not expired.
 *
 * Clearing on expiry as well as on collection matters: a request left in the
 * slot would otherwise be handed to the next viewer of that file, whenever
 * that happened to be.
 */
export function consumeReveal(
  path: string,
  now: number = Date.now(),
  scope: string | null = null,
): RevealRequest | null {
  const current = get(pending);
  if (!current) return null;
  if (now - current.at > REVEAL_TTL_MS) {
    pending.set(null);
    return null;
  }
  if (!revealIsFor(current, path, scope)) return null;
  pending.set(null);
  return current;
}

/**
 * The 1-based line a go-to-line field asks for in a file of `lineCount` lines,
 * or null when it names none.
 *
 * `value` is whatever the field bound: a `type="number"` input gives a number,
 * or null once it is cleared, never text, so this takes both shapes rather
 * than assuming a string. Only a whole number of 1 or more counts; anything
 * else is refused, not rounded. A line past the end lands on the last line,
 * the same as a reveal request.
 */
export function goToLineTarget(value: unknown, lineCount: number): number | null {
  if (lineCount < 1) return null;
  let line: number;
  if (typeof value === "number") {
    line = value;
  } else if (typeof value === "string") {
    const text = value.trim();
    if (!/^\d+$/.test(text)) return null;
    line = Number(text);
  } else {
    return null;
  }
  if (!Number.isInteger(line) || line < 1) return null;
  return Math.min(line, lineCount);
}

/**
 * Parses a go-to-line input string or number, allowing optional `:line` and
 * `:line:col` (or `line:col`) notation, and distinguishes an empty field from
 * an invalid one. Columns are 1-based; a zero column is rejected as invalid.
 */
export function parseGoToLineInput(
  raw: unknown,
  lineCount: number,
): { target: number | null; column: number | null; empty: boolean; invalid: boolean } {
  if (raw === null || raw === undefined) {
    return { target: null, column: null, empty: true, invalid: false };
  }
  if (typeof raw === "number") {
    const target = goToLineTarget(raw, lineCount);
    return { target, column: null, empty: false, invalid: target === null };
  }
  if (typeof raw !== "string") {
    return { target: null, column: null, empty: false, invalid: true };
  }
  const trimmed = raw.trim();
  if (trimmed === "" || trimmed === ":") {
    return { target: null, column: null, empty: true, invalid: false };
  }
  const match = /^(?::)?(\d+)(?::(\d+))?$/.exec(trimmed);
  if (!match) {
    return { target: null, column: null, empty: false, invalid: true };
  }
  const target = goToLineTarget(match[1], lineCount);
  if (target === null) {
    return { target: null, column: null, empty: false, invalid: true };
  }
  let column: number | null = null;
  if (match[2] !== undefined) {
    const parsedCol = Number(match[2]);
    if (!Number.isInteger(parsedCol) || parsedCol < 1 || parsedCol > MAX_REVEAL_LINE) {
      return { target: null, column: null, empty: false, invalid: true };
    }
    column = parsedCol;
  }
  return { target, column, empty: false, invalid: false };
}

/**
 * Recognizes `:42` or `:42:10` entered into Find as a line/column jump shorthand
 * when regex mode is off and the file does not already contain matching literal text.
 */
export function parseColonLineJump(
  query: string,
  lineCount: number,
  options: { regex?: boolean; hasMatches?: boolean } = {},
): { line: number; column: number | null } | null {
  if (options.regex || options.hasMatches) return null;
  const trimmed = query.trim();
  if (!trimmed.startsWith(":")) return null;
  const parsed = parseGoToLineInput(trimmed, lineCount);
  if (parsed.target === null) return null;
  return { line: parsed.target, column: parsed.column };
}


/** Drops any pending request. For teardown and tests. */
export function clearReveal(): void {
  pending.set(null);
}

/**
 * A request to show a path in the file tree: expand down to it, then scroll it
 * into view. Separate from the line request above, which lands inside a
 * viewer; this one is for the tree, whichever trees are mounted (the Code
 * page's and the sidebar's).
 *
 * `nonce` is a sequence number. A tree acts on a nonce it has not seen, so
 * asking again for the path that was just revealed is a new request, which a
 * bare path (or a selection that did not change) could not express. `at` lets
 * a tree that mounts later ignore a request nobody was there to see.
 */
export interface TreeRevealRequest {
  path: string;
  nonce: number;
  at: number;
}

let treeNonce = 0;
const treePending = writable<TreeRevealRequest | null>(null);

/** Subscribe-only view, for the components that hand it to a tree. */
export const treeRevealRequest = { subscribe: treePending.subscribe };

/**
 * Asks the file trees to show `path`. Returns false for an unusable path, the
 * same bound `requestReveal` applies.
 */
export function requestTreeReveal(path: string, now: number = Date.now()): boolean {
  if (!path || path.length > MAX_REVEAL_PATH) return false;
  treeNonce += 1;
  treePending.set({ path, nonce: treeNonce, at: now });
  return true;
}

/** Drops the pending tree request. For tests. */
export function clearTreeReveal(): void {
  treePending.set(null);
}
