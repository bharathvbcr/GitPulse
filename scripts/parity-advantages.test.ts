// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * docs/parity/ADVANTAGES.md says which test guards each promise. A guard that
 * was renamed or deleted would leave the page claiming protection that is gone.
 */
const REPO = new URL("../", import.meta.url);
const page = readFileSync(new URL("docs/parity/ADVANTAGES.md", REPO), "utf8");
const guarded = page.slice(page.indexOf("\n## Guarded"), page.indexOf("\n## Does not hold today"));

/** The rows of the guard tables, without headings and rules. */
const rows = guarded.split("\n").filter((line) => line.startsWith("| ") && !/^\| (?:Promise|---) /.test(line));

function guardProblem(row: string): string | null {
  const [, file, test] = /\| `([^`]+)` `([^`]+)` \|$/.exec(row) ?? [];
  if (!file || !test) return `no guard named: ${row}`;
  const url = new URL(file, REPO);
  if (!existsSync(url)) return `${file} does not exist`;
  const source = readFileSync(url, "utf8");
  const isBench = file.startsWith("src-tauri/benches/") && file.endsWith(".rs");
  const defined = isBench
    ? source.includes(`Case::new("${test}"`)
    : file.endsWith(".rs")
      ? new RegExp(`#\\[test\\]\\s+fn ${test}\\(`).test(source)
      : source.includes(`("${test}"`);
  return defined ? null : `${file} has no ${isBench ? "benchmark case" : "test"} "${test}"`;
}

describe("docs/parity/ADVANTAGES.md", () => {
  it("names a test or benchmark case that exists for every guarded promise", () => {
    expect(rows.length).toBeGreaterThan(20);
    expect(rows.map(guardProblem).filter(Boolean)).toEqual([]);
  });

  it("leaves no unguarded promises under Holds today, but nothing would catch losing it", () => {
    const holdsToday = page.slice(page.indexOf("\n## Holds today, but nothing would catch losing it"));
    const bullets = holdsToday.split("\n").filter((line) => line.trimStart().startsWith("- "));
    expect(bullets).toEqual([]);
  });

  it("notices a guard that was removed, renamed or never named", () => {
    const [first] = rows;
    expect(guardProblem(first!.replace(/`([^`]+)` \|$/, "`$1_gone` |"))).toMatch(/has no test/);
    expect(guardProblem("| A bench | `src-tauri/benches/mcp_protocol.rs` `no_such_bench` |")).toMatch(
      /has no benchmark case/,
    );
    expect(guardProblem("| A promise | `scripts/no-such.test.ts` `x` |")).toMatch(/does not exist/);
    expect(guardProblem("| A promise | none yet |")).toMatch(/no guard named/);
  });
});
