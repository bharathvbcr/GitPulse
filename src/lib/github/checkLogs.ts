// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { CheckRunLogsReport } from "./types";

/** One error in a job log: a line of a step, or of the raw end of the log when `stepIndex` is -1. */
export interface LogError {
  readonly stepIndex: number;
  readonly lineIndex: number;
  readonly text: string;
}

/** Mirrors `is_error_signal_line` in src-tauri/src/github/pr_coordinator.rs. */
export function isLogErrorLine(line: string): boolean {
  const text = line.trim();
  return (
    text.startsWith("##[error]") ||
    (text.includes("Process completed with exit code ") && !text.includes("Process completed with exit code 0")) ||
    text.startsWith("Error: ") ||
    text.startsWith("error[E") ||
    text.startsWith("error:") ||
    text.startsWith("FAIL ") ||
    text.includes("panicked at ")
  );
}

/** The time GitHub puts before every line; the steps come without it, the raw end of the log with it. */
const TIMESTAMP = /^\d{4}-\d\d-\d\dT[\d:.]+Z /;

/**
 * The errors of a log that match `query`, in the order they were printed. The
 * raw end of the log is searched when no step holds one: the steps are read
 * from group markers, which a log need not have.
 */
export function collectLogErrors(report: CheckRunLogsReport | undefined, query: string): LogError[] {
  if (!report?.available) return [];
  const needle = query.trim().toLowerCase();
  const errorsIn = (lines: readonly string[], stepIndex: number): LogError[] =>
    lines.flatMap((line, lineIndex) => {
      const text = line.replace(TIMESTAMP, "");
      return isLogErrorLine(text) && text.toLowerCase().includes(needle) ? [{ stepIndex, lineIndex, text }] : [];
    });
  const inSteps = (report.steps ?? []).flatMap((step, index) => errorsIn(step.lines, index));
  return inSteps.length > 0 ? inSteps : errorsIn(report.log_tail.split("\n"), -1);
}

/** The position after moving `delta` from `current`, round the ends; -1 is "none yet". */
export function stepLogError(current: number, delta: 1 | -1, total: number): number {
  if (total === 0) return -1;
  if (current < 0) return delta > 0 ? 0 : total - 1;
  return (current + delta + total) % total;
}
