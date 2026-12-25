// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { ignoreRulesFor } from "./ignoreRules";

describe("ignoreRulesFor", () => {
  it("offers the file, its extension and its folder", () => {
    expect(ignoreRulesFor("dist/assets/app.min.js")).toEqual([
      { kind: "file", label: "Ignore this file", pattern: "/dist/assets/app.min.js" },
      { kind: "extension", label: "Ignore all .js files", pattern: "*.js" },
      { kind: "folder", label: "Ignore folder dist/assets/", pattern: "/dist/assets/" },
    ]);
  });

  it("offers no extension for a dotfile, a bare name or a trailing dot, and no folder at the root", () => {
    for (const path of [".env", "Makefile", "odd."]) {
      expect(ignoreRulesFor(path).map((rule) => rule.kind)).toEqual(["file"]);
    }
    expect(ignoreRulesFor(".env.local").map((rule) => rule.pattern)).toEqual(["/.env.local", "*.local"]);
  });

  it("escapes a backslash in a name", () => {
    expect(ignoreRulesFor("back\\slash.txt")[0].pattern).toBe("/back\\\\slash.txt");
  });

  it("offers nothing for a name that one line of text cannot hold", () => {
    for (const path of ["", "a\nb", "a\rb", "bad\ufffd.txt"]) expect(ignoreRulesFor(path)).toEqual([]);
  });
});

describe("the rules, as Git reads them", () => {
  let repo = "";
  const git = (args: string[], input?: string) => spawnSync("git", args, { cwd: repo, input, encoding: "utf8" });
  const ignored = (pattern: string, path: string) => {
    writeFileSync(join(repo, ".gitignore"), `${pattern}\n`);
    // Given on stdin, so no shell or file system has a say in the name.
    const run = git(["check-ignore", "--no-index", "-z", "--stdin"], `${path}\0`);
    expect(run.status, run.stderr).toBeLessThan(2);
    return run.status === 0;
  };

  beforeAll(() => {
    repo = mkdtempSync(join(tmpdir(), "ignore-rules-"));
    expect(git(["init", "-q"]).status).toBe(0);
  });
  afterAll(() => rmSync(repo, { recursive: true, force: true }));

  // Git on Windows reads a backslash as a folder separator, so no file there has one in its name.
  const backslash = process.platform === "win32" ? [] : ["back\\slash.txt"];
  it.each(["star*.txt", "q?.txt", "[1].txt", "!keep.txt", "#note.txt", "end .t ", ...backslash, "ü/a b.txt"])(
    "every rule for %j matches it",
    (path) => {
      for (const { pattern } of ignoreRulesFor(path)) expect(ignored(pattern, path), pattern).toBe(true);
    },
  );

  it("the file and folder rules match nothing else", () => {
    const [file, , folder] = ignoreRulesFor("out/a*.log");
    expect(ignored(file.pattern, "out/ab.log")).toBe(false);
    expect(ignored(file.pattern, "sub/out/a*.log")).toBe(false);
    expect(ignored(folder.pattern, "sub/out/x")).toBe(false);
    expect(ignored(ignoreRulesFor("debug.log")[0].pattern, "sub/debug.log")).toBe(false);
  });
});
