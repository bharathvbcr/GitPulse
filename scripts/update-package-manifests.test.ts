import { spawnSync } from "node:child_process";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  main,
  parseSha256Sums,
  renderHomebrewCask,
  renderWingetInstallerYaml,
  updatePackageManifests,
} from "./update-package-manifests.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const X64_SHA = "a".repeat(64);
const ARM64_SHA = "b".repeat(64);
const DMG_SHA = "c".repeat(64);

function sampleSums(version: string): string {
  return [
    `${DMG_SHA}  Waylode_${version}_universal.dmg`,
    `${X64_SHA}  Waylode_${version}_x64-setup.exe`,
    `${ARM64_SHA}  Waylode_${version}_arm64-setup.exe`,
    "",
  ].join("\n");
}

describe("update-package-manifests", () => {
  it("parses canonical SHA256SUMS.txt and refuses all-zero placeholders", () => {
    const sums = parseSha256Sums(sampleSums("0.2.0"));
    expect(sums.get("Waylode_0.2.0_universal.dmg")).toBe(DMG_SHA);
    expect(sums.get("Waylode_0.2.0_x64-setup.exe")).toBe(X64_SHA);
    expect(sums.get("Waylode_0.2.0_arm64-setup.exe")).toBe(ARM64_SHA);

    expect(() => parseSha256Sums(`${"0".repeat(64)}  Waylode_0.2.0_universal.dmg\n`)).toThrow(/all-zero placeholder/);
    expect(() => parseSha256Sums("not-a-valid-line\n")).toThrow(/malformed SHA256SUMS/);
    expect(() => parseSha256Sums("")).toThrow(/contains no digests/);
  });

  it("renders Homebrew cask for Waylode_#{version}_universal.dmg with real SHA-256 and never :no_check", () => {
    const cask = renderHomebrewCask({ version: "0.2.0", dmgSha256: DMG_SHA });
    expect(cask).toContain('version "0.2.0"');
    expect(cask).toContain(`sha256 "${DMG_SHA}"`);
    expect(cask).toContain('Waylode_#{version}_universal.dmg');
    expect(cask).not.toContain(":no_check");
    expect(cask).not.toContain("auto_updates true");
  });

  it("renders Winget installer manifest with both x64 and arm64 uppercase SHA-256 digests", () => {
    const yaml = renderWingetInstallerYaml({
      version: "0.2.0",
      releaseDate: "2026-12-17",
      x64Sha256: X64_SHA,
      arm64Sha256: ARM64_SHA,
    });
    expect(yaml).toContain("PackageIdentifier: vbcr.Waylode");
    expect(yaml).toContain("PackageVersion: 0.2.0");
    expect(yaml).toContain("Architecture: x64");
    expect(yaml).toContain(`InstallerSha256: ${X64_SHA.toUpperCase()}`);
    expect(yaml).toContain("Architecture: arm64");
    expect(yaml).toContain(`InstallerSha256: ${ARM64_SHA.toUpperCase()}`);
    expect(yaml).toContain("ReleaseDate: 2026-12-17");
  });

  it("updates all four manifests in a scratch repo directory and supports CLI execution", () => {
    const scratch = mkdtempSync(path.join(tmpdir(), "waylode-pkg-manifests-"));
    try {
      cpSync(path.join(REPO_ROOT, "packaging"), path.join(scratch, "packaging"), { recursive: true });
      const sumsFile = path.join(scratch, "Waylode_0.2.0_SHA256SUMS.txt");
      writeFileSync(sumsFile, sampleSums("0.2.0"), "utf8");

      const exitCode = main([
        "--version", "0.2.0",
        "--checksums", sumsFile,
        "--release-date", "2026-12-17",
        "--repo-dir", scratch,
      ]);
      expect(exitCode).toBe(0);

      const cask = readFileSync(path.join(scratch, "packaging/homebrew/waylode.rb"), "utf8");
      const wingetVersion = readFileSync(path.join(scratch, "packaging/winget/vbcr.Waylode.yaml"), "utf8");
      const wingetInstaller = readFileSync(path.join(scratch, "packaging/winget/vbcr.Waylode.installer.yaml"), "utf8");
      const wingetLocale = readFileSync(path.join(scratch, "packaging/winget/vbcr.Waylode.locale.en-US.yaml"), "utf8");

      expect(cask).toContain(`sha256 "${DMG_SHA}"`);
      expect(wingetVersion).toContain("PackageVersion: 0.2.0");
      expect(wingetInstaller).toContain(`InstallerSha256: ${X64_SHA.toUpperCase()}`);
      expect(wingetInstaller).toContain(`InstallerSha256: ${ARM64_SHA.toUpperCase()}`);
      expect(wingetLocale).toContain("PackageVersion: 0.2.0");
      expect(wingetLocale).toContain("ReleaseNotesUrl: https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0");
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  });

  it("refuses updates when any required asset digest is missing", () => {
    const scratch = mkdtempSync(path.join(tmpdir(), "waylode-pkg-missing-"));
    try {
      cpSync(path.join(REPO_ROOT, "packaging"), path.join(scratch, "packaging"), { recursive: true });
      expect(() =>
        updatePackageManifests({
          version: "0.2.0",
          checksumsText: `${DMG_SHA}  Waylode_0.2.0_universal.dmg\n`,
          repoDir: scratch,
          releaseDate: "2026-12-17",
        }),
      ).toThrow(/missing or malformed SHA-256 digest/);
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  });
});

describe("distribution installers, license SPDX posture, and macOS signing config", () => {
  it("enforces fail-closed Authenticode verification by default in distribution/install.ps1 with -AllowUnsignedBeta only for -beta.", () => {
    const ps1 = readFileSync(path.join(REPO_ROOT, "distribution", "install.ps1"), "utf8");
    expect(ps1).toContain('"ARM64"');
    expect(ps1).toContain('"AMD64"');
    expect(ps1).toContain("Waylode_${CleanVersion}_${HostArch}-setup.exe");
    expect(ps1).toContain("Waylode_${CleanVersion}_SHA256SUMS.txt");
    expect(ps1).toContain("Get-AuthenticodeSignature");
    expect(ps1).toContain('$Sig.Status -ne "Valid"');
    expect(ps1).toContain("if ($AllowUnsignedBeta -and $IsBeta)");
    expect(ps1).toContain("elseif ($AllowUnsignedBeta -and -not $IsBeta)");
    expect(ps1).not.toMatch(/if\s*\(\s*\$IsBeta\s*\)\s*\{/);
  });

  it.skipIf(process.platform === "win32")("passes POSIX sh syntax validation and dry-run resolution in distribution/install.sh", () => {
    const scriptPath = path.join(REPO_ROOT, "distribution", "install.sh");
    const syntax = spawnSync("sh", ["-n", scriptPath], { encoding: "utf8" });
    expect(syntax.status, syntax.stderr).toBe(0);

    const dryRun = spawnSync("sh", [scriptPath, "--version", "v0.2.0", "--dry-run"], { encoding: "utf8" });
    expect(dryRun.status, dryRun.stderr).toBe(0);
    expect(dryRun.stdout).toContain("version:   v0.2.0");
    expect(dryRun.stdout).toContain("Waylode_0.2.0_SHA256SUMS.txt");
    expect(dryRun.stdout).toContain("https://github.com/bharathvbcr/GitPulse/releases/download/v0.2.0/");
  });

  it("keeps LICENSE as canonical verbatim MIT text alongside verbatim LICENSE-MIT and LICENSE-APACHE", () => {
    const license = readFileSync(path.join(REPO_ROOT, "LICENSE"), "utf8");
    const licenseMit = readFileSync(path.join(REPO_ROOT, "LICENSE-MIT"), "utf8");
    const licenseApache = readFileSync(path.join(REPO_ROOT, "LICENSE-APACHE"), "utf8");
    expect(license).toBe(licenseMit);
    expect(license).toContain("MIT License");
    expect(license).toContain("Permission is hereby granted, free of charge");
    expect(licenseApache).toContain("Apache License");
    expect(licenseApache).toContain("Version 2.0, January 2004");
  });

  it("removes ad-hoc signingIdentity from src-tauri/tauri.conf.json and enables hardenedRuntime", () => {
    const conf = JSON.parse(readFileSync(path.join(REPO_ROOT, "src-tauri", "tauri.conf.json"), "utf8")) as {
      bundle?: { macOS?: { signingIdentity?: string; hardenedRuntime?: boolean } };
    };
    expect(conf.bundle?.macOS?.signingIdentity).toBeUndefined();
    expect(conf.bundle?.macOS?.hardenedRuntime).toBe(true);
  });

  it("removes Gatekeeper xattr and SmartScreen bypass instructions from docs/INSTALLATION.md and README.md", () => {
    const installDoc = readFileSync(path.join(REPO_ROOT, "docs", "INSTALLATION.md"), "utf8");
    const readme = readFileSync(path.join(REPO_ROOT, "README.md"), "utf8");
    expect(installDoc).not.toContain("xattr -dr com.apple.quarantine");
    expect(installDoc).not.toContain("Run anyway");
    expect(readme).not.toContain("xattr -dr com.apple.quarantine");
    expect(readme).toContain("docs/PRICING.md");
    expect(readme).toContain("FCL-1.0-MIT");
  });
});
