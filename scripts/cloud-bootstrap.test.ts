// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";

/**
 * The cloud/SSH bootstrap (docs/CLOUD_SESSIONS.md). Hermetic: every run gets a
 * temp HOME, a PATH of system dirs plus a stub dir, and stub `devmap`/`cargo`.
 * The things worth pinning: the hook is silent off-cloud, says "unavailable"
 * rather than nothing when devmap is missing, and setup.sh never reports
 * AVAILABLE for an install that did not happen.
 *
 * Skipped on Windows: both scripts are bash for Linux cloud and SSH hosts, and
 * the stubs are `#!/bin/bash` files the sandbox's system PATH cannot run there.
 */
const root = path.resolve(__dirname, "..");
const hook = path.join(root, "scripts/cloud/session-start.sh");
const setup = path.join(root, "scripts/cloud/setup.sh");
const tmps: string[] = [];
afterAll(() => tmps.forEach((d) => rmSync(d, { recursive: true, force: true })));

/**
 * Whether `pid` has exited. A killed process stays a zombie until its new
 * parent reaps it, and `kill(pid, 0)` succeeds on a zombie: under an init that
 * reaps slowly (a container's PID 1 can take a second) a child that was killed
 * read as alive. A zombie runs nothing, so it counts as exited.
 */
function exited(pid: number): boolean {
  try {
    process.kill(pid, 0);
  } catch {
    return true;
  }
  try {
    // /proc/<pid>/stat: "pid (comm) S ...", where comm may itself hold spaces or ")".
    const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
    return stat.slice(stat.lastIndexOf(")") + 2).startsWith("Z");
  } catch {
    return false;
  }
}

/** As root, setup.sh installs into the system layout under DEVMAP_SYSROOT, not under HOME. */
const asRoot = process.getuid?.() === 0;

function sandbox() {
  const dir = mkdtempSync(path.join(tmpdir(), "cloud-bootstrap-"));
  tmps.push(dir);
  const home = path.join(dir, "home");
  const stubs = path.join(dir, "stubs");
  mkdirSync(home);
  mkdirSync(stubs);
  const stub = (name: string, body: string) => {
    const p = path.join(stubs, name);
    writeFileSync(p, `#!/bin/bash\n${body}\n`);
    chmodSync(p, 0o755);
  };
  const run = (script: string, args: string[], env: Record<string, string> = {}, withStubs = true) =>
    spawnSync("/bin/bash", [script, ...args], {
      encoding: "utf8",
      timeout: 60_000,
      env: {
        PATH: `${withStubs ? `${stubs}:` : ""}/usr/bin:/bin`,
        HOME: home,
        DEVMAP_BIN_DIR: path.join(home, "bin"),
        DEVMAP_STATE_DIR: path.join(home, "state"),
        DEVMAP_SYSROOT: path.join(dir, "sysroot"),
        ...env,
      },
    });
  /** A devmap in the sandbox's install dir with a stamp, as setup.sh would leave it. */
  const installDevmap = (body: string, stamp?: string) => {
    mkdirSync(path.join(home, "bin"), { recursive: true });
    mkdirSync(path.join(home, "state"), { recursive: true });
    const p = path.join(home, "bin/devmap");
    writeFileSync(p, `#!/bin/bash\nif [ "$1" = --version ]; then echo "devmap 9.9.9"; exit 0; fi\n${body}\n`);
    chmodSync(p, 0o755);
    if (stamp !== undefined) writeFileSync(path.join(home, "state/stamp"), `${stamp}\n`);
  };
  return { dir, home, stubs, stub, run, installDevmap };
}

/**
 * A release feed for setup.sh's default path: a tarball of stub binaries, its
 * checksum file, and a `curl` stub that copies from the feed and logs each call.
 */
function archiveFeed(s: ReturnType<typeof sandbox>): { dir: string; archiveName: string; curlLog: string } {
  const arch = process.arch === "arm64" ? "aarch64-unknown-linux-gnu" : "x86_64-unknown-linux-gnu";
  const archiveName = `devmap-${arch}.tar.xz`;
  const feedDir = path.join(s.dir, "feed");
  const pkgDir = path.join(s.dir, `pkg/devmap-${arch}`);
  mkdirSync(feedDir, { recursive: true });
  mkdirSync(pkgDir, { recursive: true });
  for (const bin of ["devmap", "dcstore", "dcverify", "dcgrep"]) {
    const p = path.join(pkgDir, bin);
    writeFileSync(p, `#!/bin/sh\necho "${bin} 0.3.2"\n`);
    chmodSync(p, 0o755);
  }
  const tarRes = spawnSync("tar", ["-C", path.join(s.dir, "pkg"), "-cJf", path.join(feedDir, archiveName), `devmap-${arch}`], { encoding: "utf8" });
  expect(tarRes.status).toBe(0);
  const shaRes = spawnSync("sha256sum", [archiveName], { cwd: feedDir, encoding: "utf8" });
  expect(shaRes.status).toBe(0);
  writeFileSync(path.join(feedDir, `${archiveName}.sha256`), shaRes.stdout);

  const curlLog = path.join(s.dir, "curl.log");
  s.stub(
    "curl",
    `echo "$*" >> "${curlLog}"\nout=""\nurl=""\nwhile [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; -*) shift;; *) url="$1"; shift;; esac; done\nbase="$(basename "$url")"\ncp "${feedDir}/$base" "$out"`,
  );
  return { dir: feedDir, archiveName, curlLog };
}

const PIN = /^ {2}DEVMAP_REV: ([0-9a-f]{40})$/m.exec(readFileSync(path.join(root, ".github/workflows/ci.yml"), "utf8"))?.[1] ?? "";

/** The additional context, whether emitted as hook JSON or as plain stdout. */
function context(stdout: string): string {
  try {
    return JSON.parse(stdout).hookSpecificOutput.additionalContext as string;
  } catch {
    return stdout;
  }
}

