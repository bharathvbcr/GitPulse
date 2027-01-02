// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  diagnostics,
  formatDiagnosticFailure,
  redactDiagnosticText,
  type DiagnosticsStore,
} from "./diagnostics";
import type { PersistedLog } from "./types";
import { formatError, INTERNAL_ERROR_COPY, isProgrammingError, markProgrammingErrorRecorded } from "../ui/formatError";

/**
 * One seam between panel-level caught errors and the persistent diagnostics
 * ring: every panel catch formats once through the shared safe formatter, feeds the ring
 * tagged with its panel source, and hands back the exact banner text the
 * panel was already showing — so the UI contract is unchanged and the log
 * side-effect is purely additive.
 */

/** Panels that report caught errors through this seam. */
export type PanelSource =
  | "blame"
  | "code-map"
  | "reflog"
  | "stack"
  | "worktrees"
  | "coverage"
  | "storage"
  | "pulse"
  | "github"
  | "firebase"
  | "health"
  | "hygiene"
  | "branch-cleanup"
  | "clone"
  | "rebase"
  | "remotes"
  | "submodules"
  | "stash-backups"
  | "config"
  | "exclude"
  | "sparse-checkout"
  | "lfs"
  | "lfs-locks"
  | "conflict"
  | "suspects"
  | "fleet"
  | "commit";

export interface ReporterOptions {
  /** Defaults to "warning": a failed panel load is degraded, not fatal. */
  severity?: "error" | "warning";
}

/** Formats and redacts an arbitrary failure before it reaches component state. */
export { formatDiagnosticFailure };

/**
 * The text a screen shows for a failure that `formatDiagnosticFailure` would
 * otherwise render raw. A runtime fault in this page (TypeError and the like)
 * becomes `INTERNAL_ERROR_COPY`, with the raw fault recorded in Diagnostics
 * under `source`; anything else keeps the redacted text. Use this, not
 * `formatDiagnosticFailure`, wherever the string is shown rather than logged.
 */
export function formatDisplayFailure(err: unknown, source: string): string {
  return isProgrammingError(err) ? formatError(err, source) : formatDiagnosticFailure(err);
}

/**
 * Builds a reporter against an injected sink (unit-testable, mirroring
 * `installGlobalDiagnostics`). The returned reporter records `err` and
 * RETURNS the human-readable banner text.
 */
export function createReporter(
  sink: Pick<DiagnosticsStore, "error" | "warn">,
): (source: PanelSource, err: unknown, opts?: ReporterOptions) => string {
  return (source, err, opts = {}) => {
    // One safe formatter owns hostile thrown values and credential redaction.
    // It renders the fault's own text (raw): this string is for the log.
    const message = formatDiagnosticFailure(err);
    if ((opts.severity ?? "warning") === "error") sink.error(source, message);
    else sink.warn(source, message);
    // The log keeps the raw text; the banner does not show a runtime fault in
    // this page (a TypeError and the like) verbatim, since it names our code,
    // not the repository, and the reader can do nothing with it.
    if (!isProgrammingError(err)) return message;
    // The fault is in the log now; a `formatError(err)` beside this call must
    // not add a second entry for it.
    markProgrammingErrorRecorded(err);
    return INTERNAL_ERROR_COPY;
  };
}

/** App-wide reporter bound to the diagnostics singleton. */
export const reportPanelError = createReporter(diagnostics);

/**
 * Appends the backend log tail to a copied diagnostics report. Empty tails
 * (command missing, IPC failure) leave the report byte-identical.
 */
export function withBackendLogSection(report: string, lines: readonly string[]): string {
  if (lines.length === 0) return report;
  return [
    report,
    "",
    `Backend log (last ${lines.length})`,
    ...lines.map((line) => `  ${redactDiagnosticText(line)}`),
  ].join("\n");
}

/**
 * Appends the backend's durable log — the half that survives the process that
 * wrote it, and therefore the only half that can still describe a crash after
 * the relaunch.
 *
 * Unlike {@link withBackendLogSection} this always writes a section. An
 * omitted one would be read as "the backend had nothing to say", which is the
 * same shape as "the backend could not be asked" and as "this build keeps no
 * durable log" — three different facts, only one of them reassuring.
 */
export function withPersistedLogSection(report: string, log: PersistedLog): string {
  const header = log.path
    ? `Durable backend log (${log.lines.length} line(s) from ${redactDiagnosticText(log.path)})`
    : "Durable backend log — unavailable";
  const note = log.degraded
    ? [`  ! incomplete: ${redactDiagnosticText(log.degraded)}`]
    : [];
  return [
    report,
    "",
    header,
    ...note,
    ...log.lines.map((line) => `  ${redactDiagnosticText(line)}`),
  ].join("\n");
}
