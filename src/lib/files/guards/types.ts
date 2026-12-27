// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Wire types of `cmd_check_language_guards` (Rust `waylode_explorer::guards`). */

export interface GuardFix {
  label: string;
  /** UTF-16 offsets into the checked text, like a textarea selection. */
  start: number;
  end: number;
  text: string;
}

export interface GuardFinding {
  rule: string;
  /** `error`, `warning` or `style`. */
  severity: string;
  message: string;
  /** 1-based. */
  line: number;
  start: number;
  end: number;
  fix: GuardFix | null;
}

export interface GuardReport {
  findings: GuardFinding[];
  truncated: boolean;
  skipped: string | null;
}
