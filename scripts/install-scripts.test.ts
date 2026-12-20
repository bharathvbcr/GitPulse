import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  REQUIRED_TARGETS,
  SUITE_BINARIES,
  buildSuiteLock,
  readSidecarPins,
  readSuiteSchemas,
  suiteArchiveName,
} from "./check-suite-lock.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const installShPath = fileURLToPath(new URL("../distribution/install.sh", import.meta.url));
const installPs1Path = fileURLToPath(new URL("../distribution/install.ps1", import.meta.url));

function currentTarget(): string {
  const isDarwin = process.platform === "darwin";
  const isArm = process.arch === "arm64";
  if (isDarwin) {
    return isArm ? "aarch64-apple-darwin" : "x86_64-apple-darwin";
  }
  return isArm ? "aarch64-unknown-linux-musl" : "x86_64-unknown-linux-musl";
}

function sha256(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex");
}

function makeFakeEnv(options: {
  version: string;
  tamperArchive?: boolean;
  mismatchSchema?: boolean;
  verifier: "cosign-ok" | "cosign-fail" | "gh-ok" | "gh-fail" | "none";
}) {
  const root = mkdtempSync(path.join(tmpdir(), "waylode-suite-install-test-"));
  const binDir = path.join(root, "fake-bin");
  const serverDir = path.join(root, "server");
  const prefixDir = path.join(root, "prefix");
  const cfgDir = path.join(root, "cfg");
  const suiteSrc = path.join(root, "suite-src");
  mkdirSync(binDir, { recursive: true });
  mkdirSync(serverDir, { recursive: true });
  mkdirSync(suiteSrc, { recursive: true });

  const cleanVersion = options.version.replace(/^v/, "");
  const target = currentTarget();

  // Build unified 14-binary waylode-suite archive for the current host target.
  for (const bin of SUITE_BINARIES) {
    writeFileSync(path.join(suiteSrc, bin), `#!/bin/sh\necho ${bin}\n`, { mode: 0o755 });
  }
  const suiteArchive = suiteArchiveName(cleanVersion, target);
  const suiteArchivePath = path.join(serverDir, suiteArchive);
  const tarRes = spawnSync("tar", ["-czf", suiteArchivePath, "-C", suiteSrc, ...SUITE_BINARIES], { encoding: "utf8" });
  if (tarRes.status !== 0) throw new Error(`tar unified suite failed: ${tarRes.stderr}`);

  const suiteSha = sha256(suiteArchivePath);
  if (options.tamperArchive) {
    // Mutate unified suite tarball after recording its SHA-256 in the lockfile.
    writeFileSync(suiteArchivePath, Buffer.concat([readFileSync(suiteArchivePath), Buffer.from("tampered")]));
  }

  const assets = REQUIRED_TARGETS.map((t) => {
    const name = suiteArchiveName(cleanVersion, t);
    const digest =
      t === target
        ? suiteSha
        : createHash("sha256").update(`stub-target-archive:${options.version}:${name}`).digest("hex");
    return { name, digest: `sha256:${digest}` };
  });

  const lock = buildSuiteLock({
    repo: "bharathvbcr/GitPulse",
    tag: options.version,
    assets,
    schemas: readSuiteSchemas(REPO_ROOT),
    pins: readSidecarPins(REPO_ROOT),
  });
  if (options.mismatchSchema) {
    lock.components.manvi.schemas.devmap_store_schema += 1;
  }

  writeFileSync(path.join(serverDir, "suite-lock.json"), `${JSON.stringify(lock, null, 2)}\n`, "utf8");
  writeFileSync(
    path.join(serverDir, "suite-lock.json.sigstore.json"),
    JSON.stringify({ mediaType: "application/vnd.dev.sigstore.bundle.v0.3+json", verificationMaterial: {} }),
    "utf8",
  );

  // Symlink essential POSIX utilities into fake-bin so we can control whether cosign/gh are on PATH.
  for (const tool of ["uname", "awk", "tar", "gzip", "sha256sum", "shasum", "mktemp", "rm", "mkdir", "install", "mv", "cat", "basename", "cp"]) {
    const resolved = spawnSync("/bin/sh", ["-c", `command -v ${tool}`], { encoding: "utf8" }).stdout.trim();
    if (resolved) {
      writeFileSync(path.join(binDir, tool), `#!/bin/sh\nexec "${resolved}" "$@"\n`, { mode: 0o755 });
    }
  }

  // Mock curl: serves files from serverDir by URL basename and asserts HTTPS flags.
  const curlScript = `#!/bin/sh
set -eu
OUT=""
URL=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    https://*) URL="$1"; shift ;;
    *) shift ;;
  esac
done
BASE="$(basename "$URL")"
if [ ! -f "${serverDir}/$BASE" ]; then
  echo "404: $BASE" >&2
  exit 22
fi
cp "${serverDir}/$BASE" "$OUT"
`;
  writeFileSync(path.join(binDir, "curl"), curlScript, { mode: 0o755 });

  const verifierLog = path.join(root, "verifier.log");
  if (options.verifier === "cosign-ok" || options.verifier === "cosign-fail") {
    const exitCode = options.verifier === "cosign-ok" ? 0 : 1;
    writeFileSync(
      path.join(binDir, "cosign"),
      `#!/bin/sh\nprintf '%s\\n' "$*" >> "${verifierLog}"\nexit ${exitCode}\n`,
      { mode: 0o755 },
    );
  } else if (options.verifier === "gh-ok" || options.verifier === "gh-fail") {
    const exitCode = options.verifier === "gh-ok" ? 0 : 1;
    writeFileSync(
      path.join(binDir, "gh"),
      `#!/bin/sh\nif [ "$*" = "attestation verify --help" ]; then exit 0; fi\nprintf '%s\\n' "$*" >> "${verifierLog}"\nexit ${exitCode}\n`,
      { mode: 0o755 },
    );
  }

  chmodSync(path.join(binDir, "curl"), 0o755);
  return { root, binDir, prefixDir, cfgDir, verifierLog };
}

