// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { parseVerifyingKeys } from "./sidecar-verifying-keys.mjs";

const script = fileURLToPath(new URL("./sidecar-verifying-keys.mjs", import.meta.url));
const key = (byte: number) => Buffer.alloc(32, byte).toString("base64");

/** The step as release.yml runs it, with a job summary to write to. */
function run(value?: string) {
  const dir = mkdtempSync(path.join(tmpdir(), "sidecar-keys-"));
  const summaryFile = path.join(dir, "summary.md");
  try {
    const env: NodeJS.ProcessEnv = { ...process.env, GITHUB_STEP_SUMMARY: summaryFile };
    delete env.WAYLODE_SIDECAR_VERIFYING_KEYS;
    if (value !== undefined) env.WAYLODE_SIDECAR_VERIFYING_KEYS = value;
    const result = spawnSync(process.execPath, [script], { encoding: "utf8", env });
    return { status: result.status, text: result.stdout + result.stderr, summary: readFileSync(summaryFile, "utf8") };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("WAYLODE_SIDECAR_VERIFYING_KEYS", () => {
  it("is read as the shared cases say, like the build script reads it", () => {
    const cases = readFileSync(new URL("../src-tauri/build_support/verifying_keys.cases.txt", import.meta.url), "utf8")
      .split("\n")
      .filter((line) => line && !line.startsWith("#"));
    expect(cases.length).toBeGreaterThan(20);
    for (const line of cases) {
      const bar = line.indexOf("|");
      const verdict = line.slice(0, bar);
      const input = line.slice(bar + 1).replaceAll("\\n", "\n").replaceAll("\\k", "KEY");
      if (verdict === "reject") expect(() => parseVerifyingKeys(input), line).toThrow();
      else expect(parseVerifyingKeys(input), line).toHaveLength(Number(verdict));
    }
  });

  it("does not stop a release when it is missing, and says what that release cannot do", () => {
    for (const value of [undefined, "", "  \n"]) {
      const { status, text, summary } = run(value);
      expect(status).toBe(0);
      expect(text).toMatch(/^::warning title=This release cannot check signed helper downloads::/);
      for (const said of [text, summary]) {
        expect(said).toContain("cannot check signed helper downloads");
        expect(said).toContain("No helper signature was checked");
      }
    }
    const doc = readFileSync(new URL("../docs/RELEASE_SIGNING.md", import.meta.url), "utf8");
    expect(run().summary).toContain('docs/RELEASE_SIGNING.md, "Helper downloads"');
    expect(doc).toMatch(/^## Helper downloads$/m);
  });

  it("stops a release when it is malformed, without repeating what was in it", () => {
    const pasted = Buffer.from("not a real key, only a stand-in!").toString("base64");
    for (const value of [pasted, `a=${pasted},`, `a=${pasted},a=${key(2)}`, `-----BEGIN PRIVATE KEY-----\n${pasted}`]) {
      const { status, text, summary } = run(value);
      expect(status).toBe(1);
      expect(text).toMatch(/^::error /);
      expect(text + summary).not.toContain(pasted.slice(0, 10));
    }
  });

  it("says to stop and make a new pair when the variable holds a private key", () => {
    const { privateKey } = generateKeyPairSync("ed25519");
    const der = privateKey.export({ type: "pkcs8", format: "der" });
    for (const value of [
      privateKey.export({ type: "pkcs8", format: "pem" }).toString(),
      `2027-a=${der.toString("base64")}`,
      `2027-a=${Buffer.concat([der.subarray(16), Buffer.alloc(32, 7)]).toString("base64")}`,
    ]) {
      const { status, text, summary } = run(value);
      expect(status).toBe(1);
      for (const said of [text, summary]) expect(said).toContain("Delete the variable and make a new key pair");
      expect(text + summary).not.toContain(der.subarray(18).toString("base64").slice(0, 10));
    }
  });

  it("names the keys of a release and does not claim that a helper was verified", () => {
    const { status, text, summary } = run(`2027-a=${key(1)},2027-b=${key(2)}`);
    expect(status).toBe(0);
    expect(text).toMatch(/^::notice /);
    expect(text).toContain("trust 2 key(s)");
    expect(summary).toContain("2027-b");
    expect(text).toContain("No helper signature was checked");
  });
});
