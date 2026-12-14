import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { declaredBinaryNames, expectedAssetNames, supplementNames } from "./check-release-assets.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PACKAGE_JSON = JSON.parse(readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")) as { version: string };
const CARGO_TOML = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
const VERSION = PACKAGE_JSON.version;
const TAG = `v${VERSION}`;
const EXPECTED_ASSETS = new Set(expectedAssetNames(VERSION));
const EXPECTED_SUMS = supplementNames(VERSION).checksums;
const DECLARED_BINARIES = declaredBinaryNames(CARGO_TOML);

const installShPath = fileURLToPath(new URL("../distribution/install.sh", import.meta.url));
const installPs1Path = fileURLToPath(new URL("../distribution/install.ps1", import.meta.url));
const installSh = readFileSync(installShPath, "utf8");
const installPs1 = readFileSync(installPs1Path, "utf8");

function runInstallShDryRun(
  { os, arch, extraEnv = {}, extraArgs = [] }: { os: string; arch: string; extraEnv?: Record<string, string>; extraArgs?: string[] },
) {
  const shimDir = mkdtempSync(path.join(tmpdir(), "waylode-uname-shim-"));
  try {
    const unamePath = path.join(shimDir, "uname");
    writeFileSync(
      unamePath,
      `#!/bin/sh
case "$1" in
  -s) printf '%s\\n' ${JSON.stringify(os)} ;;
  -m) printf '%s\\n' ${JSON.stringify(arch)} ;;
  *) printf '%s\\n' ${JSON.stringify(os)} ;;
esac
`,
      "utf8",
    );
    chmodSync(unamePath, 0o755);
    const result = spawnSync("sh", [installShPath, "--dry-run", ...extraArgs], {
      encoding: "utf8",
      env: {
        ...process.env,
        PATH: `${shimDir}:${process.env.PATH ?? ""}`,
        TERMUX_VERSION: "",
        ...extraEnv,
      },
    });
    const fields: Record<string, string> = {};
    for (const line of (result.stdout ?? "").split(/\r?\n/)) {
      const match = /^([a-z_]+):\s+(.+)$/.exec(line.trim());
      if (match) fields[match[1]] = match[2].trim();
    }
    return { status: result.status, stdout: result.stdout ?? "", stderr: result.stderr ?? "", fields };
  } finally {
    rmSync(shimDir, { recursive: true, force: true });
  }
}