describe("distribution/install.sh (lockfile suite meta-installer)", () => {
  it("passes POSIX sh syntax check and prints suite-lock.json + Sigstore bundle URLs on --dry-run", () => {
    const syntax = spawnSync("sh", ["-n", installShPath], { encoding: "utf8" });
    expect(syntax.status, syntax.stderr).toBe(0);

    const dryRun = spawnSync("sh", [installShPath, "--version", "v1.2.3", "--dry-run"], { encoding: "utf8" });
    expect(dryRun.status, dryRun.stderr).toBe(0);
    expect(dryRun.stdout).toContain("lock_url:     https://github.com/bharathvbcr/GitPulse/releases/download/v1.2.3/suite-lock.json");
    expect(dryRun.stdout).toContain("bundle_url:   https://github.com/bharathvbcr/GitPulse/releases/download/v1.2.3/suite-lock.json.sigstore.json");
    expect(dryRun.stdout).toContain("oidc_issuer:  https://token.actions.githubusercontent.com");
    expect(dryRun.stdout).toContain("workflow_uri: https://github.com/bharathvbcr/GitPulse/.github/workflows/release.yml@refs/tags/v1.2.3");
  });

  it("verifies suite-lock.json with cosign and atomically installs all 14 suite binaries into <prefix>/bin", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok" });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(res.status, res.stdout + res.stderr).toBe(0);
      for (const bin of SUITE_BINARIES) {
        const installed = path.join(env.prefixDir, "bin", bin);
        expect(existsSync(installed), `missing installed binary ${bin}`).toBe(true);
      }
      // Verify co-located binaries execute cleanly (manvi + dcstore + wl).
      expect(spawnSync(path.join(env.prefixDir, "bin", "wl"), [], { encoding: "utf8" }).stdout.trim()).toBe("wl");
      expect(spawnSync(path.join(env.prefixDir, "bin", "dcstore"), [], { encoding: "utf8" }).stdout.trim()).toBe("dcstore");
      expect(spawnSync(path.join(env.prefixDir, "bin", "manvi"), [], { encoding: "utf8" }).stdout.trim()).toBe("manvi");

      const args = readFileSync(env.verifierLog, "utf8");
      expect(args).toContain("verify-blob");
      expect(args).toContain("--certificate-identity https://github.com/bharathvbcr/GitPulse/.github/workflows/release.yml@refs/tags/v1.2.3");
      expect(args).toContain("--certificate-oidc-issuer https://token.actions.githubusercontent.com");
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("exits non-zero with zero partial installs when the unified suite archive SHA-256 is tampered", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok", tamperArchive: true });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("SHA-256 mismatch");
      expect(existsSync(path.join(env.prefixDir, "bin"))).toBe(false);
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("rejects a tampered lockfile when cosign verification fails", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-fail" });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("Sigstore verification failed");
      expect(existsSync(path.join(env.prefixDir, "bin"))).toBe(false);
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("refuses installation when cross-repo schema versions disagree", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok", mismatchSchema: true });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("schema incompatibility");
      expect(existsSync(path.join(env.prefixDir, "bin"))).toBe(false);
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("falls back to gh attestation verify with pinned workflow and OIDC issuer when cosign is absent", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "gh-ok" });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(res.status, res.stdout + res.stderr).toBe(0);
      for (const bin of SUITE_BINARIES) {
        expect(existsSync(path.join(env.prefixDir, "bin", bin)), `missing ${bin}`).toBe(true);
      }
      const args = readFileSync(env.verifierLog, "utf8");
      expect(args).toContain("attestation verify");
      expect(args).toContain("--signer-workflow bharathvbcr/GitPulse/.github/workflows/release.yml");
      expect(args).toContain("--cert-oidc-issuer https://token.actions.githubusercontent.com");
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("fails closed when neither cosign nor gh is available, and allows explicit --allow-unverified-checksums opt-out", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "none" });
    try {
      const refused = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(refused.status).toBe(1);
      expect(refused.stderr).toContain("neither cosign nor gh");
      expect(existsSync(path.join(env.prefixDir, "bin"))).toBe(false);

      const optedOut = spawnSync(
        "/bin/sh",
        [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir, "--allow-unverified-checksums"],
        {
          encoding: "utf8",
          env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
        },
      );
      expect(optedOut.status, optedOut.stdout + optedOut.stderr).toBe(0);
      expect(optedOut.stderr).toContain("--allow-unverified-checksums");
      for (const bin of SUITE_BINARIES) {
        expect(existsSync(path.join(env.prefixDir, "bin", bin)), `missing ${bin}`).toBe(true);
      }
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });
});

describe("distribution/install.ps1 (lockfile suite meta-installer)", () => {
  const ps1 = readFileSync(installPs1Path, "utf8");

  it("downloads suite-lock.json and its Sigstore bundle and validates cross-repo schemas", () => {
    expect(ps1).toContain('$LockName = "suite-lock.json"');
    expect(ps1).toContain('$BundleName = "${LockName}.sigstore.json"');
    expect(ps1).toContain("devmap_store_schema");
    expect(ps1).toContain("dc_store_schema");
    expect(ps1).toContain("workbench_schema");
    expect(ps1).toContain("Schema incompatibility");
    expect(ps1).toContain("BundleUrl    = $BundleUrl");
  });

  it("verifies the lockfile with pinned cosign or gh before trusting SHA-256 hashes and fails closed by default", () => {
    expect(ps1).toContain('$OidcIssuer = "https://token.actions.githubusercontent.com"');
    expect(ps1).toContain('$WorkflowPath = "$Repo/.github/workflows/release.yml"');
    expect(ps1).toContain('$WorkflowUri = "https://github.com/$WorkflowPath@refs/tags/$Version"');
    expect(ps1).toContain("--certificate-identity $WorkflowUri");
    expect(ps1).toContain("--certificate-oidc-issuer $OidcIssuer");
    expect(ps1).toContain("--signer-workflow $WorkflowPath");
    expect(ps1).toContain("--cert-oidc-issuer $OidcIssuer");
    expect(ps1).toContain("[switch]$AllowUnverifiedChecksums");
    expect(ps1).toContain("refusing to trust unverified $LockName");
  });

  it("stages and installs all 14 suite binaries atomically from unified targets", () => {
    for (const bin of SUITE_BINARIES) {
      expect(ps1).toContain(`"${bin}"`);
    }
    expect(ps1).toContain("$Lock.targets");
    expect(ps1).toContain("Incomplete suite staging");
    expect(ps1).toContain("Move-Item");
  });
});
