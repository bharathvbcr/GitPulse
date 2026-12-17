import { execFile } from "node:child_process";
import { cp, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";
import { expectedInstallerNames, supplementNames } from "./check-release-assets.mjs";
import { PACKAGING_MANIFESTS, checkPackagingManifests } from "./check-release-version.mjs";
import { syncPackageManifests } from "./sync-package-manifests.mjs";

const execFileAsync = promisify(execFile);
const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const SCRIPT_PATH = fileURLToPath(new URL("./sync-package-manifests.mjs", import.meta.url));

const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

async function makeTempDir(prefix: string) {
  const dir = await mkdtemp(path.join(tmpdir(), `waylode-sync-${prefix}-`));
  tempDirs.push(dir);
  return dir;
}

async function copyPackagingTree(destRoot: string) {
  await cp(path.join(REPO_ROOT, "packaging"), path.join(destRoot, "packaging"), { recursive: true });
  await cp(path.join(REPO_ROOT, "distribution"), path.join(destRoot, "distribution"), { recursive: true });
}

function buildSyntheticChecksums(version: string) {
  const installers = expectedInstallerNames(version);
  const sup = supplementNames(version);
  const digests = new Map<string, string>();
  const lines: string[] = [];
  installers.forEach((name, idx) => {
    const hex = (idx + 1).toString(16).padStart(64, "a");
    digests.set(name, hex);
    lines.push(`${hex}  ${name}`);
  });
  lines.push(`${"b".repeat(64)}  ${sup.spdx}`);
  lines.push(`${"c".repeat(64)}  ${sup.cargo}`);
  return { text: `${lines.join("\n")}\n`, digests };
}

async function runCli(args: string[]) {
  try {
    const { stdout, stderr } = await execFileAsync(process.execPath, [SCRIPT_PATH, ...args], {
      cwd: REPO_ROOT,
    });
    return { code: 0, stdout, stderr };
  } catch (err) {
    const failure = err as { code?: number | null; stdout?: string; stderr?: string };
    return { code: failure.code ?? 1, stdout: failure.stdout ?? "", stderr: failure.stderr ?? "" };
  }
}

describe("sync-package-manifests", () => {
  it("populates real SHA-256 digests into Homebrew and Winget manifests and updates install scripts", async () => {
    const version = "1.4.0-beta.3";
    const work = await makeTempDir("sync");
    const outDir = path.join(work, "out");
    await copyPackagingTree(work);

    const { text, digests } = buildSyntheticChecksums(version);
    const result = syncPackageManifests({
      root: work,
      version,
      checksumsText: text,
      outDir,
    });

    expect(result.ok).toBe(true);
    expect(result.version).toBe(version);
    expect(result.updated).toHaveLength(4);
    expect(result.violations).toEqual([]);

    const violations = checkPackagingManifests(version, outDir);
    expect(violations).toEqual([]);

    const cask = await readFile(path.join(outDir, PACKAGING_MANIFESTS.homebrew), "utf8");
    const winget = await readFile(path.join(outDir, PACKAGING_MANIFESTS.winget), "utf8");
    const installSh = await readFile(path.join(outDir, PACKAGING_MANIFESTS.installSh), "utf8");
    const installPs1 = await readFile(path.join(outDir, PACKAGING_MANIFESTS.installPs1), "utf8");

    expect(cask).toContain(`version "${version}"`);
    expect(cask).toContain(`sha256 "${digests.get(`Waylode_${version}_universal.dmg`)}"`);
    expect(winget).toContain(`PackageVersion: ${version}`);
    expect(winget).toContain(`InstallerSha256: ${digests.get(`Waylode_${version}_x64-setup.exe`)!.toUpperCase()}`);
    expect(winget).toContain(`InstallerSha256: ${digests.get(`Waylode_${version}_arm64-setup.exe`)!.toUpperCase()}`);
    expect(installSh).toContain(`DEFAULT_VERSION="${version}"`);
    expect(installPs1).toContain(`[string]$Version = "${version}"`);
  });

  it("supports CLI --out-dir and --check, and detects drift against SHA256SUMS.txt", async () => {
    const version = "2.1.0";
    const work = await makeTempDir("cli");
    const outDir = path.join(work, "synced");
    await copyPackagingTree(work);

    const { text } = buildSyntheticChecksums(version);
    const sumsFile = path.join(work, supplementNames(version).checksums);
    await writeFile(sumsFile, text, "utf8");

    const synced = await runCli([
      "--version",
      `v${version}`,
      "--checksums",
      sumsFile,
      "--root",
      work,
      "--out-dir",
      outDir,
    ]);
    expect(synced.code).toBe(0);
    expect(synced.stdout).toContain(`OK: synced 4 packaging manifests for ${version}.`);

    const verified = await runCli([
      "--version",
      version,
      "--checksums",
      sumsFile,
      "--root",
      outDir,
      "--check",
    ]);
    expect(verified.code).toBe(0);
    expect(verified.stdout).toContain(`OK: packaging manifests match ${version} SHA256SUMS.`);

    const drifted = await runCli([
      "--version",
      version,
      "--checksums",
      sumsFile,
      "--root",
      work,
      "--check",
    ]);
    expect(drifted.code).toBe(1);
    expect(drifted.stderr).toContain("manifests differ from SHA256SUMS.txt");
  });

  it("refuses a SHA256SUMS manifest missing a required platform installer", async () => {
    const version = "1.4.0";
    const work = await makeTempDir("missing-digest");
    await copyPackagingTree(work);

    const { text } = buildSyntheticChecksums(version);
    const withoutArm64 = text
      .split("\n")
      .filter((line) => !line.includes("arm64-setup.exe"))
      .join("\n");

    expect(() =>
      syncPackageManifests({
        root: work,
        version,
        checksumsText: withoutArm64,
      }),
    ).toThrow(/missing digest for Waylode_1\.4\.0_arm64-setup\.exe/);
  });
});
