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
  expectedSuiteBinaries,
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
    return "aarch64-apple-darwin";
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
  channelManifests?: {
    stable?: string | null;
    beta?: string | null;
  };
  /** A release from before the suite carried waylode-cred-broker: neither archive nor lockfile has it. */
  withoutBroker?: boolean;
  /** The lockfile lists waylode-cred-broker and the archive lacks it. */
  archiveLacksBroker?: boolean;
}) {
  const root = mkdtempSync(path.join(tmpdir(), "waylode-suite-install-test-"));
  const binDir = path.join(root, "fake-bin");
  const serverDir = path.join(root, "server");
  const prefixDir = path.join(root, "prefix");
  const cfgDir = path.join(root, "cfg");
  const suiteSrc = path.join(root, "suite-src");
  const manifestLog = path.join(root, "manifest.log");
  mkdirSync(binDir, { recursive: true });
  mkdirSync(serverDir, { recursive: true });
  mkdirSync(suiteSrc, { recursive: true });

  const cleanVersion = options.version.replace(/^v/, "");
  const target = currentTarget();
  const targetBinaries = expectedSuiteBinaries(target).filter(
    (bin) => bin !== "waylode-cred-broker" || !(options.withoutBroker || options.archiveLacksBroker),
  );

  // Build unified waylode-suite archive for the current host target (SUITE_BINARIES, and the bridge on Linux).
  for (const bin of targetBinaries) {
    writeFileSync(path.join(suiteSrc, bin), `#!/bin/sh\necho ${bin}\n`, { mode: 0o755 });
  }
  const suiteArchive = suiteArchiveName(cleanVersion, target);
  const suiteArchivePath = path.join(serverDir, suiteArchive);
  const tarRes = spawnSync("tar", ["-czf", suiteArchivePath, "-C", suiteSrc, ...targetBinaries], { encoding: "utf8" });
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
    repo: "bharathvbcr/WayLode",
    tag: options.version,
    assets,
    schemas: readSuiteSchemas(REPO_ROOT),
    pins: readSidecarPins(REPO_ROOT),
  });
  if (options.mismatchSchema) {
    lock.components.manvi.schemas.devmap_store_schema += 1;
  }

  if (options.withoutBroker) {
    for (const entry of Object.values(lock.targets)) {
      for (const asset of entry.assets) asset.binaries = asset.binaries.filter((bin) => bin !== "waylode-cred-broker");
    }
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

  if (options.channelManifests?.stable !== undefined && options.channelManifests.stable !== null) {
    writeFileSync(path.join(serverDir, "channel-stable.json"), options.channelManifests.stable, "utf8");
  }
  if (options.channelManifests?.beta !== undefined && options.channelManifests.beta !== null) {
    writeFileSync(path.join(serverDir, "channel-beta.json"), options.channelManifests.beta, "utf8");
  }

  // Mock curl: serves update-channels manifests or release files from serverDir and rejects api.github.com.
  const curlScript = `#!/bin/sh
set -eu
OUT=""
URL=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    -H|--proto|--proto-redir) shift 2 ;;
    https://*) URL="$1"; shift ;;
    *) shift ;;
  esac
done
case "$URL" in
  https://api.github.com/*)
    echo "unexpected GitHub REST API call: $URL" >&2
    exit 99
    ;;
  https://github.com/*/releases/download/update-channels/stable.json)
    printf '%s\\n' "$URL" >> "${manifestLog}"
    SRC="${serverDir}/channel-stable.json"
    ;;
  https://github.com/*/releases/download/update-channels/beta.json)
    printf '%s\\n' "$URL" >> "${manifestLog}"
    SRC="${serverDir}/channel-beta.json"
    ;;
  *)
    BASE="$(basename "$URL")"
    SRC="${serverDir}/$BASE"
    ;;
esac
if [ ! -f "$SRC" ]; then
  echo "404: $URL" >&2
  exit 22
fi
if [ -n "$OUT" ]; then
  cp "$SRC" "$OUT"
else
  cat "$SRC"
fi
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
  return { root, binDir, serverDir, prefixDir, cfgDir, verifierLog, manifestLog };
}

describe("distribution/install.sh on any host with sh", () => {
  it("passes POSIX sh syntax check", () => {
    const syntax = spawnSync("sh", ["-n", installShPath], { encoding: "utf8" });
    expect(syntax.status, syntax.stderr).toBe(0);
  });

  it("refuses Git Bash on Windows and names install.ps1 instead", () => {
    const fakeBin = mkdtempSync(path.join(tmpdir(), "waylode-fake-uname-"));
    try {
      const env = { ...process.env };
      if (process.platform !== "win32") {
        // Git Bash on Windows answers this itself; elsewhere a stand-in does.
        writeFileSync(path.join(fakeBin, "uname"), "#!/bin/sh\necho MINGW64_NT-10.0-26100\n", { mode: 0o755 });
        env.PATH = `${fakeBin}${path.delimiter}${process.env.PATH}`;
      }
      const res = spawnSync("sh", [installShPath, "--version", "v1.2.3", "--dry-run"], { encoding: "utf8", env });
      expect(res.status, res.stdout + res.stderr).toBe(1);
      expect(res.stderr).toContain("unsupported OS 'MINGW");
      // No winget package exists (issue #18): the `GitPulse` winget lists is another publisher's app.
      expect(res.stderr).not.toMatch(/winget/i);
      expect(res.stderr).toContain("distribution/install.ps1");
    } finally {
      rmSync(fakeBin, { recursive: true, force: true });
    }
  });

  it.skipIf(process.platform === "win32")("refuses an Intel Mac, and takes a shell under Rosetta for the Apple silicon Mac it runs on", () => {
    const fakeBin = mkdtempSync(path.join(tmpdir(), "waylode-fake-mac-"));
    try {
      const run = (translated: string) => {
        writeFileSync(path.join(fakeBin, "uname"), '#!/bin/sh\ncase "$1" in -s) echo Darwin ;; -m) echo x86_64 ;; esac\n', { mode: 0o755 });
        writeFileSync(path.join(fakeBin, "sysctl"), `#!/bin/sh\n${translated}\n`, { mode: 0o755 });
        return spawnSync("sh", [installShPath, "--version", "v1.2.3", "--dry-run"], {
          encoding: "utf8",
          env: { ...process.env, PATH: `${fakeBin}${path.delimiter}${process.env.PATH}` },
        });
      };
      // An Intel Mac either has no such key or answers 0.
      for (const answer of ["exit 1", "echo 0"]) {
        const intel = run(answer);
        expect(intel.status, intel.stdout + intel.stderr).toBe(1);
        expect(intel.stderr).toContain("there is no version for Intel Macs");
      }
      const rosetta = run('[ "$2" = hw.optional.arm64 ] && echo 1');
      expect(rosetta.status, rosetta.stderr).toBe(0);
      expect(rosetta.stdout).toMatch(/^target: +aarch64-apple-darwin$/m);
      if (process.platform === "darwin" && process.arch === "arm64") {
        // The real sysctl answers too, when PATH has no /usr/sbin.
        rmSync(path.join(fakeBin, "sysctl"));
        const shortPath = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--dry-run"], {
          encoding: "utf8",
          env: { ...process.env, PATH: `${fakeBin}:/usr/bin:/bin` },
        });
        expect(shortPath.status, shortPath.stderr).toBe(0);
        expect(shortPath.stdout).toMatch(/^target: +aarch64-apple-darwin$/m);
      }
    } finally {
      rmSync(fakeBin, { recursive: true, force: true });
    }
  });
});

