import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildBunAuditArgs,
  buildCargoDenyArgs,
  discoverLockfiles,
  isCargoDenyMissing,
  runDependencyAudits,
} from "./run-dependency-audits.mjs";

const tempDirs: string[] = [];

function makePolicyFile(ignores: Array<{ lockfile: string; id: string; rationale: string; revisitBy: string }>): string {
  const dir = mkdtempSync(path.join(tmpdir(), "dep-audit-test-"));
  tempDirs.push(dir);
  const file = path.join(dir, "bun-audit-ignores.json");
  writeFileSync(file, JSON.stringify({ ignores }, null, 2), "utf8");
  return file;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("run-dependency-audits", () => {
  it("discovers tracked bun.lock and Cargo.lock files while excluding node_modules/", () => {
    const fakeExec = () =>
      [
        "src-tauri/Cargo.lock",
        "bun.lock",
        "node_modules/pkg/bun.lock",
        "apps/mobile/node_modules/x/bun.lock",
        "apps/mobile/bun.lock",
        "crates/waylode-gate-proxy/Cargo.lock",
        "",
      ].join("\0");

    const { bunLockfiles, cargoLockfiles } = discoverLockfiles("/fake/repo", fakeExec);
    expect(bunLockfiles).toEqual(["apps/mobile/bun.lock", "bun.lock"]);
    expect(cargoLockfiles).toEqual(["crates/waylode-gate-proxy/Cargo.lock", "src-tauri/Cargo.lock"]);
  });

  it("scopes bun audit ignores strictly to the matching lockfile", () => {
    const ignores = [
      { lockfile: "bun.lock", id: "GHSA-aaaa-bbbb-cccc", rationale: "root only", revisitBy: "2027-01-15" },
      { lockfile: "apps/mobile/bun.lock", id: "GHSA-1111-2222-3333", rationale: "mobile only", revisitBy: "2027-01-15" },
    ];
    expect(buildBunAuditArgs("bun.lock", ignores)).toEqual(["audit", "--ignore=GHSA-aaaa-bbbb-cccc"]);
    expect(buildBunAuditArgs("apps/mobile/bun.lock", ignores)).toEqual(["audit", "--ignore=GHSA-1111-2222-3333"]);
    expect(buildBunAuditArgs("packages/waylode-core/bun.lock", ignores)).toEqual(["audit"]);
  });

  it("builds cargo deny args with manifest-path, shared deny.toml, and --all-features", () => {
    expect(buildCargoDenyArgs("src-tauri/Cargo.lock")).toEqual([
      "deny",
      "--manifest-path",
      "src-tauri/Cargo.toml",
      "--config",
      "src-tauri/deny.toml",
      "check",
      "--all-features",
    ]);
    expect(buildCargoDenyArgs("crates/waylode-gate-proxy/Cargo.lock")).toEqual([
      "deny",
      "--manifest-path",
      "crates/waylode-gate-proxy/Cargo.toml",
      "--config",
      "src-tauri/deny.toml",
      "check",
      "--all-features",
    ]);
  });

  it("executes every discovered lockfile and collects all failures even when the first lockfile fails", () => {
    const policyPath = makePolicyFile([
      { lockfile: "bun.lock", id: "GHSA-gcqx-w48m-w2h4", rationale: "dev-only", revisitBy: "2027-01-15" },
    ]);
    const calls: Array<{ file: string; args: string[]; cwd: string }> = [];
    const logs: string[] = [];
    const errors: string[] = [];

    const fakeExec = (file: string, args: string[], opts: { cwd?: string }) => {
      calls.push({ file, args, cwd: String(opts.cwd ?? "") });
      if (file === "git") {
        return ["apps/mobile/bun.lock", "bun.lock", "crates/a/Cargo.lock", "src-tauri/Cargo.lock"].join("\0");
      }
      if (file === "bun" && args[0] === "--version") return "1.4.2";
      if (file === "cargo" && args[0] === "deny" && args[1] === "--version") return "cargo-deny 0.16.0";
      if (file === "bun" && String(opts.cwd).endsWith("mobile")) {
        throw Object.assign(new Error("bun audit failed"), { status: 1, stdout: "mobile advisory", stderr: "" });
      }
      if (file === "cargo" && args.includes("crates/a/Cargo.toml")) {
        throw Object.assign(new Error("cargo deny failed"), { status: 1, stdout: "", stderr: "crate a denied" });
      }
      return "ok";
    };

    const result = runDependencyAudits({
      repoRoot: "/repo",
      ignoresPath: policyPath,
      execFile: fakeExec as never,
      log: (line) => logs.push(line),
      logError: (line) => errors.push(line),
    });

    expect(result.exitCode).toBe(1);
    expect(result.failures.map((f) => f.lockfile)).toEqual(["apps/mobile/bun.lock", "crates/a/Cargo.lock"]);
    // Confirm subsequent lockfiles still ran after earlier failures.
    expect(logs).toContain("PASS [bun audit]: bun.lock");
    expect(logs).toContain("PASS [cargo-deny]: src-tauri/Cargo.lock");
    // Confirm root bun.lock received its scoped ignore while apps/mobile did not.
    const rootCall = calls.find((c) => c.file === "bun" && c.args[0] === "audit" && c.cwd === "/repo");
    const mobileCall = calls.find((c) => c.file === "bun" && c.args[0] === "audit" && c.cwd.endsWith("mobile"));
    expect(rootCall?.args).toEqual(["audit", "--ignore=GHSA-gcqx-w48m-w2h4"]);
    expect(mobileCall?.args).toEqual(["audit"]);
  });

  it("exits with code 2 when cargo-deny is missing on a local host rather than silently passing", () => {
    const policyPath = makePolicyFile([]);
    const errors: string[] = [];

    const fakeExec = (file: string, args: string[]) => {
      if (file === "git") return ["bun.lock", "src-tauri/Cargo.lock"].join("\0");
      if (file === "bun") return "ok";
      if (file === "cargo" && args[0] === "deny") {
        throw Object.assign(new Error("no such command"), {
          status: 101,
          stderr: "error: no such command: `deny`\n",
        });
      }
      return "ok";
    };

    const result = runDependencyAudits({
      repoRoot: "/repo",
      ignoresPath: policyPath,
      execFile: fakeExec as never,
      log: () => {},
      logError: (line) => errors.push(line),
    });

    expect(result.exitCode).toBe(2);
    expect(result.missingTools).toContain("cargo-deny");
    expect(errors.join("\n")).toContain("cargo-deny is not installed");
  });

  it("detects missing cargo-deny from both ENOENT and cargo subcommand error", () => {
    expect(isCargoDenyMissing(Object.assign(new Error("spawn cargo ENOENT"), { code: "ENOENT" }))).toBe(true);
    expect(isCargoDenyMissing({ status: 101, stderr: "error: no such command: `deny`" })).toBe(true);
    expect(isCargoDenyMissing({ status: 1, stderr: "advisories FAILED" })).toBe(false);
  });

  it("exits with code 0 when all discovered lockfiles pass", () => {
    const policyPath = makePolicyFile([]);
    const logs: string[] = [];

    const fakeExec = (file: string) => {
      if (file === "git") return ["bun.lock", "src-tauri/Cargo.lock"].join("\0");
      return "ok";
    };

    const result = runDependencyAudits({
      repoRoot: "/repo",
      ignoresPath: policyPath,
      execFile: fakeExec as never,
      log: (line) => logs.push(line),
      logError: () => {},
    });

    expect(result.exitCode).toBe(0);
    expect(result.failures).toEqual([]);
    expect(result.missingTools).toEqual([]);
    expect(logs.at(-1)).toContain("audited 1 bun.lock and 1 Cargo.lock");
  });
});
