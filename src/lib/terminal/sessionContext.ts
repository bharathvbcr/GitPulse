// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a live terminal is doing, as `cmd_terminal_context` reports it, and
 * the two decisions made from it: where a tab opened beside it starts, and
 * whether ending it (a close or a restart) needs a question first.
 *
 * Every field can be unknown, because the OS can decline to describe a
 * process, and the read itself can time out or fail. The two decisions treat
 * unknown differently, on purpose. A new tab with no known directory starts at
 * the root because that is the default, not because the old shell was there.
 * A close that cannot tell whether something is running ASKS: an unknown is
 * never read as idle, because a needless question costs one click and the
 * opposite guess costs a killed job nobody was warned about.
 */

import type { TerminalContext } from "./runResult";
import { TerminalTimeoutError } from "./inputQueue";
import { relativeStartDir } from "./tabs";
export type { TerminalContext };

/**
 * One attempt to learn what a session is running. Three outcomes, kept apart
 * by type so that a caller cannot collapse "could not tell" into "nothing":
 *
 * - `known`: the host answered; fields of the context may still be unreadable.
 * - `none`: there is no process to interrupt, established by the tab's own
 *   lifecycle (it ended, or never started one), not by a failed read.
 * - `unknown`: the read timed out, failed or was malformed, or the session is
 *   in a state the tab cannot vouch for.
 */
export type ContextRead =
  | { readonly kind: "known"; readonly context: TerminalContext }
  | { readonly kind: "none" }
  | { readonly kind: "unknown"; readonly why?: UnknownWhy };

/**
 * Why nothing is known, when the tab can say. It changes the words of the
 * question, never whether it is asked.
 *
 * - `starting`: the process is still being started.
 * - `timed_out`: the host did not answer within the read's deadline.
 * - `not_connected`: the tab has no view of its session to ask.
 */
export type UnknownWhy = "starting" | "timed_out" | "not_connected";

const NO_PROCESS: ContextRead = Object.freeze({ kind: "none" });
export const CONTEXT_UNKNOWN: ContextRead = Object.freeze({ kind: "unknown" });
export const CONTEXT_STARTING: ContextRead = Object.freeze({ kind: "unknown", why: "starting" });
export const CONTEXT_TIMED_OUT: ContextRead = Object.freeze({ kind: "unknown", why: "timed_out" });
export const CONTEXT_NOT_CONNECTED: ContextRead = Object.freeze({ kind: "unknown", why: "not_connected" });

/** What the tab itself knows about its session, independent of any read. */
export interface SessionVantage {
  /** The host's id for the live session, or empty when the tab holds none. */
  sessionId: string;
  /** The tab is still the owner of that session (not disposed, not superseded). */
  current: boolean;
  /** A spawn is in flight: a process may exist that the tab has no id for yet. */
  spawning: boolean;
  /** The host reported the process gone. */
  exited: boolean;
  /** The tab's lifecycle still holds a process, even one that was never shown here. */
  holding: boolean;
}

/**
 * Reads what a session is running, failing toward "unknown".
 *
 * `read` carries its own deadline (the caller wraps the IPC in
 * `terminalDeadline`); a rejection, a timeout and a malformed answer all land
 * on `unknown`. `none` is returned only on the tab's own evidence that no
 * process exists: the host reported the exit, or no spawn was ever started.
 * A process still held is never `none`: a start that answered too late and
 * could not be closed leaves one that the tab has no session id for.
 */
export async function readSessionContext(
  vantage: SessionVantage,
  read: (sessionId: string) => Promise<unknown>,
): Promise<ContextRead> {
  if (vantage.exited && !vantage.holding) return NO_PROCESS;
  if (!vantage.sessionId && vantage.spawning) return CONTEXT_STARTING;
  if (!vantage.sessionId) return vantage.holding ? CONTEXT_UNKNOWN : NO_PROCESS;
  if (!vantage.current || vantage.exited) return CONTEXT_UNKNOWN;
  try {
    return contextReadOf(await read(vantage.sessionId));
  } catch (error) {
    return error instanceof TerminalTimeoutError ? CONTEXT_TIMED_OUT : CONTEXT_UNKNOWN;
  }
}

/** A payload the host sent, as a read: `known` when it parses, else `unknown`. */
export function contextReadOf(raw: unknown): ContextRead {
  const context = parseTerminalContext(raw);
  return context ? { kind: "known", context } : CONTEXT_UNKNOWN;
}

/**
 * Whether the host positively reported an idle shell: nothing in the
 * foreground and no job left under it. Either field unreadable is not idle.
 */
export function isProvablyIdle(context: TerminalContext): boolean {
  return context.busy === false && context.jobs === false;
}

/**
 * Whether a session's own program is a shell, by its file name. A program that
 * is the terminal's process reads as an idle shell to `isProvablyIdle`, and a
 * tab that took a session over has only the program's path to tell them apart.
 * A name this does not know is not a shell: the session is then kept running.
 */
export function isShellProgram(path: string): boolean {
  const name = path.split(/[\\/]/).pop()?.toLowerCase().replace(/\.exe$/, "") ?? "";
  return /^(?:sh|bash|zsh|fish|dash|ksh|mksh|csh|tcsh|nu|elvish|xonsh|pwsh|powershell|cmd)$/.test(name);
}

/**
 * The read of a session whose own process is `program`, which is not a shell.
 * The host sees nothing under it and reports it as idle, but the program is
 * what is running: it counts as busy. Everything else in the read is kept.
 */
export function busyWithOwnProgram(read: ContextRead, program: string): ContextRead {
  if (read.kind !== "known" || read.context.busy === true) return read;
  const process = read.context.process ?? (program.split(/[\\/]/).pop() || null);
  return { kind: "known", context: { ...read.context, process, busy: true } };
}

