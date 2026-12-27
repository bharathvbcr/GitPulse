// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Runs the Rust language guards over editor text once typing pauses.
 *
 * A report's offsets belong to the exact text it was made from, so the report
 * carries that text: a mark or a fix is only used while the editor still holds it.
 */

import { debounce } from "../../async/debounce";
import { invoke } from "../../ipc/invoke";
import type { TextEdit } from "../editing/textEdit";
import type { GuardFinding, GuardReport } from "./types";

export const GUARD_DELAY_MS = 350;
/** Rust refuses more than this; not sending it saves copying the file for nothing. */
export const MAX_GUARD_BYTES = 1024 * 1024;

/** The files Rust has rules for, so other files cost no call. Mirrors `lang_for` in guards.rs. */
const GUARDED_EXTENSIONS = new Set(
  "go py pyi pyw js mjs cjs ts mts cts c h cc cpp cxx hpp hxx sh bash zsh yaml yml mk json".split(" "),
);
const GUARDED_NAMES = new Set(["makefile", "gnumakefile"]);

export function hasLanguageGuards(path: string): boolean {
  const name = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  const dot = name.lastIndexOf(".");
  return GUARDED_NAMES.has(name) || (dot >= 0 && GUARDED_EXTENSIONS.has(name.slice(dot + 1)));
}

export interface CheckedText extends GuardReport {
  path: string;
  text: string;
  /** Set when the check itself failed, which must not look like a clean file. */
  failed: string | null;
}

const outcome = (path: string, text: string, part: Partial<CheckedText>): CheckedText => ({
  path, text, findings: [], truncated: false, skipped: null, failed: null, ...part,
});

export interface GuardChecker {
  check(path: string, text: string): void;
  /** Drops a pending check and any answer still on its way. */
  cancel(): void;
}

export function createGuardChecker(
  onReport: (report: CheckedText) => void,
  run: (path: string, text: string) => Promise<GuardReport> = (filePath, text) =>
    invoke<GuardReport>("cmd_check_language_guards", { filePath, text }),
  delay = GUARD_DELAY_MS,
): GuardChecker {
  let latest = 0;
  const start = debounce((path: string, text: string, token: number) => {
    const settle = (part: Partial<CheckedText>) => {
      if (token === latest) onReport(outcome(path, text, part));
    };
    if (text.length > MAX_GUARD_BYTES) {
      settle({ skipped: "This file is too large for language checks (over 1 MB)." });
      return;
    }
    run(path, text).then(settle, (error: unknown) =>
      settle({ failed: error instanceof Error ? error.message : String(error) }),
    );
  }, delay);
  return {
    check(path, text) {
      latest += 1;
      start(path, text, latest);
    },
    cancel() {
      latest += 1;
      start.cancel();
    },
  };
}

/** The finding's fix as one editor change, or null when the text has moved on. */
export function guardFixEdit(report: CheckedText, finding: GuardFinding, current: string): TextEdit | null {
  const { fix } = finding;
  if (!fix || report.text !== current) return null;
  const caret = fix.start + fix.text.length;
  return { from: fix.start, to: fix.end, insert: fix.text, selectionStart: caret, selectionEnd: caret };
}

const RANK: Record<string, number> = { style: 1, warning: 2, error: 3 };

/** The worst severity on each 1-based line, for the line-number gutter. */
export function guardLines(report: CheckedText | null): ReadonlyMap<number, string> {
  const lines = new Map<number, string>();
  for (const { line, severity } of report?.findings ?? []) {
    if ((RANK[severity] ?? 0) > (RANK[lines.get(line) ?? ""] ?? 0)) lines.set(line, severity);
  }
  return lines;
}

/** "2 errors, 1 warning", worst first. */
export function guardSummary(findings: readonly GuardFinding[]): string {
  const count = (severity: string) => findings.filter((f) => f.severity === severity).length;
  const part = (n: number, one: string, many = one + "s") => (n > 0 ? [`${n} ${n === 1 ? one : many}`] : []);
  return [...part(count("error"), "error"), ...part(count("warning"), "warning"), ...part(count("style"), "style note")].join(", ");
}
