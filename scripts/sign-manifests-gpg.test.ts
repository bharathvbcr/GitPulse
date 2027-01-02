// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// release.yml's "Sign SHA256SUMS With Release GPG Key" step, taken out of the
// workflow and run with throwaway keys.

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

const releaseWorkflow = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
const headlessWorkflow = readFileSync(new URL("../.github/workflows/headless-release.yml", import.meta.url), "utf8");

function stepIn(workflow: string, jobId: string): string {
  const at = (node: unknown, key: string) => (node instanceof Map ? node.get(key) : undefined);
  const steps = at(at(at(parseWorkflowYaml(workflow), "jobs"), jobId), "steps") as unknown[];
  const found = steps.find((s) => (at(s, "name") as { value?: string } | undefined)?.value?.trim() === "Sign SHA256SUMS With Release GPG Key");
  return (at(found, "run") as { value: string }).value;
}

const hasGpg = process.platform !== "win32" && spawnSync("gpg", ["--version"]).status === 0;

describe.runIf(hasGpg)("the release GPG signature step", () => {
  let root = "";
  const homes: string[] = [];
  const keys: Record<"committed" | "other", { secret: string; public: string }> = {
    committed: { secret: "", public: "" },
    other: { secret: "", public: "" },
  };
  const gpg = (home: string, args: string[]) => {
    const result = spawnSync("gpg", ["--batch", "--homedir", home, ...args], { encoding: "utf8", timeout: 60_000 });
    expect(result.status, result.stderr).toBe(0);
    return result.stdout;
  };

  beforeAll(() => {
    root = mkdtempSync(path.join(tmpdir(), "waylode-gpg-"));
    for (const name of ["committed", "other"] as const) {
      // Short: gpg-agent's socket path has to fit a Unix socket name.
      const home = mkdtempSync(path.join(tmpdir(), "g-"));
      homes.push(home);
      gpg(home, ["--passphrase", "", "--pinentry-mode", "loopback", "--quick-gen-key", `${name} <${name}@example.invalid>`, "ed25519", "sign", "never"]);
      keys[name] = { secret: gpg(home, ["--armor", "--export-secret-keys"]), public: gpg(home, ["--armor", "--export"]) };
    }
  }, 120_000);

  afterAll(() => {
    for (const home of homes) spawnSync("gpgconf", ["--homedir", home, "--kill", "all"], { timeout: 30_000 });
    for (const dir of [root, ...homes]) rmSync(dir, { recursive: true, force: true });
  });

  function sign(secret: string, workflow: string, jobId: string, checksumsDir: string, outDir: string) {
    const work = mkdtempSync(path.join(root, "run-"));
    for (const dir of ["docs/security", checksumsDir, outDir, "home", "tmp"]) mkdirSync(path.join(work, dir), { recursive: true });
    writeFileSync(path.join(work, "docs/security/WAYLODE_RELEASE_GPG.asc"), keys.committed.public);
    writeFileSync(path.join(work, `${checksumsDir}/Waylode_0.2.6_SHA256SUMS.txt`), "0  a\n");
    const result = spawnSync("bash", ["--noprofile", "--norc", "-eo", "pipefail", "-c", stepIn(workflow, jobId)], {
      cwd: work,
      encoding: "utf8",
      timeout: 60_000,
      env: {
        ...process.env, HOME: path.join(work, "home"), RUNNER_TEMP: work, RELEASE_TAG: "v0.2.6",
        GPG_PRIVATE_KEY: secret, GPG_PASSPHRASE: "",
      },
    });
    return { ...result, signature: path.join(work, `${outDir}/Waylode_0.2.6_SHA256SUMS.txt.asc`) };
  }

  it.each([
    ["release.yml", releaseWorkflow, "sign-manifests", "release-checksums", "signed-manifests"],
    ["headless-release.yml", headlessWorkflow, "sign-checksums", "signed-checksums", "signed-checksums"],
  ] as const)("%s passes with the key whose public half is committed", { timeout: 90_000 }, (_name, workflow, jobId, checksumsDir, outDir) => {
    const result = sign(keys.committed.secret, workflow, jobId, checksumsDir, outDir);
    expect(result.status, result.stderr).toBe(0);
    expect(existsSync(result.signature)).toBe(true);
  });

  it.each([
    ["release.yml", releaseWorkflow, "sign-manifests", "release-checksums", "signed-manifests"],
    ["headless-release.yml", headlessWorkflow, "sign-checksums", "signed-checksums", "signed-checksums"],
  ] as const)("%s fails with any other secret key", { timeout: 90_000 }, (_name, workflow, jobId, checksumsDir, outDir) => {
    const result = sign(keys.other.secret, workflow, jobId, checksumsDir, outDir);
    expect(result.status, result.stderr).not.toBe(0);
    expect(result.stderr).toMatch(/No public key|Can't check signature/);
  });
});
