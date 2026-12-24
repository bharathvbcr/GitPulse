// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * `src-tauri/build.rs` watches git's index, so that the build id follows a
 * checkout and what is staged. A git command that writes the index makes the script stale
 * by its own doing, and the next build compiles the whole crate again.
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

const buildRs = readFileSync(fileURLToPath(new URL("../src-tauri/build.rs", import.meta.url)), "utf8");

/** The argument lists `emit_build_id` hands to git, `name` standing for a file it watches. */
const gitCalls = () => {
  const start = buildRs.indexOf("fn emit_build_id()");
  const body = buildRs.slice(start, buildRs.indexOf("\n}\n", start));
  return [...body.matchAll(/\bgit\(&\[([\s\S]*?)\]\)/g)].map((call) =>
    call[1]
      .split(",")
      .map((arg) => arg.trim())
      .filter(Boolean)
      .map((arg) => (arg === "name" ? "index" : JSON.parse(arg) as string)),
  );
};

let dir = "";
afterEach(() => {
  if (dir) rmSync(dir, { recursive: true, force: true });
  dir = "";
});

describe("the build script and git's index", () => {
  it("watches the index", () => {
    expect(buildRs).toContain('for name in ["HEAD", "index"]');
  });

  it("runs no git command that writes the index", () => {
    const calls = gitCalls();
    expect(calls.length).toBeGreaterThanOrEqual(3);
    expect(calls.some((args) => args.includes("status"))).toBe(true);

    dir = mkdtempSync(path.join(tmpdir(), "build-script-index-"));
    const git = (args: string[]) => execFileSync("git", args, { cwd: dir, stdio: "pipe" });
    git(["init", "-q", "."]);
    const file = path.join(dir, "file");
    writeFileSync(file, "same\n");
    git(["add", "file"]);
    git(["-c", "user.name=Build Script", "-c", "user.email=build@example.test", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "one"]);
    const index = path.join(dir, ".git", "index");
    const past = new Date(Date.now() - 60_000);

    let seconds = 0;
    /** Same content, new time: what a checkout or a copy leaves for git to refresh. */
    const indexTouchedBy = (args: string[]) => {
      git(["update-index", "--refresh"]);
      seconds += 1;
      utimesSync(file, past, new Date(past.getTime() + seconds * 1_000));
      utimesSync(index, past, past);
      // Read back: a file system may round the date it is given.
      const before = statSync(index, { bigint: true }).mtimeNs;
      git(args);
      return statSync(index, { bigint: true }).mtimeNs !== before;
    };

    // The control: without it the check below would pass on a git that never writes.
    expect(indexTouchedBy(["status", "--porcelain", "--untracked-files=no"])).toBe(true);
    for (const args of calls) {
      expect(indexTouchedBy(args), `git ${args.join(" ")}`).toBe(false);
    }
  });
});
