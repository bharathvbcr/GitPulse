// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { parseUnifiedDiff } from "./wordDiff";
import { buildFilePatchForHunk, buildFilePatchFromLines, serializeSelectivePatch, type FilePatch } from "./patchBuilder";

/**
 * A selection must land on the lines the person saw, not on another copy of
 * them. Git accepts a hunk anywhere its context matches and starts looking at
 * the hunk's `+` start, so a start copied from the whole diff sends it to the
 * wrong copy as soon as an earlier hunk is left out. Judged against real git,
 * with the flags the backend uses, by the bytes that end up in the index.
 */

let repo = "";

function git(args: string[], input?: string): string {
  const run = spawnSync(
    "git",
    ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath=/dev/null", "-c", "core.autocrlf=false", ...args],
    { cwd: repo, input, encoding: "utf8" },
  );
  if (run.status !== 0) throw new Error(`git ${args.join(" ")}: ${run.stderr}`);
  return run.stdout;
}

beforeAll(() => {
  repo = mkdtempSync(join(tmpdir(), "selective-patch-"));
  git(["init", "-q"]);
});
afterAll(() => rmSync(repo, { recursive: true, force: true }));

const text = (lines: readonly string[]) => lines.map((line) => `${line}\n`).join("");
const numbered = (name: string, count: number) => Array.from({ length: count }, (_, i) => `${name} ${i}`);
const BLOCK = ["{", "  a();", "  b();", "  c();", "  value();", "  d();", "  e();", "  f();", "}"];

/** Puts `head` in the last commit, `index` in the index and `tree` in the working tree. */
function state(head: string, index: string, tree: string) {
  const write = (content: string) => writeFileSync(join(repo, "f.txt"), content);
  write(head);
  git(["add", "f.txt"]);
  git(["commit", "-q", "--allow-empty", "-m", "x"]);
  write(index);
  git(["add", "f.txt"]);
  write(tree);
}

const staged = () => git(["show", ":f.txt"]);
const rowsOf = (cached: boolean, context = 3, file = "f.txt") =>
  parseUnifiedDiff(git(["diff", `-U${context}`, ...(cached ? ["--cached"] : []), "--", file]));
const hunkRows = (rows: ReturnType<typeof rowsOf>) =>
  rows.flatMap((row, index) => (row.type === "hdr" && row.content.startsWith("@@") ? [index] : []));
const applyToIndex = (patch: string) => git(["apply", "--cached", "--unidiff-zero", "--recount", "-"], patch);

/** Park and Miller's generator: the same start gives the same numbers on every run. */
function randomFrom(start: number): (below: number) => number {
  let seed = start;
  return (below) => {
    seed = Number((BigInt(seed) * 48_271n) % 2_147_483_647n);
    return seed % below;
  };
}

type Rows = ReturnType<typeof rowsOf>;

/** `base` with the picked rows changed and every other line kept: what the index must hold. */
function selected(base: readonly string[], rows: Rows, picked: ReadonlySet<number>, staging: boolean): string[] {
  const out: string[] = [];
  let from = 0;
  let at = 0;
  rows.forEach((row, index) => {
    if (row.type === "hdr") {
      const side = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(row.content);
      if (!side) return;
      const [start, count] = (staging ? [side[1], side[2]] : [side[3], side[4]]).map((n) => Number(n ?? 1));
      at = count === 0 ? start : start - 1;
      out.push(...base.slice(from, at));
      from = at;
      return;
    }
    if (row.type !== "ctx" && row.type !== "add" && row.type !== "del") return;
    const inBase = row.type === "ctx" || row.type === (staging ? "del" : "add");
    const taken = picked.has(index);
    if (inBase ? !taken : taken) out.push(row.content.slice(1));
    if (inBase) from += 1;
  });
  return [...out, ...base.slice(from)];
}

