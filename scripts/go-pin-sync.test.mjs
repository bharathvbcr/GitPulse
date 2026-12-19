import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, it } from "node:test";
import { checkGoParity } from "./check-go-parity.mjs";
import { applyGoPinSync } from "./sync-go-pin.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * @param {{
 *   gitpulse?: string,
 *   failset?: string,
 *   container?: string,
 *   devcouncil?: string,
 *   manvi?: string,
 *   jarvis?: string,
 * }} [versions]
 */
function setupFakeWorkspace(versions = {}) {
  const base = mkdtempSync(path.join(tmpdir(), "gitpulse-go-sync-"));
  const gp = path.join(base, "GitPulse");
  const dc = path.join(base, "DevCouncil");
  const manvi = path.join(base, "Manvi");
  const jarvis = path.join(base, "Jarvis");

  mkdirSync(path.join(gp, "go"), { recursive: true });
  mkdirSync(path.join(gp, "plugins", "waylode", "skills", "merge-train", "failset"), { recursive: true });
  mkdirSync(path.join(gp, ".github", "workflows"), { recursive: true });
  mkdirSync(path.join(dc, "backend", "go_orchestrator"), { recursive: true });
  mkdirSync(path.join(manvi, "manvi"), { recursive: true });
  mkdirSync(jarvis, { recursive: true });

  writeFileSync(path.join(gp, "go", "go.mod"), `module github.com/bharathvbcr/gitpulse/go\n\ngo ${versions.gitpulse ?? "1.27.5"}\n`);
  writeFileSync(
    path.join(gp, "plugins", "waylode", "skills", "merge-train", "failset", "go.mod"),
    `module github.com/bharathvbcr/waylode/plugins/waylode/skills/merge-train/failset\n\ngo ${versions.failset ?? "1.27.5"}\n`,
  );
  writeFileSync(path.join(gp, "Containerfile.linux-test"), `FROM ubuntu:22.04\nARG GO_VERSION=${versions.container ?? "1.27.5"}\n`);
  writeFileSync(
    path.join(gp, ".github", "workflows", "ci.yml"),
    `jobs:\n  gusset:\n    env:\n      DEVCOUNCIL_PIN: ${"a".repeat(40)}\n      GUSSET_PIN: ${"b".repeat(40)}\n`,
  );
  writeFileSync(
    path.join(dc, "backend", "go_orchestrator", "go.mod"),
    `module github.com/bharathvbcr/DevCouncil/backend/go_orchestrator\n\ngo ${versions.devcouncil ?? "1.27.5"}\n`,
  );
  writeFileSync(
    path.join(manvi, "manvi", "go.mod"),
    `module github.com/bharathvbcr/Manvi/manvi\n\ngo ${versions.manvi ?? "1.27.5"}\n`,
  );
  writeFileSync(path.join(jarvis, "go.mod"), `module github.com/bharathvbcr/Jarvis\n\ngo ${versions.jarvis ?? "1.27.5"}\n`);

  return { base, gp, dc, manvi, jarvis };
}

describe("GitPulse check-go-parity", () => {
  it("passes when all sibling modules declare the exact same Go patch version", () => {
    const ws = setupFakeWorkspace();
    try {
      const res = checkGoParity({
        root: ws.gp,
        requireDevCouncil: true,
        devcouncilRoot: ws.dc,
        manviRoot: ws.manvi,
        jarvisRoot: ws.jarvis,
      });
      assert.deepEqual(res.errors, []);
      assert.equal(res.expected, "1.27.5");
      assert.equal(res.checked.length, 5);
    } finally {
      rmSync(ws.base, { recursive: true, force: true });
    }
  });

  it("fails on a single Go patch mismatch in DevCouncil or failset", () => {
    const ws = setupFakeWorkspace({ devcouncil: "1.27.6", failset: "1.27.4" });
    try {
      const res = checkGoParity({
        root: ws.gp,
        requireDevCouncil: true,
        devcouncilRoot: ws.dc,
        manviRoot: ws.manvi,
        jarvisRoot: ws.jarvis,
      });
      assert.equal(res.errors.length, 2);
      assert.match(res.errors[0], /GitPulse failset.*1\.27\.4/);
      assert.match(res.errors[1], /DevCouncil go_orchestrator.*1\.27\.6/);
    } finally {
      rmSync(ws.base, { recursive: true, force: true });
    }
  });
});

describe("GitPulse sync-go-pin", () => {
  it("updates go.mod files, Containerfile, and optional DEVCOUNCIL_PIN idempotently", () => {
    const ws = setupFakeWorkspace();
    try {
      const nextCommit = "0123456789abcdef0123456789abcdef01234567";
      const first = applyGoPinSync({ root: ws.gp, goVersion: "1.27.6", devcouncilCommit: nextCommit });
      assert.deepEqual(first.updated, [
        "go/go.mod",
        "plugins/waylode/skills/merge-train/failset/go.mod",
        "Containerfile.linux-test",
        ".github/workflows/ci.yml",
      ]);
      assert.match(readFileSync(path.join(ws.gp, "go", "go.mod"), "utf8"), /^go 1\.27\.6$/m);
      assert.match(
        readFileSync(path.join(ws.gp, "plugins", "waylode", "skills", "merge-train", "failset", "go.mod"), "utf8"),
        /^go 1\.27\.6$/m,
      );
      assert.match(readFileSync(path.join(ws.gp, "Containerfile.linux-test"), "utf8"), /^ARG GO_VERSION=1\.27\.6$/m);
      assert.match(
        readFileSync(path.join(ws.gp, ".github", "workflows", "ci.yml"), "utf8"),
        new RegExp(`DEVCOUNCIL_PIN: ${nextCommit}`),
      );

      // Idempotent second run reports no updates.
      const second = applyGoPinSync({ root: ws.gp, goVersion: "1.27.6", devcouncilCommit: nextCommit });
      assert.deepEqual(second.updated, []);
    } finally {
      rmSync(ws.base, { recursive: true, force: true });
    }
  });

  it("rejects non-patch Go versions and malformed commits", () => {
    const ws = setupFakeWorkspace();
    try {
      assert.throws(() => applyGoPinSync({ root: ws.gp, goVersion: "1.27" }), /invalid Go patch version/);
      assert.throws(
        () => applyGoPinSync({ root: ws.gp, goVersion: "1.27.6", devcouncilCommit: "not-a-sha" }),
        /invalid 40-char DevCouncil commit SHA/,
      );
    } finally {
      rmSync(ws.base, { recursive: true, force: true });
    }
  });

  it("sync-go-pin.yml follows least-privilege permissions and opens PRs without pushing to main", () => {
    const yaml = readFileSync(path.join(REPO_ROOT, ".github", "workflows", "sync-go-pin.yml"), "utf8");
    const jobsAt = yaml.search(/^jobs\s*:/m);
    assert.ok(jobsAt > 0);
    assert.match(yaml.slice(0, jobsAt), /^permissions:\n\s+contents: read$/m);
    assert.match(yaml, /devcouncil-go-pin-bump/);
    assert.match(yaml, /gh pr create --base main/);
    assert.doesNotMatch(yaml, /push.*origin\s+main/);
  });
});
