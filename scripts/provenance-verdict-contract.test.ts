// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { FAIL_VERDICTS, NARROWED_VERDICTS, PASS_VERDICTS } from "../src/lib/provenance/badge";

/**
 * Every verdict GitPulse writes into a git note must be one the badge
 * classifier recognises.
 *
 * The classifier fails closed: a verdict it has never heard of is rendered
 * `unrecognised`, never as a pass. That is the safe behaviour, and it is also
 * a silent one — a writer that started emitting `"green-ish"` would put a
 * permanent amber badge on every verified commit and nothing would say why.
 * This is the check that says why, at the moment the writer changes.
 *
 * Derived rather than hand-listed: the writers are found by looking for
 * `VerificationNote` constructions in the Rust tree, so a second writer added
 * later is covered without anyone remembering to add it here. A construction
 * whose verdict this check cannot resolve is a failure, not a skip — an
 * unreadable writer is exactly the case where a hand-maintained list would
 * quietly stop covering anything.
 */
// `fileURLToPath`, never `URL.pathname`: on Windows the latter yields
// "/D:/a/..." and joining it back onto a path produces "D:\D:\a\...".
const RUST_ROOT = fileURLToPath(new URL("../src-tauri/src/", import.meta.url));
const KNOWN = new Set([...PASS_VERDICTS, ...FAIL_VERDICTS, ...NARROWED_VERDICTS]);

function rustFiles(dir: string): string[] {
  return readdirSync(dir).flatMap((entry) => {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) return rustFiles(path);
    return path.endsWith(".rs") ? [path] : [];
  });
}

/**
 * Production source only: every top-level item gated on `test` is dropped, and
 * only that item. A small test helper near the top of a file must not hide the
 * writers below it. Test fixtures deliberately construct unrecognised verdicts — that
 * is what `badge.test.ts` asserts about — and holding them to this contract
 * would make it impossible to test the failing case.
 */
function productionSource(path: string): string {
  const kept: string[] = [];
  let inTestItem = false;
  for (const line of readFileSync(path, "utf8").split(/\r?\n/)) {
    if (/^#\[cfg\((?:all\()?test\b/.test(line)) inTestItem = true;
    if (!inTestItem) kept.push(line);
    // rustfmt ends a top-level item in column 0, or on its own line with `;`.
    else if (/^[})\]].*$/.test(line) || /^(?!#|\/\/)\S.*(?:;|\})$/.test(line)) inTestItem = false;
  }
  return kept.join("\n");
}

interface Writer {
  file: string;
  expression: string;
}

function findWriters(): Writer[] {
  const writers: Writer[] = [];
  for (const file of rustFiles(RUST_ROOT)) {
    const source = productionSource(file);
    // The struct's own definition is not a construction of it.
    for (const match of source.matchAll(/VerificationNote\s*\{([\s\S]*?)\}/g)) {
      const body = match[1];
      const verdict = /(?:^|\n)\s*verdict:\s*([^,\n]+)/.exec(body);
      if (!verdict) continue;
      // Slash-separated so writer identity — which names test cases and is
      // asserted on below — does not change shape between platforms.
      writers.push({
        file: relative(RUST_ROOT, file).split(sep).join("/"),
        expression: verdict[1].trim(),
      });
    }
  }
  return writers;
}

/**
 * Resolves a `verdict:` expression to the set of strings it can produce.
 *
 * Handles the two shapes that exist: a literal, and a call to a local function
 * that returns one of a fixed set of literals. Anything else returns null,
 * which fails the test rather than passing it.
 */
