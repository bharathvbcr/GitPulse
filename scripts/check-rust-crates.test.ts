import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  HARNESS_CRATE_DIRS,
  STANDALONE_CRATES,
  cargoArgsForMode,
  eligibleCrates,
  main,
  parseArgs,
  runChecks,
} from "./check-rust-crates.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Scan `crates/<name>/Cargo.toml` and `src-tauri/crates/<name>/Cargo.toml`,
 * excluding any `fuzz/` subcrate and the HARNESS_CRATE_DIRS that
 * scripts/check-headless-tests.mjs runs instead, and return sorted repository-relative crate
 * directories (e.g. `crates/waylode-worktree`, `src-tauri/crates/waylode-protocol`).
 */
function discoverStandaloneCrates(root = REPO_ROOT): string[] {
  const found: string[] = [];
  for (const parent of ["crates", "src-tauri/crates"]) {
    const absParent = path.join(root, parent);
    if (!existsSync(absParent)) continue;
    for (const entry of readdirSync(absParent)) {
      if (entry === "fuzz") continue;
      const absDir = path.join(absParent, entry);
      if (!statSync(absDir).isDirectory()) continue;
      if (HARNESS_CRATE_DIRS.includes(`${parent}/${entry}`)) continue;
      if (existsSync(path.join(absDir, "Cargo.toml"))) {
        found.push(`${parent}/${entry}`);
      }
    }
  }
  return found.sort();
}

/** Extract a single top-level job block from a GitHub Actions workflow file. */
function jobBlock(workflowText: string, jobId: string): string {
  const match = new RegExp(`\\n  ${jobId}:\\n([\\s\\S]*?)(?=\\n  [a-z][a-z0-9-]*:\\n|$)`).exec(workflowText);
  return match?.[1] ?? "";
}

/**
 * Extract the workspace paths listed under `Swatinem/rust-cache` `workspaces:`
 * inside a job block (handles both inline scalar `workspaces: src-tauri` and
 * multiline block `workspaces: |\n  ...`).
 */
function rustCacheWorkspaces(jobText: string): string[] {
  const cacheStep = /uses:\s*Swatinem\/rust-cache@[\s\S]*?(?=\n\s*-\s+(?:name|uses|run):|$)/.exec(jobText)?.[0];
  if (!cacheStep) return [];

  const blockMatch = /workspaces:\s*\|\s*\n((?:\s+\S.*\n?)*)/.exec(cacheStep);
  if (blockMatch) {
    const lines = blockMatch[1].split("\n");
    const firstIndent = lines.find((l) => l.trim().length > 0)?.match(/^(\s*)/)?.[1].length ?? 0;
    const workspaces: string[] = [];
    for (const line of lines) {
      if (line.trim().length === 0) continue;
      const indent = line.match(/^(\s*)/)?.[1].length ?? 0;
      if (indent < firstIndent) break;
      workspaces.push(line.trim());
    }
    return workspaces;
  }

  const inlineMatch = /workspaces:\s*(\S+)/.exec(cacheStep);
  return inlineMatch ? [inlineMatch[1].trim()] : [];
}

