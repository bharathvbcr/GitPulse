/**
 * Contract tests: parse → build → serialize → REAL `git apply --cached`.
 *
 * These pin the whole selective-staging wire format against actual git, in
 * throwaway temp repos. Every case asserts the exact corrected patch text
 * (each of which the pre-fix builder could NOT have produced):
 *   - deleted files must target +++ /dev/null or git stages an empty blob
 *     instead of removing the entry;
 *   - EOF hunks must carry `\ No newline at end of file` or git rejects the
 *     patch because the no-newline preimage cannot match;
 *   - CRLF files must keep their \r bytes (the Rust validator historically
 *     rejected them outright);
 *   - the phantom trailing "" context row from split("\n") corrupted every
 *     last-hunk patch with a fabricated empty context line.
 */
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { parseUnifiedDiff, type AnnotatedDiffLine } from "./wordDiff";
import {
  buildFilePatchForHunk,
  buildFilePatchFromLines,
  serializeSelectivePatch,
  serializeWorktreeReversePatch,
} from "./patchBuilder";

const gitAvailable = (() => {
  try {
    execFileSync("git", ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const FIXTURE_NAME = "GitPulse Contract";
const FIXTURE_EMAIL = "contract@gitpulse.test";

function git(cwd: string, ...args: string[]): string {
  // `git config user.*` persists. That is how this fixture became the author
  // of real commits. Identity is passed with `-c` on the commit instead.
  if (args[0] === "config" && (args[1] ?? "").startsWith("user.")) {
    throw new Error(
      `refusing to persist ${args[1]} — pass it with git -c on the one command that needs it`,
    );
  }
  return execFileSync("git", args, { cwd, encoding: "utf8" });
}

function gitApplyToIndex(cwd: string, patchText: string): void {
  execFileSync("git", ["apply", "--cached", "--unidiff-zero", "--recount", "-"], {
    cwd,
    input: patchText,
    encoding: "utf8",
  });
}

function gitApplyToWorktree(cwd: string, patchText: string): void {
  execFileSync("git", ["apply", "--unidiff-zero", "--recount", "-"], {
    cwd,
    input: patchText,
    encoding: "utf8",
  });
}

/** Like git(), but swallows stderr and reports success — for expected failures. */
function gitQuiet(cwd: string, ...args: string[]): boolean {
  try {
    execFileSync("git", args, { cwd, encoding: "utf8", stdio: ["pipe", "pipe", "ignore"] });
    return true;
  } catch {
    return false;
  }
}

function initRepo(): string {
  const dir = mkdtempSync(join(tmpdir(), "gitpulse-apply-contract-"));
  dirs.push(dir);
  git(dir, "init", "-q", "-b", "main");
  git(dir, "config", "core.autocrlf", "false");
  return dir;
}

function commitFile(dir: string, path: string, content: string): void {
  writeFileSync(join(dir, path), content);
  git(dir, "add", "--", path);
  git(
    dir,
    "-c",
    `user.name=${FIXTURE_NAME}`,
    "-c",
    `user.email=${FIXTURE_EMAIL}`,
    "commit",
    "-q",
    "-m",
    `add ${path}`,
  );
}

function indexOfHunkHeader(lines: AnnotatedDiffLine[]): number {
  return lines.findIndex((l) => l.type === "hdr" && l.content.startsWith("@@"));
}

const dirs: string[] = [];

afterEach(() => {
  for (const dir of dirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

describe.skipIf(!gitAvailable)("git apply --cached contract (real git)", () => {
  it("does not write the fixture identity into git config", () => {
    const dir = initRepo();
    expect(gitQuiet(dir, "config", "--local", "--get", "user.email")).toBe(false);
    expect(gitQuiet(dir, "config", "--local", "--get", "user.name")).toBe(false);
    expect(() => git(dir, "config", "user.email", FIXTURE_EMAIL)).toThrow(/refusing to persist/);
  });

  it("stages a plain modification via both hunk and line-selection variants", () => {
    const dir = initRepo();
    commitFile(dir, "plain.txt", "alpha\nbeta\ngamma\n");
    writeFileSync(join(dir, "plain.txt"), "alpha\nBETA\ngamma\n");

    const raw = git(dir, "diff");
    const lines = parseUnifiedDiff(raw);

    // Hunk variant: everything in the hunk.
    const hunkPatch = buildFilePatchForHunk(lines, "plain.txt", indexOfHunkHeader(lines))!;
    expect(hunkPatch.old_path).toBe("plain.txt");
    expect(hunkPatch.new_path).toBe("plain.txt");
    const hunkText = serializeSelectivePatch(hunkPatch, true);
    expect(hunkText).toBe(
      "--- a/plain.txt\n+++ b/plain.txt\n@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA\n gamma\n"
    );
    gitApplyToIndex(dir, hunkText);
    expect(git(dir, "show", ":plain.txt")).toBe("alpha\nBETA\ngamma\n");

    // Line-selection variant: stage only the replacement line. Reset the
    // index back to HEAD first (checkout would restore from the staged
    // index and leave nothing to diff).
    git(dir, "reset", "-q", "HEAD", "--", "plain.txt");
    const lines2 = parseUnifiedDiff(git(dir, "diff"));
    const addIdx = lines2.findIndex((l) => l.type === "add");
    const linePatch = buildFilePatchFromLines(lines2, "plain.txt", new Set([addIdx]))!;
    const lineText = serializeSelectivePatch(linePatch, true);
    // Unselected deletions ride along as context so git has a full preimage.
    expect(lineText).toBe(
      "--- a/plain.txt\n+++ b/plain.txt\n@@ -1,3 +1,4 @@\n alpha\n beta\n+BETA\n gamma\n"
    );
    gitApplyToIndex(dir, lineText);
    expect(git(dir, "show", ":plain.txt")).toBe("alpha\nbeta\nBETA\ngamma\n");
  });

  it("reproduces missing-newline markers so EOF hunks actually apply", () => {
    const dir = initRepo();
    commitFile(dir, "eof.txt", "first\nsecond");
    writeFileSync(join(dir, "eof.txt"), "first\nSECOND");

    const lines = parseUnifiedDiff(git(dir, "diff"));
    const del = lines.find((l) => l.type === "del")!;
    const add = lines.find((l) => l.type === "add")!;
    expect(del.noNewline).toBe(true);
    expect(add.noNewline).toBe(true);

    const patch = buildFilePatchForHunk(lines, "eof.txt", indexOfHunkHeader(lines))!;
    const text = serializeSelectivePatch(patch, true);
    expect(text).toBe(
      [
        "--- a/eof.txt",
        "+++ b/eof.txt",
        "@@ -1,2 +1,2 @@",
        " first",
        "-second",
        "\\ No newline at end of file",
        "+SECOND",
        "\\ No newline at end of file",
      ].join("\n") + "\n"
    );
    gitApplyToIndex(dir, text);
    const staged = git(dir, "show", ":eof.txt");
    expect(staged).toBe("first\nSECOND");
    expect(staged.endsWith("\n")).toBe(false);
  });

  it("keeps a missing trailing newline when the marker follows a context row", () => {
    const dir = initRepo();
    commitFile(dir, "ctx.txt", "one\ntwo\nthree");
    writeFileSync(join(dir, "ctx.txt"), "ONE\ntwo\nthree");

    const lines = parseUnifiedDiff(git(dir, "diff"));
    const ctx = lines.filter((l) => l.type === "ctx");
    expect(ctx[ctx.length - 1].noNewline).toBe(true);

    const patch = buildFilePatchForHunk(lines, "ctx.txt", indexOfHunkHeader(lines))!;
    const text = serializeSelectivePatch(patch, true);
    expect(text.endsWith(" three\n\\ No newline at end of file\n")).toBe(true);
    gitApplyToIndex(dir, text);
    const staged = git(dir, "show", ":ctx.txt");
    expect(staged).toBe("ONE\ntwo\nthree");
    expect(staged.endsWith("\n")).toBe(false);
  });

  it("keeps CRLF bytes intact through the whole pipeline", () => {
    const dir = initRepo();
    commitFile(dir, "crlf.txt", "one\r\ntwo\r\nthree\r\n");
    writeFileSync(join(dir, "crlf.txt"), "one\r\nTWO\r\nthree\r\n");

    const lines = parseUnifiedDiff(git(dir, "diff"));
    const patch = buildFilePatchForHunk(lines, "crlf.txt", indexOfHunkHeader(lines))!;
    const text = serializeSelectivePatch(patch, true);
    expect(text).toBe(
      "--- a/crlf.txt\n+++ b/crlf.txt\n@@ -1,3 +1,3 @@\n one\r\n-two\r\n+TWO\r\n three\r\n"
    );
    gitApplyToIndex(dir, text);
    expect(git(dir, "show", ":crlf.txt")).toBe("one\r\nTWO\r\nthree\r\n");
  });

  it("deletes the index entry via +++ /dev/null instead of staging an empty blob", () => {
    const dir = initRepo();
    commitFile(dir, "gone.txt", "keep me\ngone soon\n");
    unlinkSync(join(dir, "gone.txt"));

    const lines = parseUnifiedDiff(git(dir, "diff"));
    expect(lines.find((l) => l.content.startsWith("+++"))?.content).toBe("+++ /dev/null");

    const patch = buildFilePatchForHunk(lines, "gone.txt", indexOfHunkHeader(lines))!;
    expect(patch.new_path).toBe("/dev/null");
    const text = serializeSelectivePatch(patch, true);
    expect(text).toBe(
      "--- a/gone.txt\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-keep me\n-gone soon\n"
    );

    gitApplyToIndex(dir, text);
    expect(git(dir, "ls-files").split("\n")).not.toContain("gone.txt");
    expect(gitQuiet(dir, "show", ":gone.txt")).toBe(false);
    // Worktree untouched by --cached.
    expect(git(dir, "status", "--porcelain")).toContain("D  gone.txt");
  });

  it("creates index entries for intent-to-add files via --- /dev/null", () => {
    const dir = initRepo();
    commitFile(dir, "base.txt", "anchor\n");
    writeFileSync(join(dir, "fresh.txt"), "hola\nhey\n");
    git(dir, "add", "--intent-to-add", "fresh.txt");

    const raw = git(dir, "diff");
    const lines = parseUnifiedDiff(raw);
    expect(lines.some((l) => l.content === "--- /dev/null")).toBe(true);

    // The fresh-file hunk is the second one in the diff (after base.txt's
    // no-op section); find ITS header, not the first.
    const freshHeader = lines.findIndex(
      (l) => l.type === "hdr" && l.content.startsWith("@@ -0,0")
    );
    expect(freshHeader).toBeGreaterThan(-1);
    const patch = buildFilePatchForHunk(lines, "fresh.txt", freshHeader)!;
    expect(patch.old_path).toBe("/dev/null");
    expect(patch.new_path).toBe("fresh.txt");
    const text = serializeSelectivePatch(patch, true);
    expect(text).toBe("--- /dev/null\n+++ b/fresh.txt\n@@ -0,0 +1,2 @@\n+hola\n+hey\n");

    gitApplyToIndex(dir, text);
    expect(git(dir, "show", ":fresh.txt")).toBe("hola\nhey\n");
    // The anchor file is unaffected.
    expect(git(dir, "ls-files").split("\n")).toEqual(expect.arrayContaining(["base.txt"]));
    expect(readFileSync(join(dir, "fresh.txt"), "utf8")).toBe("hola\nhey\n");
  });

  it("discards a hunk or selected lines in the working tree without touching the index", () => {
    const dir = initRepo();
    commitFile(dir, "plain.txt", "alpha\nbeta\ngamma\n");
    writeFileSync(join(dir, "plain.txt"), "alpha\nBETA\nextra\ngamma\n");

    const lines = parseUnifiedDiff(git(dir, "diff"));
    const extraIdx = lines.findIndex((l) => l.type === "add" && l.content === "+extra");
    expect(extraIdx).toBeGreaterThan(-1);

    const linePatch = buildFilePatchFromLines(lines, "plain.txt", new Set([extraIdx]))!;
    const lineReverse = serializeWorktreeReversePatch(linePatch);
    gitApplyToWorktree(dir, lineReverse);
    expect(readFileSync(join(dir, "plain.txt"), "utf8")).toBe("alpha\nBETA\ngamma\n");
    expect(git(dir, "show", ":plain.txt")).toBe("alpha\nbeta\ngamma\n");

    // Now discard the remaining hunk completely.
    const lines2 = parseUnifiedDiff(git(dir, "diff"));
    const hunkPatch = buildFilePatchForHunk(lines2, "plain.txt", indexOfHunkHeader(lines2))!;
    const hunkReverse = serializeWorktreeReversePatch(hunkPatch);
    gitApplyToWorktree(dir, hunkReverse);
    expect(readFileSync(join(dir, "plain.txt"), "utf8")).toBe("alpha\nbeta\ngamma\n");
  });

  it("handles /dev/null files when discarding created and deleted files in the working tree", () => {
    const dir = initRepo();
    commitFile(dir, "gone.txt", "keep me\ngone soon\n");
    unlinkSync(join(dir, "gone.txt"));

    // Deleted file: restoring selected line recreates the file via --- /dev/null.
    const delLines = parseUnifiedDiff(git(dir, "diff"));
    const keepIdx = delLines.findIndex((l) => l.type === "del" && l.content === "-keep me");
    const restorePatch = buildFilePatchFromLines(delLines, "gone.txt", new Set([keepIdx]))!;
    expect(restorePatch.new_path).toBe("/dev/null");
    const restoreReverse = serializeWorktreeReversePatch(restorePatch);
    expect(restoreReverse).toBe("--- /dev/null\n+++ b/gone.txt\n@@ -0,0 +1,1 @@\n+keep me\n");
    gitApplyToWorktree(dir, restoreReverse);
    expect(readFileSync(join(dir, "gone.txt"), "utf8")).toBe("keep me\n");

    // Created file: partial discard keeps file, full discard deletes it via +++ /dev/null.
    writeFileSync(join(dir, "fresh.txt"), "hola\nhey\n");
    git(dir, "add", "--intent-to-add", "fresh.txt");
    const addLines = parseUnifiedDiff(git(dir, "diff", "--", "fresh.txt"));
    const heyIdx = addLines.findIndex((l) => l.type === "add" && l.content === "+hey");
    const partialAdd = buildFilePatchFromLines(addLines, "fresh.txt", new Set([heyIdx]))!;
    expect(partialAdd.old_path).toBe("/dev/null");
    const partialReverse = serializeWorktreeReversePatch(partialAdd);
    expect(partialReverse).toBe("--- a/fresh.txt\n+++ b/fresh.txt\n@@ -1,2 +1,1 @@\n hola\n-hey\n");
    gitApplyToWorktree(dir, partialReverse);
    expect(readFileSync(join(dir, "fresh.txt"), "utf8")).toBe("hola\n");

    const addLines2 = parseUnifiedDiff(git(dir, "diff", "--", "fresh.txt"));
    const fullAdd = buildFilePatchForHunk(addLines2, "fresh.txt", indexOfHunkHeader(addLines2))!;
    const fullReverse = serializeWorktreeReversePatch(fullAdd);
    expect(fullReverse).toBe("--- a/fresh.txt\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-hola\n");
    gitApplyToWorktree(dir, fullReverse);
    expect(existsSync(join(dir, "fresh.txt"))).toBe(false);
  });
});