function makeFakeEnv(options: {
  version: string;
  tamperManifest?: boolean;
  verifier: "cosign-ok" | "cosign-fail" | "gh-ok" | "gh-fail" | "none";
}) {
  const root = mkdtempSync(path.join(tmpdir(), "waylode-install-test-"));
  const binDir = path.join(root, "fake-bin");
  const serverDir = path.join(root, "server");
  const prefixDir = path.join(root, "prefix");
  const cfgDir = path.join(root, "cfg");
  const archiveSrcDir = path.join(root, "archive-src");
  mkdirSync(binDir, { recursive: true });
  mkdirSync(serverDir, { recursive: true });
  mkdirSync(archiveSrcDir, { recursive: true });

  const cleanVersion = options.version.replace(/^v/, "");
  const isDarwin = process.platform === "darwin";
  const assetName = isDarwin
    ? `Waylode_${cleanVersion}_universal.app.tar.gz`
    : `Waylode_${cleanVersion}_${process.arch === "arm64" ? "aarch64" : "amd64"}.AppImage`;
  const sumsName = `Waylode_${cleanVersion}_SHA256SUMS.txt`;
  const bundleName = `${sumsName}.sigstore.json`;

  const archivePath = path.join(serverDir, assetName);
  if (isDarwin) {
    const appBinDir = path.join(archiveSrcDir, "Waylode.app", "Contents", "MacOS");
    mkdirSync(appBinDir, { recursive: true });
    writeFileSync(path.join(appBinDir, "waylode"), "#!/bin/sh\necho waylode\n", { mode: 0o755 });
    const tarRes = spawnSync("tar", ["-czf", archivePath, "-C", archiveSrcDir, "Waylode.app"], { encoding: "utf8" });
    if (tarRes.status !== 0) throw new Error(`tar failed: ${tarRes.stderr}`);
  } else {
    writeFileSync(archivePath, "#!/bin/sh\necho waylode\n", { mode: 0o755 });
  }

  const archiveSha = createHash("sha256").update(readFileSync(archivePath)).digest("hex");
  const manifestSha = options.tamperManifest ? "0".repeat(64) : archiveSha;
  writeFileSync(path.join(serverDir, sumsName), `${manifestSha}  ${assetName}\n`, "utf8");
  writeFileSync(
    path.join(serverDir, bundleName),
    JSON.stringify({ mediaType: "application/vnd.dev.sigstore.bundle.v0.3+json", verificationMaterial: {} }),
    "utf8",
  );

  for (const tool of ["uname", "awk", "tar", "gzip", "sha256sum", "shasum", "mktemp", "rm", "mkdir", "install", "mv", "cat", "basename", "cp"]) {
    const resolved = spawnSync("/bin/sh", ["-c", `command -v ${tool}`], { encoding: "utf8" }).stdout.trim();
    if (resolved) {
      writeFileSync(path.join(binDir, tool), `#!/bin/sh\nexec "${resolved}" "$@"\n`, { mode: 0o755 });
    }
  }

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

function assetNameFromUrl(url: string): string {
  const parsed = new URL(url);
  expect(parsed.protocol).toBe("https:");
  const segments = url.split(/[?#]/)[0].split("/");
  return segments[segments.length - 1] ?? "";
}

describe("distribution/install.sh (canonical)", () => {
  it("passes POSIX sh syntax check and prints versioned SHA256SUMS + Sigstore bundle URLs on --dry-run", () => {
    const syntax = spawnSync("sh", ["-n", installShPath], { encoding: "utf8" });
    expect(syntax.status, syntax.stderr).toBe(0);

    const dryRun = spawnSync("sh", [installShPath, "--version", "v1.2.3", "--dry-run"], { encoding: "utf8" });
    expect(dryRun.status, dryRun.stderr).toBe(0);
    expect(dryRun.stdout).toContain("sums_url:     https://github.com/bharathvbcr/GitPulse/releases/download/v1.2.3/Waylode_1.2.3_SHA256SUMS.txt");
    expect(dryRun.stdout).toContain("bundle_url:   https://github.com/bharathvbcr/GitPulse/releases/download/v1.2.3/Waylode_1.2.3_SHA256SUMS.txt.sigstore.json");
    expect(dryRun.stdout).toContain("oidc_issuer:  https://token.actions.githubusercontent.com");
    expect(dryRun.stdout).toContain("workflow_uri: https://github.com/bharathvbcr/GitPulse/.github/workflows/release.yml@refs/tags/v1.2.3");
  });

  it("aligns workflow_uri and download URLs with caller OIDC identity for WAYLODE_REPO=bharathvbcr/GitPulse-labs", () => {
    const dryRun = spawnSync("sh", [installShPath, "--version", "v1.2.3", "--dry-run"], {
      encoding: "utf8",
      env: { ...process.env, WAYLODE_REPO: "bharathvbcr/GitPulse-labs" },
    });
    expect(dryRun.status, dryRun.stderr).toBe(0);
    expect(dryRun.stdout).toContain("sums_url:     https://github.com/bharathvbcr/GitPulse-labs/releases/download/v1.2.3/Waylode_1.2.3_SHA256SUMS.txt");
    expect(dryRun.stdout).toContain("bundle_url:   https://github.com/bharathvbcr/GitPulse-labs/releases/download/v1.2.3/Waylode_1.2.3_SHA256SUMS.txt.sigstore.json");
    expect(dryRun.stdout).toContain("workflow_uri: https://github.com/bharathvbcr/GitPulse-labs/.github/workflows/release.yml@refs/tags/v1.2.3");
  });

  it.each([
    { os: "Darwin", arch: "arm64", expectedAsset: `Waylode_${VERSION}_universal.app.tar.gz` },
    { os: "Darwin", arch: "x86_64", expectedAsset: `Waylode_${VERSION}_universal.app.tar.gz` },
    { os: "Linux", arch: "x86_64", expectedAsset: `Waylode_${VERSION}_amd64.AppImage` },
    { os: "Linux", arch: "aarch64", expectedAsset: `Waylode_${VERSION}_aarch64.AppImage` },
  ])("resolves published asset and checksum URLs for $os/$arch", ({ os, arch, expectedAsset }) => {
    const res = runInstallShDryRun({ os, arch });
    expect(res.status, res.stderr).toBe(0);
    expect(res.fields.version).toBe(TAG);
    const assetName = assetNameFromUrl(res.fields.asset_url);
    const sumsName = assetNameFromUrl(res.fields.sums_url);
    expect(assetName).toBe(expectedAsset);
    expect(EXPECTED_ASSETS.has(assetName)).toBe(true);
    expect(sumsName).toBe(EXPECTED_SUMS);
    expect(EXPECTED_ASSETS.has(sumsName)).toBe(true);
  });

  it("rejects malformed WAYLODE_REPO slugs and preserves Termux/security invariants", () => {
    const bad = runInstallShDryRun({
      os: "Linux",
      arch: "x86_64",
      extraEnv: { WAYLODE_REPO: "http://evil.example/a/b" },
    });
    expect(bad.status).not.toBe(0);

    const termux = runInstallShDryRun({
      os: "Linux",
      arch: "aarch64",
      extraEnv: { TERMUX_VERSION: "0.118.0" },
    });
    expect(termux.status).not.toBe(0);
    expect(termux.stderr).toContain("Termux environment detected");

    const nonCommentLines = installSh.split(/\r?\n/).filter((line) => !line.trim().startsWith("#")).join("\n");
    expect(nonCommentLines).not.toContain("waylode-cli-");
    expect(nonCommentLines).not.toMatch(/\bsudo\b/);
    expect(nonCommentLines).not.toMatch(/\.bashrc|\.zshrc|\.profile/);
    for (const bin of DECLARED_BINARIES) {
      expect(installSh).toContain(bin);
    }
  });

  it("verifies the Sigstore bundle with pinned cosign identity for both Primary and Labs", () => {
    for (const repo of ["bharathvbcr/GitPulse", "bharathvbcr/GitPulse-labs"]) {
      const env = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok" });
      try {
        const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
          encoding: "utf8",
          env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root, WAYLODE_REPO: repo },
        });
        expect(res.status, res.stdout + res.stderr).toBe(0);
        expect(existsSync(path.join(env.prefixDir, "bin", "waylode"))).toBe(true);
        const args = readFileSync(env.verifierLog, "utf8");
        expect(args).toContain("verify-blob");
        expect(args).toContain(`--certificate-identity https://github.com/${repo}/.github/workflows/release.yml@refs/tags/v1.2.3`);
        expect(args).toContain("--certificate-oidc-issuer https://token.actions.githubusercontent.com");
      } finally {
        rmSync(env.root, { recursive: true, force: true });
      }
    }
  });

  it("rejects a tampered manifest when cosign verification fails or SHA-256 mismatches", () => {
    const cosignFail = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-fail" });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", cosignFail.prefixDir], {
        encoding: "utf8",
        env: { PATH: cosignFail.binDir, HOME: cosignFail.root, WAYLODE_CONFIG_DIR: cosignFail.cfgDir, TMPDIR: cosignFail.root },
      });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("Sigstore verification failed");
      expect(existsSync(path.join(cosignFail.prefixDir, "bin", "waylode"))).toBe(false);
    } finally {
      rmSync(cosignFail.root, { recursive: true, force: true });
    }

    const tampered = makeFakeEnv({ version: "v1.2.3", tamperManifest: true, verifier: "cosign-ok" });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", tampered.prefixDir], {
        encoding: "utf8",
        env: { PATH: tampered.binDir, HOME: tampered.root, WAYLODE_CONFIG_DIR: tampered.cfgDir, TMPDIR: tampered.root },
      });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("SHA-256 mismatch");
      expect(existsSync(path.join(tampered.prefixDir, "bin", "waylode"))).toBe(false);
    } finally {
      rmSync(tampered.root, { recursive: true, force: true });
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
      expect(existsSync(path.join(env.prefixDir, "bin", "waylode"))).toBe(true);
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
      expect(existsSync(path.join(env.prefixDir, "bin", "waylode"))).toBe(false);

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
      expect(existsSync(path.join(env.prefixDir, "bin", "waylode"))).toBe(true);
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });
});