describe("a selection lands where it was made", () => {
  it("stages a later hunk on its own copy of a repeated block when an earlier hunk that adds lines is left out", () => {
    const base = [...numbered("top", 20), ...BLOCK, ...numbered("mid", 91), ...BLOCK, ...numbered("end", 20)];
    const changed = base.with(24, "  CHANGED();");
    state(text(base), text(base), text([...changed.slice(0, 2), ...numbered("new", 100), ...changed.slice(2)]));
    const rows = rowsOf(false);
    applyToIndex(serializeSelectivePatch(buildFilePatchForHunk(rows, "f.txt", hunkRows(rows).at(-1)!)!, true));
    expect(staged()).toBe(text(changed));
  });

  it("stages a later hunk on its own copy when an earlier hunk that removes lines is left out", () => {
    const base = [...numbered("top", 120), ...BLOCK, ...numbered("mid", 91), ...BLOCK, ...numbered("end", 20)];
    const at = 120 + 9 + 91 + 4;
    const changed = base.with(at, "  CHANGED();");
    state(text(base), text(base), text([...changed.slice(0, 5), ...changed.slice(105)]));
    const rows = rowsOf(false);
    applyToIndex(serializeSelectivePatch(buildFilePatchForHunk(rows, "f.txt", hunkRows(rows).at(-1)!)!, true));
    expect(staged()).toBe(text(changed));
  });

  it("unstages two hunks on their own copies when the first one changes the number of lines", () => {
    // Taking the 100 added lines out moves everything below up by 100, onto where the
    // second block stood, and that block already reads the way the first one is staged.
    const base = [...numbered("top", 20), ...BLOCK, ...numbered("mid", 91), ...BLOCK.with(4, "  CHANGED();"), ...numbered("end", 100)];
    const changed = base.with(24, "  CHANGED();");
    const index = [...changed.slice(0, 2), ...numbered("new", 100), ...changed.slice(2)];
    state(text(base), text(index), text(index));
    const rows = rowsOf(true);
    const all = new Set(rows.flatMap((row, i) => (row.type === "add" || row.type === "del" ? [i] : [])));
    applyToIndex(serializeSelectivePatch(buildFilePatchFromLines(rows, "f.txt", all)!, false));
    expect(staged()).toBe(text(base));
  });

  it("puts any selection where it belongs in files made of repeated lines", () => {
    // Few distinct lines, so nearly every hunk has other places it would fit. The expected
    // text is worked out from the selection alone, without a patch.
    const random = randomFrom(20_261_222);
    const line = () => ["{", "}", "  a();", ""][random(4)];
    const rounds = Array.from({ length: 60 }, (_, round) => {
      const head = Array.from({ length: 20 + random(40) }, line);
      const next = head.flatMap((old) => [[], [line(), old], [`changed ${random(3)}`]][random(16)] ?? [old]);
      return { file: `r${round}.txt`, staging: round % 2 === 0, head, next };
    }).filter(({ head, next }) => text(head) !== text(next));
    const put = (content: (round: (typeof rounds)[number]) => string) => {
      for (const round of rounds) writeFileSync(join(repo, round.file), content(round));
    };
    put(({ head }) => text(head));
    git(["add", "."]);
    git(["commit", "-qm", "rounds"]);
    put(({ staging, head, next }) => text(staging ? head : next));
    git(["add", "."]);
    put(({ next }) => text(next));
    let judged = 0;
    for (const { file, staging, head, next } of rounds) {
      const rows = rowsOf(!staging, random(4), file);
      const picked = new Set(rows.flatMap((row, i) => ((row.type === "add" || row.type === "del") && random(2) === 0 ? [i] : [])));
      const patch = buildFilePatchFromLines(rows, file, picked);
      if (!patch) continue;
      const wire = serializeSelectivePatch(patch, staging);
      applyToIndex(wire);
      const expected = text(selected(staging ? head : next, rows, picked, staging));
      expect(git(["show", `:${file}`]), `${file}, ${staging ? "stage" : "unstage"}:\n${wire}`).toBe(expected);
      judged += 1;
    }
    expect(judged).toBeGreaterThan(50);
  }, 60_000);

  it.each([0, 3])("creates, deletes and ends files without a newline as selected (%i lines of context)", (context) => {
    state("a\nb\nc", "a\nb\nc", "a\nnew\nb\nc\nd");
    const rows = rowsOf(false, context);
    const only = (content: string) => new Set([rows.findIndex((row) => row.content === content)]);
    applyToIndex(serializeSelectivePatch(buildFilePatchFromLines(rows, "f.txt", only("+new"))!, true));
    expect(staged()).toBe("a\nnew\nb\nc");
    state("a\nb\n", "a\nb\n", "a\nb\n");
    rmSync(join(repo, "f.txt"));
    const deleted = rowsOf(false, context);
    applyToIndex(serializeSelectivePatch(buildFilePatchFromLines(deleted, "f.txt", new Set(deleted.keys()))!, true));
    expect(git(["ls-files", "f.txt"])).toBe("");
    const created = parseUnifiedDiff("diff --git a/n.txt b/n.txt\nnew file mode 100644\n--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n");
    git(["rm", "-q", "--cached", "--ignore-unmatch", "n.txt"]);
    applyToIndex(serializeSelectivePatch(buildFilePatchFromLines(created, "n.txt", new Set([created.length - 1]))!, true));
    expect(git(["show", ":n.txt"])).toBe("two\n");
  });
});

/**
 * The Rust builder writes the patch the app applies; this one is its twin. Both read these
 * cases, so a start that differs in either fails there. `UPDATE_PATCH_CASES=1` writes them
 * again from this builder: only after the tests above have passed.
 */
describe("the cases shared with the Rust builder", () => {
  const cases = fileURLToPath(new URL("../../../src-tauri/src/diff/fixtures/selective_patches.json", import.meta.url));

  it("gives the recorded patch for every case", () => {
    if (process.env.UPDATE_PATCH_CASES === "1") writeFileSync(cases, `[\n${sharedCases().map((one) => JSON.stringify(one)).join(",\n")}\n]\n`);
    const recorded: { is_staging: boolean; file_patch: FilePatch; patch: string }[] = JSON.parse(readFileSync(cases, "utf8"));
    expect(recorded.length).toBe(16);
    for (const { is_staging, file_patch, patch } of recorded) expect(serializeSelectivePatch(file_patch, is_staging)).toBe(patch);
  });
});

function sharedCases() {
  const random = randomFrom(7);
  return Array.from({ length: 16 }, (_, index) => {
    const context = index % 4;
    const is_staging = index % 8 < 4;
    const head = numbered("line", 30);
    const next = head.flatMap((old, at) => (at % 9 === 2 ? [`more ${at}`, `and ${at}`, old] : at % 9 === 5 ? [] : at % 9 === 8 ? [`other ${at}`] : [old]));
    state(text(head), text(head), text(next));
    const rows = rowsOf(false, context);
    const picked = new Set(rows.flatMap((row, i) => ((row.type === "add" || row.type === "del") && random(2) === 0 ? [i] : [])));
    const file_patch = buildFilePatchFromLines(rows, "f.txt", picked)!;
    return { is_staging, file_patch, patch: serializeSelectivePatch(file_patch, is_staging) };
  });
}
