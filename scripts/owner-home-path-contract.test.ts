import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";

/**
 * No tracked file may carry the owner's home folder. The repository is
 * public; a path such as `/Users/<owner>/Code/...` names the person and lays
 * out their disk, and it also makes a command or a test work on one machine
 * only. Prose says "this repository", a command takes `--project-root "$PWD"`,
 * a fixture uses a neutral home such as `/Users/someone`, and a test that needs
 * a real sibling checkout finds it with `findSibling` (scripts/vendor-crates.mjs)
 * or `tool_install::find_sibling`.
 *
 * The needle is assembled at run time so this file does not match itself. It
 * covers `/Users/<owner>`, `/home/<owner>`, `C:\Users\<owner>` and the dashed
 * form a Claude project directory takes (`-Users-<owner>-`), in any case.
 */
const OWNER = ["bha", "rath"].join("");
const PATTERN = `[-/\\\\](users|home)[-/\\\\]{1,2}${OWNER}([^a-z0-9_]|$)`;

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));

/**
 * Tracked files under `cwd` whose working-tree content matches. `git grep`
 * exits 1 when nothing matches; anything else that is not 0 is a scan that did
 * not run, and that must fail rather than read as clean.
 */
function trackedFilesWithOwnerHome(cwd: string): string[] {
  const result = spawnSync("git", ["grep", "-l", "-i", "-E", "-e", PATTERN], {
    cwd,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  expect(result.error, "git grep could not start").toBeUndefined();
  if (result.status === 1) return [];
  expect(result.status, `git grep failed: ${result.stderr}`).toBe(0);
  return result.stdout.split("\n").filter(Boolean);
}

const fixtures: string[] = [];
afterAll(() => {
  for (const dir of fixtures) rmSync(dir, { recursive: true, force: true });
});

describe("the owner's home folder", () => {
  it("the scan finds each spelling it claims to cover, and nothing neutral", () => {
    // A guard whose pattern matches nothing passes on every tree; prove the
    // exact invocation hits a planted file before trusting its silence.
    const dir = mkdtempSync(path.join(tmpdir(), "owner-home-"));
    fixtures.push(dir);
    const git = (...args: string[]) => {
      const r = spawnSync("git", args, { cwd: dir, encoding: "utf8" });
      expect(r.status, `git ${args.join(" ")}: ${r.stderr}`).toBe(0);
    };
    git("init", "-q");
    const spellings: Record<string, string> = {
      "posix.txt": `cd /Users/${OWNER}/Code/x\n`,
      "bare.txt": `HOME=/Users/${OWNER}\n`,
      "linux.txt": `/home/${OWNER}/.cargo/bin\n`,
      "windows.txt": `C:\\Users\\${OWNER}\\AppData\n`,
      "slug.txt": `~/.claude/projects/-Users-${OWNER}-Code-x\n`,
      "upper.txt": `/USERS/${OWNER.toUpperCase()}/x\n`,
      "file-url.md": `[a](file:///Users/${OWNER}/Code/a.rs#L1)\n`,
    };
    const neutral: Record<string, string> = {
      "someone.txt": "/Users/someone/Code/x\n",
      "handle.txt": `https://github.com/${OWNER}vbcr/DevCouncil\n`,
      "longer.txt": `/Users/${OWNER}son/x\n`,
    };
    for (const [name, text] of Object.entries({ ...spellings, ...neutral })) {
      writeFileSync(path.join(dir, name), text);
    }
    writeFileSync(path.join(dir, "untracked.txt"), `/Users/${OWNER}/x\n`);
    git("add", "--", ...Object.keys(spellings), ...Object.keys(neutral));
    expect(trackedFilesWithOwnerHome(dir).sort()).toEqual(Object.keys(spellings).sort());
  });

  it("no tracked file in this repository contains it", () => {
    expect(trackedFilesWithOwnerHome(REPO_ROOT)).toEqual([]);
  });
});
