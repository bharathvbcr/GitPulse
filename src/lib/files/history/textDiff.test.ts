// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { compareTexts, MAX_EDITS, unifiedTextDiff } from "./textDiff";

/** Lets Git itself judge the patch: applied to `from`, it must give `to`. */
function applied(from: string, to: string): string {
  const dir = mkdtempSync(join(tmpdir(), "text-diff-"));
  try {
    writeFileSync(join(dir, "f"), from);
    writeFileSync(join(dir, "p"), `--- a/f\n+++ b/f\n${unifiedTextDiff(from, to)}`);
    // Git for Windows turns line endings into CRLF by default, which would test Git's setting, not the patch.
    execFileSync("git", ["-c", "core.autocrlf=false", "apply", "p"], { cwd: dir, env: { ...process.env, GIT_CEILING_DIRECTORIES: tmpdir() } });
    return readFileSync(join(dir, "f"), "utf8");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
const numbered = (count: number) => Array.from({ length: count }, (_, i) => `line ${i}`);

describe("unifiedTextDiff", () => {
  it("is empty for equal texts and joins changes that share their context", () => {
    expect(unifiedTextDiff("a\nb\n", "a\nb\n")).toBe("");
    const lines = numbered(30);
    const near = lines.with(10, "x").with(16, "y").join("\n") + "\n";
    expect(unifiedTextDiff(lines.join("\n") + "\n", near).match(/^@@/gm)).toHaveLength(1);
    const far = lines.with(3, "x").with(20, "y").join("\n") + "\n";
    expect(unifiedTextDiff(lines.join("\n") + "\n", far).match(/^@@ .*$/gm)).toEqual(["@@ -1,7 +1,7 @@", "@@ -18,7 +18,7 @@"]);
  });

  it("finds the short edit, not a wholesale replacement", () => {
    const diff = unifiedTextDiff("a\nb\nc\nd\ne\n", "a\nc\nd\nX\ne\n");
    expect(diff).toBe("@@ -1,5 +1,5 @@\n a\n-b\n c\n d\n+X\n e\n");
  });

  it.each([
    ["an empty old side", "", "a\nb\n"],
    ["a file emptied but for a line", "a\nb\n", "b\n"],
    ["a lost final line break", "a\nb\n", "a\nb"],
    ["a gained final line break", "a\nb", "a\nb\n"],
    ["no final line break on either side", "a\nb\nc", "x\nb\nc"],
    ["Windows line endings", "a\r\nb\r\n", "a\r\nc\r\n"],
  ])("gives a patch Git accepts for %s", (_name, from, to) => {
    expect(applied(from, to)).toBe(to);
  });

  it("gives a patch Git accepts for scattered random edits", () => {
    let seed = 7;
    const random = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
    for (let round = 0; round < 12; round += 1) {
      const from = Array.from({ length: 60 }, () => `l${random(9)}`);
      const to = from.flatMap((line) => (random(5) === 0 ? [] : random(5) === 0 ? [line, `n${random(9)}`] : [line]));
      expect(applied(`${from.join("\n")}\n`, `${to.join("\n")}\n`)).toBe(`${to.join("\n")}\n`);
    }
  });

  it("compares a CRLF version with an LF draft by its lines, and says so", () => {
    const crlf = "a\r\nb\r\nc\r\n";
    expect(compareTexts(crlf, "a\nB\nc\n")).toEqual({ text: "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n", endingsIgnored: true });
    expect(compareTexts(crlf, "a\nb\nc\n")).toEqual({ text: "", endingsIgnored: true });
    expect(compareTexts(crlf, crlf)).toEqual({ text: "", endingsIgnored: false });
    expect(compareTexts(crlf, "a\r\nB\r\nc\r\n")).toEqual({ text: "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n", endingsIgnored: false });
    expect(compareTexts("a\n", "b\n").endingsIgnored).toBe(false);
  });

  it("stays correct past the edit budget", () => {
    const from = numbered(MAX_EDITS).map((line) => `old ${line}`).join("\n") + "\n";
    const to = numbered(MAX_EDITS).map((line) => `new ${line}`).join("\n") + "\n";
    expect(applied(from, to)).toBe(to);
  });
});