describe.skipIf(process.platform === "win32")("scripts/cloud/session-start.sh", () => {
  it("is silent and exits 0 when CLAUDE_CODE_REMOTE is not true", () => {
    const s = sandbox();
    const envs: Record<string, string>[] = [{}, { CLAUDE_CODE_REMOTE: "false" }, { CLAUDE_CODE_REMOTE: "1" }];
    for (const env of envs) {
      const r = s.run(hook, [], env);
      expect(r.status).toBe(0);
      expect(r.stdout).toBe("");
    }
  });

  it("says DevMap and Waylode are unavailable when devmap is not installed", () => {
    const s = sandbox();
    const r = s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" });
    expect(r.status).toBe(0);
    const text = context(r.stdout);
    expect(text).toMatch(/UNAVAILABLE/);
    expect(text).toMatch(/source inspection/);
    expect(text).not.toMatch(/DevMap is available/);
    expect(text.length).toBeLessThan(10_000);
  });

  it("runs `devmap build --manifest` from the repo root when devmap is present", () => {
    const s = sandbox();
    const log = path.join(s.dir, "calls.log");
    s.installDevmap(`echo "$PWD :: $*" >> "${log}"`, `source ${PIN}`);
    const r = s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" });
    expect(r.status).toBe(0);
    expect(readFileSync(log, "utf8").trim()).toBe(`${root} :: build --manifest`);
    const text = context(r.stdout);
    expect(text).toMatch(/DevMap is available \(devmap 9\.9\.9\)/);
    expect(text).toMatch(/at the repo's pin/);
    expect(text).toMatch(/waylode-mcp .*not installed/);
    expect(text).not.toMatch(/desktop-only trust|is not available in remote sessions/);
  });

  it("does not call a binary from an old pin, or an unstamped one, available", () => {
    for (const stamp of [`source ${"a".repeat(40)}`, undefined]) {
      const s = sandbox();
      s.installDevmap("true", stamp);
      const text = context(s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" }).stdout);
      expect(text).toMatch(/NOT at the repo's pin/);
      expect(text).not.toMatch(/DevMap is available/);
    }
  });

  // setup.sh's default install leaves an `archive <tag>` stamp. The hook knew only
  // `source <rev>`, so it told every such session there was no install stamp.
  it("names the release behind an archive stamp, and says it is not verified against the pin", () => {
    const s = sandbox();
    s.installDevmap("true", "archive v9.9.9");
    const text = context(s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" }).stdout);
    expect(text).toMatch(/release archive v9\.9\.9/);
    expect(text).not.toMatch(/no install stamp/);
    expect(text).toMatch(new RegExp(`UNVERIFIED[^.]*${PIN.slice(0, 12)}|${PIN.slice(0, 12)}[^.]*UNVERIFIED`));
    expect(text).toMatch(/treat graph answers as unverified/);
    expect(text).toMatch(/setup\.sh --from-source/);
    // Naming the release is not a claim that it matches.
    expect(text).not.toMatch(/DevMap is available|Build is at the repo's pin/);
    expect(text).toMatch(/not verified to match the repo/);
  });

  it("reads the exact stamp setup.sh's default install writes", () => {
    const s = sandbox();
    archiveFeed(s);
    const installed = s.run(setup, [], { DEVMAP_VERSION: "v0.3.2", DEVMAP_RELEASE_BASE: "https://example.invalid/releases" });
    expect(installed.stdout).toMatch(/devmap: AVAILABLE/);
    // The outcome line must not read as an install at the pin either.
    expect(installed.stdout.trim().split("\n").at(-1)).toMatch(/not checked against the repo's DEVMAP_REV pin/);
    const text = context(s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" }).stdout);
    expect(text).toMatch(/release archive v0\.3\.2/);
    expect(text).not.toMatch(/no install stamp/);
    expect(text).not.toMatch(/DevMap is available/);
  });

  it("finds a devmap and stamp installed under the root layout (waylode-devmap and legacy gitpulse-devmap)", () => {
    for (const dirName of ["waylode-devmap", "gitpulse-devmap"]) {
      const s = sandbox();
      const bin = path.join(s.dir, "sysroot/usr/local/bin");
      const state = path.join(s.dir, `sysroot/usr/local/share/${dirName}`);
      mkdirSync(bin, { recursive: true });
      mkdirSync(state, { recursive: true });
      writeFileSync(path.join(bin, "devmap"), '#!/bin/bash\nif [ "$1" = --version ]; then echo "devmap 9.9.9"; fi\n');
      chmodSync(path.join(bin, "devmap"), 0o755);
      writeFileSync(path.join(state, "stamp"), `source ${PIN}\n`);
      const text = context(s.run(hook, [], { CLAUDE_CODE_REMOTE: "true", DEVMAP_BIN_DIR: "", DEVMAP_STATE_DIR: "" }).stdout);
      expect(text).toMatch(/at the repo's pin/);
    }
  });

  it("supports WAYLODE_SESSION_BOOTSTRAP and legacy GITPULSE_SESSION_BOOTSTRAP on SSH, while SSH_CONNECTION alone stays silent", () => {
    const s = sandbox();
    s.installDevmap("true", `source ${PIN}`);
    expect(s.run(hook, [], { SSH_CONNECTION: "1.2.3.4 22 5.6.7.8 22" }).stdout).toBe("");
    expect(context(s.run(hook, [], { WAYLODE_SESSION_BOOTSTRAP: "1" }).stdout)).toMatch(/DevMap is available/);
    expect(context(s.run(hook, [], { GITPULSE_SESSION_BOOTSTRAP: "1" }).stdout)).toMatch(/DevMap is available/);
  });

  it("reports a failed build instead of claiming the index is ready", () => {
    const s = sandbox();
    s.installDevmap("echo boom >&2; exit 7", `source ${PIN}`);
    const r = s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" });
    expect(r.status).toBe(0);
    const text = context(r.stdout);
    expect(text).toMatch(/FAILED/);
    expect(text).toMatch(/boom/);
    expect(text).not.toMatch(/DevMap is available/);
  });

  it("reports a timed-out build as a timeout and kills the build's children", () => {
    const s = sandbox();
    const pidFile = path.join(s.dir, "child.pid");
    s.installDevmap(`sleep 30 & echo $! > "${pidFile}"; wait`, `source ${PIN}`);
    const r = s.run(hook, [], { CLAUDE_CODE_REMOTE: "true", DEVMAP_BUILD_TIMEOUT: "1" });
    expect(context(r.stdout)).toMatch(/TIMED OUT after 1s/);
    const pid = Number(readFileSync(pidFile, "utf8").trim());
    expect(exited(pid), `child ${pid} still running`).toBe(true);
  });

  it("is registered as the SessionStart hook and keeps the attribution block", () => {
    const settings = JSON.parse(readFileSync(path.join(root, ".claude/settings.json"), "utf8"));
    expect(settings.attribution).toEqual({ commit: "", pr: "", sessionUrl: false });
    const commands = settings.hooks.SessionStart.flatMap((g: { hooks: { command: string }[] }) => g.hooks.map((h) => h.command));
    expect(commands.join("\n")).toContain("scripts/cloud/session-start.sh");
    const group = settings.hooks.SessionStart[0];
    expect(group.matcher).toBe("startup|resume");
    expect(group.hooks[0].timeout).toBe(180);
  });
});

/**
 * What the hook says about `waylode-mcp`, from what is on PATH and what one
 * bounded read-only probe of this repository really did. The hook never runs
 * `trust`, never says the repository is trusted, and never lets a probe that
 * could not run read as available.
 */
describe.skipIf(process.platform === "win32")("scripts/cloud/session-start.sh and waylode-mcp", () => {
  /**
   * The system directories with every entry but timeout(1) and gtimeout, so the
   * hook takes its own bound, as it does on a host without coreutils (GitHub's
   * macOS runners). Made once, on first use.
   */
  let farm = "";
  function withoutTimeout(): string {
    if (farm) return farm;
    farm = mkdtempSync(path.join(tmpdir(), "cloud-bootstrap-path-"));
    tmps.push(farm);
    linkFarm(farm, ["/usr/bin", "/bin"], new Set(["timeout", "gtimeout"]));
    return farm;
  }

  /** Links each name found in `dirs` into `farm` once, the first directory's entry winning, leaving out `skip`. */
  function linkFarm(farm: string, dirs: string[], skip: Set<string>): void {
    const linked = new Set<string>();
    for (const dir of dirs) {
      for (const name of readdirSync(dir)) {
        if (skip.has(name) || linked.has(name)) continue;
        symlinkSync(path.join(dir, name), path.join(farm, name));
        linked.add(name);
      }
    }
  }

  // On Ubuntu /bin is /usr/bin (usrmerge), so every name comes twice, and some
  // entries are dangling symlinks (/bin/grub-ntldr-img): existsSync() follows
  // the farm's link to them and reads false, so the second pass linked the name
  // again and failed with EEXIST (CI run 46797642555).
  it("the timeout-free PATH links a name found twice once, even when it is a dangling symlink", () => {
    const base = mkdtempSync(path.join(tmpdir(), "cloud-bootstrap-farm-"));
    tmps.push(base);
    const [a, b, out] = ["a", "b", "out"].map((d) => path.join(base, d));
    [a, b, out].forEach((d) => mkdirSync(d));
    for (const dir of [a, b]) {
      symlinkSync(path.join(base, "nowhere"), path.join(dir, "dangling"));
      writeFileSync(path.join(dir, "tool"), "");
    }
    writeFileSync(path.join(a, "timeout"), "");
    linkFarm(out, [a, b], new Set(["timeout"]));
    expect(readdirSync(out).sort()).toEqual(["dangling", "tool"]);
    expect(lstatSync(path.join(out, "dangling")).isSymbolicLink()).toBe(true);
  });

  /** A sandbox with a devmap that builds, and a `waylode-mcp` stub that logs every call. */
  function withMcp(name: string, body: string, env: Record<string, string> = {}, opts: { noTimeout?: boolean } = {}) {
    const s = sandbox();
    const log = path.join(s.dir, "mcp.log");
    s.installDevmap("true", `source ${PIN}`);
    s.stub(name, `echo "$*" >> "${log}"\nif [ "$1" = --version ]; then echo "waylode-mcp 9.9.9"; exit 0; fi\n${body}`);
    const path_: Record<string, string> = opts.noTimeout ? { PATH: `${s.stubs}:${withoutTimeout()}` } : {};
    const started = Date.now();
    const r = s.run(hook, [], { CLAUDE_CODE_REMOTE: "true", ...env, ...path_ });
    const elapsedMs = Date.now() - started;
    const calls = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : [];
    return { r, text: context(r.stdout), calls, elapsedMs };
  }

  // Without timeout(1) the hook bounds each command itself. It used to look in
  // whole seconds, so every bounded command, however quick, held the hook for
  // a second, and an overrun for a second more: on a macOS runner the probe
  // tests outlived vitest's 5 s limit (CI run 46726506536).
  it("without timeout(1), a probe that answers at once does not hold the hook for a second", () => {
    expect(spawnSync("/bin/bash", ["-c", "command -v timeout gtimeout"], { env: { PATH: withoutTimeout() } }).status).not.toBe(0);
    const { text, elapsedMs } = withMcp("waylode-mcp", `echo '{"ok":true}'`, {}, { noTimeout: true });
    expect(text).toMatch(/answered a read-only probe/);
    // The probe and the devmap build are each bounded: the old whole-second
    // poll took at least 2 s for the pair.
    expect(elapsedMs).toBeLessThan(1900);
  });

  // This used to assert elapsed < 2900 ms from spawn to exit, which counts
  // process start-up and scheduling: loaded macOS runners measured 3012 ms
  // (PR #92) and 2918 ms (PR #94, run 47483354952) for a probe that was cut
  // correctly. It now asserts the cut itself. The probe would sleep 20 s and
  // records the SIGTERM it gets; the whole-second poll this file once guarded
  // against is the quick-probe test's job above.
  const pidAlive = (pid: number): boolean => {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  };

  it("without timeout(1), a probe that overruns is cut off by the hook's own bound", () => {
    expect(spawnSync("/bin/bash", ["-c", "command -v timeout gtimeout"], { env: { PATH: withoutTimeout() } }).status).not.toBe(0);
    const marks = mkdtempSync(path.join(tmpdir(), "cloud-bootstrap-probe-"));
    tmps.push(marks);
    const body = [
      `trap 'echo TERM >> "${marks}/term"; exit 143' TERM`,
      `sleep 20 & echo $! > "${marks}/sleep.pid"`,
      "wait",
    ].join("\n");
    const { r, text, elapsedMs } = withMcp("waylode-mcp", body, { WAYLODE_MCP_PROBE_TIMEOUT: "1" }, { noTimeout: true });
    // The hook ended by itself (not spawnSync's 60 s timeout) and reported the
    // probe through its bound's exit status (124 or 137), the only path that
    // prints this sentence.
    expect(r.signal).toBeNull();
    expect(r.status).toBe(0);
    expect(text).toMatch(/did not answer a read-only probe within 1s/);
    // The hook's SIGTERM reached the probe, and the probe's child is gone: it
    // was cut, and its process group with it, rather than left running.
    expect(existsSync(path.join(marks, "term"))).toBe(true);
    const sleeper = Number(readFileSync(path.join(marks, "sleep.pid"), "utf8").trim());
    // A killed child stays visible to signal 0 as a zombie until init reaps it,
    // so wait (bounded) for the pid to go away before asserting it is gone.
    for (let waited = 0; waited < 2000 && pidAlive(sleeper); waited += 25) {
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 25);
    }
    expect(pidAlive(sleeper)).toBe(false);
    // Not cut before its 1 s bound: load only lengthens this.
    expect(elapsedMs).toBeGreaterThanOrEqual(1000);
    // Far below the probe's own 20 s, so a probe that ran to its end, or was
    // waited out, cannot pass. Runs measure about 1.5 s here and 3 s on a
    // loaded macOS runner; 10 s leaves more than three times the worst seen.
    expect(elapsedMs).toBeLessThan(10_000);
    // vitest's 5 s default would otherwise be the real, tighter bound.
  }, 30_000);

  it("says it is not installed when neither name is on PATH, without a stale reason", () => {
    const s = sandbox();
    s.installDevmap("true", `source ${PIN}`);
    const text = context(s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" }).stdout);
    expect(text).toMatch(/waylode-mcp .*not installed/);
    expect(text).toMatch(/no Linux build is published/);
    expect(text).not.toMatch(/desktop-only|not available in remote sessions/);
  });

  it("reports the version and the probe's answer, and does not call that trusted", () => {
    const { r, text, calls } = withMcp("waylode-mcp", `echo '{"ok":true}'`);
    expect(r.status).toBe(0);
    expect(text).toMatch(/waylode-mcp 9\.9\.9/);
    expect(text).toMatch(/answered a read-only probe/);
    expect(text).toMatch(/not (a claim|proof)[^.]*trusted/);
    expect(calls).toContain(`call waylode_status repo_path=${root} --compact --timeout-ms 15000`);
  });

  it("never runs trust, in any form, and never names the flag that skips the prompt", () => {
    for (const body of [`echo '{"ok":true}'`, `echo "REPOSITORY_TRUST_REQUIRED: x"; exit 1`]) {
      const { text, calls } = withMcp("waylode-mcp", body);
      expect(calls.some((call) => /(^|\s)trust(\s|$)/.test(call)), calls.join("|")).toBe(false);
      expect(text).not.toMatch(/--yes/);
    }
  });

  it("reports a refusal as the person's step, naming the command and telling the agent not to run it", () => {
    const { text } = withMcp("waylode-mcp", `echo "REPOSITORY_TRUST_REQUIRED: not yet" >&2; exit 1`);
    expect(text).toMatch(/refuses this repository \(REPOSITORY_TRUST_REQUIRED\)/);
    expect(text).toMatch(/`waylode-mcp trust <path>`/);
    expect(text).toMatch(/never run `waylode-mcp trust`/);
    expect(text).not.toMatch(/answered a read-only probe/);
  });

  it("reports a probe that timed out as unavailable, not as a refusal or an answer", () => {
    const { text } = withMcp("waylode-mcp", "sleep 20", { WAYLODE_MCP_PROBE_TIMEOUT: "1" });
    expect(text).toMatch(/did not answer a read-only probe within 1s/);
    expect(text).toMatch(/UNAVAILABLE/);
    expect(text).not.toMatch(/answered a read-only probe|refuses this repository/);
  });

  it("reports a probe that failed with its exit status, not as an answer", () => {
    const { text } = withMcp("waylode-mcp", `echo "boom" >&2; exit 2`);
    expect(text).toMatch(/probe failed \(exit 2/);
    expect(text).toMatch(/UNAVAILABLE/);
    expect(text).not.toMatch(/answered a read-only probe/);
  });

  it("reads exit 3 (an answer that says part of it is incomplete) as an answer, not as a dead server", () => {
    // The real waylode-mcp exits 3 on waylode_status for a repository whose code graph is not built
    // yet, which is the state this hook runs in: it must not call a working server UNAVAILABLE.
    const { text } = withMcp("waylode-mcp", `echo '{"codeintel":{"available":false}}'; exit 3`);
    expect(text).toMatch(/answered a read-only probe/);
    expect(text).toMatch(/exit 3: it reported part of its answer as incomplete/);
    expect(text).not.toMatch(/UNAVAILABLE|probe failed/);
  });

  it("does not call an empty exit-0 probe an answer", () => {
    const { text } = withMcp("waylode-mcp", "exit 0");
    expect(text).toMatch(/probe failed \(exit 0: no output\)/);
    expect(text).toMatch(/UNAVAILABLE/);
    expect(text).not.toMatch(/answered a read-only probe/);
  });

  it("reads the CLI's own deadline (exit 4) as unavailable", () => {
    const { text } = withMcp("waylode-mcp", "exit 4");
    expect(text).toMatch(/within its own 15s deadline/);
    expect(text).toMatch(/UNAVAILABLE/);
    expect(text).not.toMatch(/answered a read-only probe/);
  });

  it("does not read a successful answer that merely contains a refusal word as a refusal", () => {
    const { text } = withMcp("waylode-mcp", `echo '{"title":"fix untrusted_repository REPOSITORY_TRUST_REQUIRED"}'`);
    expect(text).toMatch(/answered a read-only probe/);
    expect(text).not.toMatch(/refuses this repository/);
  });

  it("still reports a trust refusal that arrives with exit 3 as a refusal", () => {
    const { text } = withMcp("waylode-mcp", `echo "REPOSITORY_TRUST_REQUIRED: not yet"; exit 3`);
    expect(text).toMatch(/refuses this repository/);
    expect(text).not.toMatch(/answered a read-only probe/);
  });

  it("names `waylode-mcp trust` in the agent files and the cloud doc once the trust CLI exists in the tree", () => {
    expect(existsSync(path.join(root, "src-tauri/src/trust_cli.rs")), "trust_cli.rs moved: update this test").toBe(true);
    for (const file of ["AGENTS.md", "CLAUDE.md", "docs/CLOUD_SESSIONS.md"]) {
      const text = readFileSync(path.join(root, file), "utf8");
      expect(text, file).toMatch(/waylode-mcp trust/);
      expect(text, file).not.toMatch(/made in the desktop app on the machine that holds it|desktop-only trust grant/);
    }
  });

  it("falls back to the legacy name and says which one it found", () => {
    const { text, calls } = withMcp("gitpulse-mcp", `echo '{"ok":true}'`);
    expect(text).toMatch(/gitpulse-mcp 9\.9\.9|waylode-mcp 9\.9\.9/);
    expect(text).toMatch(/\(legacy gitpulse-mcp\)/);
    expect(calls.length).toBeGreaterThan(1);
  });

  it("still reports waylode-mcp when devmap is missing", () => {
    const s = sandbox();
    s.stub("waylode-mcp", `if [ "$1" = --version ]; then echo "waylode-mcp 9.9.9"; exit 0; fi\necho '{"ok":true}'`);
    const text = context(s.run(hook, [], { CLAUDE_CODE_REMOTE: "true" }).stdout);
    expect(text).toMatch(/UNAVAILABLE/);
    expect(text).toMatch(/answered a read-only probe/);
  });
});

describe.skipIf(process.platform === "win32")("scripts/cloud/setup.sh", () => {
  const pin = /^ {2}DEVMAP_REV: ([0-9a-f]{40})$/m.exec(readFileSync(path.join(root, ".github/workflows/ci.yml"), "utf8"))?.[1];

  it("finds the pin in ci.yml", () => expect(pin).toBeDefined());

  it("exits 0 with UNAVAILABLE (never AVAILABLE) when cargo is missing under --from-source, and 1 under --strict", () => {
    const s = sandbox();
    const r = s.run(setup, ["--from-source"], {}, false);
    expect(r.status).toBe(0);
    const last = r.stdout.trim().split("\n").at(-1) ?? "";
    expect(last).toMatch(/^devmap: UNAVAILABLE: cargo not found/);
    expect(r.stdout).not.toMatch(/devmap: AVAILABLE/);
    expect(r.stdout).toMatch(/waylode-mcp \(legacy gitpulse-mcp\): not installed by setup\.sh/);
    expect(r.stdout).not.toMatch(/desktop-only trust/);
    expect(existsSync(path.join(s.home, "bin/devmap"))).toBe(false);
    expect(s.run(setup, ["--from-source", "--strict"], {}, false).status).toBe(1);
  });

  it("downloads and SHA-256 verifies a prebuilt archive by default without invoking cargo, and rejects tampered checksums", () => {
    const s = sandbox();
    const cargoLog = path.join(s.dir, "cargo.log");
    s.stub("cargo", `echo "unexpected cargo $*" >> "${cargoLog}"\nexit 1`);

    const { dir: feedDir, archiveName, curlLog } = archiveFeed(s);

    const first = s.run(setup, [], { DEVMAP_VERSION: "v0.3.2", DEVMAP_RELEASE_BASE: "https://example.invalid/releases" });
    expect(first.status).toBe(0);
    expect(first.stdout.trim().split("\n").at(-1)).toMatch(/^devmap: AVAILABLE devmap 0\.3\.2 .*installed from SHA-256-verified archive v0\.3\.2/);
    expect(existsSync(cargoLog)).toBe(false);
    expect(existsSync(path.join(s.home, "bin/devmap"))).toBe(true);
    expect(existsSync(path.join(s.home, "bin/dcstore"))).toBe(true);

    // Second run is idempotent and skips downloading.
    const countAfterFirst = readFileSync(curlLog, "utf8").trim().split("\n").length;
    const second = s.run(setup, [], { DEVMAP_VERSION: "v0.3.2", DEVMAP_RELEASE_BASE: "https://example.invalid/releases" });
    expect(second.stdout.trim().split("\n").at(-1)).toMatch(/already installed from verified archive v0\.3\.2/);
    expect(readFileSync(curlLog, "utf8").trim().split("\n")).toHaveLength(countAfterFirst);

    // Tampered checksum must fail closed and not install.
    writeFileSync(path.join(feedDir, `${archiveName}.sha256`), `${"0".repeat(64)}  ${archiveName}\n`);
    const sBad = sandbox();
    sBad.stub(
      "curl",
      `out=""\nurl=""\nwhile [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; -*) shift;; *) url="$1"; shift;; esac; done\nbase="$(basename "$url")"\ncp "${feedDir}/$base" "$out"`,
    );
    const bad = sBad.run(setup, ["--strict"], { DEVMAP_VERSION: "v0.3.2", DEVMAP_RELEASE_BASE: "https://example.invalid/releases" });
    expect(bad.status).toBe(1);
    expect(bad.stdout.trim().split("\n").at(-1)).toMatch(/SHA-256 verification failed/);
    expect(existsSync(path.join(sBad.home, "bin/devmap"))).toBe(false);
  });

  it("does not carry a stale v0.2.3 release fallback", () => {
    const content = readFileSync(setup, "utf8");
    expect(content).not.toContain("v0.2.3");
    expect(content).not.toContain("schema 22");
    const s = sandbox();
    // The flag is gone, so it is an unknown argument like any other (below).
    const r = s.run(setup, ["--allow-stale-release"], {}, false);
    expect(r.status).toBe(0);
    expect(r.stdout.trim().split("\n").at(-1)).toMatch(/^devmap: UNAVAILABLE: unknown argument: --allow-stale-release/);
  });

  // A setup script that exits non-zero stops the cloud session from starting,
  // so a mistyped or retired flag must cost DevMap and not the session.
  it("reports an unknown argument as UNAVAILABLE and exits 0, installing nothing; --strict anywhere still fails", () => {
    const s = sandbox();
    const curlLog = path.join(s.dir, "curl.log");
    s.stub("curl", `echo "$*" >> "${curlLog}"\nexit 1`);
    const r = s.run(setup, ["--bogus", "--from-source", "--other"]);
    expect(r.status).toBe(0);
    const last = r.stdout.trim().split("\n").at(-1) ?? "";
    expect(last).toMatch(/^devmap: UNAVAILABLE: unknown argument: --bogus --other/);
    expect(last).toMatch(/--strict, --from-source/);
    expect(r.stdout).not.toMatch(/devmap: AVAILABLE/);
    expect(existsSync(curlLog)).toBe(false);
    expect(existsSync(path.join(s.home, "bin"))).toBe(false);

    for (const args of [["--bogus", "--strict"], ["--strict", "--bogus"]]) {
      const strict = s.run(setup, args);
      expect(strict.status, args.join(" ")).toBe(1);
      expect(strict.stdout, args.join(" ")).toMatch(/UNAVAILABLE: unknown argument: --bogus/);
    }
    expect(s.run(setup, ["--bogus"], { DEVMAP_SETUP_STRICT: "1" }).status).toBe(1);
  });

  it("docs/CLOUD_SESSIONS.md documents the flags and the layout setup.sh really has", () => {
    const script = readFileSync(setup, "utf8");
    const doc = readFileSync(path.join(root, "docs/CLOUD_SESSIONS.md"), "utf8");
    const accepted = new Set([...script.matchAll(/^ {4}(--[a-z-]+)\)/gm)].map((m) => m[1]));
    expect([...accepted].sort()).toEqual(["--from-source", "--strict"]);
    for (const flag of accepted) expect(doc, flag).toContain(`\`${flag}\``);
    // Every DEVMAP_* variable the document names is one the scripts read.
    const scripts = script + readFileSync(hook, "utf8");
    for (const [, name] of doc.matchAll(/\b(DEVMAP_[A-Z_]+)\b/g)) expect(scripts, name).toContain(name);
    expect(doc).not.toMatch(/stale-release|STALE_RELEASE|v0\.2\.3|stale release/i);
    expect(doc).toContain("/usr/local/share/waylode-devmap");
    // The default release, named where the document says what it installs.
    const release = /^DEVMAP_VERSION="\$\{DEVMAP_VERSION:-(v[0-9.]+)\}"$/m.exec(script)?.[1];
    expect(release).toBeDefined();
    expect(doc).toContain(`DevCouncil ${release}`);
  });

  it("installs from the ci.yml pin with --locked under --from-source, and a second run does not rebuild", () => {
    const s = sandbox();
    const log = path.join(s.dir, "cargo.log");
    s.stub(
      "cargo",
      `echo "$*" >> "${log}"\nroot=""\nwhile [ $# -gt 0 ]; do [ "$1" = --root ] && root="$2"; shift; done\nmkdir -p "$root/bin"\nprintf '#!/bin/bash\\necho "devmap 9.9.9"\\n' > "$root/bin/devmap"\nchmod +x "$root/bin/devmap"`,
    );
    const first = s.run(setup, ["--from-source"]);
    expect(first.status).toBe(0);
    expect(first.stdout.trim().split("\n").at(-1)).toMatch(/^devmap: AVAILABLE devmap 9\.9\.9 .*built from source at pinned rev/);
    const calls = readFileSync(log, "utf8");
    expect(calls).toContain(`--rev ${pin}`);
    expect(calls).toContain("--locked");
    expect(calls).toContain("devmap-cli");

    const second = s.run(setup, ["--from-source"]);
    expect(second.stdout.trim().split("\n").at(-1)).toMatch(/already installed at pinned rev/);
    expect(readFileSync(log, "utf8").trim().split("\n")).toHaveLength(1);
  });

  it("reuses a matching legacy gitpulse-devmap stamp when waylode-devmap stamp does not yet exist", () => {
    const s = sandbox();
    const log = path.join(s.dir, "cargo.log");
    s.stub("cargo", `echo "$*" >> "${log}"\nexit 1`);
    // The layout setup.sh picks for this user: the system one as root.
    const base = asRoot ? path.join(s.dir, "sysroot/usr/local") : path.join(s.home, ".local");
    const binDir = path.join(base, "bin");
    const legacyState = path.join(base, "share/gitpulse-devmap");
    mkdirSync(binDir, { recursive: true });
    mkdirSync(legacyState, { recursive: true });
    writeFileSync(path.join(binDir, "devmap"), '#!/bin/bash\necho "devmap 9.9.9"\n');
    chmodSync(path.join(binDir, "devmap"), 0o755);
    writeFileSync(path.join(legacyState, "stamp"), `source ${PIN}\n`);
    const r = s.run(setup, ["--from-source"], { DEVMAP_BIN_DIR: "", DEVMAP_STATE_DIR: "" });
    expect(r.status).toBe(0);
    expect(r.stdout.trim().split("\n").at(-1)).toMatch(/already installed at pinned rev/);
    expect(existsSync(log)).toBe(false);
  });

  it("reports UNAVAILABLE when the cargo build fails under --from-source", () => {
    const s = sandbox();
    s.stub("cargo", "echo 'segfault in rustc' >&2\nexit 101");
    const r = s.run(setup, ["--from-source"]);
    expect(r.status).toBe(0);
    const last = r.stdout.trim().split("\n").at(-1) ?? "";
    expect(last).toMatch(/^devmap: UNAVAILABLE: cargo install .* failed with exit status 101/);
    expect(last).not.toMatch(/timed out/);
    expect(last).not.toMatch(/network|github\.com/i);
    expect(last).toContain("segfault in rustc");
    expect(existsSync(path.join(s.home, "bin/devmap"))).toBe(false);
  });

  it("bounds the stderr tail it reports to 5 lines and 600 characters", () => {
    const s = sandbox();
    s.stub("cargo", `for i in 1 2 3 4 5 6 7 8; do echo "line$i ${"x".repeat(200)}" >&2; done\nexit 1`);
    const last = (s.run(setup, ["--from-source"]).stdout.trim().split("\n").at(-1) ?? "");
    const tail = last.split("last output: ")[1] ?? "";
    expect(tail.length).toBeLessThanOrEqual(600);
    expect(last).not.toContain("line1 ");
    expect(last).toContain("line");
  });

  it("names a network error only when the output shows one", () => {
    const s = sandbox();
    s.stub("cargo", "echo 'fatal: unable to access https://github.com/x: Could not resolve host: github.com' >&2\nexit 101");
    expect(s.run(setup, ["--from-source"]).stdout).toMatch(/output shows a network error/);
  });

  it("still says timed out when the build overruns its timeout", () => {
    const s = sandbox();
    s.stub("cargo", "exec sleep 30");
    const r = s.run(setup, ["--from-source"], { DEVMAP_INSTALL_TIMEOUT: "1" });
    expect(r.status).toBe(0);
    expect(r.stdout.trim().split("\n").at(-1)).toMatch(/^devmap: UNAVAILABLE: cargo install .* timed out after 1s \(exit 124\)/);
  });

  it("rebuilds when the pin changes under --from-source", () => {
    const s = sandbox();
    const log = path.join(s.dir, "cargo.log");
    s.stub("cargo", `echo "$*" >> "${log}"\nroot=""\nwhile [ $# -gt 0 ]; do [ "$1" = --root ] && root="$2"; shift; done\nmkdir -p "$root/bin"\nprintf '#!/bin/bash\\necho "devmap 9.9.9"\\n' > "$root/bin/devmap"\nchmod +x "$root/bin/devmap"`);
    s.run(setup, ["--from-source"], { DEVMAP_REV: "a".repeat(40) });
    s.run(setup, ["--from-source"], { DEVMAP_REV: "b".repeat(40) });
    expect(readFileSync(log, "utf8").trim().split("\n")).toHaveLength(2);
  });

  it("refuses a malformed pin rather than installing something unpinned", () => {
    const s = sandbox();
    const r = s.run(setup, ["--from-source"], { DEVMAP_REV: "main" });
    expect(r.stdout).toMatch(/UNAVAILABLE: could not resolve a 40-character DEVMAP_REV/);
  });

  const cargoOk = `root=""\nwhile [ $# -gt 0 ]; do [ "$1" = --root ] && root="$2"; shift; done\nmkdir -p "$root/bin"\nprintf '#!/bin/bash\\necho "devmap 9.9.9"\\n' > "$root/bin/devmap"\nchmod +x "$root/bin/devmap"`;
  const lastLine = (out: string) => out.trim().split("\n").at(-1) ?? "";

  it("keeps its exit-0 contract with no HOME at all", () => {
    // DEVMAP_SYSROOT only matters as root, where HOME is not used: it keeps
    // the run off this host's real /usr/local, whose devmap would answer.
    const sysroot = mkdtempSync(path.join(tmpdir(), "cloud-bootstrap-"));
    tmps.push(sysroot);
    const r = spawnSync("/bin/bash", [setup, "--from-source"], { encoding: "utf8", timeout: 60_000, env: { PATH: "/usr/bin:/bin", DEVMAP_SYSROOT: sysroot } });
    expect(r.status).toBe(0);
    expect(r.stderr).not.toMatch(/unbound variable/);
    expect(lastLine(r.stdout)).toMatch(/^devmap: UNAVAILABLE/);
  });

  it("turns an unwritable install dir into an UNAVAILABLE line, and --strict into exit 1", () => {
    const s = sandbox();
    s.stub("cargo", cargoOk);
    const blocker = path.join(s.dir, "file");
    writeFileSync(blocker, "x");
    const env = { DEVMAP_BIN_DIR: path.join(blocker, "bin") };
    const r = s.run(setup, ["--from-source"], env);
    expect(r.status).toBe(0);
    expect(lastLine(r.stdout)).toMatch(/^devmap: UNAVAILABLE: cannot create/);
    expect(s.run(setup, ["--from-source", "--strict"], env).status).toBe(1);
  });

  it("as root installs a real 0755 copy and a world-readable stamp in waylode-devmap, not a symlink into root's home", () => {
    const s = sandbox();
    s.stub("cargo", cargoOk);
    s.stub("id", 'echo 0');
    const r = s.run(setup, ["--from-source"], { DEVMAP_BIN_DIR: "", DEVMAP_STATE_DIR: "" });
    expect(r.status).toBe(0);
    const bin = path.join(s.dir, "sysroot/usr/local/bin/devmap");
    const stamp = path.join(s.dir, "sysroot/usr/local/share/waylode-devmap/stamp");
    expect(lastLine(r.stdout)).toMatch(/^devmap: AVAILABLE/);
    expect(lstatSync(bin).isSymbolicLink()).toBe(false);
    expect(lstatSync(bin).mode & 0o777).toBe(0o755);
    expect(lstatSync(stamp).mode & 0o777).toBe(0o644);
    expect(readFileSync(stamp, "utf8").trim()).toBe(`source ${PIN}`);
    expect(existsSync(path.join(s.home, ".local"))).toBe(false);
  });

  it("says where the pin came from, and an explicit DEVMAP_REV wins", () => {
    const s = sandbox();
    s.stub("cargo", cargoOk);
    expect(lastLine(s.run(setup, ["--from-source"]).stdout)).toContain(`pin ${PIN.slice(0, 12)} from repo ci.yml`);
    const s2 = sandbox();
    s2.stub("cargo", cargoOk);
    expect(lastLine(s2.run(setup, ["--from-source"], { DEVMAP_REV: "e".repeat(40) }).stdout)).toContain("pin eeeeeeeeeeee from env DEVMAP_REV");
  });

  it("labels a pin fetched from GitHub main when the repo is not present (WAYLODE_RAW_BASE and legacy GITPULSE_RAW_BASE)", () => {
    const s = sandbox();
    s.stub("cargo", cargoOk);
    s.stub("curl", `echo "  DEVMAP_REV: ${"d".repeat(40)}"`);
    const pasted = path.join(s.dir, "pasted/setup.sh");
    mkdirSync(path.dirname(pasted));
    copyFileSync(setup, pasted);
    expect(lastLine(s.run(pasted, ["--from-source"]).stdout)).toContain("pin dddddddddddd from github main ci.yml");
  });

  it("kills the build's children, not just cargo, when it overruns", () => {
    const s = sandbox();
    const pidFile = path.join(s.dir, "child.pid");
    s.stub("cargo", `sleep 30 &\necho $! > "${pidFile}"\nwait`);
    const r = s.run(setup, ["--from-source"], { DEVMAP_INSTALL_TIMEOUT: "1" });
    expect(lastLine(r.stdout)).toMatch(/timed out after 1s/);
    const pid = Number(readFileSync(pidFile, "utf8").trim());
    expect(exited(pid), `child ${pid} still running`).toBe(true);
  });

  it("the devcontainer setup calls the same installer", () => {
    expect(readFileSync(path.join(root, ".devcontainer/setup.sh"), "utf8")).toContain("scripts/cloud/setup.sh");
  });
});

describe.skipIf(process.platform === "win32")("scripts/cloud/bootstrap.sh, cloud-init.yaml, and Containerfile.headless", () => {
  const bootstrap = path.join(root, "scripts/cloud/bootstrap.sh");
  const cloudInit = path.join(root, "scripts/cloud/cloud-init.yaml");
  const containerfile = path.join(root, "Containerfile.headless");

  it("bootstrap.sh is valid POSIX sh and seeds repository trust only outside agent sessions", () => {
    const syntax = spawnSync("/bin/sh", ["-n", bootstrap], { encoding: "utf8" });
    expect(syntax.status).toBe(0);

    const s = sandbox();
    const binDir = path.join(s.dir, "out-bin");
    mkdirSync(binDir, { recursive: true });
    const trustLog = path.join(s.dir, "trust.log");
    const mcpBin = path.join(binDir, "waylode-mcp");
    writeFileSync(mcpBin, `#!/bin/sh\necho "$*" >> "${trustLog}"\n`);
    chmodSync(mcpBin, 0o755);

    // Outside an agent session, --trust-folder invokes `waylode-mcp trust --yes --folder <dir>`.
    const ok = spawnSync(
      "/bin/sh",
      [bootstrap, "--bin-dir", binDir, "--skip-waylode", "--skip-devmap", "--skip-manvi", "--trust-folder", "/tmp/workspace"],
      { encoding: "utf8", env: { PATH: "/usr/bin:/bin", HOME: s.home } },
    );
    expect(ok.status).toBe(0);
    expect(readFileSync(trustLog, "utf8").trim()).toBe("trust --yes --folder /tmp/workspace");

    // Inside an agent session (CLAUDECODE=1), trust seeding is refused.
    const refused = spawnSync(
      "/bin/sh",
      [bootstrap, "--bin-dir", binDir, "--skip-waylode", "--skip-devmap", "--skip-manvi", "--trust-folder", "/tmp/workspace"],
      { encoding: "utf8", env: { PATH: "/usr/bin:/bin", HOME: s.home, CLAUDECODE: "1" } },
    );
    expect(refused.status).not.toBe(0);
    expect(refused.stderr).toMatch(/refusing to seed repository trust inside an agent session/);
  });

  it("bootstrap.sh warns on stderr when /usr/bin/bwrap or /usr/bin/pasta is missing and exits zero", () => {
    const s = sandbox();
    const binDir = path.join(s.dir, "out-bin");
    const sysBin = path.join(s.dir, "sys-bin");
    mkdirSync(binDir, { recursive: true });
    mkdirSync(sysBin, { recursive: true });

    const runWithSysBin = () =>
      spawnSync("/bin/sh", [bootstrap, "--bin-dir", binDir, "--skip-waylode", "--skip-devmap", "--skip-manvi"], {
        encoding: "utf8",
        env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_CONTAINMENT_BIN_DIR: sysBin },
      });

    // Both missing: warns naming both binaries and packages, exits 0.
    const bothMissing = runWithSysBin();
    expect(bothMissing.status).toBe(0);
    expect(bothMissing.stderr).toContain("/usr/bin/bwrap");
    expect(bothMissing.stderr).toContain("/usr/bin/pasta");
    expect(bothMissing.stderr).toContain("bubblewrap");
    expect(bothMissing.stderr).toContain("passt");

    // Only pasta missing: warns naming pasta only.
    writeFileSync(path.join(sysBin, "bwrap"), "#!/bin/sh\nexit 0\n");
    chmodSync(path.join(sysBin, "bwrap"), 0o755);
    const pastaMissing = runWithSysBin();
    expect(pastaMissing.status).toBe(0);
    expect(pastaMissing.stderr).not.toContain("/usr/bin/bwrap");
    expect(pastaMissing.stderr).toContain("/usr/bin/pasta");

    // Both present: no containment warning on stderr.
    writeFileSync(path.join(sysBin, "pasta"), "#!/bin/sh\nexit 0\n");
    chmodSync(path.join(sysBin, "pasta"), 0o755);
    const allPresent = runWithSysBin();
    expect(allPresent.status).toBe(0);
    expect(allPresent.stderr).not.toContain("missing containment prerequisite");
  });

  it("cloud-init.yaml embeds bootstrap.sh via write_files and installs bubblewrap, git, and openssh-server without tmux or embedded secrets", () => {
    const yaml = readFileSync(cloudInit, "utf8");
    expect(yaml.startsWith("#cloud-config")).toBe(true);
    expect(yaml).toMatch(/^\s*-\s*bubblewrap\b/m);
    expect(yaml).toContain("apt-cache show passt");
    expect(yaml).toContain("git");
    expect(yaml).toContain("openssh-server");
    expect(Buffer.byteLength(yaml)).toBeLessThanOrEqual(16 * 1024);
    expect(yaml).toContain("write_files:");
    expect(yaml).toContain("path: /usr/local/share/waylode/bootstrap.sh");
    expect(yaml).toContain("permissions: '0755'");
    expect(yaml).toContain("owner: root:root");
    expect(yaml).toContain("/usr/local/share/waylode/bootstrap.sh --bin-dir /usr/local/bin");
    expect(yaml).not.toContain("/opt/waylode/bootstrap.sh");
    expect(yaml).not.toMatch(/^\s*-\s*tmux\b/m);
    expect(yaml).not.toMatch(/BEGIN (OPENSSH|RSA|EC) PRIVATE KEY/);
    expect(yaml).not.toMatch(/ghp_|sk-ant-|AKIA/);
  });

  it("cloud-init.yaml embeds bootstrap.sh byte for byte", () => {
    const yaml = readFileSync(cloudInit, "utf8");
    // A repeated top-level key is invalid YAML; parsers that accept it keep only one.
    for (const key of ["packages", "write_files", "runcmd"]) {
      expect(yaml.match(new RegExp(`^${key}:$`, "gm")), key).toHaveLength(1);
    }
    const lines = yaml.split("\n");
    const start = lines.findIndex((line) => line === "    content: |");
    expect(start, "cloud-init.yaml has a write_files content block").toBeGreaterThan(-1);
    const embedded: string[] = [];
    for (const line of lines.slice(start + 1)) {
      if (line !== "" && !line.startsWith("      ")) break;
      embedded.push(line.slice(6));
    }
    while (embedded.length > 0 && embedded[embedded.length - 1] === "") embedded.pop();
    const source = readFileSync(bootstrap, "utf8").replace(/\n+$/, "").split("\n");
    expect(embedded).toEqual(source);
  });

  it("bootstrap.sh downloads, SHA-256 verifies, and installs all headless binaries from waylode-suite-<version>-<target>.tar.gz and fails closed on mismatch or missing entry", () => {
    const s = sandbox();
    const suiteTarget = process.arch === "arm64" ? "aarch64-unknown-linux-musl" : "x86_64-unknown-linux-musl";
    const version = "0.2.0";
    const releaseTag = `v${version}`;
    const releaseDir = path.join(s.dir, "releases", releaseTag);
    const suiteStage = path.join(s.dir, "suite-stage");
    const binDir = path.join(s.dir, "out-bin");
    mkdirSync(releaseDir, { recursive: true });
    mkdirSync(suiteStage, { recursive: true });
    mkdirSync(binDir, { recursive: true });

    const suiteBins = [
      "wl",
      "wayloded",
      "waylode-mcp",
      "waylode-hook",
      "waylode-ptyd",
      "waylode-cred-broker",
      "devcouncil",
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "dcredact",
      "dc-compat",
      "manvi",
      "manvi-desktop",
      "anthropic-account",
      "manvi-proxy-bridge",
    ];
    for (const bin of suiteBins) {
      const p = path.join(suiteStage, bin);
      writeFileSync(p, `#!/bin/sh\necho "${bin}"\n`);
      chmodSync(p, 0o755);
    }

    const suiteArchive = `waylode-suite-${version}-${suiteTarget}.tar.gz`;
    const tarRes = spawnSync("tar", ["-czf", path.join(releaseDir, suiteArchive), "-C", suiteStage, "."], {
      encoding: "utf8",
    });
    expect(tarRes.status, tarRes.stderr).toBe(0);

    const shaRes = spawnSync("sha256sum", [suiteArchive], { cwd: releaseDir, encoding: "utf8" });
    expect(shaRes.status).toBe(0);
    const sumsFile = path.join(releaseDir, `Waylode_${version}_SHA256SUMS.txt`);
    writeFileSync(sumsFile, shaRes.stdout, "utf8");

    const releaseBase = `file://${path.join(s.dir, "releases")}`;
    const ok = spawnSync("/bin/sh", [bootstrap, "--bin-dir", binDir, "--waylode-version", releaseTag], {
      encoding: "utf8",
      env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase },
    });
    expect(ok.status, ok.stderr).toBe(0);
    for (const bin of [
      "wl",
      "wayloded",
      "waylode-mcp",
      "waylode-hook",
      "waylode-ptyd",
      "waylode-cred-broker",
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "manvi",
      "manvi-proxy-bridge",
    ]) {
      expect(existsSync(path.join(binDir, bin)), bin).toBe(true);
    }
    const pinManifest = readFileSync(path.join(binDir, "cred-broker-pins.sha256"), "utf8");
    expect(pinManifest).toMatch(/^[0-9a-f]{64}  .*\/wayloded$/m);
    expect(pinManifest).toMatch(/^[0-9a-f]{64}  .*\/waylode-mcp$/m);
    expect(pinManifest).toMatch(/^[0-9a-f]{64}  .*\/manvi$/m);
    expect(pinManifest).not.toContain("waylode-hook");
    expect(pinManifest).not.toContain("waylode-ptyd");

    // --skip-* flags selectively omit component binaries while still installing requested ones.
    const onlyManviDir = path.join(s.dir, "out-bin-manvi-only");
    const onlyManvi = spawnSync(
      "/bin/sh",
      [bootstrap, "--bin-dir", onlyManviDir, "--waylode-version", releaseTag, "--skip-waylode", "--skip-devmap"],
      {
        encoding: "utf8",
        env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase },
      },
    );
    expect(onlyManvi.status, onlyManvi.stderr).toBe(0);
    expect(existsSync(path.join(onlyManviDir, "manvi"))).toBe(true);
    expect(existsSync(path.join(onlyManviDir, "manvi-proxy-bridge"))).toBe(true);
    expect(existsSync(path.join(onlyManviDir, "wayloded"))).toBe(false);
    expect(existsSync(path.join(onlyManviDir, "devmap"))).toBe(false);

    // Tamper with SHA256SUMS digest and confirm fail-closed refusal.
    const badBinDir = path.join(s.dir, "out-bin-bad");
    mkdirSync(badBinDir, { recursive: true });
    writeFileSync(sumsFile, `${"0".repeat(64)}  ${suiteArchive}\n`, "utf8");
    const bad = spawnSync("/bin/sh", [bootstrap, "--bin-dir", badBinDir, "--waylode-version", releaseTag], {
      encoding: "utf8",
      env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase },
    });
    expect(bad.status).not.toBe(0);
    expect(existsSync(path.join(badBinDir, "wayloded"))).toBe(false);
    expect(existsSync(path.join(badBinDir, "manvi-proxy-bridge"))).toBe(false);

    // Missing target entry in SHA256SUMS is refused fail-closed.
    writeFileSync(sumsFile, `${"a".repeat(64)}  waylode-suite-${version}-other-target.tar.gz\n`, "utf8");
    const missingEntry = spawnSync("/bin/sh", [bootstrap, "--bin-dir", badBinDir, "--waylode-version", releaseTag], {
      encoding: "utf8",
      env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase },
    });
    expect(missingEntry.status).not.toBe(0);
    expect(missingEntry.stderr).toMatch(/checksum entry missing/);

    // An empty checksum manifest is refused fail-closed.
    writeFileSync(sumsFile, "", "utf8");
    const emptySums = spawnSync("/bin/sh", [bootstrap, "--bin-dir", badBinDir, "--waylode-version", releaseTag], {
      encoding: "utf8",
      env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase },
    });
    expect(emptySums.status).not.toBe(0);
    expect(emptySums.stderr).toMatch(/checksum file missing or empty/);
  });

  it("bootstrap.sh installs its default release, whose suite archive has no waylode-cred-broker", () => {
    const s = sandbox();
    const suiteTarget = process.arch === "arm64" ? "aarch64-unknown-linux-musl" : "x86_64-unknown-linux-musl";
    const version = /^WAYLODE_VERSION="\$\{WAYLODE_VERSION:-v([^}"]+)\}"$/m.exec(readFileSync(bootstrap, "utf8"))?.[1] ?? "";
    expect(version).not.toBe("");
    const releaseDir = path.join(s.dir, "releases", `v${version}`);
    const suiteStage = path.join(s.dir, "suite-stage");
    const binDir = path.join(s.dir, "out-bin");
    mkdirSync(releaseDir, { recursive: true });
    mkdirSync(suiteStage, { recursive: true });
    const installed = ["wl", "wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd", "devmap", "dcstore", "dcverify", "dcgrep", "manvi", "manvi-proxy-bridge"];
    for (const bin of installed) writeFileSync(path.join(suiteStage, bin), `#!/bin/sh\necho "${bin}"\n`, { mode: 0o755 });
    const suiteArchive = `waylode-suite-${version}-${suiteTarget}.tar.gz`;
    expect(spawnSync("tar", ["-czf", path.join(releaseDir, suiteArchive), "-C", suiteStage, "."]).status).toBe(0);
    writeFileSync(
      path.join(releaseDir, `Waylode_${version}_SHA256SUMS.txt`),
      spawnSync("sha256sum", [suiteArchive], { cwd: releaseDir, encoding: "utf8" }).stdout,
      "utf8",
    );
    const res = spawnSync("/bin/sh", [bootstrap, "--bin-dir", binDir], {
      encoding: "utf8",
      env: { PATH: "/usr/bin:/bin", HOME: s.home, WAYLODE_RELEASE_BASE: `file://${path.join(s.dir, "releases")}` },
    });
    expect(res.status, res.stderr).toBe(0);
    for (const bin of installed) expect(existsSync(path.join(binDir, bin)), bin).toBe(true);
    expect(existsSync(path.join(binDir, "waylode-cred-broker"))).toBe(false);
    expect(readFileSync(path.join(binDir, "cred-broker-pins.sha256"), "utf8")).toMatch(/^[0-9a-f]{64}  .*\/manvi$/m);
  });

  it("bootstrap.sh verifies Waylode_<version>_SHA256SUMS.txt.asc when --gpg-key and gpg are provided and fails closed on bad signature", () => {
    const s = sandbox();
    const suiteTarget = process.arch === "arm64" ? "aarch64-unknown-linux-musl" : "x86_64-unknown-linux-musl";
    const version = "0.3.0";
    const releaseTag = `v${version}`;
    const releaseDir = path.join(s.dir, "releases", releaseTag);
    const suiteStage = path.join(s.dir, "suite-stage");
    const binDir = path.join(s.dir, "out-bin-gpg");
    mkdirSync(releaseDir, { recursive: true });
    mkdirSync(suiteStage, { recursive: true });
    mkdirSync(binDir, { recursive: true });

    for (const bin of ["wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd", "waylode-cred-broker", "devmap", "dcstore", "dcverify", "dcgrep", "manvi", "manvi-proxy-bridge"]) {
      const p = path.join(suiteStage, bin);
      writeFileSync(p, `#!/bin/sh\necho "${bin}"\n`);
      chmodSync(p, 0o755);
    }
    const suiteArchive = `waylode-suite-${version}-${suiteTarget}.tar.gz`;
    expect(spawnSync("tar", ["-czf", path.join(releaseDir, suiteArchive), "-C", suiteStage, "."]).status).toBe(0);
    const shaRes = spawnSync("sha256sum", [suiteArchive], { cwd: releaseDir, encoding: "utf8" });
    expect(shaRes.status).toBe(0);
    writeFileSync(path.join(releaseDir, `Waylode_${version}_SHA256SUMS.txt`), shaRes.stdout, "utf8");
    writeFileSync(path.join(releaseDir, `Waylode_${version}_SHA256SUMS.txt.asc`), "-----BEGIN PGP SIGNATURE-----\nVALID\n-----END PGP SIGNATURE-----\n", "utf8");
    const pubKey = path.join(s.dir, "release-key.asc");
    writeFileSync(pubKey, "-----BEGIN PGP PUBLIC KEY BLOCK-----\nTEST\n-----END PGP PUBLIC KEY BLOCK-----\n", "utf8");

    const gpgLog = path.join(s.dir, "gpg.log");
    s.stub(
      "gpg",
      `echo "$*" >> "${gpgLog}"\nfor arg in "$@"; do\n  if [ "$arg" = "--verify" ]; then\n    if grep -q "VALID" "$3"; then exit 0; fi\n    echo "gpg: BAD signature" >&2\n    exit 1\n  fi\ndone\nexit 0`,
    );

    const releaseBase = `file://${path.join(s.dir, "releases")}`;
    const ok = spawnSync(
      "/bin/sh",
      [bootstrap, "--bin-dir", binDir, "--waylode-version", releaseTag, "--gpg-key", pubKey],
      { encoding: "utf8", env: { PATH: `${s.stubs}:/usr/bin:/bin`, HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase } },
    );
    expect(ok.status, ok.stderr).toBe(0);
    const gpgCalls = readFileSync(gpgLog, "utf8");
    expect(gpgCalls).toContain("--import");
    expect(gpgCalls).toContain("--verify");
    expect(existsSync(path.join(binDir, "manvi-proxy-bridge"))).toBe(true);

    // Tampered .asc signature fails closed before extraction.
    writeFileSync(path.join(releaseDir, `Waylode_${version}_SHA256SUMS.txt.asc`), "-----BEGIN PGP SIGNATURE-----\nTAMPERED\n-----END PGP SIGNATURE-----\n", "utf8");
    const badBin = path.join(s.dir, "out-bin-gpg-bad");
    const bad = spawnSync(
      "/bin/sh",
      [bootstrap, "--bin-dir", badBin, "--waylode-version", releaseTag, "--gpg-key", pubKey],
      { encoding: "utf8", env: { PATH: `${s.stubs}:/usr/bin:/bin`, HOME: s.home, WAYLODE_RELEASE_BASE: releaseBase } },
    );
    expect(bad.status).not.toBe(0);
    expect(existsSync(path.join(badBin, "wayloded"))).toBe(false);
  });

  it("bootstrap.sh --from-source builds all 11 headless binaries including wl and manvi-proxy-bridge", () => {
    const s = sandbox();
    const cargoLog = path.join(s.dir, "cargo.log");
    const goLog = path.join(s.dir, "go.log");
    const srcWaylode = path.join(s.dir, "src-waylode");
    const srcDevmap = path.join(s.dir, "src-devmap");
    const srcManvi = path.join(s.dir, "src-manvi/manvi");
    mkdirSync(path.join(srcWaylode, "src-tauri"), { recursive: true });
    mkdirSync(srcDevmap, { recursive: true });
    mkdirSync(srcManvi, { recursive: true });
    writeFileSync(path.join(srcManvi, "go.mod"), "module example.com/manvi\n");

    s.stub(
      "cargo",
      `echo "$*" >> "${cargoLog}"\ntarget_dir=""\nbins=""\nwhile [ $# -gt 0 ]; do case "$1" in --target-dir) target_dir="$2"; shift 2;; --bin) bins="$bins $2"; shift 2;; *) shift;; esac; done\nmkdir -p "$target_dir/release"\nfor b in $bins; do printf '#!/bin/sh\\necho %s\\n' "$b" > "$target_dir/release/$b"; chmod +x "$target_dir/release/$b"; done`,
    );
    s.stub(
      "go",
      `echo "$*" >> "${goLog}"\nout=""\nwhile [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; *) shift;; esac; done\nprintf '#!/bin/sh\\necho built\\n' > "$out"\nchmod +x "$out"`,
    );

    const binDir = path.join(s.dir, "from-source-bin");
    const res = spawnSync("/bin/sh", [bootstrap, "--from-source", "--bin-dir", binDir], {
      encoding: "utf8",
      env: {
        PATH: `${s.stubs}:/usr/bin:/bin`,
        HOME: s.home,
        WAYLODE_SOURCE_DIR: srcWaylode,
        DEVMAP_SOURCE_DIR: srcDevmap,
        MANVI_SOURCE_DIR: path.join(s.dir, "src-manvi"),
      },
    });
    expect(res.status, res.stderr).toBe(0);
    for (const bin of [
      "wl",
      "wayloded",
      "waylode-mcp",
      "waylode-hook",
      "waylode-ptyd",
      "waylode-cred-broker",
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "manvi",
      "manvi-proxy-bridge",
    ]) {
      expect(existsSync(path.join(binDir, bin)), bin).toBe(true);
    }
    const fromSourcePins = readFileSync(path.join(binDir, "cred-broker-pins.sha256"), "utf8");
    expect(fromSourcePins).toMatch(/^[0-9a-f]{64}  .*\/wayloded$/m);
    expect(fromSourcePins).toMatch(/^[0-9a-f]{64}  .*\/waylode-mcp$/m);
    expect(fromSourcePins).toMatch(/^[0-9a-f]{64}  .*\/manvi$/m);
    expect(fromSourcePins).not.toContain("waylode-hook");
    expect(fromSourcePins).not.toContain("waylode-ptyd");
    const cargoCalls = readFileSync(cargoLog, "utf8");
    expect(cargoCalls).toContain("--no-default-features");
    expect(cargoCalls).toContain("--bin wayloded");
    expect(cargoCalls).toContain("--bin waylode-cred-broker");
    expect(cargoCalls).toContain("--bin devmap");
    const goCalls = readFileSync(goLog, "utf8");
    expect(goCalls).toContain("./cmd/manvi");
    expect(goCalls).toContain("./cmd/manvi-proxy-bridge");
  });

  it("bootstrap.sh --from-source clones the pinned ref and fails closed when it cannot", () => {
    const s = sandbox();
    const gitLog = path.join(s.dir, "git.log");
    // A git that clones only refs named in GOOD_REFS (one per line); any other
    // --branch fails the way a missing tag does.
    const goodRefs = path.join(s.dir, "good-refs");
    s.stub(
      "git",
      `echo "$*" >> "${gitLog}"\nref=""\ndest=""\nwhile [ $# -gt 0 ]; do case "$1" in --branch) ref="$2"; shift 2;; clone|--depth) [ "$1" = --depth ] && shift; shift;; *) dest="$1"; shift;; esac; done\nif [ -z "$ref" ] || ! grep -qx "$ref" "${goodRefs}"; then echo "fatal: Remote branch $ref not found in upstream origin" >&2; exit 128; fi\nmkdir -p "$dest/src-tauri" "$dest/manvi"`,
    );
    s.stub(
      "cargo",
      `target_dir=""\nbins=""\nwhile [ $# -gt 0 ]; do case "$1" in --target-dir) target_dir="$2"; shift 2;; --bin) bins="$bins $2"; shift 2;; *) shift;; esac; done\nmkdir -p "$target_dir/release"\nfor b in $bins; do printf '#!/bin/sh\\n' > "$target_dir/release/$b"; chmod +x "$target_dir/release/$b"; done`,
    );

    // The pinned ref exists: it is what gets cloned, with --branch.
    writeFileSync(goodRefs, "v9.9.9\n");
    const okBin = path.join(s.dir, "ok-bin");
    const ok = spawnSync(
      "/bin/sh",
      [bootstrap, "--from-source", "--bin-dir", okBin, "--skip-devmap", "--skip-manvi", "--waylode-version", "v9.9.9"],
      { encoding: "utf8", env: { PATH: `${s.stubs}:/usr/bin:/bin`, HOME: s.home } },
    );
    expect(ok.status, ok.stderr).toBe(0);
    expect(readFileSync(gitLog, "utf8")).toContain("--branch v9.9.9");
    expect(existsSync(path.join(okBin, "wayloded"))).toBe(true);

    // The pinned ref is missing: refuse, name the repo and the ref, clone
    // nothing else and install nothing.
    writeFileSync(gitLog, "");
    const badBin = path.join(s.dir, "bad-bin");
    const bad = spawnSync(
      "/bin/sh",
      [bootstrap, "--from-source", "--bin-dir", badBin, "--skip-devmap", "--skip-manvi", "--waylode-version", "v0.0.0-missing"],
      { encoding: "utf8", env: { PATH: `${s.stubs}:/usr/bin:/bin`, HOME: s.home } },
    );
    expect(bad.status).not.toBe(0);
    expect(bad.stderr).toMatch(/could not clone https:\/\/github\.com\/bharathvbcr\/WayLode\.git at the pinned ref v0\.0\.0-missing/);
    const clones = readFileSync(gitLog, "utf8").trim().split("\n");
    expect(clones).toHaveLength(1);
    expect(clones[0]).toContain("--branch v0.0.0-missing");
    expect(existsSync(path.join(badBin, "wayloded"))).toBe(false);
  });

  it("Containerfile.headless uses rust:1.100, consumes sidecar-pins.json without stale defaults, bundles manvi-proxy-bridge, omits openssh-server, and runs long-lived sleep infinity", () => {
    const df = readFileSync(containerfile, "utf8");
    const nonComments = df
      .split("\n")
      .filter((line) => !line.trimStart().startsWith("#"))
      .join("\n");
    expect(nonComments).toContain("rust:1.100-bookworm");
    expect(nonComments).toContain("debian:trixie-slim");
    expect(nonComments).not.toContain("debian:bookworm-slim");
    expect(nonComments).toContain("trixie-backports");
    expect(nonComments).toMatch(/dpkg --compare-versions .* ge 2\.50\.1/);
    for (const dir of [
      "src-tauri/crates",
      "src-tauri/vendored",
      "src-tauri/framework",
      "src-tauri/build_support",
      "src-tauri/tests",
      "src-tauri/benches",
      "src-tauri/examples",
      "src-tauri/protocols",
      "contracts",
      "scripts/fixtures",
    ]) {
      expect(nonComments, dir).toContain(`COPY ${dir} ./${dir}`);
    }
    for (const bin of [
      "git",
      "/usr/local/bin/wl",
      "wayloded",
      "waylode-mcp",
      "waylode-hook",
      "waylode-ptyd",
      "waylode-cred-broker",
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "manvi",
      "manvi-proxy-bridge",
    ]) {
      expect(nonComments, bin).toContain(bin);
    }
    expect(nonComments).toContain("COPY sidecar-pins.json");
    expect(nonComments).toContain("devmap_rev");
    expect(nonComments).toContain("manvi_rev");
    expect(nonComments).not.toContain("DEVMAP_VERSION=v0.3.2");
    expect(nonComments).not.toContain("MANVI_VERSION=v0.2.0");
    expect(nonComments).toContain("--no-default-features");
    expect(nonComments).toContain("bubblewrap");
    expect(nonComments).toContain("passt");
    expect(nonComments).toContain("test -x /usr/bin/bwrap");
    expect(nonComments).toContain("test -x /usr/bin/pasta");
    expect(nonComments).not.toMatch(/webkit2gtk|libgtk-3|xvfb|weston|tmux|openssh-server|slirp4netns/i);
    // Exec transport: no listener, no daemon, no key material in the image.
    expect(nonComments).not.toMatch(/^\s*EXPOSE\b/m);
    expect(nonComments).not.toMatch(/sshd|authorized_keys|ssh_host_|ssh-keygen|ENTRYPOINT/);
    expect(nonComments).toMatch(/^USER waylode$/m);
    expect(nonComments).toContain('CMD ["sleep", "infinity"]');
    expect(nonComments).not.toContain('CMD ["--help"]');
  });

  it("headless-release.yml publishes and attests multi-arch images on v* tags only, from a commit CI passed, and leaves every archive and GitHub release to release.yml, while headless-pr.yml validates Containerfile.headless read-only on PRs", () => {
    const releaseWf = readFileSync(path.join(root, ".github/workflows/headless-release.yml"), "utf8");
    expect(releaseWf).not.toMatch(/^\s*pull_request:/m);
    expect(releaseWf).toContain("group: ${{ github.workflow }}-${{ inputs.tag || github.ref_name }}");
    expect(releaseWf).toContain("cancel-in-progress: false");
    expect(releaseWf).toContain("github.ref == format('refs/tags/{0}', inputs.tag || github.ref_name)");
    expect(releaseWf).toContain("startsWith(github.ref, 'refs/tags/v')");
    expect(releaseWf).toContain("file: Containerfile.headless");
    expect(releaseWf).toContain("platforms: linux/amd64,linux/arm64");
    expect(releaseWf).toContain("ghcr.io/bharathvbcr/waylode-headless");
    expect(releaseWf).toContain("packages: write");
    expect(releaseWf).toContain("id-token: write");
    expect(releaseWf).toContain("attestations: write");
    expect(releaseWf).toContain("id: build");
    expect(releaseWf).toContain("push: true");
    expect(releaseWf).not.toContain("cache-from:");
    expect(releaseWf).not.toContain("cache-to:");
    expect(releaseWf).toContain("actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8");
    expect(releaseWf).toContain("subject-name: ghcr.io/bharathvbcr/waylode-headless");
    expect(releaseWf).toContain("subject-digest: ${{ steps.build.outputs.digest }}");
    expect(releaseWf).toContain(
      "type=raw,value=latest,enable=${{ startsWith(github.ref, 'refs/tags/v') && !contains(github.ref_name, '-') }}",
    );
    // release.yml alone builds, signs and uploads the suite archives, onto a draft.
    expect(releaseWf).not.toMatch(/unknown-linux-musl|waylode-suite-|cargo build/);
    expect(releaseWf).not.toMatch(/contents: write|releases\/|gh release|GPG_|environment:/);
    const suiteWf = readFileSync(path.join(root, ".github/workflows/release.yml"), "utf8");
    expect(suiteWf).toContain("--manifest-path crates/waylode-cred-broker/Cargo.toml");
    expect(suiteWf).toMatch(/expected\+=\(waylode-cred-broker\)/);
    // No image comes from a commit CI has not passed.
    expect(releaseWf).toContain("git ls-remote --exit-code origin");
    const preflight = releaseWf.slice(releaseWf.indexOf("  preflight:\n"), releaseWf.indexOf("  oci-image:\n"));
    expect(preflight).toContain("run: node scripts/release-state.mjs ready\n");
    expect(preflight).toContain("    permissions:\n      contents: read\n      actions: read\n    outputs:\n");
    const image = releaseWf.slice(releaseWf.indexOf("  oci-image:\n"));
    expect(image).toContain("    needs: [preflight]\n");
    expect(image).not.toMatch(/^    if:/m);
    expect(image).toContain("          ref: ${{ needs.preflight.outputs.commit }}\n");
    expect(releaseWf).toContain("target: runtime-base");
    expect(releaseWf).toContain("dpkg --compare-versions");
    expect(releaseWf).toContain("ge 2.50.1");
    expect(releaseWf).toContain("worktree add -q --relative-paths");
    expect(releaseWf.indexOf("worktree add -q --relative-paths")).toBeLessThan(releaseWf.indexOf("Build and push multi-arch headless OCI image"));
    expect(releaseWf).not.toContain("package-headless-linux.sh");
    expect(releaseWf).toContain("/usr/bin/bwrap --version");
    expect(releaseWf).toContain("/usr/bin/pasta --version");
    expect(releaseWf).toContain("--unshare-user");
    expect(releaseWf).not.toContain("{{is_default_branch}}");
    expect(releaseWf).not.toContain("waylode-headless-*.tar.gz");

    const prWf = readFileSync(path.join(root, ".github/workflows/headless-pr.yml"), "utf8");
    expect(prWf).toMatch(/^\s*pull_request:/m);
    expect(prWf).toContain("'Containerfile.headless'");
    expect(prWf).toContain("'crates/waylode-cred-broker/**'");
    expect(prWf).toContain("'sidecar-pins.json'");
    expect(prWf).toContain("'scripts/cloud/**'");
    expect(prWf).toContain("'.github/workflows/headless-pr.yml'");
    expect(prWf).toContain("'.github/workflows/headless-release.yml'");
    expect(prWf).toContain("cancel-in-progress: true");
    expect(prWf).toContain("contents: read");
    expect(prWf).not.toMatch(/:\s*write\b/);
    expect(prWf).toContain("file: Containerfile.headless");
    expect(prWf).toContain("platforms: linux/amd64,linux/arm64");
    expect(prWf).toContain("push: false");
    expect(prWf).toContain("cache-from: type=gha");
    expect(prWf).toContain("cache-to: type=gha,mode=max");
    // A pull request runs the same Git floor and containment smoke checks a release does.
    const smoke = (yaml: string, end: string) =>
      yaml.slice(yaml.indexOf("      - name: Build headless runtime base for Git smoke check"), yaml.indexOf(`      - name: ${end}`));
    const releaseSmoke = smoke(releaseWf, "Build and push multi-arch headless OCI image");
    expect(releaseSmoke).toContain("wl doctor --json");
    expect(smoke(prWf, "Build multi-arch headless OCI image")).toBe(releaseSmoke);
  });
});

