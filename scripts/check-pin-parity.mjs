#!/usr/bin/env node
/**
 * Pin parity and lag gate for GitPulse.
 *
 * Verifies:
 *   1. All DevCouncil pins across ci.yml (DEVMAP_REV, DEVCOUNCIL_PIN),
 *      test-parallel.yml, coverage.yml, release.yml, Containerfile.linux-test,
 *      and src-tauri/vendored/VENDOR.json agree on one 40-hex commit SHA.
 *   2. All Manvi pins across ci.yml, test-parallel.yml, coverage.yml,
 *      release.yml, and Containerfile.linux-test agree on one 40-hex commit SHA.
 *   3. GUSSET_PIN in ci.yml is a 40-hex commit SHA.
 *   4. go/go.mod declares the target Go version (and toolchain when go_toolchain > go)
 *      and rust-toolchain.toml pins the target Rust channel (1.100.0).
 *   5. Agreement with active release-train.json manifest (when provided) and
 *      lag ceiling enforcement against local upstream checkouts or lag overrides.
 */
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_GO = "1.27.5";
const DEFAULT_TOOLCHAIN = "go1.27.5";
const DEFAULT_RUST = "1.100.0";
const DEFAULT_MAX_LAG = 50;
const SHA40_RE = /^[0-9a-f]{40}$/;

/**
 * @param {string} repoDir
 * @param {string} pinnedSha
 * @returns {number | null}
 */
