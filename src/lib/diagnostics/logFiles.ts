// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The durable log files on disk: where they are, how long they are kept, and
 * the frontend's route into them.
 *
 * Mirrors the payloads of the four `cmd_diagnostic_*` log-file commands in
 * src-tauri/src/logging/. Field names are the wire names (snake_case).
 *
 * The files are plain text, one entry per line, UTC timestamps, and a
 * `--- <binary> start ... ---` marker per process, so a person, a maintainer
 * or an agent can read them without Waylode running. docs/LOGS.md is the
 * reader's guide.
 */
import { invoke } from "../ipc/invoke";

/** Days a rotated log file is kept before the prune removes it. */
export const LOG_RETENTION_DAYS = 7;

/** One file in the log directory. */
export interface LogFileInfo {
  /** File name only, e.g. `waylode.log` or `waylode.2026-11-27T235959Z.log`. */
  name: string;
  /** Absolute path. */
  path: string;
  bytes: number;
  /** Last modification, ISO-8601 UTC. */
  modified_utc: string;
  /** The file a running process appends to, as opposed to a rotated archive. */
  live: boolean;
}

/** What the most recent prune did. */
export interface LogPruneSummary {
  /** When it ran, ISO-8601 UTC. */
  at_utc: string;
  removed_files: number;
  removed_bytes: number;
  /** Files the prune could not remove, and why. Empty when it removed all it meant to. */
  errors: string[];
}

/** The log directory's own account of itself. */
export interface LogFilesReport {
  /** Absolute log directory, or "" when this process keeps no durable log. */
  dir: string;
  /** `dir` with the home directory written as `~`, for text that may be shared. */
  dir_display: string;
  /** The user's home directory, or "" when unknown; used to scrub shared text. */
  home_dir: string;
  retention_days: number;
  /** Size cap across the directory; the prune removes the oldest archives past it. */
  max_total_bytes: number;
  total_bytes: number;
  /** Newest first. */
  files: LogFileInfo[];
  /** Modification time of the oldest file still kept, ISO-8601 UTC. */
  oldest_retained_utc: string | null;
  /**
   * The size cap removed a file younger than `retention_days`, so the record
   * covers less than the full retention window. A report must say so.
   */
  capped_short: boolean;
  /** Debug-level lines from Waylode's own code are being recorded right now. */
  detailed: boolean;
  last_prune: LogPruneSummary | null;
  /** Why this report is incomplete, when it is. */
  degraded: string | null;
}

export type ForwardLevel = "error" | "warn" | "info";

/** One frontend diagnostic, sent to the durable log. */
export interface FrontendLogEntry {
  level: ForwardLevel;
  /** Short origin, e.g. `uncaught`, `rejection`, `ipc`, `ui`. Written as the target `frontend:<source>`. */
  source: string;
  message: string;
  /** When it happened in the frontend, epoch milliseconds. */
  at_ms: number;
}

/** What the backend did with a forwarded batch. */
export interface ForwardOutcome {
  accepted: number;
  /** Dropped by the backend's per-call cap or rate limit. */
  dropped: number;
}

/** Most entries one forward call may carry; the backend drops the rest. */
export const MAX_FORWARD_BATCH = 50;

/*
 * These go through the one IPC entry point like every other command. Its
 * wrapper notes each settled command for stall attribution and reads the
 * error payload; it records nothing as a diagnostic, so a failed forward
 * cannot loop. The forwarder itself swallows and counts its own failures
 * (forward.ts).
 */

export function readLogFiles(): Promise<LogFilesReport> {
  return invoke<LogFilesReport>("cmd_diagnostic_log_files");
}

export function forwardFrontendLogs(entries: FrontendLogEntry[]): Promise<ForwardOutcome> {
  return invoke<ForwardOutcome>("cmd_diagnostic_log_forward", {
    entries: entries.slice(0, MAX_FORWARD_BATCH),
  });
}

/** Turns debug-level logging on or off until the app restarts. Resolves to the new state. */
export function setDetailedLogging(enabled: boolean): Promise<boolean> {
  return invoke<boolean>("cmd_diagnostic_set_detailed", { enabled });
}

/** Opens the log directory in the platform file manager. */
export function revealLogFolder(): Promise<void> {
  return invoke<void>("cmd_diagnostic_reveal_logs");
}