const MAX_FIELD = 4096;

function optionalString(value: unknown): string | null | undefined {
  if (value === null || value === undefined) return null;
  if (typeof value !== "string" || value.length > MAX_FIELD || value.includes("\0")) return undefined;
  return value;
}

/**
 * The foreground program's name for the local-launcher check: the backend's
 * classified `agent` (`null`: not an agent, or not classified). The app
 * always sends the field, `null` included, so the process-name fallback is
 * only for a payload without it (test fixtures, a frontend talking to an app
 * that predates it). A terminal host older than the app leaves `agent` unset,
 * which reaches here as `null`: such a tab asks until its host restarts.
 */
export function foregroundName(context: TerminalContext | null): string | null {
  if (!context) return null;
  return context.agent !== undefined ? context.agent : context.process;
}

/** Validates the payload at the boundary. A malformed answer is no answer. */
export function parseTerminalContext(raw: unknown): TerminalContext | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  const process = optionalString(record.process);
  const cwd = optionalString(record.cwd);
  const repoDir = optionalString(record.repo_dir);
  const busy = record.busy === null || record.busy === undefined ? null : record.busy;
  if (process === undefined || cwd === undefined || repoDir === undefined) return null;
  if (busy !== null && typeof busy !== "boolean") return null;
  const jobs = record.jobs === null || record.jobs === undefined ? null : record.jobs;
  if (jobs !== null && typeof jobs !== "boolean") return null;
  // Kept when sent, `null` included: `null` is the backend's answer, and only
  // a payload without the field falls back to the process name (see
  // `foregroundName`).
  const agent = "agent" in record ? optionalString(record.agent) : null;
  if (agent === undefined) return null;
  return { process, busy, ...(jobs === null ? {} : { jobs }), ...("agent" in record ? { agent } : {}), cwd, repo_dir: repoDir };
}

/**
 * The repository-relative directory a tab opened beside this one should
 * start in, or null for the root. A path that climbs or is absolute is not
 * one the backend would accept, so it is not offered. An unknown read offers
 * none either: here unknown means "the default", the root, which is safe in a
 * way that unknown-means-idle is not for a close.
 */
export function startDirFrom(read: ContextRead): string | null {
  return read.kind === "known" ? relativeStartDir(read.context.repo_dir) : null;
}

/** What the panel knows about a tab whose process *is* an agent CLI. */
export interface AgentTab {
  /** The CLI's name as the tab strip shows it ("Claude"). */
  name: string;
  /** The tab's own lifecycle says the process is starting or running. */
  running: boolean;
  /** The process is a task attempt's, which a close ends for good. */
  taskAttempt: boolean;
}

/** What is about to end the session: its tab closing, or a new process replacing it. */
export type SessionEnding = "close" | "restart";

const ENDING_WORDS: Record<SessionEnding, { title: string; doing: string; anyway: string }> = {
  close: { title: "Close", doing: "Closing it", anyway: "Close it anyway?" },
  restart: { title: "Restart", doing: "Restarting it", anyway: "Restart it anyway?" },
};

/**
 * The question to ask before closing or restarting, or null when it needs none.
 *
 * Two ways to have something worth asking about. A shell with a job in the
 * foreground reports `busy`. An agent tab never does: its PTY's child *is*
 * the agent, so the foreground leader is the root process and `busy` reads
 * false — which is how closing a working Claude Code tab, or a task
 * attempt's, used to kill it without a word. So a running agent tab asks on
 * the strength of the panel's own lifecycle, even when the OS could not
 * describe the process at all.
 *
 * Fails closed. Null means the tab is positively known to hold nothing worth
 * stopping: no process (`none`), or a host-reported idle shell. A read that
 * failed, timed out or came back with the foreground or the job list
 * unreadable asks, and says it could not tell rather than naming a cause.
 */
export function closeQuestion(
  read: ContextRead,
  tabLabel: string,
  agent: AgentTab | null = null,
  ending: SessionEnding = "close",
): { title: string; message: string } | null {
  const { doing, anyway, ...words } = ENDING_WORDS[ending];
  const title = `${words.title} ${tabLabel}?`;
  if (agent?.running) {
    return {
      title,
      // A task attempt is reconnected, never restarted, so only a close asks about one.
      message: agent.taskAttempt
        ? `${agent.name} is still working on this task. Closing the tab stops it and ends this run; it cannot be restarted, only resumed as a new conversation.`
        : `${agent.name} is still running in this tab. ${doing} stops the agent.`,
    };
  }
  if (read.kind === "none") return null;
  const couldNotTell = `Waylode couldn't tell whether something is still running in this terminal. ${anyway}`;
  if (read.kind === "unknown") {
    switch (read.why) {
      case "starting":
        return { title, message: `This terminal is still starting, so Waylode can't tell yet what runs in it. ${doing} stops whatever has started.` };
      case "timed_out":
        return { title, message: `The terminal didn't answer in time, so Waylode can't tell whether something is still running in it. ${anyway}` };
      case "not_connected":
        return { title, message: `This tab isn't connected to its terminal, so Waylode can't tell whether something is still running in it. ${anyway}` };
      default:
        return { title, message: couldNotTell };
    }
  }
  const { context } = read;
  if (context.busy === true) {
    const program = context.process?.trim() || "A program";
    return {
      title,
      message: `${program} is still running in this terminal. ${doing} stops ${context.process ? "it" : "that program"}.`,
    };
  }
  // Nothing in the foreground, but a background or stopped job is still the
  // user's work, and ending the shell kills it as surely as it kills the foreground.
  if (context.jobs === true) {
    return { title, message: `A background or stopped job is still running in this terminal. ${doing} stops that job.` };
  }
  return isProvablyIdle(context) ? null : { title, message: couldNotTell };
}
