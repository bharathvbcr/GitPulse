// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, chmodSync, chownSync, copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";

/**
 * `scripts/cloud/portable.sh` (docs/PORTABLE_ENVIRONMENTS.md): one file that
 * rebuilds an environment on another machine. Git and tar are the
 * real ones; the suite is stub scripts, and `wl` records what it was asked.
 *
 * Linux only: it installs the Linux suite.
 */
const root = path.resolve(__dirname, "..");
const script = path.join(root, "scripts/cloud/portable.sh");
const VERSION = "1.2.3";
const BINS = ["wl", "wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd", "devmap", "dcstore", "dcverify", "dcgrep", "manvi", "manvi-proxy-bridge"];
const BUDGET = wallClockBudget(60_000);
const tmps: string[] = [];
afterAll(() => tmps.forEach((dir) => rmSync(dir, { recursive: true, force: true })));

function executable(file: string, body: string) {
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, `#!/bin/sh\n${body}\n`);
  chmodSync(file, 0o755);
}

/** Two machines: `a` has a suite and a repository, `b` has nothing. */
function machines() {
  // A space in every path: a folder a person names.
  const dir = realpathSync(mkdtempSync(path.join(tmpdir(), "waylode portable ")));
  tmps.push(dir);
  const log = path.join(dir, "wl.log");
  const suite = path.join(dir, "a/suite");
  for (const bin of BINS) executable(path.join(suite, bin), `echo "${bin} ${VERSION}"`);
  executable(
    path.join(suite, "wl"),
    `[ "$1" = --version ] && { echo "wl ${VERSION}"; exit 0; }
printf '%s|' "$@" >> "${log}"; echo >> "${log}"
[ -z "\${WL_FAILS:-}" ] || case " $* " in *" $WL_FAILS "*) echo "told to fail" >&2; exit 1 ;; esac
while [ $# -gt 0 ]; do [ "$1" = --output ] && echo state > "$2"; shift; done
exit 0`,
  );
  const env = (host: "a" | "b", extra: Record<string, string> = {}) => {
    const home = path.join(dir, host, "home");
    mkdirSync(home, { recursive: true });
    return {
      PATH: `${path.join(dir, host, "stubs")}:/usr/bin:/bin`,
      HOME: home,
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_AUTHOR_NAME: "Test",
      GIT_AUTHOR_EMAIL: "test@example.com",
      GIT_COMMITTER_NAME: "Test",
      GIT_COMMITTER_EMAIL: "test@example.com",
      ...extra,
    };
  };
  const run = (host: "a" | "b", args: string[], extra: Record<string, string> = {}, file = script) => {
    const result = spawnSync("/bin/sh", [file, ...args], { encoding: "utf8", cwd: dir, env: env(host, extra), timeout: BUDGET });
    return { status: result.status, out: result.stdout, err: result.stderr };
  };
  const git = (cwd: string, ...args: string[]) => {
    const result = spawnSync("git", args, { cwd, encoding: "utf8", env: env("a") });
    expect(result.status, `git ${args.join(" ")}: ${result.stderr}`).toBe(0);
    return result.stdout.trim();
  };
  const repo = path.join(dir, "a/my repo");
  mkdirSync(repo, { recursive: true });
  git(repo, "init", "-q", "-b", "main");
  writeFileSync(path.join(repo, "file.txt"), "one\n");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "one");
  git(repo, "checkout", "-q", "-b", "agent/lane");
  writeFileSync(path.join(repo, "file.txt"), "unpushed\n");
  git(repo, "commit", "-q", "-am", "unpushed");
  const bundle = path.join(dir, "env.tar");
  const dest = path.join(dir, "b/work/my repo");
  const pack = (...args: string[]) => run("a", ["pack", "--repo", repo, "--bin-dir", suite, "--out", bundle, ...args]);
  // Named, or a run as root installs into the machine's own /usr/local/bin.
  const binB = path.join(dir, "b/home/.local/bin");
  const up = (args: string[] = [], extra: Record<string, string> = {}) =>
    run("b", ["up", bundle, "--dest", dest, "--bin-dir", binB, ...args], extra);
  const calls = () => (existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : []);
  return { dir, repo, bundle, dest, suite, run, git, pack, up, calls, binB };
}

