// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { collectLogErrors, stepLogError } from "./checkLogs";
import type { CheckRunLogsReport } from "./types";

const report = (over: Partial<CheckRunLogsReport>): CheckRunLogsReport => ({
  available: true,
  check_run_id: 1,
  head_oid: "",
  cached: false,
  failed_steps: [],
  steps: [],
  log_tail: "",
  truncated: false,
  total_bytes: 0,
  error: null,
  ...over,
});
const step = (name: string, lines: string[]) => ({ name, has_error: false, lines, truncated: false });

describe("collectLogErrors", () => {
  it("names the step and line of each error, narrowed by the search", () => {
    const log = report({ steps: [step("a", ["fine", "error: one"]), step("b", ["##[error]Process completed with exit code 1."])] });
    expect(collectLogErrors(log, "")).toEqual([
      { stepIndex: 0, lineIndex: 1, text: "error: one" },
      { stepIndex: 1, lineIndex: 0, text: "##[error]Process completed with exit code 1." },
    ]);
    expect(collectLogErrors(log, " ONE ").map((hit) => hit.stepIndex)).toEqual([0]);
  });

  it("finds an error that is only in the raw end of the log, although steps were read", () => {
    const log = report({
      steps: [step("a", ["fine"])],
      log_tail: "2026-12-28T21:55:34.0413584Z fine\n2026-12-28T21:55:34.5068952Z ##[error]Process completed with exit code 1.",
    });
    expect(collectLogErrors(log, "")).toEqual([
      { stepIndex: -1, lineIndex: 1, text: "##[error]Process completed with exit code 1." },
    ]);
  });

  it("finds nothing in a log that was not read", () => {
    expect(collectLogErrors(undefined, "")).toEqual([]);
    expect(collectLogErrors(report({ available: false, log_tail: "error: x" }), "")).toEqual([]);
  });
});

describe("stepLogError", () => {
  it("starts at either end and goes round", () => {
    expect(stepLogError(-1, 1, 3)).toBe(0);
    expect(stepLogError(-1, -1, 3)).toBe(2);
    expect(stepLogError(2, 1, 3)).toBe(0);
    expect(stepLogError(0, -1, 3)).toBe(2);
    expect(stepLogError(0, 1, 0)).toBe(-1);
  });
});
