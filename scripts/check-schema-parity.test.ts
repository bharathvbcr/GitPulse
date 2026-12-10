import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import {
  SERVE_CONTRACT,
  collect,
  contractRow,
  parseArgs,
  summarize,
  usage,
} from "./check-schema-parity.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SCRIPT = path.join(REPO_ROOT, "scripts", "check-schema-parity.mjs");

const tempDirs: string[] = [];
afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

describe("check-schema-parity (dc-parity wrapper)", () => {
  it("parses CLI flags and rejects invalid options", () => {
    expect(parseArgs([])).toEqual({
      app: "/Applications/Waylode.app",
      timeoutMs: 10_000,
      json: false,
    });
    expect(parseArgs(["--json", "--app", "/tmp/Custom.app", "--timeout", "2500"])).toEqual({
      app: "/tmp/Custom.app",
      timeoutMs: 2500,
      json: true,
    });
    expect("error" in parseArgs(["--timeout", "0"])).toBe(true);
    expect("error" in parseArgs(["--timeout", "abc"])).toBe(true);
    expect("error" in parseArgs(["--bogus"])).toBe(true);
    expect(usage()).toContain("check-schema-parity");
  });

  it("summarizes verdicts cleanly and requires at least one match", () => {
    expect(summarize([
      { reader: "a", verdict: "match", detail: "ok" },
      { reader: "b", verdict: "absent", detail: "not installed" },
    ])).toEqual({ ok: true, summary: "OK: 1 match · 1 absent (not checked)" });

    expect(summarize([
      { reader: "a", verdict: "match", detail: "ok" },
      { reader: "b", verdict: "stale", detail: "behind" },
    ]).ok).toBe(false);

    expect(summarize([
      { reader: "a", verdict: "match", detail: "ok" },
      { reader: "b", verdict: "unverifiable", detail: "bad" },
    ]).ok).toBe(false);

    expect(summarize([
      { reader: "a", verdict: "absent", detail: "not installed" },
    ]).ok).toBe(false);
  });

  it("compares Manvi serve contract byte for byte", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-contract-"));
    tempDirs.push(dir);
    const ownerDir = path.join(dir, "manvi");
    const copyPath = path.join(dir, "copy.json");
    const ownedPath = path.join(ownerDir, SERVE_CONTRACT);
    mkdirSync(path.dirname(ownedPath), { recursive: true });
    writeFileSync(ownedPath, '{"v":1}\n');
    writeFileSync(copyPath, '{"v":1}\n');

    expect(contractRow("serve", copyPath, null).verdict).toBe("absent");
    expect(contractRow("serve", copyPath, ownerDir).verdict).toBe("match");

    writeFileSync(copyPath, '{"v":2}\n');
    expect(contractRow("serve", copyPath, ownerDir).verdict).toBe("stale");
  });

  it("collects structured parity rows from dc-parity --json", async () => {
    const res = await collect({
      app: "/nonexistent/Waylode.app",
      timeoutMs: 5_000,
      env: { ...process.env, PATH: "/usr/bin:/bin" },
    });
    expect(res.ownerError).toBeNull();
    expect(res.owner).not.toBeNull();
    expect(res.owner?.store).toBeGreaterThan(0);
    expect(res.owner?.dc_verify).toBeGreaterThan(0);
    expect(res.owner?.dc_evidence).toBeGreaterThan(0);
    expect(res.owner?.dc_grep).toBeGreaterThan(0);
    expect(res.owner?.dc_grep_cache).toBeGreaterThan(0);

    const manifestRow = res.rows.find((r) => r.reader === "DevCouncil protocols/schema-versions/v1.json");
    expect(manifestRow?.verdict).toBe("match");

    const vendoredRow = res.rows.find((r) => r.reader === "Waylode vendored crates");
    expect(vendoredRow?.verdict).toBe("match");

    const { ok } = summarize(res.rows);
    expect(ok).toBe(true);
  });

  it("CLI emits valid JSON and exits 0 on pass, 2 on bad flag", () => {
    const okRun = spawnSync(process.execPath, [SCRIPT, "--json", "--app", "/nonexistent/Waylode.app"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
      env: { ...process.env, PATH: "/usr/bin:/bin" },
    });
    expect(okRun.status).toBe(0);
    const parsed = JSON.parse(okRun.stdout);
    expect(parsed.ok).toBe(true);
    expect(Array.isArray(parsed.rows)).toBe(true);

    const badRun = spawnSync(process.execPath, [SCRIPT, "--bogus"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
    });
    expect(badRun.status).toBe(2);

    const helpRun = spawnSync(process.execPath, [SCRIPT, "--help"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
    });
    expect(helpRun.status).toBe(0);
    expect(helpRun.stdout).toContain("check-schema-parity");
  });
});
