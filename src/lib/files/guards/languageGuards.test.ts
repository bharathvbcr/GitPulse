// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyEdit } from "../editing/textEdit";
import { createGuardPref, GUARDS_STORAGE_KEY } from "./guardPref";
import {
  createGuardChecker, GUARD_DELAY_MS, guardFixEdit, guardLines, guardSummary, hasLanguageGuards, MAX_GUARD_BYTES,
  type CheckedText,
} from "./languageGuards";
import type { GuardFinding, GuardReport } from "./types";

const TEXT = "func f()\n{\n}\n";
const finding = (over: Partial<GuardFinding> = {}): GuardFinding => ({
  rule: "go-brace-same-line", severity: "error", message: "m", line: 2, start: 9, end: 10,
  fix: { label: "Move", start: 8, end: 10, text: " {" }, ...over,
});
const report = (over: Partial<CheckedText> = {}): CheckedText => ({
  path: "a.go", text: TEXT, findings: [finding()], truncated: false, skipped: null, failed: null, ...over,
});

describe("hasLanguageGuards", () => {
  it("knows exactly the files the Rust side has rules for", () => {
    const rust = readFileSync("src-tauri/crates/waylode-explorer/src/guards.rs", "utf8");
    const body = rust.slice(rust.indexOf("fn lang_for"), rust.indexOf("pub fn check("));
    const names = [...body.slice(body.indexOf("match ext")).matchAll(/"([a-z]+)"(?=\s*(?:\||=>|\n\s*if))/g)].map((m) => m[1]);
    expect(names.length).toBeGreaterThan(20);
    for (const ext of names) expect(hasLanguageGuards(`dir/a.${ext}`), ext).toBe(true);
    for (const path of ["Makefile", "x/GNUmakefile", "A.GO"]) expect(hasLanguageGuards(path), path).toBe(true);
    for (const path of ["a.rs", "go", "json", "x.go/readme", ""]) expect(hasLanguageGuards(path), path).toBe(false);
  });
});

describe("createGuardChecker", () => {
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => void vi.useRealTimers());
  const clean: GuardReport = { findings: [], truncated: false, skipped: null };

  it("waits for a pause and checks only the last text", async () => {
    const run = vi.fn(async () => clean);
    const seen: CheckedText[] = [];
    const checker = createGuardChecker((r) => seen.push(r), run);
    checker.check("a.go", "a");
    checker.check("a.go", "ab");
    await vi.advanceTimersByTimeAsync(GUARD_DELAY_MS);
    expect(run.mock.calls).toEqual([["a.go", "ab"]]);
    expect(seen).toMatchObject([{ path: "a.go", text: "ab", failed: null }]);
  });

  it("drops an answer that newer typing or a cancel has overtaken", async () => {
    const answers: ((r: GuardReport) => void)[] = [];
    const seen: CheckedText[] = [];
    const checker = createGuardChecker((r) => seen.push(r), () => new Promise((done) => answers.push(done)));
    checker.check("a.go", "old");
    await vi.advanceTimersByTimeAsync(GUARD_DELAY_MS);
    checker.check("a.go", "new");
    answers[0](clean);
    await vi.advanceTimersByTimeAsync(GUARD_DELAY_MS);
    expect(seen).toEqual([]);
    checker.cancel();
    answers[1](clean);
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toEqual([]);
  });

  it("reports a failure as a failure, and does not send a file Rust would refuse", async () => {
    const run = vi.fn(async (): Promise<GuardReport> => { throw new Error("gone"); });
    const seen: CheckedText[] = [];
    const checker = createGuardChecker((r) => seen.push(r), run);
    checker.check("a.go", "a");
    await vi.advanceTimersByTimeAsync(GUARD_DELAY_MS);
    checker.check("a.go", "x".repeat(MAX_GUARD_BYTES + 1));
    await vi.advanceTimersByTimeAsync(GUARD_DELAY_MS);
    expect(run).toHaveBeenCalledTimes(1);
    expect(seen[0].failed).toBe("gone");
    expect(seen[1].skipped).toContain("too large");
  });
});

describe("findings", () => {
  it("applies a fix to the text it was made from, and never to another", () => {
    const edit = guardFixEdit(report(), finding(), TEXT);
    expect(applyEdit({ text: TEXT, selectionStart: 0, selectionEnd: 0 }, edit!).text).toBe("func f() {\n}\n");
    expect(guardFixEdit(report(), finding(), TEXT + " ")).toBeNull();
    expect(guardFixEdit(report(), finding({ fix: null }), TEXT)).toBeNull();
  });

  it("marks each line with its worst finding and counts them in words", () => {
    const findings = [finding({ severity: "style" }), finding(), finding({ severity: "warning" }), finding({ line: 5, severity: "style" })];
    expect([...guardLines(report({ findings }))]).toEqual([[2, "error"], [5, "style"]]);
    expect(guardLines(null).size).toBe(0);
    expect(guardSummary(findings)).toBe("1 error, 1 warning, 2 style notes");
  });
});

describe("guardPref", () => {
  it("is on by default and remembers being turned off", () => {
    const kept = new Map<string, string>();
    const storage = { getItem: (k: string) => kept.get(k) ?? null, setItem: (k: string, v: string) => void kept.set(k, v) };
    const values: boolean[] = [];
    const pref = createGuardPref(storage);
    pref.subscribe((on) => values.push(on));
    pref.set(false);
    expect(kept.get(GUARDS_STORAGE_KEY)).toBe("off");
    createGuardPref(storage).subscribe((on) => values.push(on));
    expect(values).toEqual([true, false, false]);
  });
});