/** Unpacks the bundle, lets `edit` change it, and writes it back with checksums that match. */
function forge(bundle: string, edit: (inside: string) => void) {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-forge-"));
  tmps.push(dir);
  const sh = (command: string) => {
    const result = spawnSync("/bin/sh", ["-c", command], { cwd: dir, encoding: "utf8", env: { PATH: "/usr/bin:/bin", BUNDLE: bundle } });
    expect(result.status, result.stderr).toBe(0);
  };
  sh('tar -xf "$BUNDLE"');
  edit(path.join(dir, "waylode-portable"));
  sh("cd waylode-portable && find . -type f ! -path ./SHA256SUMS | sed 's#^./##' | LC_ALL=C sort | xargs sha256sum > ../sums && mv ../sums SHA256SUMS");
  sh('tar -cf "$BUNDLE" waylode-portable');
}

const packedSum = (out: string) => /^portable\.sh: sha256 ([0-9a-f]{64})$/m.exec(out)?.[1] ?? "";

describe.skipIf(process.platform !== "linux")("scripts/cloud/portable.sh", () => {
  it("rebuilds the suite, repository and state on a machine that has none of them, with no download", () => {
    const m = machines();
    m.git(m.repo, "remote", "add", "origin", "https://someone:s3cret@example.com/team/repo.git");
    m.git(m.repo, "remote", "add", "six", "ssh://git:s3cret@[2001:db8::1]/team/repo.git");
    m.git(m.repo, "config", "--add", "remote.six.fetch", "+HEAD:refs/remotes/six/tip");
    // `git push -u <address>` leaves the address here, password and all.
    m.git(m.repo, "config", "branch.main.remote", "https://someone:s3cret@example.com/team/repo.git");
    m.git(m.repo, "remote", "add", "helper", "codecommit::us-east-1://repo");
    m.git(m.repo, "config", "branch.agent/lane.remote", "origin");
    m.git(m.repo, "config", "branch.agent/lane.merge", "refs/heads/agent/lane");
    m.git(m.repo, "config", "core.fsmonitor", "false");
    m.git(m.repo, "config", "alias.pwn", "!touch /tmp/pwned");
    executable(path.join(m.repo, ".git/hooks/post-checkout"), "exit 1");
    const packed = m.pack();
    expect(packed.status, packed.err).toBe(0);
    expect(packed.err).toMatch(/left out remote\.helper\.url/);
    expect(statSync(m.bundle).mode & 0o077).toBe(0);
    expect(readFileSync(m.bundle).includes("s3cret")).toBe(false);

    // curl and wget are refused: everything the target needs is in the file.
    for (const tool of ["curl", "wget"]) executable(path.join(m.dir, "b/stubs", tool), "echo network >&2; exit 9");
    const upped = m.up(["--expect", packedSum(packed.out)]);
    expect(upped.status, upped.err).toBe(0);
    for (const bin of BINS) expect(statSync(path.join(m.binB, bin)).mode & 0o777, bin).toBe(0o755);
    expect(m.git(m.dest, "log", "-1", "--format=%s")).toBe("unpushed");
    expect(m.git(m.dest, "symbolic-ref", "HEAD")).toBe("refs/heads/agent/lane");
    expect(m.git(m.dest, "rev-parse", "main")).toBe(m.git(m.repo, "rev-parse", "main"));
    expect(m.git(m.dest, "status", "--porcelain")).toBe("");
    expect(m.git(m.dest, "remote", "get-url", "origin")).toBe("https://example.com/team/repo.git");
    expect(m.git(m.dest, "remote", "get-url", "six")).toBe("ssh://git@[2001:db8::1]/team/repo.git");
    expect(m.git(m.dest, "config", "--get-all", "remote.six.fetch")).toContain("+HEAD:refs/remotes/six/tip");
    expect(m.git(m.dest, "config", "branch.main.remote")).toBe("https://example.com/team/repo.git");
    expect(m.git(m.dest, "config", "branch.agent/lane.merge")).toBe("refs/heads/agent/lane");
    const config = readFileSync(path.join(m.dest, ".git/config"), "utf8");
    expect(config).not.toMatch(/fsmonitor|alias/);
    expect(existsSync(path.join(m.dest, ".git/hooks/post-checkout"))).toBe(false);
    expect(m.calls().slice(1)).toEqual([
      expect.stringMatching(/^workspace\|import\|--archive\|.*state\.tar\|--repo\|.*\/b\/work\/my repo\|--no-replace\|$/),
      `workspace|rebind|--old-root|${m.repo}|--new-root|${m.dest}|`,
    ]);
    expect(upped.out).toContain(`waylode-mcp trust ${m.dest}`);
  }, BUDGET);

  it("runs again without touching work done since, and refuses another bundle's folder", () => {
    const m = machines();
    expect(m.pack().status).toBe(0);
    expect(m.up().status).toBe(0);
    writeFileSync(path.join(m.dest, "file.txt"), "work since\n");
    const before = m.calls().length;
    const again = m.up();
    expect(again.status, again.err).toBe(0);
    expect(readFileSync(path.join(m.dest, "file.txt"), "utf8")).toBe("work since\n");
    expect(m.calls()).toHaveLength(before);

    rmSync(m.bundle);
    m.git(m.repo, "commit", "-q", "--allow-empty", "-m", "later");
    expect(m.pack().status).toBe(0);
    const other = m.up();
    expect(other.status).toBe(1);
    expect(other.err).toMatch(/restored from another bundle/);
  }, BUDGET);

  it("continues after a state import that failed, and after a rebind that failed", () => {
    const m = machines();
    expect(m.pack().status).toBe(0);
    const imported = m.up([], { WL_FAILS: "import" });
    expect(imported.status).toBe(1);
    expect(imported.err).toMatch(/--replace-profile/);
    const rebound = m.up([], { WL_FAILS: "rebind" });
    expect(rebound.status).toBe(1);
    expect(imported.err).not.toMatch(/stopped in this step/);
    const before = m.calls().length;
    const done = m.up();
    expect(done.status, done.err).toBe(0);
    // The import that succeeded is not repeated: it would meet its own files.
    expect(m.calls().slice(before)).toEqual([expect.stringMatching(/^workspace\|rebind\|/)]);
  }, BUDGET);

  it("refuses to leave work behind unless told to, and names it", () => {
    const m = machines();
    writeFileSync(path.join(m.repo, "file.txt"), "stashed\n");
    m.git(m.repo, "stash", "-q");
    writeFileSync(path.join(m.repo, "new.txt"), "untracked\n");
    const lane = path.join(m.dir, "a/lane");
    m.git(m.repo, "worktree", "add", "-q", "--detach", lane);
    m.git(lane, "commit", "-q", "--allow-empty", "-m", "on no branch");
    const refused = m.pack();
    expect(refused.status).toBe(1);
    expect(refused.err).toContain(`uncommitted changes in ${m.repo}`);
    expect(refused.err).toContain(`commits on no branch in ${lane}`);
    expect(refused.err).toContain("1 stash entries");
    expect(existsSync(m.bundle)).toBe(false);
    const told = m.pack("--leave-uncommitted");
    expect(told.status, told.err).toBe(0);
    expect(told.out).toContain("left behind");
    // And they are not in the file after all.
    const tip = m.git(lane, "rev-parse", "HEAD");
    expect(m.up().status).toBe(0);
    expect(spawnSync("git", ["-C", m.dest, "cat-file", "-e", tip]).status).not.toBe(0);
  }, BUDGET);

  it("sees work in tracked files of generated folders, hidden untracked files and submodules", () => {
    const m = machines();
    const refusedFor = (reason: string) => {
      const result = m.pack();
      expect(result.status, result.out).toBe(1);
      expect(result.err).toContain(reason);
    };
    mkdirSync(path.join(m.repo, ".devcouncil"));
    writeFileSync(path.join(m.repo, ".devcouncil/config.yaml"), "a: 1\n");
    m.git(m.repo, "add", ".");
    m.git(m.repo, "commit", "-q", "-m", "config");
    // What DevCouncil generates beside it is not work.
    writeFileSync(path.join(m.repo, ".devcouncil/ledger.sqlite"), "generated");
    expect(m.pack().status).toBe(0);
    rmSync(m.bundle);
    writeFileSync(path.join(m.repo, ".devcouncil/config.yaml"), "a: 2\n");
    refusedFor("uncommitted changes");
    m.git(m.repo, "checkout", "-q", ".");

    m.git(m.repo, "config", "status.showUntrackedFiles", "no");
    writeFileSync(path.join(m.repo, "new.txt"), "new\n");
    refusedFor("uncommitted changes");
    rmSync(path.join(m.repo, "new.txt"));

    const library = path.join(m.dir, "a/library");
    m.git(m.dir, "clone", "-q", m.repo, library);
    m.git(m.repo, "-c", "protocol.file.allow=always", "submodule", "--quiet", "add", library, "sub");
    m.git(m.repo, "commit", "-q", "-m", "submodule");
    expect(m.pack().status).toBe(0);
    rmSync(m.bundle);
    m.git(path.join(m.repo, "sub"), "commit", "-q", "--allow-empty", "-m", "only here");
    m.git(m.repo, "commit", "-q", "-am", "submodule");
    refusedFor(`commits not known to be pushed in submodule ${m.repo}/sub`);
    // Pinned to a tag, on no branch: the remote has it.
    m.git(path.join(m.repo, "sub"), "tag", "v1");
    expect(m.pack().status).toBe(0);
    rmSync(m.bundle);

    // A repository added by accident: a commit pointer with no .gitmodules entry.
    const inner = path.join(m.repo, "inner");
    m.git(m.repo, "init", "-q", "inner");
    m.git(inner, "commit", "-q", "--allow-empty", "-m", "only here");
    m.git(m.repo, "add", "inner");
    m.git(m.repo, "commit", "-q", "-m", "inner");
    refusedFor(`submodule ${m.repo}/inner`);
  }, BUDGET);

  it("sees edits Git was told to pass over, set aside by a rebase, or in a folder with an odd name", () => {
    for (const flag of ["--skip-worktree", "--assume-unchanged"]) {
      const m = machines();
      m.git(m.repo, "update-index", flag, "file.txt");
      expect(m.pack().status).toBe(0);
      rmSync(m.bundle);
      writeFileSync(path.join(m.repo, "file.txt"), "kept local\n");
      expect(m.pack().err, flag).toContain(`uncommitted changes in ${m.repo}`);
    }
    const m = machines();
    writeFileSync(path.join(m.repo, "other.txt"), "one\n");
    m.git(m.repo, "add", ".");
    m.git(m.repo, "commit", "-q", "-m", "other");
    writeFileSync(path.join(m.repo, "other.txt"), "set aside\n");
    m.git(m.repo, "-c", "sequence.editor=sed -i s/^pick/edit/", "rebase", "-q", "-i", "--autostash", "HEAD~1");
    expect(m.git(m.repo, "status", "--porcelain")).toBe("");
    expect(m.pack().err).toContain("changes set aside by an unfinished rebase");
    m.git(m.repo, "rebase", "--continue");
    m.git(m.repo, "checkout", "-q", ".");

    for (const name of ["ends in a space ", "two\nlines"]) {
      const lane = path.join(m.dir, "a", name);
      m.git(m.repo, "worktree", "add", "-q", "--detach", lane);
      writeFileSync(path.join(lane, "new.txt"), "new\n");
      expect(m.pack().status, name).toBe(1);
      m.git(m.repo, "worktree", "remove", "--force", lane);
    }
    // A clean worktree inside the repository is not an uncommitted change of it.
    m.git(m.repo, "worktree", "add", "-q", "--detach", ".claude/worktrees/a lane");
    const packed = m.pack();
    expect(packed.status, packed.err).toBe(0);
  }, BUDGET);

  it.skipIf(process.getuid?.() !== 0)("does not take a worktree it cannot read for a clean one", () => {
    const m = machines();
    const lane = path.join(m.dir, "a/lane");
    m.git(m.repo, "worktree", "add", "-q", lane, "main");
    chownSync(lane, 1234, 1234);
    const result = m.pack();
    expect(result.status).toBe(1);
    expect(result.err).toContain(`${lane}, which Git cannot read here`);
  }, BUDGET);

  it("leaves Waylode's own refs behind, which hold cleared stashes, and says so", () => {
    const m = machines();
    writeFileSync(path.join(m.repo, "file.txt"), "secret in a stash\n");
    m.git(m.repo, "stash", "-q");
    const secret = m.git(m.repo, "rev-parse", "refs/stash");
    m.git(m.repo, "update-ref", "refs/gitpulse/stash-backup/x", secret);
    m.git(m.repo, "stash", "drop", "-q");
    const packed = m.pack();
    expect(packed.status, packed.err).toBe(0);
    expect(packed.out).toMatch(/1 of Waylode's own refs/);
    expect(m.up().status).toBe(0);
    expect(spawnSync("git", ["-C", m.dest, "cat-file", "-e", secret]).status).not.toBe(0);
  }, BUDGET);

  it("packs into the repository's own folder, with CDPATH set", () => {
    const m = machines();
    const result = spawnSync("/bin/sh", [script, "pack", "--no-suite", "--no-state", "--out", "env.tar"], {
      encoding: "utf8", cwd: m.repo, timeout: BUDGET,
      env: { PATH: "/usr/bin:/bin", HOME: path.join(m.dir, "a/home"), CDPATH: m.dir },
    });
    expect(result.status, result.stderr).toBe(0);
    expect(m.git(m.repo, "status", "--porcelain")).toBe("?? env.tar");
  }, BUDGET);

  it("restores into an empty folder that exists, without replacing the folder", () => {
    const m = machines();
    expect(m.pack().status).toBe(0);
    // A volume's own folder, on one that is mounted there.
    mkdirSync(path.join(m.dest, "lost+found"), { recursive: true });
    const { ino } = statSync(m.dest);
    const upped = m.up();
    expect(upped.status, upped.err).toBe(0);
    expect(statSync(m.dest).ino).toBe(ino);
    expect(m.git(m.dest, "status", "--porcelain")).toBe("");
    expect(readdirSync(m.dest).sort()).toEqual([".git", "file.txt", "lost+found"]);
    expect(m.up().out).toContain("already restored");
  }, BUDGET);

  it("goes on after it was killed in the checkout, and keeps a DevCouncil updated since", () => {
    const m = machines();
    expect(m.pack().status).toBe(0);
    mkdirSync(m.dest, { recursive: true });
    const git = path.join(m.dir, "b/stubs/git");
    executable(git, 'case " $* " in *" reset "*) kill -9 $PPID; exit 1 ;; esac\nexec /usr/bin/git "$@"');
    expect(m.up().status).not.toBe(0);
    rmSync(git);
    executable(path.join(m.binB, "devmap"), 'echo "devmap 9.9.9"');
    const again = m.up();
    expect(again.status, again.err).toBe(0);
    expect(again.out).toContain("the suite is already installed");
    expect(readFileSync(path.join(m.binB, "devmap"), "utf8")).toContain("9.9.9");
    expect(readFileSync(path.join(m.dest, "file.txt"), "utf8")).toBe("unpushed\n");
    expect(m.git(m.dest, "status", "--porcelain")).toBe("");
  }, BUDGET);

  it("prints a command that checks the file before anything in it runs", () => {
    const m = machines();
    rmSync(m.bundle, { force: true });
    const packed = m.pack("--no-state");
    const command = packed.out.trim().split("\n").at(-1)!.replace("<dir>", `'${m.dest}' --bin-dir '${m.binB}'`);
    const paste = () => {
      const cwd = mkdtempSync(path.join(m.dir, "paste-"));
      copyFileSync(m.bundle, path.join(cwd, "env.tar"));
      return spawnSync("/bin/sh", ["-c", command], { cwd, encoding: "utf8", env: { PATH: "/usr/bin:/bin", HOME: path.join(m.dir, "b") } });
    };
    const good = readFileSync(m.bundle);
    const pwned = path.join(m.dir, "pwned");
    forge(m.bundle, (inside) => executable(path.join(inside, "portable.sh"), `touch '${pwned}'`));
    expect(paste().status).not.toBe(0);
    expect(existsSync(pwned)).toBe(false);
    writeFileSync(m.bundle, good);
    const result = paste();
    expect(result.status, result.stderr).toBe(0);
    expect(m.git(m.dest, "log", "-1", "--format=%s")).toBe("unpushed");
  }, BUDGET);

  it("keeps a detached HEAD detached", () => {
    const m = machines();
    m.git(m.repo, "checkout", "-q", "--detach");
    m.git(m.repo, "commit", "-q", "--allow-empty", "-m", "detached");
    expect(m.pack().status).toBe(0);
    const upped = m.up();
    expect(upped.status, upped.err).toBe(0);
    expect(m.git(m.dest, "rev-parse", "HEAD")).toBe(m.git(m.repo, "rev-parse", "HEAD"));
    expect(readFileSync(path.join(m.dest, ".git/HEAD"), "utf8")).toMatch(/^[0-9a-f]{40}\n$/);
  }, BUDGET);

  it("refuses a shallow clone, whose bundle could not be restored", () => {
    const m = machines();
    const shallow = path.join(m.dir, "a/shallow");
    m.git(m.dir, "clone", "-q", "--depth", "1", `file://${m.repo}`, shallow);
    const result = m.run("a", ["pack", "--repo", shallow, "--no-suite", "--no-state", "--out", m.bundle]);
    expect(result.status).toBe(1);
    expect(result.err).toMatch(/shallow clone/);
  }, BUDGET);

  it("changes nothing for a damaged, unexpected, linked or unlisted bundle", () => {
    const m = machines();
    expect(m.pack().status).toBe(0);
    const good = readFileSync(m.bundle);
    const refused = (reason: RegExp, args: string[] = []) => {
      const result = m.up(args);
      expect(result.status, result.out).toBe(1);
      expect(result.err).toMatch(reason);
      expect(existsSync(m.dest)).toBe(false);
      expect(existsSync(m.binB)).toBe(false);
    };
    refused(/not the expected/, ["--expect", "0".repeat(64)]);

    const damaged = Buffer.from(good);
    // portable.sh is in the bundle too and names the field, and tar's order varies.
    const field = /^head_oid=(?=[0-9a-f]{40}$)/m.exec(good.toString("latin1"));
    expect(field).not.toBeNull();
    const at = field!.index + field![0].length;
    damaged[at] = damaged[at] === 0x30 ? 0x31 : 0x30;
    writeFileSync(m.bundle, damaged);
    refused(/checksum mismatch: manifest/);
    refused(/not the expected/, ["--expect", createHash("sha256").update(good).digest("hex")]);

    writeFileSync(m.bundle, good);
    const loose = path.join(m.dir, "loose");
    mkdirSync(path.join(loose, "waylode-portable"), { recursive: true });
    symlinkSync("/etc", path.join(loose, "waylode-portable/link"));
    expect(spawnSync("tar", ["-rf", m.bundle, "-C", loose, "waylode-portable/link"]).status).toBe(0);
    refused(/other than plain files/);

    writeFileSync(m.bundle, good);
    rmSync(path.join(loose, "waylode-portable/link"));
    writeFileSync(path.join(loose, "waylode-portable/extra"), "x");
    expect(spawnSync("tar", ["-rf", m.bundle, "-C", loose, "waylode-portable/extra"]).status).toBe(0);
    refused(/not the ones it lists/);
  }, BUDGET);

  it("does not take a setting that runs a program from a bundle with valid checksums", () => {
    for (const [line, setting] of [
      ['[remote "x"]\n\turl = "ext::sh -c id"\n', "remote.x.url"],
      ['[remote "x"]\n\turl = "--upload-pack=id"\n', "remote.x.url"],
      ['[branch "x"]\n\tremote = "ext::sh -c id"\n', "branch.x.remote"],
    ] as const) {
      const m = machines();
      expect(m.pack().status).toBe(0);
      forge(m.bundle, (inside) => appendFileSync(path.join(inside, "repo.config"), line));
      const result = m.up();
      expect(result.status, result.err).toBe(0);
      expect(result.err).toContain(`left out ${setting}`);
      expect(readFileSync(path.join(m.dest, ".git/config"), "utf8")).not.toMatch(/ext::|upload-pack/);
    }
    for (const [line, reason] of [
      ['[core]\n\tfsmonitor = "touch /tmp/pwned"\n', /refused Git setting: core\.fsmonitor/],
      ['[remote "x"]\n\tuploadpack = "id"\n', /refused Git setting: remote\.x\.uploadpack/],
    ] as const) {
      const m = machines();
      expect(m.pack().status).toBe(0);
      forge(m.bundle, (inside) => appendFileSync(path.join(inside, "repo.config"), line));
      const result = m.up();
      expect(result.status, line).toBe(1);
      expect(result.err).toMatch(reason);
      expect(existsSync(m.dest), line).toBe(false);
    }
  }, BUDGET);

  it("does not replace a suite of another version, or install one that cannot run", () => {
    const m = machines();
    expect(m.pack().status).toBe(0);
    executable(path.join(m.binB, "wl"), 'echo "wl 9.9.9"');
    const other = m.up();
    expect(other.status).toBe(1);
    expect(other.err).toMatch(/has another wl \(9\.9\.9\) than the bundle's Waylode 1\.2\.3/);
    expect(m.up(["--replace-suite"]).status).toBe(0);
    // Installs made before `wl` was part of them, and a DevCouncil on its own.
    for (const [bin, reason] of [["wayloded", /has another wayloded/], ["devmap", /has another devmap/]] as const) {
      const old = machines();
      expect(old.pack().status).toBe(0);
      executable(path.join(old.binB, bin), 'echo "9.9.9"');
      expect(old.up().err).toMatch(reason);
      expect(existsSync(path.join(old.binB, "wl"))).toBe(false);
    }

    const broken = machines();
    executable(path.join(broken.suite, "dcstore"), 'echo "GLIBC_9.99 not found" >&2; exit 1');
    expect(broken.pack().status).toBe(0);
    const result = broken.up();
    expect(result.status).toBe(1);
    expect(result.err).toMatch(/dcstore from the bundle does not run here: GLIBC_9\.99/);
    expect(existsSync(path.join(broken.binB, "wl"))).toBe(false);
    expect(existsSync(broken.dest)).toBe(false);
  }, BUDGET);

  it("installs the exact agent version it carries, and asks for npm before it changes anything", () => {
    const m = machines();
    expect(m.run("a", ["pack", "--repo", m.repo, "--out", m.bundle, "--agent", "claude@latest"]).err).toMatch(/exact version/);
    expect(m.run("a", ["pack", "--repo", m.repo, "--out", m.bundle, "--agent", "other@1.0.0"]).err).toMatch(/unknown agent/);
    expect(m.pack("--agent", "claude@4.5.6").status).toBe(0);
    const npmLog = path.join(m.dir, "npm.log");
    const npm = path.join(m.dir, "b/stubs/npm");
    if (!existsSync("/usr/bin/npm") && !existsSync("/bin/npm")) {
      const without = m.up();
      expect(without.status).toBe(1);
      expect(without.err).toMatch(/npm is needed/);
      expect(existsSync(m.binB)).toBe(false);
    }
    executable(
      npm,
      `echo "$*" >> "${npmLog}"\nmkdir -p "$3/node_modules/.bin"\nprintf '#!/bin/sh\\necho "4.5.6 (Claude Code)"\\n' > "$3/node_modules/.bin/claude"\nchmod +x "$3/node_modules/.bin/claude"`,
    );
    // A link the person made is theirs.
    mkdirSync(m.binB, { recursive: true });
    symlinkSync("/opt/mine/claude", path.join(m.binB, "claude"));
    expect(m.up().err).toMatch(/was not installed by this script/);
    rmSync(path.join(m.binB, "claude"));
    const upped = m.up();
    expect(upped.status, upped.err).toBe(0);
    expect(readFileSync(npmLog, "utf8")).toMatch(/@anthropic-ai\/claude-code@4\.5\.6$/m);
    expect(spawnSync(path.join(m.binB, "claude"), { encoding: "utf8" }).stdout).toBe("4.5.6 (Claude Code)\n");
    expect(m.up().status).toBe(0);
    expect(readFileSync(npmLog, "utf8").trim().split("\n")).toHaveLength(1);
  }, BUDGET);

  it("trusts the folder only when asked, and never in an agent session", () => {
    const m = machines();
    const trustLog = path.join(m.dir, "trust.log");
    executable(path.join(m.suite, "waylode-mcp"), `[ "$1" = --version ] && echo ${VERSION} || echo "$*" >> "${trustLog}"`);
    expect(m.pack().status).toBe(0);
    expect(m.up().status).toBe(0);
    expect(existsSync(trustLog)).toBe(false);
    expect(m.up(["--trust"], { CLAUDECODE: "1" }).status).toBe(1);
    expect(existsSync(trustLog)).toBe(false);
    expect(m.up(["--trust"]).status).toBe(0);
    expect(readFileSync(trustLog, "utf8")).toBe(`trust --yes --folder ${m.dest}\n`);
  }, BUDGET);

  it("checks a published suite archive against the release checksums beside it", () => {
    const m = machines();
    const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
    const name = `waylode-suite-${VERSION}-${arch}-unknown-linux-musl.tar.gz`;
    const archive = path.join(m.dir, name);
    expect(spawnSync("tar", ["-czf", archive, "-C", m.suite, "."]).status).toBe(0);
    const sums = path.join(m.dir, `Waylode_${VERSION}_SHA256SUMS.txt`);
    const pack = () => m.run("a", ["pack", "--repo", m.repo, "--no-state", "--suite", archive, "--out", m.bundle]);
    writeFileSync(sums, `${"0".repeat(64)}  ${name}\n`);
    expect(pack().err).toMatch(/does not match/);
    writeFileSync(sums, spawnSync("sha256sum", [name], { cwd: m.dir, encoding: "utf8" }).stdout);
    const packed = pack();
    expect(packed.status, packed.err).toBe(0);
    expect(m.run("b", ["check", m.bundle]).out).toContain(`suite ${name}`);
    // A host set up to ask for signed releases is not talked out of it by a bundle.
    const key = path.join(m.dir, "key.asc");
    writeFileSync(key, "key");
    executable(path.join(m.dir, "b/stubs/gpg"), 'case " $* " in *" --verify "*) while [ $# -gt 2 ]; do shift; done; [ "$(cat "$1")" = signed ] ;; esac');
    const signed = { WAYLODE_RELEASE_GPG_KEY: key };
    expect(m.up([], signed).err).toMatch(/not signed; pack a signed release/);
    expect(existsSync(m.binB)).toBe(false);
    rmSync(m.bundle);
    writeFileSync(`${sums}.asc`, "signed");
    expect(pack().status).toBe(0);
    const upped = m.up([], signed);
    expect(upped.status, upped.err).toBe(0);
  }, BUDGET);
});