describe("distribution/install.ps1 (canonical)", () => {
  it("defaults to current version, fetches versioned SHA256SUMS.txt + Sigstore bundle, and maps x64/arm64", () => {
    const versionMatch = /\[string\]\$Version\s*=\s*"([^"]+)"/.exec(installPs1);
    expect(versionMatch?.[1]).toBe(TAG);
    expect(installPs1).toContain('$SumsName = "Waylode_${CleanVersion}_SHA256SUMS.txt"');
    expect(installPs1).toContain('$BundleName = "${SumsName}.sigstore.json"');
    expect(installPs1).toContain('$SumsUrl = "$BaseUrl/$SumsName"');
    expect(installPs1).toContain('$BundleUrl = "$BaseUrl/$BundleName"');
    expect(installPs1).not.toContain("$BaseUrl/SHA256SUMS");
    expect(installPs1).toContain("BundleUrl   = $BundleUrl");
    expect(installPs1).toContain('PROCESSOR_ARCHITECTURE -eq "ARM64"');
    expect(installPs1).toContain('PROCESSOR_ARCHITECTURE -eq "AMD64"');
    expect(installPs1).toContain("Waylode_${CleanVersion}_${HostArch}-setup.exe");
    for (const arch of ["x64", "arm64"]) {
      expect(EXPECTED_ASSETS.has(`Waylode_${VERSION}_${arch}-setup.exe`)).toBe(true);
    }
  });

  it("verifies the manifest with pinned cosign or gh before trusting SHA-256 hashes and fails closed by default", () => {
    expect(installPs1).toContain('$OidcIssuer = "https://token.actions.githubusercontent.com"');
    expect(installPs1).toContain('$WorkflowPath = "$Repo/.github/workflows/release.yml"');
    expect(installPs1).toContain('$WorkflowUri = "https://github.com/$WorkflowPath@refs/tags/$Version"');
    expect(installPs1).toContain("--certificate-identity $WorkflowUri");
    expect(installPs1).toContain("--certificate-oidc-issuer $OidcIssuer");
    expect(installPs1).toContain("--signer-workflow $WorkflowPath");
    expect(installPs1).toContain("--cert-oidc-issuer $OidcIssuer");
    expect(installPs1).toContain("[switch]$AllowUnverifiedChecksums");
    expect(installPs1).toContain("refusing to trust unverified $SumsName");
  });

  it("enforces Authenticode on both stable and beta unless -AllowUnsignedBeta is explicitly passed", () => {
    expect(installPs1).toContain('$AssetUrl -notlike "https://*" -or $SumsUrl -notlike "https://*"');
    expect(installPs1).toContain("if ($ActualSha -ne $ExpectedSha)");
    expect(installPs1).toContain("$IsBeta = $CleanVersion -match '-beta\\.'");
    expect(installPs1).toContain("[switch]$AllowUnsignedBeta");
    expect(installPs1).toContain("if ($IsBeta -and $AllowUnsignedBeta)");
    expect(installPs1).toContain("elseif ($IsBeta) {");
    expect(installPs1).toContain("Pass -AllowUnsignedBeta to allow running an unsigned SHA-256-verified beta installer.");
    expect(installPs1).not.toMatch(/(?<!else)if\s*\(\s*\$IsBeta\s*\)\s*\{/);
    expect(installPs1).toContain("Authenticode signature verification failed");
  });
});
