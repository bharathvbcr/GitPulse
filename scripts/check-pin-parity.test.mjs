import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, it } from "node:test";
import { checkGitPulseParity } from "./check-pin-parity.mjs";

const DC = "7a38ae6409e99254fa3d2cd7a2bef97f5f6d8131";
const MANVI = "f13549ef90d089d9c333ba54a99f6162f90e8cfb";
const GUSSET = "4bf426aeaa18a3f70908b87f7385835be553bd9a";

/**
 * @param {{ ciYml?: string; vendorCommit?: string; goMod?: string; rustToml?: string }} [overrides]
 */
function makeGitPulseFixture(overrides = {}) {
  const dir = mkdtempSync(path.join(tmpdir(), "gp-pin-parity-"));
  mkdirSync(path.join(dir, ".github", "workflows"), { recursive: true });
  mkdirSync(path.join(dir, "go"), { recursive: true });
  mkdirSync(path.join(dir, "src-tauri", "vendored"), { recursive: true });

  writeFileSync(
    path.join(dir, ".github", "workflows", "ci.yml"),
    overrides.ciYml ??
      `env:\n  DEVMAP_REV: ${DC}\n  MANVI_REV: ${MANVI}\njobs:\n  gusset:\n    env:\n      DEVCOUNCIL_PIN: ${DC}\n      GUSSET_PIN: ${GUSSET}\n`,
  );
  writeFileSync(
    path.join(dir, "src-tauri", "vendored", "VENDOR.json"),
    JSON.stringify({ crates: [{ name: "devmap-store", origin: { repo: "devcouncil", commit: overrides.vendorCommit ?? DC } }] }),
  );
  writeFileSync(path.join(dir, "go", "go.mod"), overrides.goMod ?? "module github.com/bharathvbcr/gitpulse/go\n\ngo 1.27.5\n");
  writeFileSync(path.join(dir, "rust-toolchain.toml"), overrides.rustToml ?? '[toolchain]\nchannel = "1.100.0"\n');
  return dir;
}

describe("GitPulse check-pin-parity", () => {
  it("passes when workflows, VENDOR.json, go.mod, and rust-toolchain.toml agree", () => {
    const dir = makeGitPulseFixture();
    try {
      const res = checkGitPulseParity({ root: dir, lagOverrides: { DevCouncil: 0, Manvi: 0, gusset: 0 } });
      assert.equal(res.ok, true, res.errors.join("\n"));
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("fails on internal DevCouncil pin conflict between DEVMAP_REV and DEVCOUNCIL_PIN", () => {
    const dir = makeGitPulseFixture({
      ciYml: `env:\n  DEVMAP_REV: ${DC}\n  MANVI_REV: ${MANVI}\njobs:\n  gusset:\n    env:\n      DEVCOUNCIL_PIN: 3b58dd7ce790fedb8510fa581cba492727e749ad\n      GUSSET_PIN: ${GUSSET}\n`,
    });
    try {
      const res = checkGitPulseParity({ root: dir });
      assert.equal(res.ok, false);
      assert.match(res.errors.join("\n"), /internal pin conflict for DevCouncil/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("fails when toolchain directive is removed while manifest requires go_toolchain > go", () => {
    const dir = makeGitPulseFixture({ goMod: "module github.com/bharathvbcr/gitpulse/go\n\ngo 1.27.0\n" });
    const manifestPath = path.join(dir, "manifest.json");
    writeFileSync(manifestPath, JSON.stringify({ toolchains: { go: "1.27.0", go_toolchain: "go1.27.5", rust: "1.100.0" }, lag_limits: { max_commits: 50 } }));
    try {
      const res = checkGitPulseParity({ root: dir, manifestPath });
      assert.equal(res.ok, false);
      assert.match(res.errors.join("\n"), /missing toolchain directive/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("fails when lag exceeds configured ceiling", () => {
    const dir = makeGitPulseFixture();
    try {
      const res = checkGitPulseParity({ root: dir, lagOverrides: { DevCouncil: 120, Manvi: 0, gusset: 0 } });
      assert.equal(res.ok, false);
      assert.match(res.errors.join("\n"), /lags HEAD by 120 commits \(limit: 50\)/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
