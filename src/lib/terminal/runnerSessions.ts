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
 * disk, where those routes can ask. A reload while a start is still running
 * leaves no reply to take the id from; the host's own row then says it.
 *
 * Which runner session a terminal showed is kept beside them, under its own
 * key, so an ended tab can reconnect it. The id list keeps its plain shape: a
 * build that knows only that list must still recognise every runner's tab.
 */

const STORAGE_KEY = "gitpulse.terminal.runnerSessions";
/** `[terminal id, runner session id]` pairs, oldest first. */
const OWNERS_KEY = "gitpulse.terminal.runnerSessionOwners";
/** Far more than one page holds open; the oldest are forgotten first. */
const MAX_REMEMBERED = 256;

/**
 * The program a runner's terminal is started as on Unix (`env … ssh …`,
 * `build_ssh_tab_command` in `runner/service.rs`). On Windows, `/usr/bin/env`
 * does not exist and `ssh.exe` is started directly. A local tab runs the user's
 * shell or an agent CLI.
 */
const RUNNER_TAB_PROGRAM = "/usr/bin/env";

function isRunnerTabProgram(shell: string): boolean {
  if (shell === RUNNER_TAB_PROGRAM) return true;
  const base = shell.replace(/\\/g, "/").split("/").pop()?.toLowerCase();
  return base === "ssh.exe";
}

/** Kept for this page even when storage cannot be read or written. */
const known = new Set<string>();
const owners = new Map<string, string>();

function stored(): string[] {
  try {
    const parsed: unknown = JSON.parse(globalThis.localStorage?.getItem(STORAGE_KEY) ?? "[]");
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === "string") : [];
  } catch {
    return [];
  }
}

function storedOwners(): [string, string][] {
  try {
    const parsed: unknown = JSON.parse(globalThis.localStorage?.getItem(OWNERS_KEY) ?? "[]");
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((pair): pair is [string, string] =>
      Array.isArray(pair) && pair.length === 2 && pair.every((id) => typeof id === "string" && id !== ""));
  } catch {
    return [];
  }
}

/** `runnerSessionId` is the runner session the terminal `sessionId` shows, when the caller knows it. */
export function rememberRunnerSession(sessionId: string, runnerSessionId?: string): void {
  if (!sessionId) return;
  known.add(sessionId);
  if (runnerSessionId) {
    owners.set(sessionId, runnerSessionId);
    try {
      const next = [...storedOwners().filter(([id]) => id !== sessionId), [sessionId, runnerSessionId]].slice(-MAX_REMEMBERED);
      globalThis.localStorage?.setItem(OWNERS_KEY, JSON.stringify(next));
    } catch {
      // As below: the in-page record covers every route but a reload.
    }
  }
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

/** The runner session the terminal `sessionId` showed, or null when that was never recorded. */
export function runnerSessionIdFor(sessionId: string | null | undefined): string | null {
  if (!sessionId) return null;
  return owners.get(sessionId) ?? storedOwners().find(([id]) => id === sessionId)?.[1] ?? null;
}

/**
 * Remembers which of the sessions the host lists are a runner's. A task attempt
 * and an agent's child are local whatever program they run.
 */
export function rememberListedRunnerSessions(
  rows: readonly { id: string; shell: string; run_id: string | null; parent_session_id?: string }[],
): void {
  for (const row of rows) {
    if (isRunnerTabProgram(row.shell) && !row.run_id && !row.parent_session_id) rememberRunnerSession(row.id);
  }
}