// install.sh refuses Windows (tested above), where install.ps1 installs the
// suite, so nothing past its OS check can run there.
describe.skipIf(process.platform === "win32")("distribution/install.sh (lockfile suite meta-installer)", () => {
  it("prints suite-lock.json + Sigstore bundle URLs on --dry-run", () => {
    const dryRun = spawnSync("sh", [installShPath, "--version", "v1.2.3", "--dry-run"], { encoding: "utf8" });
    expect(dryRun.status, dryRun.stderr).toBe(0);
    expect(dryRun.stdout).toContain("lock_url:     https://github.com/bharathvbcr/WayLode/releases/download/v1.2.3/suite-lock.json");
    expect(dryRun.stdout).toContain("bundle_url:   https://github.com/bharathvbcr/WayLode/releases/download/v1.2.3/suite-lock.json.sigstore.json");
    expect(dryRun.stdout).toContain("oidc_issuer:  https://token.actions.githubusercontent.com");
    expect(dryRun.stdout).toContain("workflow_uri: https://github.com/bharathvbcr/WayLode/.github/workflows/release.yml@refs/tags/v1.2.3");
  });

  it("verifies suite-lock.json with cosign and atomically installs all 14 suite binaries into <prefix>/bin", () => {
    const env = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok" });
    try {
      const res = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(res.status, res.stdout + res.stderr).toBe(0);
      for (const bin of expectedSuiteBinaries(currentTarget())) {
        const installed = path.join(env.prefixDir, "bin", bin);
        expect(existsSync(installed), `missing installed binary ${bin}`).toBe(true);
      }
      // Verify co-located binaries execute cleanly (manvi + dcstore + wl + waylode-cred-broker).
      expect(spawnSync(path.join(env.prefixDir, "bin", "wl"), [], { encoding: "utf8" }).stdout.trim()).toBe("wl");
      expect(spawnSync(path.join(env.prefixDir, "bin", "dcstore"), [], { encoding: "utf8" }).stdout.trim()).toBe("dcstore");
      expect(spawnSync(path.join(env.prefixDir, "bin", "manvi"), [], { encoding: "utf8" }).stdout.trim()).toBe("manvi");
      expect(
        spawnSync(path.join(env.prefixDir, "bin", "waylode-cred-broker"), [], { encoding: "utf8" }).stdout.trim(),
      ).toBe("waylode-cred-broker");

      // Verify SHA-256 pin manifest is emitted for authorized broker clients only.
      const pinManifestPath = path.join(env.prefixDir, "share", "waylode", "cred-broker-pins.sha256");
      expect(existsSync(pinManifestPath)).toBe(true);
      const pinManifest = readFileSync(pinManifestPath, "utf8");
      for (const clientBin of ["wayloded", "waylode-mcp", "manvi"]) {
        const expectedHash = createHash("sha256")
          .update(readFileSync(path.join(env.prefixDir, "bin", clientBin)))
          .digest("hex");
        expect(pinManifest).toContain(`${expectedHash}  `);
        expect(pinManifest).toContain(`/${clientBin}\n`);
      }
      expect(pinManifest).not.toContain("waylode-hook");
      expect(pinManifest).not.toContain("waylode-ptyd");

      const args = readFileSync(env.verifierLog, "utf8");
      expect(args).toContain("verify-blob");
      expect(args).toContain("--certificate-identity https://github.com/bharathvbcr/WayLode/.github/workflows/release.yml@refs/tags/v1.2.3");
      expect(args).toContain("--certificate-oidc-issuer https://token.actions.githubusercontent.com");

      // Default --channel stable persists canonical "oss-stable" in channel.json.
      expect(JSON.parse(readFileSync(path.join(env.cfgDir, "channel.json"), "utf8"))).toEqual({
        channel: "oss-stable",
      });
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("installs a release from before the suite carried waylode-cred-broker, and refuses an archive that lacks one its lockfile lists", () => {
    const install = (env: ReturnType<typeof makeFakeEnv>) =>
      spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
    const older = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok", withoutBroker: true });
    const broken = makeFakeEnv({ version: "v1.2.3", verifier: "cosign-ok", archiveLacksBroker: true });
    try {
      const res = install(older);
      expect(res.status, res.stdout + res.stderr).toBe(0);
      for (const bin of expectedSuiteBinaries(currentTarget())) {
        expect(existsSync(path.join(older.prefixDir, "bin", bin)), bin).toBe(bin !== "waylode-cred-broker");
      }
      const refused = install(broken);
      expect(refused.status).not.toBe(0);
      expect(refused.stderr).toContain("did not contain expected binary 'waylode-cred-broker'");
      expect(existsSync(path.join(broken.prefixDir, "bin"))).toBe(false);
    } finally {
      for (const env of [older, broken]) rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("defaults to bharathvbcr/WayLode, allowlists bharathvbcr/waylode-releases, and persists oss-beta for --channel preview", () => {
    const installSh = readFileSync(installShPath, "utf8");
    expect(installSh).toContain('REPO="${WAYLODE_REPO:-bharathvbcr/WayLode}"');
    expect(installSh).toContain("bharathvbcr/WayLode|bharathvbcr/waylode-releases|bharathvbcr/WayLode-labs");

    const env = makeFakeEnv({ version: "v1.5.0-beta.2", verifier: "cosign-ok" });
    try {
      const res = spawnSync(
        "/bin/sh",
        [installShPath, "--channel", "preview", "--version", "v1.5.0-beta.2", "--prefix", env.prefixDir],
        {
          encoding: "utf8",
          env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
        },
      );
      expect(res.status, res.stdout + res.stderr).toBe(0);
      expect(JSON.parse(readFileSync(path.join(env.cfgDir, "channel.json"), "utf8"))).toEqual({
        channel: "oss-beta",
      });
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("saves the channel where Waylode reads it, and a reinstall that names none keeps the choice", () => {
    const env = makeFakeEnv({ version: "v1.5.0-beta.2", verifier: "cosign-ok" });
    try {
      const install = (...channel: string[]) =>
        spawnSync("/bin/sh", [installShPath, ...channel, "--version", "v1.5.0-beta.2", "--prefix", env.prefixDir], {
          encoding: "utf8",
          // No WAYLODE_CONFIG_DIR: this is about the folder a real install picks.
          env: { PATH: env.binDir, HOME: env.root, TMPDIR: env.root },
        });
      // The same folders as config_dir() in src-tauri/src/path_layout.rs.
      const configDir =
        process.platform === "darwin"
          ? path.join(env.root, "Library", "Application Support", "Waylode")
          : path.join(env.root, ".config", "waylode");
      const saved = () => JSON.parse(readFileSync(path.join(configDir, "channel.json"), "utf8")) as unknown;

      const first = install("--channel", "preview");
      expect(first.status, first.stdout + first.stderr).toBe(0);
      expect(saved()).toEqual({ channel: "oss-beta" });

      const again = install();
      expect(again.status, again.stdout + again.stderr).toBe(0);
      expect(saved()).toEqual({ channel: "oss-beta" });

      const switched = install("--channel", "stable");
      expect(switched.status, switched.stdout + switched.stderr).toBe(0);
      expect(saved()).toEqual({ channel: "oss-stable" });
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  }, 30_000);

  it("never moves a Labs install off its channel, and honours WAYLODE_HOME", () => {
    const env = makeFakeEnv({ version: "v1.5.0-beta.2", verifier: "cosign-ok" });
    try {
      const home = path.join(env.root, "waylode-home");
      const file = path.join(home, "config", "channel.json");
      mkdirSync(path.dirname(file), { recursive: true });
      for (const labs of ["labs-beta", "labs", "preview"]) {
        const before = JSON.stringify({ channel: labs });
        writeFileSync(file, before);
        const res = spawnSync(
          "/bin/sh",
          [installShPath, "--channel", "stable", "--version", "v1.5.0-beta.2", "--prefix", env.prefixDir],
          { encoding: "utf8", env: { PATH: env.binDir, HOME: env.root, WAYLODE_HOME: home, TMPDIR: env.root } },
        );
        expect(res.status, res.stdout + res.stderr).toBe(0);
        expect(readFileSync(file, "utf8")).toBe(before);
        expect(res.stdout).toContain("Kept the Labs update channel");
      }
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  }, 30_000);

  it("resolves the latest stable release from update-channels/stable.json when --version is omitted", () => {
    const env = makeFakeEnv({
      version: "v1.4.0",
      verifier: "cosign-ok",
      channelManifests: {
        stable: JSON.stringify({
          version: "1.4.0",
          notes: 'Release notes mentioning {"version":"9.9.9","halted":true}',
          pub_date: "2026-04-01T00:00:00Z",
          platforms: {
            "darwin-aarch64-app": { signature: "sig", url: "https://github.com/bharathvbcr/WayLode/releases/download/v1.4.0/app.tar.gz" },
          },
          waylode: {
            schema: 1,
            channel: "stable",
            halted: false,
            halt_reason: "",
            rollout: { percent: 100 },
          },
        }),
      },
    });
    try {
      const dryRun = spawnSync("/bin/sh", [installShPath, "--channel", "stable", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(dryRun.status, dryRun.stdout + dryRun.stderr).toBe(0);
      expect(dryRun.stdout).toContain("channel:      stable");
      expect(dryRun.stdout).toContain("version:      v1.4.0");
      expect(dryRun.stdout).toContain("lock_url:     https://github.com/bharathvbcr/WayLode/releases/download/v1.4.0/suite-lock.json");
      expect(dryRun.stdout).toContain("workflow_uri: https://github.com/bharathvbcr/WayLode/.github/workflows/release.yml@refs/tags/v1.4.0");

      const installed = spawnSync("/bin/sh", [installShPath, "--prefix", env.prefixDir], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(installed.status, installed.stdout + installed.stderr).toBe(0);
      expect(readFileSync(env.manifestLog, "utf8")).toContain(
        "https://github.com/bharathvbcr/WayLode/releases/download/update-channels/stable.json",
      );
      expect(readFileSync(env.verifierLog, "utf8")).toContain("@refs/tags/v1.4.0");
      for (const bin of SUITE_BINARIES) {
        expect(existsSync(path.join(env.prefixDir, "bin", bin)), `missing ${bin}`).toBe(true);
      }
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("resolves the preview release from update-channels/beta.json for --channel preview when --version is omitted", () => {
    const env = makeFakeEnv({
      version: "v1.5.0-beta.2",
      verifier: "cosign-ok",
      channelManifests: {
        beta: JSON.stringify({
          version: "1.5.0-beta.2",
          notes: "Preview release",
          pub_date: "2026-04-02T00:00:00Z",
          platforms: {},
          waylode: {
            schema: 1,
            channel: "beta",
            halted: false,
            halt_reason: "",
            rollout: { percent: 100 },
          },
        }),
      },
    });
    try {
      const dryRun = spawnSync("/bin/sh", [installShPath, "--channel", "preview", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(dryRun.status, dryRun.stdout + dryRun.stderr).toBe(0);
      expect(dryRun.stdout).toContain("channel:      preview");
      expect(dryRun.stdout).toContain("version:      v1.5.0-beta.2");
      expect(dryRun.stdout).toContain("lock_url:     https://github.com/bharathvbcr/WayLode/releases/download/v1.5.0-beta.2/suite-lock.json");
      expect(dryRun.stdout).toContain("workflow_uri: https://github.com/bharathvbcr/WayLode/.github/workflows/release.yml@refs/tags/v1.5.0-beta.2");
      expect(readFileSync(env.manifestLog, "utf8")).toContain(
        "https://github.com/bharathvbcr/WayLode/releases/download/update-channels/beta.json",
      );
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("fails closed with the manifest halt reason when waylode.halted is true, unless --version is passed", () => {
    const env = makeFakeEnv({
      version: "v1.4.0",
      verifier: "cosign-ok",
      channelManifests: {
        stable: JSON.stringify({
          version: "1.4.0",
          notes: "Halted release",
          waylode: {
            schema: 1,
            channel: "stable",
            halted: true,
            halt_reason: "Regression in daemon startup",
            rollout: { percent: 0 },
          },
        }),
      },
    });
    try {
      const halted = spawnSync("/bin/sh", [installShPath, "--channel", "stable", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(halted.status).toBe(1);
      expect(halted.stderr).toContain("currently halted");
      expect(halted.stderr).toContain("Regression in daemon startup");
      expect(halted.stderr).toContain("--version");

      rmSync(env.manifestLog, { force: true });

      const pinned = spawnSync("/bin/sh", [installShPath, "--channel", "stable", "--version", "v1.4.0", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(pinned.status, pinned.stderr).toBe(0);
      expect(pinned.stdout).toContain("version:      v1.4.0");
      expect(existsSync(env.manifestLog)).toBe(false);
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("suggests --channel preview or --version when stable manifest is missing, and fails on missing preview manifest", () => {
    const env = makeFakeEnv({
      version: "v1.2.3",
      verifier: "cosign-ok",
      channelManifests: {
        stable: null,
        beta: JSON.stringify({ waylode: { halted: false } }),
      },
    });
    try {
      const stableMissing = spawnSync("/bin/sh", [installShPath, "--channel", "stable", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(stableMissing.status).toBe(1);
      expect(stableMissing.stderr).toContain("--channel preview");
      expect(stableMissing.stderr).toContain("--version");

      const previewEmpty = spawnSync("/bin/sh", [installShPath, "--channel", "preview", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(previewEmpty.status).toBe(1);
      expect(previewEmpty.stderr).toContain("did not contain a valid version");
    } finally {
      rmSync(env.root, { recursive: true, force: true });
    }
  });

  it("rejects non-semver manifest versions and skips manifest fetches for explicit --version or local --lockfile", () => {
    const env = makeFakeEnv({
      version: "v1.2.3",
      verifier: "cosign-ok",
      channelManifests: {
        stable: JSON.stringify({ version: "not-a-semver-tag", waylode: { halted: false, halt_reason: "" } }),
      },
    });
    try {
      const badTag = spawnSync("/bin/sh", [installShPath, "--channel", "stable", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(badTag.status).toBe(1);
      expect(badTag.stderr).toContain("vMAJOR.MINOR.PATCH");

      rmSync(env.manifestLog, { force: true });

      const explicitVersion = spawnSync("/bin/sh", [installShPath, "--version", "v1.2.3", "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(explicitVersion.status, explicitVersion.stderr).toBe(0);
      expect(existsSync(env.manifestLog)).toBe(false);

      const localLock = path.join(env.serverDir, "suite-lock.json");
      const localRun = spawnSync("/bin/sh", [installShPath, "--lockfile", localLock, "--dry-run"], {
        encoding: "utf8",
        env: { PATH: env.binDir, HOME: env.root, WAYLODE_CONFIG_DIR: env.cfgDir, TMPDIR: env.root },
      });
      expect(localRun.status, localRun.stderr).toBe(0);
      expect(localRun.stdout).toContain(`lock_url:     ${localLock}`);
      expect(localRun.stdout).toContain("version:      v1.2.3");
      expect(existsSync(env.manifestLog)).toBe(false);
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
      expect(args).toContain("--signer-workflow bharathvbcr/WayLode/.github/workflows/release.yml");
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

  it("resolves default version from update-channels manifests via ConvertFrom-Json and enforces waylode.halted", () => {
    expect(ps1).toContain('[string]$Version = ""');
    expect(ps1).not.toContain("v0.2.0-beta.2");
    expect(ps1).not.toContain("api.github.com");
    expect(ps1).not.toContain("Invoke-RestMethod");
    expect(ps1).toContain("https://github.com/$Repo/releases/download/update-channels/$ManifestAsset");
    expect(ps1).toContain('"stable.json"');
    expect(ps1).toContain('"beta.json"');
    expect(ps1).toContain("ConvertFrom-Json");
    expect(ps1).toContain('PSObject.Properties["waylode"]');
    expect(ps1).toContain('PSObject.Properties["halted"]');
    expect(ps1).toContain('PSObject.Properties["halt_reason"]');
    expect(ps1).toContain("currently halted");
    expect(ps1).toContain("-Channel preview");
    expect(ps1).toContain("-Version vX.Y.Z");
    expect(ps1).toContain("if (-not $LockIsLocal)");
    expect(ps1).toContain("bharathvbcr/WayLode-labs");
  });

  it("defaults to bharathvbcr/WayLode, allowlists bharathvbcr/waylode-releases, and writes canonical oss-stable/oss-beta to channel.json", () => {
    expect(ps1).toContain('$Repo = if ($env:WAYLODE_REPO) { $env:WAYLODE_REPO } else { "bharathvbcr/WayLode" }');
    expect(ps1).toContain('"bharathvbcr/waylode-releases"');
    expect(ps1).toContain('$PersistedChannel = if ($Channel -eq "preview") { "oss-beta" } else { "oss-stable" }');
    expect(ps1).toContain('$ChannelJson = "{`"channel`":`"$PersistedChannel`"}`n"');
    // Where Waylode reads it on Windows, and without the mark 5.1's UTF8 adds.
    expect(ps1).toContain('Join-Path $env:APPDATA "Waylode"');
    expect(ps1).toContain('Join-Path $env:WAYLODE_HOME "config"');
    expect(ps1).toContain('if ($SavedChannel -match "labs|preview")');
    expect(ps1).toContain("[System.IO.File]::WriteAllText($ChannelFile, $ChannelJson)");
  });
});
