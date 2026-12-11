import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Rust 1.91 stabilized `str::floor_char_boundary` and `str::ceil_char_boundary`
 * (and `src-tauri/Cargo.toml` pins `rust-version = "1.100"`), so hand-rolled
 * `while ... !s.is_char_boundary(...)` clamping loops are unnecessary boilerplate
 * that drifts across modules.
 *
 * Non-loop `is_char_boundary` checks (e.g. slice guards or test assertions) are
 * intentional and remain allowed; only `while` loops invoking `is_char_boundary`
 * are forbidden.
 */
const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const RUST_ROOTS = ["src-tauri/src", "crates", "src-tauri/crates"];
const SKIP_DIRS = new Set(["node_modules", "dist", ".git", "coverage", "target"]);

function rustSourceFiles(dir: string): string[] {
  let entries: string[];
  try {
    entries = readdirSync(dir);
  } catch {
    return [];
  }
  return entries.flatMap((entry) => {
    if (SKIP_DIRS.has(entry)) return [];
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) return rustSourceFiles(full);
    return entry.endsWith(".rs") ? [full] : [];
  });
}

function stripLineComments(source: string): string {
  return source
    .split("\n")
    .map((line) => {
      const idx = line.indexOf("//");
      return idx === -1 ? line : line.slice(0, idx);
    })
    .join("\n");
}

function findManualBoundaryLoops(source: string): number[] {
  const cleaned = stripLineComments(source);
  const pattern = /\bwhile\b[^{;]*\.is_char_boundary\s*\(/gs;
  const lines: number[] = [];
  for (const match of cleaned.matchAll(pattern)) {
    const offset = match.index ?? 0;
    const line = cleaned.slice(0, offset).split("\n").length;
    lines.push(line);
  }
  return lines;
}

const RUST_FILES = RUST_ROOTS.flatMap((root) => rustSourceFiles(join(REPO_ROOT, root)));
const rel = (file: string) => relative(REPO_ROOT, file).split(sep).join("/");

describe("Rust UTF-8 boundary clamping uses standard library methods", () => {
  it("scans a real Rust source tree, so a passing run is not vacuous", () => {
    expect(RUST_FILES.length).toBeGreaterThan(50);
  });

  it("flags manual while loops calling is_char_boundary and allows non-loop guards", () => {
    const bad = [
      "fn clip(s: &str, max: usize) -> &str {",
      "    let mut end = max;",
      "    while end > 0 && !s.is_char_boundary(end) {",
      "        end -= 1;",
      "    }",
      "    &s[..end]",
      "}",
      "fn tail(s: &str, max: usize) -> &str {",
      "    let mut start = s.len() - max;",
      "    while start < s.len()",
      "        && !s.is_char_boundary(start)",
      "    {",
      "        start += 1;",
      "    }",
      "    &s[start..]",
      "}",
    ].join("\n");
    expect(findManualBoundaryLoops(bad)).toEqual([3, 10]);

    const ok = [
      "// while !s.is_char_boundary(end) { end -= 1; }",
      "if rest.len() != each * 2 + 3 || !rest.is_char_boundary(each) { return None; }",
      "assert!(out.is_char_boundary(out.len()));",
      "let end = s.floor_char_boundary(max);",
      "let start = s.ceil_char_boundary(s.len().saturating_sub(max));",
    ].join("\n");
    expect(findManualBoundaryLoops(ok)).toEqual([]);
  });

  it("contains zero manual while loops calling is_char_boundary in Rust sources", () => {
    const offenders: string[] = [];
    for (const file of RUST_FILES) {
      const source = readFileSync(file, "utf8");
      const lines = findManualBoundaryLoops(source);
      for (const line of lines) {
        offenders.push(`${rel(file)}:${line}`);
      }
    }
    expect(
      offenders,
      "use str::floor_char_boundary or str::ceil_char_boundary instead of manual is_char_boundary while loops",
    ).toEqual([]);
  });
});