function resolveVerdicts(writer: Writer): string[] | null {
  const literal = /^"([^"]*)"(?:\.to_string\(\)|\.into\(\))?$/.exec(writer.expression);
  if (literal) return [literal[1]];

  const call = /^([a-z_][a-z0-9_]*)\s*\(/.exec(writer.expression);
  if (!call) return null;

  const source = productionSource(join(RUST_ROOT, writer.file));
  const fn = new RegExp(`fn ${call[1]}\\b[^{]*\\{([\\s\\S]*?)\\n\\}`).exec(source);
  if (!fn) return null;

  const literals = [...fn[1].matchAll(/"([^"]*)"/g)].map((m) => m[1]);
  return literals.length > 0 ? literals : null;
}

describe("every verdict GitPulse writes is one the badge understands", () => {
  const writers = findWriters();

  it("finds the writers at all", () => {
    // A rename that made this scan match nothing would turn every assertion
    // below into a vacuous pass.
    expect(writers.length).toBeGreaterThan(0);
    // Its first `#[cfg(test)]` item sits far above the writer.
    expect(writers.map((w) => w.file)).toContain("ci_local.rs");
  });

  it("the narrowed verdict is written, and sits in neither the pass nor the fail set", () => {
    const ci = writers.find((w) => w.file === "ci_local.rs");
    expect(ci, "ci_local.rs must be a writer").toBeDefined();
    const written = resolveVerdicts(ci!);
    expect(written).toContain("passed-affected");
    expect(NARROWED_VERDICTS).toContain("passed-affected");
    expect(PASS_VERDICTS).not.toContain("passed-affected");
    expect(FAIL_VERDICTS).not.toContain("passed-affected");
  });

  for (const writer of writers) {
    it(`${writer.file}: ${writer.expression}`, () => {
      const verdicts = resolveVerdicts(writer);
      expect(
        verdicts,
        `this contract could not work out which verdict ${writer.file} writes from ` +
          `${JSON.stringify(writer.expression)}. Resolve it here rather than leaving the ` +
          `writer unchecked.`,
      ).not.toBeNull();

      for (const verdict of verdicts!) {
        expect(
          KNOWN.has(verdict.toLowerCase()),
          `${writer.file} writes verdict ${JSON.stringify(verdict)}, which ` +
            `freshnessBadge does not recognise — it would render "unrecognised" ` +
            `forever. Add it to PASS_VERDICTS, FAIL_VERDICTS or NARROWED_VERDICTS in ` +
            `src/lib/provenance/badge.ts.`,
        ).toBe(true);
      }
    });
  }
});

/**
 * The Rust side classifies the same notes for `verified` and `confidence`
 * (what `gitpulse_provenance` answers over MCP), and the badge classifies them
 * for the screen. Two copies of one closed set drift apart the first time a
 * verdict is added to only one, and then an agent and a person are told
 * different things about the same commit. This holds them equal.
 */
describe("the Rust pass set matches the badge's", () => {
  const source = productionSource(join(RUST_ROOT, "engine/provenance.rs"));

  function rustSet(name: string): string[] {
    const m = new RegExp(`const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\];`).exec(source);
    expect(m, `engine/provenance.rs must define ${name} as a &[&str] literal`).not.toBeNull();
    return [...m![1].matchAll(/"([^"]*)"/g)].map((v) => v[1]);
  }

  // The other two sets decide which words an agent is told, and whether a
  // verdict recorded on this computer stands against a fetched one.
  it("PASS_VERDICTS", () => {
    expect([...rustSet("PASS_VERDICTS")].sort()).toEqual([...PASS_VERDICTS].sort());
  });
  it("NARROWED_VERDICTS", () => {
    expect([...rustSet("NARROWED_VERDICTS")].sort()).toEqual([...NARROWED_VERDICTS].sort());
  });
  it("FAIL_VERDICTS", () => {
    expect([...rustSet("FAIL_VERDICTS")].sort()).toEqual([...FAIL_VERDICTS].sort());
  });
  it("the Rust pass set never admits a narrowed or failed verdict", () => {
    const rust = rustSet("PASS_VERDICTS");
    for (const v of [...NARROWED_VERDICTS, ...FAIL_VERDICTS]) expect(rust).not.toContain(v);
  });
});