function measureLocalCommitLag(repoDir, pinnedSha) {
  if (!existsSync(path.join(repoDir, ".git"))) return null;
  try {
    const out = execFileSync("git", ["-C", repoDir, "rev-list", "--count", `${pinnedSha}..HEAD`], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    const n = Number.parseInt(out, 10);
    return Number.isNaN(n) ? null : n;
  } catch {
    return null;
  }
}

/**
 * @typedef {Object} CheckGitPulseParityOptions
 * @property {string} [root]
 * @property {string} [manifestPath]
 * @property {string} [localWorkspace]
 * @property {number} [maxLag]
 * @property {Record<string, number | null>} [lagOverrides]
 */

/**
 * @param {CheckGitPulseParityOptions} [options]
 */
export function checkGitPulseParity({
  root = DEFAULT_ROOT,
  manifestPath = "",
  localWorkspace = "",
  maxLag,
  lagOverrides = {},
} = {}) {
  /** @type {string[]} */
  const errors = [];
  let manifest = null;
  const resolvedManifest =
    manifestPath || (localWorkspace ? path.join(localWorkspace, "DevCouncil", "release-train.json") : "");
  if (resolvedManifest && existsSync(resolvedManifest)) {
    try {
      manifest = JSON.parse(readFileSync(resolvedManifest, "utf8"));
    } catch (err) {
      errors.push(`failed to parse manifest ${resolvedManifest}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  const expectedGo = manifest?.toolchains?.go ?? DEFAULT_GO;
  const expectedToolchain = manifest?.toolchains?.go_toolchain ?? DEFAULT_TOOLCHAIN;
  const expectedRust = manifest?.toolchains?.rust ?? DEFAULT_RUST;
  const ceiling =
    typeof maxLag === "number" && Number.isInteger(maxLag)
      ? maxLag
      : (manifest?.lag_limits?.max_commits ?? DEFAULT_MAX_LAG);

  /** @type {Map<string, string>} */
  const dcPins = new Map();
  /** @type {Map<string, string>} */
  const manviPins = new Map();
  /** @type {string | null} */
  let gussetPin = null;

  for (const wf of [
    ".github/workflows/ci.yml",
    ".github/workflows/test-parallel.yml",
    ".github/workflows/coverage.yml",
    ".github/workflows/release.yml",
  ]) {
    const full = path.join(root, wf);
    if (!existsSync(full)) continue;
    const text = readFileSync(full, "utf8");
    const devmap = /^\s+DEVMAP_REV:\s*(\S+)\s*$/m.exec(text)?.[1];
    if (devmap) dcPins.set(`${wf}:DEVMAP_REV`, devmap);
    const manvi = /^\s+MANVI_REV:\s*(\S+)\s*$/m.exec(text)?.[1];
    if (manvi) manviPins.set(`${wf}:MANVI_REV`, manvi);
    if (wf === ".github/workflows/ci.yml") {
      const dcPin = /^\s+DEVCOUNCIL_PIN:\s*(\S+)\s*$/m.exec(text)?.[1];
      if (dcPin) dcPins.set(`${wf}:DEVCOUNCIL_PIN`, dcPin);
      else errors.push(`${wf}: missing DEVCOUNCIL_PIN`);
      gussetPin = /^\s+GUSSET_PIN:\s*(\S+)\s*$/m.exec(text)?.[1] ?? null;
      if (!gussetPin || !SHA40_RE.test(gussetPin)) {
        errors.push(`${wf}: GUSSET_PIN must be a 40-char lowercase SHA, got ${JSON.stringify(gussetPin)}`);
      }
    }
  }

  const containerfile = path.join(root, "Containerfile.linux-test");
  if (existsSync(containerfile)) {
    const text = readFileSync(containerfile, "utf8");
    const devmap = /^ARG DEVMAP_REV=(\S+)\s*$/m.exec(text)?.[1];
    if (devmap) dcPins.set("Containerfile.linux-test:DEVMAP_REV", devmap);
    const manvi = /^ARG MANVI_REV=(\S+)\s*$/m.exec(text)?.[1];
    if (manvi) manviPins.set("Containerfile.linux-test:MANVI_REV", manvi);
  }

  const vendorPath = path.join(root, "src-tauri", "vendored", "VENDOR.json");
  if (existsSync(vendorPath)) {
    const vendor = JSON.parse(readFileSync(vendorPath, "utf8"));
    for (const c of vendor.crates || []) {
      if (c.origin?.repo === "devcouncil") {
        dcPins.set(`VENDOR.json:${c.name}`, c.origin.commit);
      }
    }
  }

  const uniqueDc = new Set(dcPins.values());
  if (uniqueDc.size === 0) {
    errors.push("no DevCouncil pins found");
  } else if (uniqueDc.size > 1) {
    errors.push(
      `internal pin conflict for DevCouncil: ${[...dcPins.entries()].map(([k, v]) => `${k}=${v.slice(0, 12)}`).join(", ")}`,
    );
  }
  const [dcSha] = uniqueDc;
  if (dcSha && !SHA40_RE.test(dcSha)) {
    errors.push(`DevCouncil pin ${JSON.stringify(dcSha)} is not a 40-char lowercase SHA`);
  }

  const uniqueManvi = new Set(manviPins.values());
  if (uniqueManvi.size === 0) {
    errors.push("no Manvi pins found");
  } else if (uniqueManvi.size > 1) {
    errors.push(
      `internal pin conflict for Manvi: ${[...manviPins.entries()].map(([k, v]) => `${k}=${v.slice(0, 12)}`).join(", ")}`,
    );
  }
  const [manviSha] = uniqueManvi;
  if (manviSha && !SHA40_RE.test(manviSha)) {
    errors.push(`Manvi pin ${JSON.stringify(manviSha)} is not a 40-char lowercase SHA`);
  }

  const goModPath = path.join(root, "go", "go.mod");
  if (!existsSync(goModPath)) {
    errors.push("missing go/go.mod");
  } else {
    const goMod = readFileSync(goModPath, "utf8");
    const goVer = /^go\s+(\S+)\s*$/m.exec(goMod)?.[1] ?? null;
    const tc = /^toolchain\s+(\S+)\s*$/m.exec(goMod)?.[1] ?? null;
    if (goVer !== expectedGo) {
      errors.push(`go/go.mod: declares go ${goVer ?? "(missing)"}, expected go ${expectedGo}`);
    }
    const needsExplicitToolchain = expectedToolchain !== `go${expectedGo}`;
    if (needsExplicitToolchain) {
      if (!tc) errors.push(`go/go.mod: missing toolchain directive (expected toolchain ${expectedToolchain})`);
      else if (tc !== expectedToolchain) errors.push(`go/go.mod: declares toolchain ${tc}, expected toolchain ${expectedToolchain}`);
    } else if (tc && tc !== expectedToolchain) {
      errors.push(`go/go.mod: declares toolchain ${tc}, expected toolchain ${expectedToolchain}`);
    }
  }

  const rustPath = path.join(root, "rust-toolchain.toml");
  if (!existsSync(rustPath)) {
    errors.push("missing rust-toolchain.toml");
  } else {
    const channel = /^\s*channel\s*=\s*"([^"]+)"\s*$/m.exec(readFileSync(rustPath, "utf8"))?.[1] ?? null;
    if (channel !== expectedRust) {
      errors.push(`rust-toolchain.toml: channel is ${JSON.stringify(channel)}, expected ${JSON.stringify(expectedRust)}`);
    }
  }

  const resolvedPins = { DevCouncil: dcSha, Manvi: manviSha, gusset: gussetPin };
  if (manifest?.upstreams) {
    for (const [name, sha] of Object.entries(resolvedPins)) {
      const expectedSha = manifest.upstreams[name]?.commit;
      if (expectedSha && sha && sha !== expectedSha) {
        errors.push(`manifest mismatch: GitPulse pins ${name} at ${sha} but release-train manifest expects ${expectedSha}`);
      }
    }
  }

  for (const [name, sha] of Object.entries(resolvedPins)) {
    if (!sha || !SHA40_RE.test(sha)) continue;
    let commitsBehind = null;
    if (Object.prototype.hasOwnProperty.call(lagOverrides, name)) {
      commitsBehind = lagOverrides[name];
    } else if (localWorkspace) {
      commitsBehind = measureLocalCommitLag(path.join(localWorkspace, name), sha);
    }
    if (commitsBehind !== null && commitsBehind > ceiling) {
      errors.push(`upstream ${name} pin ${sha.slice(0, 12)} lags HEAD by ${commitsBehind} commits (limit: ${ceiling})`);
    }
  }

  return { ok: errors.length === 0, errors };
}

/**
 * @param {string[]} argv
 */
function main(argv) {
  let root = DEFAULT_ROOT;
  let manifestPath = "";
  let localWorkspace = "";
  /** @type {number | undefined} */
  let maxLag;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--root") root = path.resolve(argv[++i] ?? "");
    else if (arg === "--manifest") manifestPath = path.resolve(argv[++i] ?? "");
    else if (arg === "--local-workspace") localWorkspace = path.resolve(argv[++i] ?? "");
    else if (arg === "--max-lag") maxLag = Number.parseInt(argv[++i] ?? "", 10);
    else {
      console.error(`check-pin-parity: unknown argument: ${arg}`);
      return 2;
    }
  }
  const res = checkGitPulseParity({ root, manifestPath, localWorkspace, maxLag });
  if (res.ok) {
    console.log("check-pin-parity: OK (GitPulse pins, VENDOR.json, and toolchains aligned)");
    return 0;
  }
  for (const err of res.errors) console.error(`check-pin-parity: FAIL: ${err}`);
  return 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
