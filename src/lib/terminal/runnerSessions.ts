// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which terminal sessions belong to a remote runner.
 *
 * A runner's tab must never start a local process: the only start a terminal
 * view can make is a local spawn, which would run a local agent under the
 * runner's title. The tab a runner is handed to carries the hand-over
 * (`attachSpawned`), but a tab brought back after a reload, or opened again
 * from Sessions, carries only the session id. So the ids are kept here, on
 * disk, where those routes can ask.
 */

const STORAGE_KEY = "gitpulse.terminal.runnerSessions";
/** Far more than one page holds open; the oldest are forgotten first. */
const MAX_REMEMBERED = 256;

/** Kept for this page even when storage cannot be read or written. */
const known = new Set<string>();

function stored(): string[] {
  try {
    const parsed: unknown = JSON.parse(globalThis.localStorage?.getItem(STORAGE_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === "string") : [];
  } catch {
    return [];
  }
}

export function rememberRunnerSession(sessionId: string): void {
  if (!sessionId) return;
  known.add(sessionId);
  try {
    const next = [...stored().filter((id) => id !== sessionId), sessionId].slice(-MAX_REMEMBERED);
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    // A full or blocked store leaves the in-page record, which covers every route but a reload.
  }
}

export function isRunnerSession(sessionId: string | null | undefined): boolean {
  return Boolean(sessionId) && (known.has(sessionId!) || stored().includes(sessionId!));
}