describe("check-rust-crates CLI and execution", () => {
  it("parses --mode fmt, clippy, test and rejects missing/unknown arguments", () => {
    expect(parseArgs(["--mode", "fmt"])).toEqual({ ok: true, help: false, mode: "fmt" });
    expect(parseArgs(["--mode=clippy"])).toEqual({ ok: true, help: false, mode: "clippy" });
    expect(parseArgs(["--mode", "test"])).toEqual({ ok: true, help: false, mode: "test" });
    expect(parseArgs(["--help"])).toEqual({ ok: true, help: true });
    expect(parseArgs(["-h"])).toEqual({ ok: true, help: true });

    expect(parseArgs([]).ok).toBe(false);
    expect(parseArgs(["--mode"]).ok).toBe(false);
    expect(parseArgs(["--mode", "bench"]).ok).toBe(false);
    expect(parseArgs(["--unknown"]).ok).toBe(false);
  });

  it("answers --help and -h with usage and exit 0, and rejects unknown flags with exit 2", () => {
    for (const flag of ["--help", "-h"]) {
      const logs: string[] = [];
      const code = main([flag], { log: (line) => logs.push(line), error: () => {} });
      expect(code).toBe(0);
      expect(logs.join("\n")).toContain("Usage:");
    }

    const errs: string[] = [];
    const code = main(["--nope"], { log: () => {}, error: (line) => errs.push(line) });
    expect(code).toBe(2);
    expect(errs.join("\n")).toContain("unknown argument");
  });

  it("filters crates by host OS: all 4 on Linux/macOS, all but the Unix-only worktree crate on Windows", () => {
    const linux = eligibleCrates("linux").map((c) => c.dir);
    const darwin = eligibleCrates("darwin").map((c) => c.dir);
    const win32 = eligibleCrates("win32").map((c) => c.dir);

    expect(linux).toEqual([
      "crates/waylode-worktree",
      "crates/waylode-gate-proxy",
      "src-tauri/crates/waylode-vt",
      "src-tauri/crates/waylode-protocol",
    ]);
    expect(darwin).toEqual(linux);
    expect(win32).toEqual([
      "crates/waylode-gate-proxy",
      "src-tauri/crates/waylode-vt",
      "src-tauri/crates/waylode-protocol",
    ]);
  });

  it("builds exact locked, non-fail-fast cargo arguments per mode", () => {
    const manifest = "src-tauri/crates/waylode-protocol/Cargo.toml";
    expect(cargoArgsForMode(manifest, "fmt")).toEqual([
      "fmt",
      "--manifest-path",
      manifest,
      "--",
      "--check",
    ]);
    expect(cargoArgsForMode(manifest, "clippy")).toEqual([
      "clippy",
      "--manifest-path",
      manifest,
      "--locked",
      "--all-targets",
      "--",
      "-D",
      "warnings",
    ]);
    expect(cargoArgsForMode(manifest, "test")).toEqual([
      "test",
      "--manifest-path",
      manifest,
      "--locked",
      "--no-fail-fast",
      "--",
      "--test-threads=1",
    ]);
  });

  it("runs all eligible crates without short-circuiting on failure and emits ::group:: markers", () => {
    const calls: string[][] = [];
    const logs: string[] = [];
    const errs: string[] = [];

    const code = main(["--mode", "test"], {
      platform: "linux",
      log: (line) => logs.push(line),
      error: (line) => errs.push(line),
      run: (_program, args) => {
        calls.push(args);
        const failFirst = args.includes("crates/waylode-worktree/Cargo.toml");
        return { ok: !failFirst, detail: failFirst ? "exit 101" : "exit 0", ms: 1 };
      },
    });

    expect(code).toBe(1);
    expect(calls).toHaveLength(STANDALONE_CRATES.length);
    expect(calls.some((a) => a.includes("src-tauri/crates/waylode-protocol/Cargo.toml"))).toBe(true);
    expect(logs.filter((l) => l.startsWith("::group::"))).toHaveLength(STANDALONE_CRATES.length);
    expect(logs.filter((l) => l === "::endgroup::")).toHaveLength(STANDALONE_CRATES.length);
    expect(errs.join("\n")).toContain("waylode-worktree");
  });

  it("skips unixOnly crates on Windows and still runs cross-platform crates", () => {
    const ran: string[] = [];
    const logs: string[] = [];
    const outcomes = runChecks({
      mode: "clippy",
      platform: "win32",
      log: (line) => logs.push(line),
      run: (_program, args) => {
        ran.push(args.join(" "));
        return { ok: true, detail: "exit 0", ms: 1 };
      },
    });

    expect(outcomes.filter((o) => o.status === "skipped").map((o) => o.crate.name)).toEqual([
      "waylode-worktree",
    ]);
    expect(outcomes.filter((o) => o.status === "passed").map((o) => o.crate.name)).toEqual([
      "waylode-gate-proxy",
      "waylode-vt",
      "waylode-protocol",
    ]);
    expect(ran).toHaveLength(3);
    expect(ran.some((a) => a.includes("crates/waylode-worktree/Cargo.toml"))).toBe(false);
    expect(ran[2]).toContain("src-tauri/crates/waylode-protocol/Cargo.toml");
  });
});

describe("standalone Rust crate manifest-discovery contract", () => {
  const discovered = discoverStandaloneCrates();
  const registered = STANDALONE_CRATES.map((c) => c.dir).sort();

  it("registers every non-fuzz standalone crate under crates/ and src-tauri/crates/", () => {
    expect(discovered.length).toBeGreaterThanOrEqual(4);
    expect(registered).toEqual(discovered);
    for (const crate of STANDALONE_CRATES) {
      expect(crate.manifest).toBe(`${crate.dir}/Cargo.toml`);
      expect(existsSync(path.join(REPO_ROOT, crate.manifest))).toBe(true);
    }
  });

  it("caches every standalone crate in Swatinem/rust-cache workspaces in ci.yml and release.yml", () => {
    const ci = readFileSync(path.join(REPO_ROOT, ".github/workflows/ci.yml"), "utf8");
    const release = readFileSync(path.join(REPO_ROOT, ".github/workflows/release.yml"), "utf8");

    // Jobs in ci.yml that run all standalone crates (Linux/macOS + matrix rust-lint)
    for (const jobId of ["rust-lint", "rust-test-linux-extras", "rust-test-macos-extras"]) {
      const workspaces = rustCacheWorkspaces(jobBlock(ci, jobId));
      for (const crateDir of discovered) {
        expect(
          workspaces,
          `ci.yml job "${jobId}" Swatinem/rust-cache workspaces is missing "${crateDir}"`,
        ).toContain(crateDir);
      }
    }

    // Windows extras runs only cross-platform standalone crates
    const winWorkspaces = rustCacheWorkspaces(jobBlock(ci, "rust-test-windows-extras"));
    for (const crate of STANDALONE_CRATES.filter((c) => !c.unixOnly)) {
      expect(
        winWorkspaces,
        `ci.yml job "rust-test-windows-extras" Swatinem/rust-cache workspaces is missing "${crate.dir}"`,
      ).toContain(crate.dir);
    }

    // release.yml tests-rust-extras runs on Ubuntu and checks all standalone crates
    const releaseWorkspaces = rustCacheWorkspaces(jobBlock(release, "tests-rust-extras"));
    for (const crateDir of discovered) {
      expect(
        releaseWorkspaces,
        `release.yml job "tests-rust-extras" Swatinem/rust-cache workspaces is missing "${crateDir}"`,
      ).toContain(crateDir);
    }
  });
});