describe("supply-chain pins (OpenSSF Scorecard: PinnedDependencies, BinaryArtifacts)", () => {
  const setupSh = readFileSync(path.join(root, ".devcontainer/setup.sh"), "utf8");

  it("the devcontainer setup runs no downloaded script and no unpinned global npm install", () => {
    expect(setupSh).not.toMatch(/\|\s*(ba)?sh\b/);
    expect(setupSh).not.toMatch(/npm\s+(install|i)\s+(-g|--global)/);
  });

  it("every devcontainer download goes through the sha256-verified helper with a pinned digest", () => {
    const curls = setupSh.split("\n").filter((line) => /^\s*curl\s+-/.test(line));
    expect(curls).toHaveLength(1); // the body of fetch_pinned, nothing else
    expect(setupSh).toMatch(/echo "\$2  \$DOWNLOAD_DIR\/\$3" \| sha256sum -c -/);
    const digests = [...setupSh.matchAll(/^\s*(?:ACTIONLINT|BUN)_SHA256=(\S+)$/gm)].map((m) => m[1]);
    expect(digests).toHaveLength(4); // two tools x two architectures
    for (const digest of digests) expect(digest).toMatch(/^[0-9a-f]{64}$/);
    const fetches = setupSh.split("\n").filter((line) => /^\s*fetch_pinned\s+"/.test(line));
    expect(fetches).toHaveLength(2);
  });

  it("the devcontainer installs the bun version package.json names", () => {
    const pkg = JSON.parse(readFileSync(path.join(root, "package.json"), "utf8")) as { packageManager: string };
    expect(setupSh).toContain(`BUN_VERSION=${pkg.packageManager.replace("bun@", "")} `);
  });

  it("the vendored framework tree holds no WebAssembly binary and PATCHES.json records its removal", () => {
    const framework = path.join(root, "src-tauri/framework");
    const found: string[] = [];
    const walk = (dir: string) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) walk(full);
        else if (entry.name.endsWith(".wasm")) found.push(path.relative(framework, full));
      }
    };
    walk(framework);
    expect(found).toEqual([]);
    const manifest = JSON.parse(readFileSync(path.join(framework, "PATCHES.json"), "utf8")) as {
      crates: { name: string; files: Record<string, string>; changes: Record<string, { patched: string | null }> }[];
    };
    const wry = manifest.crates.find((crate) => crate.name === "wry");
    expect(wry?.files["examples/custom_protocol/wasm.wasm"]).toBeUndefined();
    expect(wry?.changes["examples/custom_protocol/wasm.wasm"]?.patched).toBeNull();
  });

  it("no workspace resolves a vitest or @vitest/mocker inside GHSA-82fw-gwwq-j7x9 (>=2.1.0 <4.1.11, 5.0.0-beta.1 up to 5.0.0-rc.2)", () => {
    const parse = (v: string) => v.split(/[-.]/).slice(0, 3).map(Number);
    const vulnerable = (version: string) => {
      const [major, minor, patch] = parse(version);
      const pre = version.includes("-");
      if (major === 5) return major === 5 && minor === 0 && patch === 0 && /^5\.0\.0-(beta|alpha|rc\.[01]$)/.test(version) && pre;
      if (major === 4) return minor < 1 || (minor === 1 && patch < 11);
      return major >= 2;
    };
    for (const lock of ["bun.lock", "packages/waylode-core/bun.lock", "apps/mobile/bun.lock"]) {
      const text = readFileSync(path.join(root, lock), "utf8");
      const resolved = [...text.matchAll(/"(vitest|@vitest\/mocker)": \["[^"@]*(?:@vitest\/mocker|vitest)@([^"]+)"/g)];
      expect(resolved.length, `${lock} resolves vitest`).toBeGreaterThan(0);
      for (const [, name, version] of resolved) expect(vulnerable(version), `${lock}: ${name}@${version}`).toBe(false);
    }
  });
});
