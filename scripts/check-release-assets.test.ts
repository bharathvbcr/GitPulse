// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { chmodSync, existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, truncateSync, writeFileSync } from "node:fs";
import { execFile } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";
import { afterAll, describe, expect, it } from "vitest";
import {
  BudgetExhausted,
  HEADLESS_BINARIES,
  PLATFORM_HEADLESS_BUNDLES,
  PLATFORM_INSTALLERS,
  PLATFORM_SUITE_ARCHIVES,
  SUITE_BINARIES,
  bundleArgs,
  bundleSpecs,
  checkSevenZipListing,
  createBudget,
  credentialFreeEnv,
  declaredBinaryNames,
  extractWithSevenZip,
  expectedAssetNames,
  expectedGpgSignatureNames,
  expectedHeadlessBundleNames,
  expectedHeadlessCliNames,
  expectedInstallerNames,
  expectedSignatureNames,
  expectedStagedNames,
  expectedSuiteArchiveNames,
  expectedUploadNames,
  gpgSignedInstallerNames,
  hasPeAuthenticodeSignature,
  inspectHeadlessProvisioningContract,
  msiHasDigitalSignatureStream,
  peSecurityDirectoryIsEmpty,
  releaseArtifactNames,
  signedAssetNames,
  signedInstallerNames,
  updateMetaName,
  verifyArmoredPgpSignature,
  verifyOsSignatures,
  inspectAppBundle,
  inspectBundleContents,
  inspectBundles,
  inspectHeadlessBundle,
  inspectReleaseAssets,
  supplementNames,
} from "./check-release-assets.mjs";

const execFileAsync = promisify(execFile);
const scriptPath = fileURLToPath(new URL("./check-release-assets.mjs", import.meta.url));
const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

function payload(version = "0.0.3", names = expectedAssetNames(version), size = 10) {
  return JSON.stringify({
    assets: names.map((name) => ({ name, size, state: "uploaded" })),
  });
}

async function runScript(tag: string, source: string) {
  const dir = await mkdtemp(path.join(tmpdir(), "waylode-release-assets-"));
  tempDirs.push(dir);
  const jsonPath = path.join(dir, "assets.json");
  await writeFile(jsonPath, source);
  try {
    const { stdout, stderr } = await execFileAsync(process.execPath, [
      scriptPath,
      "--tag",
      tag,
      "--json",
      jsonPath,
    ]);
    return { code: 0, output: stdout + stderr };
  } catch (err) {
    const failure = err as { code?: number | null; stdout?: string; stderr?: string };
    return {
      code: failure.code ?? 1,
      output: (failure.stdout ?? "") + (failure.stderr ?? ""),
    };
  }
}

describe("release asset completeness contract", () => {
  it("accepts the exact non-empty asset manifest for the configured matrix", async () => {
    const result = inspectReleaseAssets({ tag: "v0.0.3", json: payload() });
    expect(result.ok).toBe(true);
    expect(result.violations).toEqual([]);

    const cli = await runScript("v0.0.3", payload());
    expect(cli.code).toBe(0);
    expect(cli.output).toContain("OK: release asset manifest holds");
  });

  it("rejects stale, wrong-version, missing, and unexpected assets", async () => {
    const names = expectedAssetNames("0.0.3").filter((name) => !name.endsWith(".dmg"));
    names.push("Waylode_0.0.2_aarch64.dmg", "old-release.deb");
    const result = inspectReleaseAssets({
      tag: "v0.0.3",
      json: payload("0.0.3", names),
    });
    expect(result.ok).toBe(false);
    expect(result.violations.join("\n")).toMatch(/missing: Waylode_0\.0\.3_aarch64\.dmg/);
    expect(result.violations.join("\n")).toMatch(/unexpected: Waylode_0\.0\.2_aarch64\.dmg/);
    expect(result.violations.join("\n")).toMatch(/unexpected: old-release\.deb/);

    const cli = await runScript("v0.0.3", payload("0.0.3", names));
    expect(cli.code).toBe(1);
  });

  it("treats duplicate names, zero-size assets, malformed JSON, and bad tags as invalid input", async () => {
    const names = expectedAssetNames("0.0.3");
    const duplicate = JSON.stringify({
      assets: [
        ...names.map((name) => ({ name, size: 10, state: "uploaded" })),
        { name: names[0], size: 10, state: "uploaded" },
      ],
    });
    expect(inspectReleaseAssets({ tag: "v0.0.3", json: duplicate }).invalid).toBe(true);
    expect(
      inspectReleaseAssets({
        tag: "v0.0.3",
        json: payload("0.0.3", names, 0),
      }).invalid,
    ).toBe(true);

    expect(inspectReleaseAssets({ tag: "v0.0.3", json: "not json" }).invalid).toBe(true);
    const cli = await runScript("release-0.0.3", payload());
    expect(cli.code).toBe(2);
  });

  it("accepts the real payload gh produced for v0.0.2", () => {
    // scripts/fixtures/gh-release-view-v1.json is `gh release view --json
    // assets` for a real release — the exact command release.yml runs — with
    // per-account noise (urls, ids, download counts) dropped and every other
    // field kept verbatim.
    //
    // This checker runs only on a `v*` tag, so a wrong expectation here would
    // surface at release time after the whole matrix had built. That is exactly
    // what happened when `tauri-apps/tauri-action` went v0 -> v1 and started
    // versioning the macOS updater archive.
    const payload = readFileSync(
      new URL("./fixtures/gh-release-view-v1.json", import.meta.url),
      "utf8",
    ).replaceAll("GitPulse", "Waylode");
    //
    // That release predates the ARM legs and the attest stage, and its macOS
    // files were universal. So its five other names must all still be expected,
    // and what it lacks must be exactly the ARM installers (the macOS ones are
    // among them), the signatures and the supplements added since: no renamed
    // x64 asset may hide in either list.
    const result = inspectReleaseAssets({ tag: "v0.0.3", json: payload });
    expect(result.invalid).toBe(false);
    expect(result.violations.filter((violation) => !violation.startsWith("missing: "))).toEqual([
      "unexpected: Waylode_0.0.3_universal.app.tar.gz",
      "unexpected: Waylode_0.0.3_universal.dmg",
    ]);
    const supplements = Object.values(supplementNames("0.0.3"));
    const headless = expectedHeadlessCliNames("0.0.3");
    const suites = expectedSuiteArchiveNames("0.0.3");
    const arm = expectedInstallerNames("0.0.3").filter((name) => /aarch64|arm64/.test(name));
    expect(arm).toHaveLength(8);
    expect(headless).toHaveLength(5);
    expect(suites).toHaveLength(5);
    expect(result.violations.filter((violation) => violation.startsWith("missing: ")).map((violation) => violation.slice("missing: ".length)).sort())
      .toEqual([...arm, ...expectedHeadlessBundleNames("0.0.3"), ...headless, ...suites, ...expectedSignatureNames("0.0.3"), ...expectedGpgSignatureNames("0.0.3"), updateMetaName("0.0.3"), ...supplements].sort());
    expect(result.actual.filter((name) => !name.includes("_universal."))).toEqual(expectedInstallerNames("0.0.3").filter((name) => !arm.includes(name)));
    // Signatures arrived with the updater: 9 for a stable release (macOS app
    // archive, 2 NSIS, 2 AppImage, 2 MSI, 2 Linux headless suite archives) plus
    // the update metadata's, none for dmg, deb or rpm.
    expect(expectedSignatureNames("0.0.3")).toHaveLength(10);
  });

  it("rejects the pre-v1 archive name, so the rename cannot silently come back", () => {
    // The v0.0.2 payload is kept verbatim: under `tauri-action@v0` the macOS
    // updater archive carried no version. It is a real payload that this
    // manifest must now refuse, which is what proves the manifest tracks the
    // action's naming rather than accepting whatever shows up.
    const payload = readFileSync(
      new URL("./fixtures/gh-release-view.json", import.meta.url),
      "utf8",
    );
    const result = inspectReleaseAssets({ tag: "v0.0.2", json: payload });
    expect(result.ok).toBe(false);
    expect(result.violations).toContain("missing: Waylode_0.0.2_aarch64.app.tar.gz");
    expect(result.violations).toContain("unexpected: GitPulse_universal.app.tar.gz");
  });

  it("notices if a platform silently stops producing an installer", () => {
    // The failure this exists to catch: a green matrix that uploaded less
    // than it should have.
    const payload = JSON.parse(
      readFileSync(new URL("./fixtures/gh-release-view.json", import.meta.url), "utf8"),
    ) as { assets: Array<{ name: string }> };
    payload.assets = payload.assets.filter((asset) => !asset.name.endsWith(".msi"));
    const result = inspectReleaseAssets({ tag: "v0.0.2", json: JSON.stringify(payload) });
    expect(result.ok).toBe(false);
    expect(result.violations.join(" ")).toContain(".msi");
  });
});


describe("release metadata cannot imply an unperformed upload", () => {
  it.each([undefined, null, "new", "starter", "failed"])("rejects upload state %s", (state) => {
    const assets = expectedAssetNames("1.2.3").map(name => ({ name, size: 10, state }));
    expect(inspectReleaseAssets({tag: "v1.2.3", json: {assets}}).invalid).toBe(true);
  });
});

describe("installer manifest follows the release matrix", () => {
  it("names exactly the runners build-installers.yml builds on", () => {
    // Every build job uploads its installers as `release-assets-<runner>`: the
    // matrix legs under their own label, and the macOS bundle job, which is
    // not a leg, under a name written out in full.
    const builds = readFileSync(new URL("../.github/workflows/build-installers.yml", import.meta.url), "utf8");
    const legs = [...builds.matchAll(/- platform: '([^']+)'/g)].map((match) => match[1]);
    const named = [...builds.matchAll(/^ {10}name: release-assets-([a-z0-9-]+)$/gm)].map((match) => match[1]);
    expect(builds).toContain("          name: release-assets-${{ matrix.platform }}\n");
    expect(legs).toHaveLength(4);
    expect(named).toEqual(["macos-latest"]);
    expect([...legs, ...named].sort()).toEqual(Object.keys(PLATFORM_INSTALLERS).sort());
  });

  it("names exactly the ARM runners ci.yml's arm-bundle job proves", () => {
    const ci = readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8");
    const job = ci.slice(ci.indexOf("\n  arm-bundle:"), ci.indexOf("\n  gusset:"));
    const legs = /platform: \[([^\]]+)\]/.exec(job)?.[1].split(",").map((leg) => leg.trim()).sort();
    const arm = Object.keys(PLATFORM_INSTALLERS).filter((platform) => platform.endsWith("-arm")).sort();
    expect(arm).toHaveLength(2);
    expect(legs).toEqual(arm);
    expect(job).toContain("bun scripts/check-release-assets.mjs --bundles");
  });

  it("passes each runner's bundle args to tauri build, in build-installers.yml (release and nightly) and in ci.yml's arm-bundle job", () => {
    // The targets bundled and the names this manifest expects come from one
    // rule (bundleArgs): a workflow that bundled all targets for a beta would
    // fail on the rpm, and one that dropped the args would never reach it.
    const release = readFileSync(new URL("../.github/workflows/build-installers.yml", import.meta.url), "utf8");
    const ci = readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8");
    const jobs = [
      release.slice(release.indexOf("\n  build:")),
      ci.slice(ci.indexOf("\n  arm-bundle:"), ci.indexOf("\n  gusset:")),
    ];
    for (const job of jobs) {
      const step = job.indexOf("id: bundle_args");
      const build = job.indexOf("uses: tauri-apps/tauri-action@");
      expect(step).toBeGreaterThan(0);
      expect(build).toBeGreaterThan(step);
      expect(job).toContain('bun scripts/check-release-assets.mjs --bundle-args "$PLATFORM"');
      expect(job).toContain("PLATFORM: ${{ matrix.platform }}");
      expect(job.slice(build)).toMatch(/args: [^\n]*\$\{\{ steps\.bundle_args\.outputs\.args \}\} -- --locked/);
    }
  });
});

describe("a beta ships no rpm", () => {
  // RPM forbids `-` in a version and Tauri has no rpm-only version setting, so
  // the bundler cannot build an rpm for X.Y.Z-beta.N (CI's ARM Bundle failed
  // with `invalid version "0.2.0-beta.1": contains invalid character`).
  const beta = "0.2.0-beta.1";
  const rpms = (names: string[]) => names.filter((name) => name.endsWith(".rpm"));

  it("expects eleven installers and no rpm for a beta, thirteen with both rpms for a stable release", () => {
    expect(expectedInstallerNames(beta)).toHaveLength(11);
    expect(rpms(expectedInstallerNames(beta))).toEqual([]);
    expect(expectedInstallerNames("0.2.0")).toHaveLength(13);
    expect(rpms(expectedInstallerNames("0.2.0"))).toEqual(["Waylode-0.2.0-1.aarch64.rpm", "Waylode-0.2.0-1.x86_64.rpm"]);
    // Only the rpms differ: every other installer is the same set by name.
    const stableWithoutRpm = expectedInstallerNames("0.2.0").filter((name) => !name.endsWith(".rpm"));
    expect(expectedInstallerNames(beta)).toEqual(stableWithoutRpm.map((name) => name.replace("0.2.0", beta)).sort());
  });

  it("accepts a beta's Linux deb and AppImage alone, and refuses an rpm the bundler should not have made", () => {
    const linux = [`/b/deb/Waylode_${beta}_arm64.deb`, `/b/appimage/Waylode_${beta}_aarch64.AppImage`];
    expect(inspectBundles({ platform: "ubuntu-22.04-arm", version: beta, paths: linux }).ok).toBe(true);
    const withRpm = inspectBundles({ platform: "ubuntu-22.04-arm", version: beta, paths: [...linux, `/b/rpm/Waylode-${beta}-1.aarch64.rpm`] });
    expect(withRpm.ok).toBe(false);
    expect(withRpm.violations).toEqual([`unexpected: Waylode-${beta}-1.aarch64.rpm`]);
  });

  it("verifies a complete beta draft without rpms, and still requires both rpms of a stable one", () => {
    // Built from the stable set minus its rpms (and their .rpm.asc GPG signatures),
    // not from the manifest under test, so a manifest that still wanted rpms for a beta fails here.
    // A beta's MSI is never offered as an update, so it has no .msi.sig either.
    const betaDraft = expectedAssetNames("0.2.0")
      .filter((name) => !name.endsWith(".rpm") && !name.endsWith(".rpm.asc") && !name.endsWith(".msi.sig"))
      .map((name) => name.replace("0.2.0", beta));
    expect(betaDraft).toHaveLength(44); // 11 installers (+macOS .pkg) + 2 headless Linux bundles + 5 headless CLI archives + 5 headless suite archives + 8 updater sigs + 4 Linux GPG .asc + update-meta + 4 supplements + 4 Sigstore bundles
    expect(inspectReleaseAssets({ tag: `v${beta}`, json: payload(beta, betaDraft) })).toMatchObject({ ok: true, violations: [] });
    const stable = expectedAssetNames("0.2.0").filter((name) => !name.endsWith(".rpm"));
    const result = inspectReleaseAssets({ tag: "v0.2.0", json: payload("0.2.0", stable) });
    expect(result.ok).toBe(false);
    expect(result.violations.sort()).toEqual(["missing: Waylode-0.2.0-1.aarch64.rpm", "missing: Waylode-0.2.0-1.x86_64.rpm"]);
  });

  it("bundles a beta's Linux legs as deb and AppImage only, and leaves every other leg and every stable release to the config's targets", () => {
    for (const platform of ["ubuntu-22.04", "ubuntu-22.04-arm"]) {
      expect(bundleArgs(platform, beta)).toEqual(["--bundles", "deb,appimage"]);
      expect(bundleArgs(platform, "0.2.0")).toEqual([]);
      // The formats selected are exactly the ones the manifest expects.
      const formats = PLATFORM_INSTALLERS[platform](beta).map((name) => name.slice(name.lastIndexOf(".") + 1).toLowerCase()).sort();
      expect(formats).toEqual(bundleArgs(platform, beta)[1].split(",").sort());
    }
    for (const platform of ["macos-latest", "windows-latest", "windows-11-arm"]) {
      expect(bundleArgs(platform, beta)).toEqual([]);
    }
    expect(() => bundleArgs("solaris", beta)).toThrow(/unknown release platform/);
  });

  it("opens the same seven installers for a beta and says no rpm was expected", () => {
    expect(bundleSpecs(beta).map((spec) => spec.asset.replace(beta, "1.2.3")).sort())
      .toEqual(bundleSpecs("1.2.3").map((spec) => spec.asset).sort());
    const result = inspectBundleContents({ version: beta, binaries: BINS, files: {} });
    expect(result.coverage).toBe("opened 0 of 11 installers; AppImage, dmg and pkg are not opened");
  });

  it("prints a runner's bundle args at tauri.conf.json's version from the CLI", async () => {
    const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8")) as { version: string };
    for (const platform of ["ubuntu-22.04-arm", "windows-11-arm"]) {
      const printed = await execFileAsync(process.execPath, [scriptPath, "--bundle-args", platform]);
      expect(printed.stdout).toBe(`${bundleArgs(platform, config.version).join(" ")}\n`);
    }
    await expect(execFileAsync(process.execPath, [scriptPath, "--bundle-args", "solaris"])).rejects.toMatchObject({ code: 2 });
    await expect(execFileAsync(process.execPath, [scriptPath, "--bundle-args", "ubuntu-22.04", "--tag", "v1.0.0"]))
      .rejects.toMatchObject({ code: 2 });
  });
});

describe("local bundle names", () => {
  const linuxArm = [
    "/w/src-tauri/target/release/bundle/deb/Waylode_1.5.0_arm64.deb",
    "/w/src-tauri/target/release/bundle/rpm/Waylode-1.5.0-1.aarch64.rpm",
    "/w/src-tauri/target/release/bundle/appimage/Waylode_1.5.0_aarch64.AppImage",
  ];
  const windowsArm = [
    "D:\\a\\Waylode\\src-tauri\\target\\release\\bundle\\msi\\Waylode_1.5.0_arm64_en-US.msi",
    "D:\\a\\Waylode\\src-tauri\\target\\release\\bundle\\nsis\\Waylode_1.5.0_arm64-setup.exe",
  ];

  it("accepts each ARM runner's bundler output, Windows separators included", () => {
    expect(inspectBundles({ platform: "ubuntu-22.04-arm", version: "1.5.0", paths: linuxArm }).ok).toBe(true);
    expect(inspectBundles({ platform: "windows-11-arm", version: "1.5.0", paths: windowsArm }).ok).toBe(true);
  });

  it("rejects an x64 installer produced on an ARM runner, and a missing format", () => {
    const result = inspectBundles({
      platform: "ubuntu-22.04-arm",
      version: "1.5.0",
      paths: [linuxArm[0], linuxArm[1], "/w/bundle/appimage/Waylode_1.5.0_amd64.AppImage"],
    });
    expect(result.ok).toBe(false);
    expect(result.violations).toEqual([
      "missing: Waylode_1.5.0_aarch64.AppImage",
      "unexpected: Waylode_1.5.0_amd64.AppImage",
    ]);
  });

  it("accepts a beta Linux ARM build with .deb and .AppImage only, and rejects .rpm", () => {
    const beta = "0.2.0-beta.1";
    expect(expectedInstallerNames(beta)).toHaveLength(11);
    expect(expectedInstallerNames(beta).some((name) => name.endsWith(".rpm"))).toBe(false);
    expect(expectedInstallerNames("0.2.0")).toHaveLength(13);
    const betaLinuxArm = [
      `/w/bundle/deb/Waylode_${beta}_arm64.deb`,
      `/w/bundle/appimage/Waylode_${beta}_aarch64.AppImage`,
    ];
    expect(inspectBundles({ platform: "ubuntu-22.04-arm", version: beta, paths: betaLinuxArm }).ok).toBe(true);
    const withRpm = [
      ...betaLinuxArm,
      `/w/bundle/rpm/Waylode-${beta}-1.aarch64.rpm`,
    ];
    const unexpectedRpm = inspectBundles({ platform: "ubuntu-22.04-arm", version: beta, paths: withRpm });
    expect(unexpectedRpm.ok).toBe(false);
    expect(unexpectedRpm.violations).toContain(`unexpected: Waylode-${beta}-1.aarch64.rpm`);
  });

  it("refuses what it cannot judge rather than passing it", () => {
    expect(() => inspectBundles({ platform: "macos-latest", version: "1.5.0", paths: ["/x/Waylode.app.tar.gz"] })).toThrow(/rewritten at upload/);
    expect(() => inspectBundles({ platform: "solaris", version: "1.5.0", paths: linuxArm })).toThrow(/unknown release platform/);
    expect(() => inspectBundles({ platform: "windows-11-arm", version: "1.5.0", paths: [] })).toThrow(/non-empty array/);
  });

  it("checks against tauri.conf.json's version from the CLI", async () => {
    const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8")) as { version: string };
    const paths = PLATFORM_INSTALLERS["windows-11-arm"](config.version).map((name) => `C:\\b\\${name}`);
    const ok = await execFileAsync(process.execPath, [scriptPath, "--bundles", JSON.stringify(paths), "--platform", "windows-11-arm"]);
    expect(ok.stdout).toContain("OK: windows-11-arm bundled exactly");
    await expect(execFileAsync(process.execPath, [scriptPath, "--bundles", JSON.stringify(paths.slice(1)), "--platform", "windows-11-arm"]))
      .rejects.toMatchObject({ code: 1 });
    await expect(execFileAsync(process.execPath, [scriptPath, "--bundles", "[]", "--platform", "macos-latest", "--tag", "v1.0.0"]))
      .rejects.toMatchObject({ code: 2 });
  });
});

describe("declared binaries", () => {
  it("reads every [[bin]] name wherever its key sits, and ignores comments and other tables", () => {
    const toml = [
      "[package]",
      'name = "not-a-bin"',
      "[[bin]]",
      'path = "src/main.rs"   # the key order is the author\'s',
      'name = "alpha"',
      "# [[bin]]",
      '# name = "commented-out"',
      "[[bin]]  # trailing comment",
      'name = "beta-two" # and here',
      "required-features = []",
      "[[test]]",
      'name = "a-test-not-a-bin"',
      "[[bin]]",
      'name="gamma"',
      "[dependencies]",
      'name = "dep"',
    ].join("\r\n");
    expect(declaredBinaryNames(toml)).toEqual(["alpha", "beta-two", "gamma"]);
  });

  it("reads TOML literal strings, quoted keys and a spaced header", () => {
    expect(declaredBinaryNames("[[bin]]\nname = 'alpha'\n[[ bin ]]\n\"name\" = \"beta\"\n[[\"bin\"]]\nname = 'gamma' # c\n")).toEqual(["alpha", "beta", "gamma"]);
  });

  it.each([
    ["a [[bin]] without a name", "[[bin]]\npath = \"a.rs\"\n[[bin]]\nname = \"b\"\n"],
    ["a name that is not a plain string", "[[bin]]\nname = 5\n"],
    ["two names in one table", "[[bin]]\nname = \"a\"\nname = \"b\"\n"],
    ["an inline bin array", 'bin = [{ name = "alpha", path = "a.rs" }]\n'],
    ["a dotted bin table", '[bin.alpha]\nname = "alpha"\n'],
    ["a manifest with no [[bin]] at all", '[package]\nname = "x"\n'],
    ["an empty manifest", ""],
  ])("refuses %s rather than returning a shorter list", (_label, toml) => {
    expect(() => declaredBinaryNames(toml)).toThrow(/Cargo\.toml/);
  });

  it("does not mistake a dependency named bin for a binary table", () => {
    expect(declaredBinaryNames('[dependencies]\nbin = "1"\n[[bin]]\nname = "alpha"\n')).toEqual(["alpha"]);
  });

  it("finds the seven executables this crate builds, so an eighth would be required automatically", () => {
    const cargo = readFileSync(new URL("../src-tauri/Cargo.toml", import.meta.url), "utf8");
    expect(declaredBinaryNames(cargo).sort()).toEqual(["waylode", "waylode-hook", "waylode-mcp", "waylode-ptyd", "waylode-rustc", "wayloded", "wl"]);
  });
});

describe("headless suite archives", () => {
  it("pins all 16 suite binaries and 6 cross-platform suite archive targets", () => {
    expect(SUITE_BINARIES).toEqual([
      "wl",
      "wayloded",
      "waylode-mcp",
      "waylode-hook",
      "waylode-ptyd",
      "waylode-rustc",
      "devcouncil",
      "devmap",
      "dcstore",
      "dcverify",
      "dcgrep",
      "dcredact",
      "dc-compat",
      "manvi",
      "manvi-desktop",
      "anthropic-account",
    ]);
    expect(Object.keys(PLATFORM_SUITE_ARCHIVES).sort()).toEqual([
      "aarch64-apple-darwin",
      "aarch64-pc-windows-msvc",
      "aarch64-unknown-linux-musl",
      "x86_64-pc-windows-msvc",
      "x86_64-unknown-linux-musl",
    ]);
    const suiteArchives = expectedSuiteArchiveNames("1.2.3");
    expect(suiteArchives).toEqual([
      "waylode-suite-1.2.3-aarch64-apple-darwin.tar.gz",
      "waylode-suite-1.2.3-aarch64-pc-windows-msvc.zip",
      "waylode-suite-1.2.3-aarch64-unknown-linux-musl.tar.gz",
      "waylode-suite-1.2.3-x86_64-pc-windows-msvc.zip",
      "waylode-suite-1.2.3-x86_64-unknown-linux-musl.tar.gz",
    ]);
    for (const archive of suiteArchives) {
      expect(expectedUploadNames("1.2.3")).toContain(archive);
      expect(expectedAssetNames("1.2.3")).toContain(archive);
    }
  });

  it("enforces alignment across DEFAULT_OCI_IMAGE, headless-release.yml, release.yml, bootstrap.sh, cloud-init.yaml, Containerfile.headless, and sidecar-pins.json", () => {
    const result = inspectHeadlessProvisioningContract();
    expect(result.violations).toEqual([]);
    expect(result.ok).toBe(true);

    // Simulated drift in any contract file must be caught and reported.
    const repoRoot = fileURLToPath(new URL("..", import.meta.url));
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-headless-contract-"));
    try {
      const files = [
        "src-tauri/src/runner/cloud.rs",
        "src-tauri/src/runner/provision.rs",
        ".github/workflows/headless-release.yml",
        ".github/workflows/headless-pr.yml",
        ".github/workflows/release.yml",
        "scripts/cloud/bootstrap.sh",
        "scripts/cloud/cloud-init.yaml",
        "Containerfile.headless",
        "sidecar-pins.json",
        "package.json",
      ];
      for (const rel of files) {
        const dest = path.join(dir, rel);
        mkdirSync(path.dirname(dest), { recursive: true });
        writeFileSync(dest, readFileSync(path.join(repoRoot, rel), "utf8"), "utf8");
      }
      expect(inspectHeadlessProvisioningContract(dir).ok).toBe(true);

      // A tree that moved on without the bootstrap's default release.
      const pkg = path.join(dir, "package.json");
      const kept = readFileSync(pkg, "utf8");
      writeFileSync(pkg, JSON.stringify({ version: "9.9.9" }), "utf8");
      expect(inspectHeadlessProvisioningContract(dir).violations).toEqual([
        "scripts/cloud/bootstrap.sh default WAYLODE_VERSION is not v9.9.9, the version in package.json",
      ]);
      writeFileSync(pkg, kept, "utf8");

      // Reintroduce is_default_branch gating, write permission on the PR workflow, and the stale
      // Containerfile.headless default, omit the smoke check, and drop the containment packages.
      writeFileSync(
        path.join(dir, ".github/workflows/headless-release.yml"),
        readFileSync(path.join(dir, ".github/workflows/headless-release.yml"), "utf8")
          .replace(
            "type=raw,value=latest,enable=${{ startsWith(github.ref, 'refs/tags/v') && !contains(github.ref_name, '-') }}",
            "type=raw,value=latest,enable={{is_default_branch}}",
          )
          .replace("wl doctor --json", "wl --version")
          .replace("run: node scripts/release-state.mjs ready", "run: 'true'")
          .concat("  suite:\n    permissions:\n      contents: write\n    env:\n      ASSET: waylode-suite-1.2.3.tar.gz\n"),
        "utf8",
      );
      writeFileSync(
        path.join(dir, ".github/workflows/headless-pr.yml"),
        readFileSync(path.join(dir, ".github/workflows/headless-pr.yml"), "utf8").replace(
          "contents: read",
          "contents: read\n  packages: write",
        ),
        "utf8",
      );
      writeFileSync(
        path.join(dir, "Containerfile.headless"),
        `${readFileSync(path.join(dir, "Containerfile.headless"), "utf8")
          .replace(/\bbubblewrap\b/g, "")
          .replace(/\bpasst\b/g, "")}\nARG DEVMAP_VERSION=v0.3.2\n`,
        "utf8",
      );
      writeFileSync(
        path.join(dir, "scripts/cloud/cloud-init.yaml"),
        readFileSync(path.join(dir, "scripts/cloud/cloud-init.yaml"), "utf8").replace("  - bubblewrap\n", ""),
        "utf8",
      );
      const drifted = inspectHeadlessProvisioningContract(dir);
      expect(drifted.ok).toBe(false);
      expect(drifted.violations.some((v) => v.includes("{{is_default_branch}}"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("headless-release.yml must not build the waylode-suite archives"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("headless-release.yml must not write a GitHub release"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("headless-release.yml must require green CI"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("headless-pr.yml must not grant any write permissions"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("DEVMAP_VERSION=v0.3.2"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("Containerfile.headless runtime stage must install bubblewrap and passt"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("scripts/cloud/cloud-init.yaml must declare bubblewrap in packages:"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("bubblewrap and passt"))).toBe(true);
      expect(drifted.violations.some((v) => v.includes("wl doctor --json"))).toBe(true);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

/** Builders for the installer layouts the bundle check opens. */
const VERSION = "1.2.3";
const BINS = ["waylode", "waylode-hook", "waylode-mcp", "waylode-ptyd", "waylode-rustc", "wayloded", "wl"];
const ARM64 = 0x0100000c;
const X86_64 = 0x01000007;

/** A fat header whose slices each hold 8 bytes, laid out after the header. */
function fat(cpus: number[]): Buffer {
  const headerEnd = 8 + cpus.length * 20;
  const head = Buffer.alloc(headerEnd + cpus.length * 8);
  head.writeUInt32BE(0xcafebabe, 0);
  head.writeUInt32BE(cpus.length, 4);
  cpus.forEach((cpu, index) => {
    head.writeUInt32BE(cpu, 8 + index * 20);
    head.writeUInt32BE(headerEnd + index * 8, 8 + index * 20 + 8);
    head.writeUInt32BE(8, 8 + index * 20 + 12);
  });
  return head;
}
const universal = () => fat([ARM64, X86_64]);
/** A thin 64-bit Mach-O program, as the macOS release ships them for arm64. */
function thin(cpu = ARM64, filetype = 2): Buffer {
  const out = Buffer.alloc(32);
  out.writeUInt32LE(0xfeedfacf, 0);
  out.writeUInt32LE(cpu, 4);
  out.writeUInt32LE(filetype, 12);
  return out;
}
function elf(machine: number): Buffer {
  const out = Buffer.alloc(64);
  out.writeUInt32BE(0x7f454c46, 0);
  out[4] = 2;
  out[5] = 1;
  out.writeUInt16LE(machine, 18);
  return out;
}
function pe(machine: number): Buffer {
  const out = Buffer.alloc(0x100);
  out.write("MZ", 0, "latin1");
  out.writeUInt32LE(0x80, 0x3c);
  out.write("PE\0\0", 0x80, "latin1");
  out.writeUInt16LE(machine, 0x84);
  return out;
}

function octal(value: number, width: number): string {
  return `${value.toString(8).padStart(width - 1, "0")}\0`;
}
function tarHeader(name: string, size: number, type = "0", mode = 0o755): Buffer {
  const header = Buffer.alloc(512);
  header.write(name, 0, 100, "utf8");
  header.write(octal(mode, 8), 100, "latin1");
  header.write(octal(0, 8), 108, "latin1");
  header.write(octal(0, 8), 116, "latin1");
  header.write(octal(size, 12), 124, "latin1");
  header.write(octal(0, 12), 136, "latin1");
  header.write("        ", 148, "latin1");
  header.write(type, 156, "latin1");
  header.write("ustar\0" + "00", 257, "latin1");
  let sum = 0;
  for (const byte of header) sum += byte;
  header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, "latin1");
  return header;
}
const padded = (data: Buffer) => Buffer.concat([data, Buffer.alloc((512 - (data.length % 512)) % 512)]);
function tarEntry(name: string, data: Buffer, opts: { type?: string; mode?: number; declaredSize?: number } = {}): Buffer {
  const size = opts.declaredSize ?? data.length;
  return Buffer.concat([tarHeader(name, size, opts.type ?? "0", opts.mode ?? 0o755), padded(data)]);
}
function paxRecord(key: string, value: string): string {
  const body = ` ${key}=${value}\n`;
  let length = body.length + 1;
  while (String(length).length + body.length !== length) length = String(length).length + body.length;
  return `${length}${body}`;
}
function paxEntry(records: Record<string, string>, realName: string, data: Buffer, mode = 0o755): Buffer {
  const text = Buffer.from(Object.entries(records).map(([key, value]) => paxRecord(key, value)).join(""));
  return Buffer.concat([tarEntry("PaxHeader/x", text, { type: "x", mode: 0o644 }), tarEntry(realName, data, { mode })]);
}
const tarball = (...entries: Buffer[]) => Buffer.concat([...entries, Buffer.alloc(1024)]);

function arMember(name: string, data: Buffer): Buffer {
  const header = Buffer.from(`${name.padEnd(16)}${"0".padEnd(12)}${"0".padEnd(6)}${"0".padEnd(6)}${"100644".padEnd(8)}${String(data.length).padEnd(10)}\`\n`, "latin1");
  return Buffer.concat([header, data, data.length % 2 ? Buffer.from("\n") : Buffer.alloc(0)]);
}
const infoPlist = (
  version = VERSION,
  identifier = "dev.vbcr.waylode",
  bundleVersion = version,
) =>
  Buffer.from(
    `<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict>\n  <key>CFBundleShortVersionString</key>\n  <string>${version}</string>\n  <key>CFBundleVersion</key>\n  <string>${bundleVersion}</string>\n  <key>CFBundleIdentifier</key>\n  <string>${identifier}</string>\n</dict></plist>\n`,
  );
const debControl = (version = VERSION, arch = "amd64", pkg = "waylode") =>
  gzipSync(tarball(tarEntry("./control", Buffer.from(`Package: ${pkg}\nVersion: ${version}\nArchitecture: ${arch}\n`), { mode: 0o644 })));
const debOf = (dataName: string, data: Buffer, control: Buffer = debControl()) =>
  Buffer.concat([Buffer.from("!<arch>\n"), arMember("debian-binary", Buffer.from("2.0\n")), arMember("control.tar.gz", control), arMember(dataName, data)]);

type Extracted = Record<string, Buffer | { symlink: string } | { hardlink: string }>;

/** A scratch dir holding all seven bundled installers, with per-asset overrides. */
async function bundles(overrides: Record<string, Buffer | Extracted> = {}, bins = BINS) {
  const dir = await mkdtemp(path.join(tmpdir(), "waylode-bundles-"));
  tempDirs.push(dir);
  const files: Record<string, string> = {};
  const windows = new Map<string, Extracted>();
  for (const spec of bundleSpecs(VERSION)) {
    const target = path.join(dir, spec.asset);
    files[spec.asset] = target;
    const override = overrides[spec.asset];
    if (spec.format === "app-tar") {
      const body = override instanceof Buffer ? override
        : gzipSync(tarball(
          tarEntry("./Waylode.app/Contents/Info.plist", infoPlist(), { mode: 0o644 }),
          ...bins.map((bin) => tarEntry(`./Waylode.app/Contents/MacOS/${bin}`, thin())),
        ));
      writeFileSync(target, body);
    } else if (spec.format === "deb") {
      const machine = spec.arch === "arm64" ? 0xb7 : 0x3e;
      const debArch = spec.arch === "arm64" ? "arm64" : "amd64";
      const body = override instanceof Buffer ? override
        : debOf(
          "data.tar.gz",
          gzipSync(tarball(...bins.map((bin) => tarEntry(`./usr/bin/${bin}`, elf(machine))))),
          debControl(VERSION, debArch),
        );
      writeFileSync(target, body);
    } else {
      writeFileSync(target, "installer");
      const machine = spec.arch === "arm64" ? 0xaa64 : 0x8664;
      const id = (bin: string) => (spec.format === "msi" ? (bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`) : `${bin}.exe`);
      const layout = override === undefined || Buffer.isBuffer(override) ? undefined : override;
      windows.set(target, layout ?? Object.fromEntries(bins.map((bin) => [id(bin), pe(machine)])));
    }
  }
  const extract = (archive: string, outDir: string) => {
    const layout = windows.get(archive);
    if (!layout) throw new Error(`unexpected archive ${archive}`);
    for (const [name, content] of Object.entries(layout)) {
      const dest = path.join(outDir, name);
      mkdirSync(path.dirname(dest), { recursive: true });
      if (Buffer.isBuffer(content)) writeFileSync(dest, content);
      else if ("symlink" in content) symlinkSync(content.symlink, dest);
      else linkSync(path.join(outDir, content.hardlink), dest);
    }
  };
  return { files, extract, dir };
}
const check = (made: Awaited<ReturnType<typeof bundles>>, binaries = BINS, extra: Record<string, unknown> = {}) =>
  inspectBundleContents({ version: VERSION, binaries, files: made.files, extract: made.extract, ...extra });
const MAC = `Waylode_${VERSION}_aarch64.app.tar.gz`;
const DEB = `Waylode_${VERSION}_amd64.deb`;
const DEB_ARM = `Waylode_${VERSION}_arm64.deb`;
const MSI = `Waylode_${VERSION}_x64_en-US.msi`;
const MSI_ARM = `Waylode_${VERSION}_arm64_en-US.msi`;
const NSIS = `Waylode_${VERSION}_x64-setup.exe`;
const NSIS_ARM = `Waylode_${VERSION}_arm64-setup.exe`;
const macTar = (...entries: Buffer[]) => gzipSync(tarball(...entries));
const macBin = (bin: string, data = thin(), opts = {}) => tarEntry(`Waylode.app/Contents/MacOS/${bin}`, data, opts);
const macPlist = (version = VERSION, identifier = "dev.vbcr.waylode", bundleVersion = version) =>
  tarEntry("Waylode.app/Contents/Info.plist", infoPlist(version, identifier, bundleVersion), { mode: 0o644 });
const allMacBins = (skip = "") => [
  macPlist(),
  ...BINS.filter((bin) => bin !== skip).map((bin) => macBin(bin)),
];

describe("7z listing", () => {
  const listing = (...entries: string[]) => `\nListing archive: x\n\n--\nPath = /a/x.msi\nType = Compound\n----------\n${entries.join("\n\n")}\n`;
  it("accepts entries inside the output directory within the size bound", () => {
    expect(() => checkSevenZipListing(listing("Path = waylode.exe\nSize = 10", "Path = $PLUGINSDIR\\System.dll\nSize = 5", "Path = dir\nFolder = +", "Path = [NSIS].nsi\nSize = \nPacked Size = "), 100, "msi")).not.toThrow();
  });
  it.each([
    ["an absolute path", "Path = /etc/passwd\nSize = 1", /leaves the output directory/],
    ["a drive-letter path", "Path = C:\\Windows\\x.dll\nSize = 1", /leaves the output directory/],
    ["a parent segment", "Path = a\\..\\..\\x\nSize = 1", /leaves the output directory/],
    ["a size that is not a number", "Path = a\nSize = lots", /not a number/],
    ["declared sizes over the bound", "Path = a\nSize = 101", /more than 100 bytes/],
  ])("refuses %s before anything is extracted", (_label, entry, expected) => {
    expect(() => checkSevenZipListing(listing(entry), 100, "msi")).toThrow(expected);
  });
  it("refuses a listing with no entries", () => {
    expect(() => checkSevenZipListing("Listing archive: x\n", 100, "msi")).toThrow(/no entries/);
    expect(() => checkSevenZipListing(listing(), 100, "msi")).toThrow(/no entries/);
  });
  it("refuses an extraction that left a link pointing outside its directory", async () => {
    const outside = await bundles();
    const link = inspectBundleContents({
      version: VERSION, binaries: BINS, files: outside.files,
      extract: (archive, outDir) => { outside.extract(archive, outDir); symlinkSync("/etc", path.join(outDir, "escape")); },
    });
    expect(link.invalid).toBe(true);
    expect(link.violations.some((violation) => violation.includes("outside its directory"))).toBe(true);
  });

  describe("links and archive type, as 7z prints them", () => {
    // Field names and values as printed by 7-Zip 23.01 for a tar holding a
    // symlink and a hardlink, and for the real v1.3.1 installers.
    const entry = (extra: string) => `Path = x\nFolder = -\nSize = 5\n${extra}\nCharacteristics = 0`;
    it.each([
      ["a symlink", "Mode = lrwxrwxrwx\nSymbolic Link = real.txt\nHard Link = "],
      ["a symlink known only by its mode", "Mode = lrwxrwxrwx\nSymbolic Link = \nHard Link = "],
      ["a hardlink", "Mode = -rw-r--r--\nSymbolic Link = \nHard Link = real.txt"],
    ])("refuses %s before anything is extracted", (_label, fields) => {
      expect(() => checkSevenZipListing(listing(entry(fields)), 100, "msi")).toThrow(/holds a link/);
      expect(() => checkSevenZipListing(listing(entry(fields)).replace("Compound", "Nsis"), 100, "nsis")).toThrow(/holds a link/);
    });
    it("accepts regular entries whose link fields are empty", () => {
      expect(() => checkSevenZipListing(listing(entry("Mode = -rw-r--r--\nSymbolic Link = \nHard Link = ")), 100, "msi")).not.toThrow();
    });

    const header = (...types: string[]) => `\nListing archive: x\n\n--\nPath = /a/x\n${types.map((type) => `Type = ${type}`).join("\n----\nPath = app.cab\n")}\n----------\nPath = a\nSize = 1\n`;
    it.each([
      ["msi", ["Compound"]], ["msi", ["Compound", "Cab"]], ["nsis", ["Nsis"]],
    ] as const)("accepts a %s installer 7z opens as %j", (format, types) => {
      expect(() => checkSevenZipListing(header(...types), 100, format)).not.toThrow();
    });
    it.each([
      ["a tar renamed .msi", "msi", ["tar"]],
      ["a zip renamed .exe", "nsis", ["zip"]],
      ["an NSIS installer in an MSI slot", "msi", ["Nsis"]],
      ["an MSI in an NSIS slot", "nsis", ["Compound", "Cab"]],
      ["a Compound file that holds a tar", "msi", ["Compound", "tar"]],
    ] as const)("refuses %s", (_label, format, types) => {
      expect(() => checkSevenZipListing(header(...types), 100, format)).toThrow(/opens this (?:msi|nsis) installer as/);
    });
    it("refuses a header with no Type at all", () => {
      expect(() => checkSevenZipListing("\nListing archive: x\n\n--\nPath = /a/x\n----------\nPath = a\nSize = 1\n", 100, "msi")).toThrow(/as nothing/);
    });

    it.skipIf(process.platform === "win32")("never runs the extraction when the real listing step refuses (stub 7z on PATH)", () => {
      const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-stub-7z-"));
      tempDirs.push(dir);
      const mark = path.join(dir, "extracted");
      writeFileSync(path.join(dir, "7z"), `#!/bin/bash\nif [ "$1" = "l" ]; then cat "$FAKE_7Z_LISTING"; exit 0; fi\ntouch "${mark}"\n`, { mode: 0o755 });
      const previous = { path: process.env.PATH, listing: process.env.FAKE_7Z_LISTING };
      process.env.PATH = `${dir}${path.delimiter}${process.env.PATH ?? ""}`;
      try {
        for (const [format, body, expected] of [
          ["msi", header("Compound").replace("Path = a", entry("Mode = lrwxrwxrwx\nSymbolic Link = t\nHard Link = ")), /holds a link/],
          ["msi", header("tar"), /opens this msi installer as tar/],
          ["nsis", header("Compound"), /opens this nsis installer as Compound/],
        ] as const) {
          writeFileSync(path.join(dir, "listing.txt"), body);
          process.env.FAKE_7Z_LISTING = path.join(dir, "listing.txt");
          expect(() => extractWithSevenZip(path.join(dir, "a.bin"), path.join(dir, "out"), { format })).toThrow(expected);
        }
        expect(existsSync(mark)).toBe(false);
        writeFileSync(path.join(dir, "listing.txt"), header("Nsis"));
        extractWithSevenZip(path.join(dir, "a.bin"), path.join(dir, "out"), { format: "nsis" });
        expect(existsSync(mark)).toBe(true);
      } finally {
        process.env.PATH = previous.path;
        if (previous.listing === undefined) delete process.env.FAKE_7Z_LISTING;
        else process.env.FAKE_7Z_LISTING = previous.listing;
      }
    });

    it("drops credential variables and keeps the rest", () => {
      expect(credentialFreeEnv({ PATH: "/bin", GH_TOKEN: "t", GITHUB_TOKEN: "t", ACTIONS_ID_TOKEN_REQUEST_TOKEN: "t", NPM_PASSWORD: "p", AWS_SECRET_ACCESS_KEY: "s", HOME: "/h" }))
        .toEqual({ PATH: "/bin", HOME: "/h" });
    });

    it.skipIf(process.platform === "win32")("never hands 7-Zip the job's GitHub token (stub 7z on PATH)", () => {
      const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-stub-7z-env-"));
      tempDirs.push(dir);
      const seen = path.join(dir, "env.txt");
      writeFileSync(path.join(dir, "7z"), `#!/bin/bash\nenv >> "${seen}"\nif [ "$1" = "l" ]; then cat "$FAKE_7Z_LISTING"; fi\nexit 0\n`, { mode: 0o755 });
      writeFileSync(path.join(dir, "listing.txt"), header("Nsis"));
      const previous = { path: process.env.PATH, listing: process.env.FAKE_7Z_LISTING, token: process.env.GH_TOKEN };
      process.env.PATH = `${dir}${path.delimiter}${process.env.PATH ?? ""}`;
      process.env.FAKE_7Z_LISTING = path.join(dir, "listing.txt");
      process.env.GH_TOKEN = "ghs_must_not_reach_7z";
      try {
        extractWithSevenZip(path.join(dir, "a.bin"), path.join(dir, "out"), { format: "nsis" });
        const env = readFileSync(seen, "utf8");
        expect(env).toContain("FAKE_7Z_LISTING=");
        expect(env).not.toContain("ghs_must_not_reach_7z");
      } finally {
        process.env.PATH = previous.path;
        for (const [name, value] of [["FAKE_7Z_LISTING", previous.listing], ["GH_TOKEN", previous.token]] as const) {
          if (value === undefined) delete process.env[name];
          else process.env[name] = value;
        }
      }
    });
  });
});

describe("one time budget for the bundle check", () => {
  it("hands each call min(its cap, the time left) and refuses once nothing is left, on an injected clock", () => {
    let now = 5_000;
    const budget = createBudget({ totalMs: 1_000, now: () => now });
    expect(budget.callTimeout(120_000)).toBe(1_000);
    now += 400;
    expect(budget.callTimeout(120_000)).toBe(600);
    expect(budget.callTimeout(100)).toBe(100);
    now += 600;
    expect(() => budget.callTimeout(1)).toThrow(BudgetExhausted);
    now += 10_000;
    expect(() => budget.callTimeout(1)).toThrow(BudgetExhausted);
  });

  it("stops inspecting, by name and as unreadable, when the 7z calls use the budget up", async () => {
    const made = await bundles();
    let now = 0;
    const granted: number[] = [];
    const result = inspectBundleContents({
      version: VERSION, binaries: BINS, files: made.files,
      budget: createBudget({ totalMs: 500, now: () => now }),
      extract: (archive, outDir, options) => {
        granted.push(options.budget?.callTimeout(120_000) ?? -1);
        now += 300;
        made.extract(archive, outDir);
      },
    });
    // The two tar bundles and the first deb need no 7z; NSIS and MSI x64 take
    // 300 ms each of the 500, so the third Windows installer finds nothing left.
    expect(granted).toEqual([500, 200]);
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(true);
    expect(result.opened).toHaveLength(5);
    expect(result.violations).toEqual(["bundle check budget exhausted after 5 of 7 bundles"]);
  });

  it("calls a 7z killed by a budget-clamped timeout the budget running out, not an unreadable installer", async () => {
    const made = await bundles();
    const result = inspectBundleContents({
      version: VERSION, binaries: BINS, files: made.files,
      extract: () => { throw new BudgetExhausted(); },
    });
    expect(result.violations).toEqual(["bundle check budget exhausted after 3 of 7 bundles"]);
  });
});

describe("bundle contents", () => {
  it("opens exactly the seven bundled installers, derived from the release matrix", () => {
    const specs = bundleSpecs(VERSION);
    expect(specs.map((spec) => spec.asset).sort()).toEqual([MAC, DEB, DEB_ARM, MSI, MSI_ARM, NSIS, NSIS_ARM].sort());
    for (const spec of specs) expect(expectedInstallerNames(VERSION)).toContain(spec.asset);
    expect(specs.filter((spec) => spec.arch === "arm64").map((spec) => spec.asset).sort()).toEqual([MAC, DEB_ARM, MSI_ARM, NSIS_ARM].sort());
  });

  it("passes when every installer holds every binary, and states what was not opened", async () => {
    const result = check(await bundles());
    expect(result.violations).toEqual([]);
    expect(result.ok).toBe(true);
    expect(result.opened).toHaveLength(7);
    expect(result.coverage).toBe("opened 7 of 13 installers; AppImage, dmg, pkg and rpm are not opened");
  });

  it("names the binary and the installer when one is missing from each format", async () => {
    const made = await bundles({
      [MAC]: macTar(...allMacBins("waylode-hook")),
      [DEB]: debOf("data.tar.gz", gzipSync(tarball(...BINS.filter((bin) => bin !== "waylode-hook").map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e)))))),
      [MSI]: Object.fromEntries(BINS.filter((bin) => bin !== "waylode-hook").map((bin) => [bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`, pe(0x8664)])),
      [NSIS_ARM]: Object.fromEntries(BINS.filter((bin) => bin !== "waylode-hook").map((bin) => [`${bin}.exe`, pe(0xaa64)])),
    });
    const result = check(made);
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(false);
    expect(result.violations).toEqual([
      `${MAC}: missing: waylode-hook`,
      `${DEB}: missing: waylode-hook`,
      `${MSI}: missing: waylode-hook`,
      `${NSIS_ARM}: missing: waylode-hook`,
    ]);
  });

  it("requires a sixth [[bin]] the moment one is declared", async () => {
    const result = check(await bundles(), [...BINS, "waylode-newtool"]);
    expect(result.violations).toHaveLength(7);
    expect(result.violations.every((violation) => violation.endsWith(": missing: waylode-newtool"))).toBe(true);
  });

  it("refuses an installer that was not provided rather than skipping it", async () => {
    const made = await bundles();
    const { [DEB]: _omitted, ...rest } = made.files;
    const result = inspectBundleContents({ version: VERSION, binaries: BINS, files: rest, extract: made.extract });
    expect(result.ok).toBe(false);
    expect(result.violations).toEqual([`missing: ${DEB} was not provided for inspection`]);
    expect(result.opened).toHaveLength(6);
  });

  describe("architecture", () => {
    it("fails an Intel, universal or other program in the macOS archive, which is for Apple silicon alone", async () => {
      for (const wrong of [thin(X86_64), thin(ARM64, 6), thin().subarray(0, 12), universal(), fat([ARM64]), fat([X86_64]), elf(0xb7)]) {
        const result = check(await bundles({ [MAC]: macTar(...allMacBins("wayloded"), macBin("wayloded", wrong)) }));
        expect(result.violations, String(wrong.subarray(0, 16).toString("hex"))).toEqual([`${MAC}: wrong-arch: wayloded`]);
      }
    });

    it("fails an amd64 ELF in the arm64 deb, an arm64 ELF in the amd64 deb, and a non-ELF", async () => {
      const deb = (machine: number, debArch: string, bin = "wayloded") => debOf(
        "data.tar.gz",
        gzipSync(tarball(
          ...BINS.filter((name) => name !== bin).map((name) => tarEntry(`./usr/bin/${name}`, elf(machine === 0x3e ? 0xb7 : 0x3e))),
          tarEntry(`./usr/bin/${bin}`, elf(machine)),
        )),
        debControl(VERSION, debArch),
      );
      const wrongArm = check(await bundles({ [DEB_ARM]: deb(0x3e, "arm64") }));
      expect(wrongArm.violations).toEqual([`${DEB_ARM}: wrong-arch: wayloded`]);
      const wrongX64 = check(await bundles({ [DEB]: deb(0xb7, "amd64") }));
      expect(wrongX64.violations).toEqual([`${DEB}: wrong-arch: wayloded`]);
      const notElf = check(await bundles({ [DEB]: debOf("data.tar.gz", gzipSync(tarball(...BINS.map((name) => tarEntry(`./usr/bin/${name}`, name === "wayloded" ? pe(0x8664) : elf(0x3e)))))) }));
      expect(notElf.violations).toEqual([`${DEB}: wrong-arch: wayloded`]);
    });

    it("fails an x64 PE in an arm64 installer and an arm64 PE in an x64 one, in MSI and NSIS", async () => {
      const layout = (machine: number, msi: boolean, bad: number) => Object.fromEntries(BINS.map((bin) =>
        [msi ? (bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`) : `${bin}.exe`, pe(bin === "wayloded" ? bad : machine)]));
      const result = check(await bundles({
        [MSI_ARM]: layout(0xaa64, true, 0x8664), [NSIS_ARM]: layout(0xaa64, false, 0x8664),
        [MSI]: layout(0x8664, true, 0xaa64), [NSIS]: layout(0x8664, false, 0xaa64),
      }));
      expect(result.violations).toEqual([NSIS, MSI, NSIS_ARM, MSI_ARM].map((asset) => `${asset}: wrong-arch: wayloded`));
    });
  });

  describe("tar entries", () => {
    const only = (entry: Buffer, skip = "waylode-hook") => macTar(...allMacBins(skip), entry);

    it("fails a symlink, a hardlink, an empty file, a non-executable file and a directory named as the binary", async () => {
      const cases: [string, Buffer][] = [
        ["symlink", tarEntry("Waylode.app/Contents/MacOS/waylode-hook", Buffer.alloc(0), { type: "2" })],
        ["hardlink", tarEntry("Waylode.app/Contents/MacOS/waylode-hook", Buffer.alloc(0), { type: "1" })],
        ["empty", macBin("waylode-hook", Buffer.alloc(0))],
        ["not-executable", macBin("waylode-hook", thin(), { mode: 0o644 })],
        ["not-regular", tarEntry("Waylode.app/Contents/MacOS/waylode-hook", Buffer.alloc(0), { type: "5" })],
      ];
      for (const [violation, entry] of cases) {
        expect(check(await bundles({ [MAC]: only(entry) })).violations, violation).toEqual([`${MAC}: ${violation}: waylode-hook`]);
      }
    });

    it("fails a binary listed twice, however the second copy is spelled", async () => {
      const dup = check(await bundles({ [MAC]: macTar(...allMacBins(), tarEntry("./Waylode.app/Contents/MacOS/waylode-hook", thin())) }));
      expect(dup.violations).toEqual([`${MAC}: duplicate: waylode-hook`]);
    });

    it("fails a path that climbs out of the archive", async () => {
      const result = check(await bundles({ [MAC]: macTar(...allMacBins(), tarEntry("Waylode.app/../../evil", thin())) }));
      expect(result.violations).toEqual([`${MAC}: unsafe-path: Waylode.app/../../evil`]);
    });

    it("counts the path an extractor would write: a pax path counts, and a decoy header name does not", async () => {
      const smuggled = paxEntry({ path: "Waylode.app/Contents/MacOS/waylode-hook" }, "decoy", thin());
      expect(check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), smuggled) })).violations).toEqual([]);
      const redirected = paxEntry({ path: "somewhere/else" }, "Waylode.app/Contents/MacOS/waylode-hook", thin());
      expect(check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), redirected) })).violations).toEqual([`${MAC}: missing: waylode-hook`]);
    });

    it("reads a GNU long name", async () => {
      const longName = `Waylode.app/Contents/MacOS/${"x".repeat(120)}`;
      const entry = Buffer.concat([
        tarEntry("././@LongLink", Buffer.from(`Waylode.app/Contents/MacOS/waylode-hook\0`), { type: "L", mode: 0o644 }),
        tarEntry(longName.slice(0, 100), thin()),
      ]);
      expect(check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), entry) })).violations).toEqual([]);
    });

    it("refuses an archive whose sizes lie, whose checksum is wrong, or that never ends", async () => {
      const lying = macTar(...allMacBins("waylode-hook"), tarEntry("Waylode.app/Contents/MacOS/waylode-hook", thin(), { declaredSize: 4_000_000 }));
      const corrupt = Buffer.from(tarball(...allMacBins()));
      corrupt[0] ^= 0xff;
      const unterminated = Buffer.concat(allMacBins());
      for (const body of [lying, gzipSync(corrupt), gzipSync(unterminated)]) {
        const result = check(await bundles({ [MAC]: body }));
        expect(result.invalid).toBe(true);
        expect(result.ok).toBe(false);
        expect(result.violations[0]).toContain(`${MAC}: cannot be opened`);
      }
    });

    it("refuses a size on an entry that carries no data", async () => {
      const entry = tarEntry("Waylode.app/Contents/MacOS/waylode-hook", Buffer.alloc(0), { type: "2", declaredSize: 600 });
      const result = check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), entry) }));
      expect(result.invalid).toBe(true);
    });

    it("bounds what a gzip stream may unpack to", async () => {
      const result = check(await bundles(), BINS, { maxUnpackedBytes: 2048 });
      expect(result.invalid).toBe(true);
      expect(result.violations.some((violation) => violation.startsWith(`${MAC}: cannot be opened`))).toBe(true);
    });
  });

  describe("deb", () => {
    it("fails closed on a data member it cannot decompress", async () => {
      for (const name of ["data.tar.xz", "data.tar.zst"]) {
        const result = check(await bundles({ [DEB]: debOf(name, Buffer.from("not read")) }));
        expect(result.invalid, name).toBe(true);
        expect(result.violations).toEqual([`${DEB}: cannot be opened: deb data member is ${name}; only data.tar.gz can be opened`]);
      }
    });

    it("refuses a deb with no data member, two of them, or no ar magic", async () => {
      const data = gzipSync(tarball(...BINS.map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e)))));
      const none = Buffer.concat([Buffer.from("!<arch>\n"), arMember("debian-binary", Buffer.from("2.0\n"))]);
      const two = Buffer.concat([debOf("data.tar.gz", data), arMember("data.tar.gz", data)]);
      for (const body of [none, two, Buffer.from("not an archive at all")]) {
        expect(check(await bundles({ [DEB]: body })).invalid).toBe(true);
      }
    });

    it("walks ar members past odd-length padding", async () => {
      const data = gzipSync(tarball(...BINS.map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e)))));
      const odd = Buffer.concat([Buffer.from("!<arch>\n"), arMember("debian-binary", Buffer.from("2.0")), arMember("control.tar.gz", debControl()), arMember("data.tar.gz", data)]);
      expect(check(await bundles({ [DEB]: odd })).violations).toEqual([]);
    });

    it("refuses a deb whose control Package, Version, or Architecture disagrees or lacks control", async () => {
      const data = gzipSync(tarball(...BINS.map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e)))));
      const wrongMeta = debOf("data.tar.gz", data, debControl("0.0.1", "arm64", "gitpulse"));
      expect(check(await bundles({ [DEB]: wrongMeta })).violations).toEqual([
        `${DEB}: deb-package: expected waylode, found gitpulse`,
        `${DEB}: deb-version: expected ${VERSION}, found 0.0.1`,
        `${DEB}: deb-arch: expected amd64, found arm64`,
      ]);
      const emptyControl = debOf("data.tar.gz", data, gzipSync(tarball()));
      expect(check(await bundles({ [DEB]: emptyControl })).violations).toEqual([
        `${DEB}: missing: deb control`,
      ]);
    });

    it("refuses an app.tar.gz whose Info.plist version, CFBundleVersion, or bundle identifier disagrees", async () => {
      const wrongPlist = macTar(macPlist("0.0.1", "com.wrong.id", "9.9.9"), ...BINS.map((bin) => macBin(bin)));
      expect(check(await bundles({ [MAC]: wrongPlist })).violations).toEqual([
        `${MAC}: plist-version: expected ${VERSION}, found 0.0.1`,
        `${MAC}: plist-bundle-version: expected ${VERSION}, found 9.9.9`,
        `${MAC}: plist-identifier: expected dev.vbcr.waylode, found com.wrong.id`,
      ]);
      const noPlist = macTar(...BINS.map((bin) => macBin(bin)));
      expect(check(await bundles({ [MAC]: noPlist })).violations).toEqual([
        `${MAC}: missing: Contents/Info.plist`,
      ]);
    });
  });

  describe("windows installers", () => {
    const msiLayout = (change: (layout: Extracted) => void) => {
      const layout: Extracted = Object.fromEntries(BINS.map((bin) => [bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`, pe(0x8664)]));
      change(layout);
      return layout;
    };

    it("fails a symlink, a hardlink, an empty file and a duplicate", async () => {
      const cases: [string, (layout: Extracted) => void][] = [
        ["symlink", (layout) => { layout.Bin_waylode_hook = { symlink: "Path" }; }],
        ["hardlink", (layout) => { delete layout.Bin_waylode_hook; layout.Spare = pe(0x8664); layout.Bin_waylode_hook = { hardlink: "Spare" }; }],
        ["empty", (layout) => { layout.Bin_waylode_hook = Buffer.alloc(0); }],
        ["duplicate", (layout) => { layout.Bin_waylode_hook_1 = pe(0x8664); }],
        ["wrong-arch", (layout) => { layout.Bin_waylode_hook = Buffer.from("MZ not a pe"); }],
      ];
      for (const [violation, change] of cases) {
        const result = check(await bundles({ [MSI]: msiLayout(change) }));
        expect(result.violations, violation).toEqual([`${MSI}: ${violation}: waylode-hook`]);
      }
    });

    it("finds NSIS binaries by their own file names and fails a duplicate there too", async () => {
      const layout = (extra: Extracted = {}): Extracted => ({ ...Object.fromEntries(BINS.map((bin) => [`${bin}.exe`, pe(0x8664)])), ...extra });
      expect(check(await bundles({ [NSIS]: layout() })).violations).toEqual([]);
      expect(check(await bundles({ [NSIS]: layout({ "waylode-mcp_1.exe": pe(0x8664) }) })).violations).toEqual([`${NSIS}: duplicate: waylode-mcp`]);
      const { "waylode-ptyd.exe": _gone, ...without } = layout();
      expect(check(await bundles({ [NSIS]: without })).violations).toEqual([`${NSIS}: missing: waylode-ptyd`]);
    });

    it("exits through a thrown error, never a pass, when 7z is missing", async () => {
      const made = await bundles();
      const missing = Object.assign(new Error("spawn 7z ENOENT"), { code: "ENOENT" });
      const result = inspectBundleContents({ version: VERSION, binaries: BINS, files: made.files, extract: () => { throw missing; } });
      expect(result.ok).toBe(false);
      expect(result.invalid).toBe(true);
      expect(result.violations).toHaveLength(4);
      expect(result.violations[0]).toContain("cannot be opened: spawn 7z ENOENT");
    });
  });

  describe("source maps", () => {
    it("fails .app.tar.gz when a .map file (lowercase, uppercase, symlinked, or pax-renamed) or sourceMappingURL is present", async () => {
      const leaky = await bundles({
        [MAC]: macTar(
          ...allMacBins(),
          tarEntry("Waylode.app/Contents/Resources/assets/main.js.map", Buffer.from("{}"), { mode: 0o644 }),
          tarEntry("Waylode.app/Contents/Resources/assets/MAIN.JS.MAP", Buffer.from("{}"), { mode: 0o644 }),
          tarEntry("Waylode.app/Contents/Resources/assets/link.js.map", Buffer.alloc(0), { type: "2", mode: 0o777 }),
          paxEntry({ path: "Waylode.app/Contents/Resources/leak.js.map" }, "decoy.txt", Buffer.from("{}"), 0o644),
          tarEntry("Waylode.app/Contents/Resources/assets/main.js", Buffer.from("console.log(1);\n//# sourceMappingURL=main.js.map\n"), { mode: 0o644 }),
          tarEntry("Waylode.app/Contents/Resources/assets/app.css", Buffer.from("body{}\n/*# sourceMappingURL=app.css.map */"), { mode: 0o644 }),
        ),
      });
      const result = check(leaky);
      expect(result.ok).toBe(false);
      expect(result.invalid).toBe(false);
      expect(result.violations).toEqual([
        `${MAC}: sourcemap: Waylode.app/Contents/Resources/assets/main.js.map`,
        `${MAC}: sourcemap: Waylode.app/Contents/Resources/assets/MAIN.JS.MAP`,
        `${MAC}: sourcemap: Waylode.app/Contents/Resources/assets/link.js.map`,
        `${MAC}: sourcemap: Waylode.app/Contents/Resources/leak.js.map`,
        `${MAC}: sourcemap-ref: Waylode.app/Contents/Resources/assets/main.js`,
        `${MAC}: sourcemap-ref: Waylode.app/Contents/Resources/assets/app.css`,
      ]);
    });

    it("fails .deb, NSIS, and MSI (including WiX PathFile_I* source-map JSON payloads), while passing benign MSI resources", async () => {
      const wixMapId = "PathFile_I0123456789abcdef0123456789abcdef";
      const wixBenignId = "PathFile_Ifedcba9876543210fedcba9876543210";
      const result = check(await bundles({
        [DEB]: debOf("data.tar.gz", gzipSync(tarball(
          ...BINS.map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e))),
          tarEntry("./usr/lib/waylode/leak.js.map", Buffer.from("{}"), { mode: 0o644 }),
        ))),
        [NSIS]: {
          ...Object.fromEntries(BINS.map((bin) => [`${bin}.exe`, pe(0x8664)])),
          "plugin/leak.js.map": Buffer.from("{}"),
          "plugin/app.js": Buffer.from("export {};\n//# sourceMappingURL=app.js.map\n"),
        },
        [MSI]: {
          ...Object.fromEntries(BINS.map((bin) => [bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`, pe(0x8664)])),
          "leak.js.map": Buffer.from("{}"),
          [wixMapId]: Buffer.from(JSON.stringify({ version: 3, sources: ["src/App.svelte"], mappings: "AAAA" })),
          [wixBenignId]: Buffer.from(JSON.stringify({ name: "waylode", version: "1.99.0" })),
        },
      }));
      expect(result.ok).toBe(false);
      expect(result.invalid).toBe(false);
      expect(result.violations).toEqual([
        `${DEB}: sourcemap: usr/lib/waylode/leak.js.map`,
        `${NSIS}: sourcemap-ref: plugin/app.js`,
        `${NSIS}: sourcemap: plugin/leak.js.map`,
        `${MSI}: sourcemap: ${wixMapId}`,
        `${MSI}: sourcemap: leak.js.map`,
      ]);
    });
  });

  it("exits 2 from the CLI when the extraction tool is absent, and 1 when installers are not there", async () => {
    const made = await bundles();
    const env = { ...process.env, PATH: path.join(made.dir, "no-tools") };
    const args = ["--contents", made.dir, "--tag", `v${VERSION}`];
    const noSevenZip = await execFileAsync(process.execPath, [scriptPath, ...args], { env }).catch((error) => error);
    expect(noSevenZip.code).toBe(2);
    expect(String(noSevenZip.stderr)).toContain("7z could not run");
    for (const asset of [MSI, MSI_ARM, NSIS, NSIS_ARM]) await rm(path.join(made.dir, asset));
    const absent = await execFileAsync(process.execPath, [scriptPath, ...args], { env }).catch((error) => error);
    expect(absent.code).toBe(1);
    expect(String(absent.stderr)).toContain(`missing: ${MSI} was not provided`);
    expect(String(absent.stdout)).toContain("opened 3 of 13 installers");
  });
});

/**
 * Adversarial cases for ft-ac3bba92 (adversary pass, build run 2026-10-26).
 * Each `it` says whether it broke the implementation (`BREAKS`) or documents
 * a case that held (`HOLDS`).
 */
describe("bundle contents: adversarial bundles", () => {
  /** What real v1.3.1 Windows installers extract to: every binary at the root of the tree (checked with 7z 23.01 on both). */
  const windowsExtract = (place: (bin: string, id: string) => string, extraFile?: (outDir: string) => void) => (archive: string, outDir: string) => {
    const msi = archive.endsWith(".msi");
    const machine = archive.includes("arm64") ? 0xaa64 : 0x8664;
    for (const bin of BINS) {
      const id = msi ? (bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`) : `${bin}.exe`;
      const dest = path.join(outDir, place(bin, id));
      mkdirSync(path.dirname(dest), { recursive: true });
      writeFileSync(dest, pe(machine));
    }
    extraFile?.(outDir);
  };
  const runWindows = async (extract: (archive: string, outDir: string) => void, extra: Record<string, unknown> = {}) =>
    inspectBundleContents({ version: VERSION, binaries: BINS, files: (await bundles()).files, extract, ...extra });

  /** A header with a ustar `prefix`, the way GNU tar splits a path longer than 100 bytes. */
  function prefixedEntry(prefix: string, name: string, data: Buffer): Buffer {
    const header = Buffer.from(tarHeader(name, data.length));
    header.write(prefix, 345, 155, "utf8");
    header.write("        ", 148, "latin1");
    let sum = 0;
    for (const byte of header) sum += byte;
    header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, "latin1");
    return Buffer.concat([header, padded(data)]);
  }

  describe("a symlinked ancestor directory (BREAKS)", () => {
    // An extractor writes a regular file named under a symlinked directory
    // through the link, so the installed binary does not live in the app.
    it.each([
      ["the macOS MacOS directory", "Waylode.app/Contents/MacOS"],
      ["the macOS Contents directory", "Waylode.app/Contents"],
    ])("fails a bundle whose binaries sit under %s when it is a symlink", async (_label, link) => {
      const result = check(await bundles({ [MAC]: macTar(tarEntry(link, Buffer.alloc(0), { type: "2" }), ...allMacBins()) }));
      expect(result.ok).toBe(false);
    });

    it("fails a deb whose usr/bin is a symlink", async () => {
      const link = tarEntry("./usr/bin", Buffer.alloc(0), { type: "2" });
      const deb = debOf("data.tar.gz", gzipSync(tarball(link, ...BINS.map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e))))));
      const result = check(await bundles({ [DEB]: deb }));
      expect(result.ok).toBe(false);
    });
  });

  describe("a binary only in the wrong place in a Windows installer (BREAKS)", () => {
    // 7-Zip lays both real v1.3.1 installers out with every binary at the
    // root; an NSIS `$PLUGINSDIR` copy is a temp file the installer never installs.
    it("accepts the layout the real installers have: every binary at the root of the extracted tree", async () => {
      const result = await runWindows(windowsExtract((_bin, id) => id));
      expect(result.violations).toEqual([]);
    });

    it.each([
      ["NSIS", NSIS, "$PLUGINSDIR"],
      ["MSI", MSI, "somewhere/else"],
    ])("fails %s when waylode-hook is found only inside a subdirectory", async (_label, asset, dir) => {
      const result = await runWindows(windowsExtract((bin, id) => (bin === "waylode-hook" ? `${dir}/${id}` : id)));
      expect(result.ok).toBe(false);
      expect(result.violations.some((violation) => violation.startsWith(`${asset}:`) && violation.includes("waylode-hook"))).toBe(true);
    });
  });

  it("bounds what 7z may unpack, not only what gunzip may (BREAKS)", async () => {
    // maxUnpackedBytes is the one extraction ceiling, but only the gzip path applies it.
    const extract = windowsExtract((_bin, id) => id, (outDir) => {
      const big = path.join(outDir, "big.dat");
      writeFileSync(big, Buffer.alloc(1));
      truncateSync(big, 10 * 1024 * 1024);
    });
    const result = await runWindows(extract, { maxUnpackedBytes: 64 * 1024 });
    expect(result.ok).toBe(false);
  });

  it("does not pass a fat Mach-O whose slices lie past the end of the file (BREAKS)", async () => {
    const lying = universal();
    lying.writeUInt32BE(0x4000, 16);
    lying.writeUInt32BE(0x4000_0000, 20);
    lying.writeUInt32BE(0x8000, 36);
    lying.writeUInt32BE(0x4000_0000, 40);
    const result = check(await bundles({ [MAC]: macTar(...allMacBins("wayloded"), macBin("wayloded", lying)) }));
    expect(result.ok).toBe(false);
  });

  describe("declaredBinaryNames never drops a [[bin]] quietly (BREAKS)", () => {
    // Either spelling is fine: read the name, or throw. A silent omission
    // makes that binary optional in every bundle.
    it.each([
      ["a TOML literal string", "[[bin]]\nname = 'alpha'\npath = 'a.rs'\n"],
      ["whitespace inside the table header", '[[ bin ]]\nname = "alpha"\n'],
      ["an inline bin array", 'bin = [{ name = "alpha", path = "a.rs" }]\n'],
    ])("reads %s or refuses it", (_label, toml) => {
      let names: string[];
      try {
        names = declaredBinaryNames(toml);
      } catch {
        return;
      }
      expect(names).toContain("alpha");
    });
  });

  describe("cases that hold", () => {
    it("HOLDS: a suffixed, prefixed or wrongly placed copy of a binary does not stand in for it", async () => {
      for (const entry of [
        macBin("waylode-hook.bak"),
        macBin("xwaylode-hook"),
        tarEntry("Waylode.app/Contents/Resources/waylode-hook", thin()),
        tarEntry("Waylode.app//Contents/MacOS/waylode-hook", thin()),
      ]) {
        const result = check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), entry) }));
        expect(result.violations).toEqual([`${MAC}: missing: waylode-hook`]);
      }
    });

    it("HOLDS: a path with spaces and non-ASCII names, and a ustar prefix split, are read", async () => {
      const body = macTar(
        ...allMacBins("waylode-hook"),
        prefixedEntry("Waylode.app/Contents", "MacOS/waylode-hook", thin()),
        tarEntry("Waylode.app/Contents/Resources/é file 日本.txt", Buffer.from("x"), { mode: 0o644 }),
      );
      expect(check(await bundles({ [MAC]: body })).violations).toEqual([]);
    });

    it("HOLDS: a truncated gzip, a corrupted gzip and an uncompressed tar are refused as unreadable", async () => {
      const good = macTar(...allMacBins());
      const flipped = Buffer.from(good);
      flipped[Math.floor(good.length / 2)] ^= 0xff;
      for (const body of [good.subarray(0, Math.floor(good.length / 2)), flipped, tarball(...allMacBins())]) {
        const result = check(await bundles({ [MAC]: body }));
        expect(result.invalid).toBe(true);
        expect(result.ok).toBe(false);
      }
    });

    it("HOLDS: a bundle that is zero bytes is refused as unreadable, not as missing", async () => {
      const result = check(await bundles({ [MAC]: Buffer.alloc(0) }));
      expect(result.invalid).toBe(true);
      expect(result.violations[0]).toContain("bundle size 0");
    });

    it("HOLDS: a 7z that exits 0 and extracts nothing is a refusal for every binary", async () => {
      const result = await runWindows(() => undefined);
      expect(result.ok).toBe(false);
      expect(result.violations.filter((violation) => violation.startsWith(NSIS))).toHaveLength(BINS.length);
    });

    it.skipIf(process.platform === "win32")("HOLDS: the scratch directory is removed whether the extractor succeeds, fails or throws", async () => {
      const made = await bundles();
      const scratch = mkdtempSync(path.join(tmpdir(), "gitpulse-adv-tmp-"));
      tempDirs.push(scratch);
      const previous = process.env.TMPDIR;
      process.env.TMPDIR = scratch;
      try {
        inspectBundleContents({ version: VERSION, binaries: BINS, files: made.files, extract: made.extract });
        inspectBundleContents({ version: VERSION, binaries: BINS, files: made.files, extract: () => { throw new Error("7z exited 2"); } });
        inspectBundleContents({
          version: VERSION, binaries: BINS, files: made.files,
          extract: (_archive, outDir) => { writeFileSync(path.join(outDir, "partial"), "x"); throw new Error("7z hung"); },
        });
      } finally {
        if (previous === undefined) delete process.env.TMPDIR;
        else process.env.TMPDIR = previous;
      }
      expect(readdirSync(scratch)).toEqual([]);
    });
  });
});

// POSIX-only: a .app bundle is a macOS artifact whose executables are told apart by mode bits
// (and its symlinks need no privilege); NTFS reports 0o666 for every file, so nothing there is executable.
describe.skipIf(process.platform === "win32")("app bundle on disk", () => {
  function makeApp(mutate?: (appDir: string) => void, bins = BINS, machO: () => Buffer = thin): string {
    const parent = mkdtempSync(path.join(tmpdir(), "waylode-app-"));
    tempDirs.push(parent);
    const appDir = path.join(parent, "Waylode.app");
    mkdirSync(path.join(appDir, "Contents", "MacOS"), { recursive: true });
    mkdirSync(path.join(appDir, "Contents", "Resources", "plugin"), { recursive: true });
    writeFileSync(
      path.join(appDir, "Contents", "Info.plist"),
      infoPlist(
        (JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8")) as { version: string }).version,
        "dev.vbcr.waylode",
      ),
    );
    writeFileSync(path.join(appDir, "Contents", "Resources", "plugin", "plugin.json"), '{"name":"waylode"}');
    for (const bin of bins) {
      writeFileSync(path.join(appDir, "Contents", "MacOS", bin), machO(), { mode: 0o755 });
    }
    mutate?.(appDir);
    return appDir;
  }

  it("passes on a clean arm64 .app bundle, and refuses an Intel or universal one as a release", () => {
    const thinApp = makeApp(undefined, BINS, () => thin(ARM64));
    expect(inspectAppBundle({ appPath: thinApp, binaries: BINS })).toEqual({ ok: true, invalid: false, violations: [] });
    expect(inspectAppBundle({ appPath: thinApp, binaries: BINS, requireArm64: true })).toEqual({ ok: true, invalid: false, violations: [] });

    // A local build on an Intel Mac can be inspected; it is not what a release ships.
    const wrongArch = BINS.map((bin) => `wrong-arch: ${bin}`);
    const intelApp = makeApp(undefined, BINS, () => thin(X86_64));
    expect(inspectAppBundle({ appPath: intelApp, binaries: BINS }).ok).toBe(true);
    expect(inspectAppBundle({ appPath: intelApp, binaries: BINS, requireArm64: true }).violations).toEqual(wrongArch);
    const fatApp = makeApp(undefined, BINS, universal);
    expect(inspectAppBundle({ appPath: fatApp, binaries: BINS }).violations).toEqual(wrongArch);
    expect(inspectAppBundle({ appPath: fatApp, binaries: BINS, requireArm64: true }).violations).toEqual(wrongArch);

    const wrongMeta = makeApp((appDir) => {
      writeFileSync(path.join(appDir, "Contents", "Info.plist"), infoPlist("9.9.9", "com.legacy.app", "8.8.8"));
    });
    expect(
      inspectAppBundle({ appPath: wrongMeta, binaries: BINS, expectedVersion: "1.2.3-beta.1", expectedIdentifier: "dev.vbcr.waylode" }),
    ).toEqual({
      ok: false,
      invalid: false,
      violations: [
        "plist-version: expected 1.2.3-beta.1, found 9.9.9",
        "plist-bundle-version: expected 1.2.3-beta.1, found 8.8.8",
        "plist-identifier: expected dev.vbcr.waylode, found com.legacy.app",
      ],
    });

    const betaApp = makeApp((appDir) => {
      writeFileSync(path.join(appDir, "Contents", "Info.plist"), infoPlist("1.2.3-beta.1"));
    });
    expect(
      inspectAppBundle({ appPath: betaApp, binaries: BINS, expectedVersion: "1.2.3-beta.1", expectedIdentifier: "dev.vbcr.waylode" }),
    ).toEqual({ ok: true, invalid: false, violations: [] });
  });

  // Info.plist of the real 0.2.0-beta.2 universal bundle (built from e7354a5d1 with
  // @tauri-apps/cli 2.13.0), trimmed to the keys that matter plus the nested document
  // types the parser must step over. The bundler wrote the suffixed version to BOTH keys;
  // an earlier expectation that CFBundleVersion is "0.2.0" refused this very bundle.
  const REAL_BETA2_PLIST = [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<plist version="1.0">',
    "<dict>",
    "\t<key>CFBundleDocumentTypes</key>",
    "\t<array>",
    "\t\t<dict>",
    "\t\t\t<key>CFBundleTypeName</key>",
    "\t\t\t<string>Git Repository</string>",
    "\t\t</dict>",
    "\t</array>",
    "\t<key>CFBundleIdentifier</key>",
    "\t<string>dev.vbcr.waylode</string>",
    "\t<key>CFBundleShortVersionString</key>",
    "\t<string>0.2.0-beta.2</string>",
    "\t<key>CFBundleVersion</key>",
    "\t<string>0.2.0-beta.2</string>",
    "</dict>",
    "</plist>",
  ].join("\n");

  it("accepts the real prerelease bundle plist, which carries the full suffixed version in both keys", () => {
    const real = makeApp((appDir) => {
      writeFileSync(path.join(appDir, "Contents", "Info.plist"), REAL_BETA2_PLIST);
    });
    expect(
      inspectAppBundle({ appPath: real, binaries: BINS, expectedVersion: "0.2.0-beta.2", expectedIdentifier: "dev.vbcr.waylode" }),
    ).toEqual({ ok: true, invalid: false, violations: [] });
  });

  it("still refuses a genuinely wrong version: a stable release carrying a beta, or a beta carrying the wrong number", () => {
    const check = (plist: string, expectedVersion: string) =>
      inspectAppBundle({
        appPath: makeApp((appDir) => writeFileSync(path.join(appDir, "Contents", "Info.plist"), plist)),
        binaries: BINS,
        expectedVersion,
        expectedIdentifier: "dev.vbcr.waylode",
      }).violations;
    expect(check(REAL_BETA2_PLIST, "0.2.0")).toEqual([
      "plist-version: expected 0.2.0, found 0.2.0-beta.2",
      "plist-bundle-version: expected 0.2.0, found 0.2.0-beta.2",
    ]);
    expect(check(REAL_BETA2_PLIST, "0.2.0-beta.3")).toEqual([
      "plist-version: expected 0.2.0-beta.3, found 0.2.0-beta.2",
      "plist-bundle-version: expected 0.2.0-beta.3, found 0.2.0-beta.2",
    ]);
    expect(check(REAL_BETA2_PLIST.replace("<string>0.2.0-beta.2</string>\n</dict>", "<string>0.2.0</string>\n</dict>"), "0.2.0-beta.2")).toEqual([
      "plist-bundle-version: expected 0.2.0-beta.2, found 0.2.0",
    ]);
  });

  it("fails on .map files, uppercase .MAP files, symlinked .map entries, .map directories, and sourceMappingURL comments", () => {
    const leaky = makeApp((appDir) => {
      mkdirSync(path.join(appDir, "Contents", "Resources", "assets"), { recursive: true });
      mkdirSync(path.join(appDir, "Contents", "Resources", "bad.map"), { recursive: true });
      writeFileSync(path.join(appDir, "Contents", "Resources", "assets", "index.js.map"), "{}");
      writeFileSync(path.join(appDir, "Contents", "Resources", "assets", "UPPER.MAP"), "{}");
      symlinkSync("../bad.map", path.join(appDir, "Contents", "Resources", "assets", "link.map"));
      writeFileSync(path.join(appDir, "Contents", "Resources", "script.js"), "console.log(1);\n//# sourceMappingURL=script.js.map\n");
    });
    const result = inspectAppBundle({ appPath: leaky, binaries: BINS });
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(false);
    expect(result.violations).toEqual([
      "sourcemap: Contents/Resources/assets/UPPER.MAP",
      "sourcemap: Contents/Resources/assets/index.js.map",
      "sourcemap: Contents/Resources/assets/link.map",
      "sourcemap: Contents/Resources/bad.map",
      "sourcemap-ref: Contents/Resources/script.js",
    ]);
  });

  it("allows internal framework symlinks but fails escaping symlinks, missing/empty/non-exec/hardlinked binaries, and missing Info.plist", () => {
    const frameworkOk = makeApp((appDir) => {
      const vers = path.join(appDir, "Contents", "Frameworks", "Example.framework", "Versions");
      mkdirSync(path.join(vers, "A"), { recursive: true });
      symlinkSync("A", path.join(vers, "Current"));
    });
    expect(inspectAppBundle({ appPath: frameworkOk, binaries: BINS })).toEqual({ ok: true, invalid: false, violations: [] });

    const escape = makeApp((appDir) => {
      symlinkSync("/etc", path.join(appDir, "Contents", "Resources", "escape"));
    });
    const escapeResult = inspectAppBundle({ appPath: escape, binaries: BINS });
    expect(escapeResult.invalid).toBe(true);
    expect(escapeResult.ok).toBe(false);
    expect(escapeResult.violations[0]).toContain("cannot be opened:");

    const broken = makeApp((appDir) => {
      rmSync(path.join(appDir, "Contents", "Info.plist"));
      rmSync(path.join(appDir, "Contents", "MacOS", "waylode-hook"));
      chmodSync(path.join(appDir, "Contents", "MacOS", "waylode-mcp"), 0o644);
      writeFileSync(path.join(appDir, "Contents", "MacOS", "waylode-ptyd"), Buffer.alloc(0), { mode: 0o755 });
      writeFileSync(path.join(appDir, "Contents", "MacOS", "wayloded"), elf(0x3e), { mode: 0o755 });
    });
    const brokenResult = inspectAppBundle({ appPath: broken, binaries: BINS });
    expect(brokenResult.ok).toBe(false);
    expect(brokenResult.invalid).toBe(false);
    expect(brokenResult.violations).toEqual([
      "missing: Contents/Info.plist",
      "missing: waylode-hook",
      "not-executable: waylode-mcp",
      "empty: waylode-ptyd",
      "wrong-arch: wayloded",
    ]);
  });

  it("drives --app through the CLI with exit codes 0 (clean), 1 (sourcemap leak), and 2 (bad path or invalid flag combinations)", async () => {
    const cleanApp = makeApp();
    const ok = await execFileAsync(process.execPath, [scriptPath, "--app", cleanApp]);
    expect(ok.stdout).toContain("OK: Waylode.app holds every declared binary and no source maps");

    const leakyApp = makeApp((appDir) => {
      writeFileSync(path.join(appDir, "Contents", "Resources", "leak.js.map"), "{}");
    });
    const leakErr = await execFileAsync(process.execPath, [scriptPath, "--app", leakyApp]).catch((error) => error);
    expect(leakErr.code).toBe(1);
    expect(String(leakErr.stderr)).toContain("FAIL: app bundle sourcemap: Contents/Resources/leak.js.map");

    const missingErr = await execFileAsync(process.execPath, [scriptPath, "--app", path.join(cleanApp, "missing.app")]).catch((error) => error);
    expect(missingErr.code).toBe(2);

    const combinedErr = await execFileAsync(process.execPath, [scriptPath, "--app", cleanApp, "--tag", "v1.2.3"]).catch((error) => error);
    expect(combinedErr.code).toBe(2);

    const arm64OnlyErr = await execFileAsync(process.execPath, [scriptPath, "--arm64"]).catch((error) => error);
    expect(arm64OnlyErr.code).toBe(2);
  });
});

describe("signed updater assets and the nightly installer set", () => {
  const nightly = "0.2.6-nightly.20261202";
  const stable = "0.2.6";
  const beta = "0.2.6-beta.1";

  it("signs exactly what the updater applies: app archive, NSIS, AppImage, and a stable release's MSI", () => {
    expect(signedInstallerNames(stable)).toEqual([
      `Waylode_${stable}_aarch64.AppImage`,
      `Waylode_${stable}_amd64.AppImage`,
      `Waylode_${stable}_arm64-setup.exe`,
      `Waylode_${stable}_arm64_en-US.msi`,
      `Waylode_${stable}_aarch64.app.tar.gz`,
      `Waylode_${stable}_x64-setup.exe`,
      `Waylode_${stable}_x64_en-US.msi`,
      `waylode-suite-${stable}-aarch64-unknown-linux-musl.tar.gz`,
      `waylode-suite-${stable}-x86_64-unknown-linux-musl.tar.gz`,
    ].sort());
    // dmg, deb and rpm are never updater payloads, so they carry no signature.
    expect(expectedSignatureNames(stable).some((name) => /\.(?:dmg|deb|rpm)\.sig$/.test(name))).toBe(false);
    expect(expectedSignatureNames(beta).some((name) => name.endsWith(".msi.sig"))).toBe(false);
    expect(expectedSignatureNames(beta)).toHaveLength(8); // 5 desktop + 2 Linux headless suite payloads + the update metadata
  });

  it("uploads staged assets plus signatures and expects the supplements after them", () => {
    for (const version of [stable, beta, nightly]) {
      expect(expectedUploadNames(version)).toEqual([
        ...expectedStagedNames(version),
        ...(version === nightly ? [] : expectedHeadlessCliNames(version)),
        ...(version === nightly ? [] : expectedSuiteArchiveNames(version)),
        updateMetaName(version),
        ...expectedSignatureNames(version),
        ...expectedGpgSignatureNames(version),
      ].sort());
      expect(expectedAssetNames(version)).toEqual([...expectedUploadNames(version), ...Object.values(supplementNames(version))].sort());
    }
  });

  it("gives a nightly the dmg, app archive, NSIS and AppImage, and no deb, rpm or MSI", () => {
    expect(expectedInstallerNames(nightly)).toEqual([
      `Waylode_${nightly}_aarch64.AppImage`,
      `Waylode_${nightly}_amd64.AppImage`,
      `Waylode_${nightly}_arm64-setup.exe`,
      `Waylode_${nightly}_aarch64.app.tar.gz`,
      `Waylode_${nightly}_aarch64.dmg`,
      `Waylode_${nightly}_x64-setup.exe`,
    ].sort());
    expect(expectedSignatureNames(nightly)).toHaveLength(6); // 5 payloads + the update metadata
  });

  it("names the update metadata a signed asset and the build artifacts exactly, one per runner", () => {
    for (const version of [stable, beta, nightly]) {
      expect(updateMetaName(version)).toBe(`Waylode_${version}_update-meta.json`);
      expect(signedAssetNames(version)).toEqual([...signedInstallerNames(version), updateMetaName(version)].sort());
      expect(expectedSignatureNames(version)).toContain(`${updateMetaName(version)}.sig`);
    }
    expect(releaseArtifactNames()).toEqual(Object.keys(PLATFORM_INSTALLERS).map((platform) => `release-assets-${platform}`).sort());
  });

  it("bundles a nightly's Linux legs as appimage and Windows legs as nsis, and gives macOS the config's targets", () => {
    expect(bundleArgs("ubuntu-22.04", nightly)).toEqual(["--bundles", "appimage"]);
    expect(bundleArgs("ubuntu-22.04-arm", nightly)).toEqual(["--bundles", "appimage"]);
    expect(bundleArgs("windows-latest", nightly)).toEqual(["--bundles", "nsis"]);
    expect(bundleArgs("windows-11-arm", nightly)).toEqual(["--bundles", "nsis"]);
    expect(bundleArgs("macos-latest", nightly)).toEqual([]);
    expect(bundleArgs("windows-latest", stable)).toEqual([]);
  });

  it("refuses a deb or MSI that a nightly's bundler should not have made", () => {
    const paths = [`/b/nsis/Waylode_${nightly}_x64-setup.exe`, `/b/msi/Waylode_${nightly}_x64_en-US.msi`];
    const result = inspectBundles({ platform: "windows-latest", version: nightly, paths });
    expect(result.ok).toBe(false);
    expect(result.violations).toEqual([`unexpected: Waylode_${nightly}_x64_en-US.msi`]);
    const linux = inspectBundles({ platform: "ubuntu-22.04", version: nightly, paths: [`/b/appimage/Waylode_${nightly}_amd64.AppImage`, `/b/deb/Waylode_${nightly}_amd64.deb`] });
    expect(linux.violations).toEqual([`unexpected: Waylode_${nightly}_amd64.deb`]);
  });

  it("requires every signature in a release payload, by name", () => {
    const all = expectedAssetNames(stable);
    const withoutSig = all.filter((name) => name !== `Waylode_${stable}_x64-setup.exe.sig`);
    const result = inspectReleaseAssets({ tag: `v${stable}`, json: payload(stable, withoutSig) });
    expect(result.ok).toBe(false);
    expect(result.violations).toEqual([`missing: Waylode_${stable}_x64-setup.exe.sig`]);
  });

  it("keeps the v* asset checker closed to a nightly tag", () => {
    const result = inspectReleaseAssets({ tag: "nightly-20261202", json: payload(nightly, expectedAssetNames(nightly)) });
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(true);
  });

  it("verifies .pkg, .asc GPG signatures, and OS-level signatures before release upload", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-os-sig-"));
    tempDirs.push(dir);
    const validAsc = [
      "-----BEGIN PGP SIGNATURE-----",
      "",
      "iQIzBAABCAAdFiEEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACgkQAAAAAAAAAA==",
      "=abcd",
      "-----END PGP SIGNATURE-----",
    ].join("\n");
    expect(verifyArmoredPgpSignature(validAsc)).toBe(true);
    expect(verifyArmoredPgpSignature("not a pgp signature")).toBe(false);

    // Build a minimal PE32+ executable buffer with a valid Authenticode Security Directory.
    const signedPe = Buffer.alloc(512);
    signedPe[0] = 0x4d;
    signedPe[1] = 0x5a;
    signedPe.writeUInt32LE(0x80, 0x3c); // e_lfanew
    signedPe.write("PE\0\0", 0x80, "latin1");
    signedPe.writeUInt16LE(0x20b, 0x80 + 24); // PE32+
    // Security Directory = DataDirectory[4] at optOffset + 112 + 32 = 0x80 + 24 + 144 = 0x128
    signedPe.writeUInt32LE(0x180, 0x128);
    signedPe.writeUInt32LE(0x40, 0x12c);
    expect(hasPeAuthenticodeSignature(signedPe)).toBe(true);

    const unsignedPe = Buffer.from(signedPe);
    unsignedPe.writeUInt32LE(0, 0x128);
    unsignedPe.writeUInt32LE(0, 0x12c);
    expect(hasPeAuthenticodeSignature(unsignedPe)).toBe(false);

    for (const name of expectedInstallerNames(stable)) {
      writeFileSync(path.join(dir, name), name.endsWith(".exe") ? signedPe : Buffer.from("signed-installer"));
    }
    for (const asc of expectedGpgSignatureNames(stable)) {
      writeFileSync(path.join(dir, asc), validAsc);
    }

    expect(gpgSignedInstallerNames(stable)).toHaveLength(6);
    expect(expectedGpgSignatureNames(stable)).toHaveLength(6);

    const ok = verifyOsSignatures({ dir, version: stable, platform: "linux", requireAuthenticode: true });
    expect(ok.ok).toBe(true);
    expect(ok.violations).toEqual([]);
    expect(ok.checked).toContain(`Waylode_${stable}_aarch64.pkg`);
    expect(ok.checked).toContain(`Waylode_${stable}_amd64.deb.asc`);

    // Missing .pkg fails verification.
    rmSync(path.join(dir, `Waylode_${stable}_aarch64.pkg`));
    const missingPkg = verifyOsSignatures({ dir, version: stable, platform: "linux" });
    expect(missingPkg.ok).toBe(false);
    expect(missingPkg.violations.join("\n")).toContain(`Waylode_${stable}_aarch64.pkg`);

    // Unsigned PE .exe fails when requireAuthenticode is enabled.
    writeFileSync(path.join(dir, `Waylode_${stable}_aarch64.pkg`), "signed-pkg");
    writeFileSync(path.join(dir, `Waylode_${stable}_x64-setup.exe`), unsignedPe);
    const unsignedWin = verifyOsSignatures({ dir, version: stable, platform: "linux", requireAuthenticode: true });
    expect(unsignedWin.ok).toBe(false);
    expect(unsignedWin.violations.join("\n")).toContain("Authenticode");

    // macOS verifier invokes codesign, pkgutil, and stapler.
    const calls: string[] = [];
    const macOk = verifyOsSignatures({
      dir,
      version: stable,
      platform: "darwin",
      scope: "macos",
      runner: (cmd, args) => {
        calls.push(`${cmd} ${args[0]}`);
        return { status: 0, stdout: "", stderr: "" };
      },
    });
    expect(macOk.ok).toBe(true);
    expect(calls).toContain("codesign --verify");
    expect(calls).toContain("pkgutil --check-signature");
    expect(calls).toContain("xcrun stapler");
  });
});

describe("headless Linux bundle manifest and inspection", () => {
  function makeElf(arch: "x64" | "arm64"): Buffer {
    const buf = Buffer.alloc(64);
    buf.writeUInt32BE(0x7f454c46, 0);
    buf[4] = 2;
    buf[5] = 1;
    buf.writeUInt16LE(arch === "arm64" ? 0xb7 : 0x3e, 18);
    return buf;
  }

  function buildTarGz(entries: Array<{ name: string; data: Buffer; mode?: number }>): Buffer {
    const chunks: Buffer[] = [];
    for (const { name, data, mode = 0o755 } of entries) {
      const header = Buffer.alloc(512);
      header.write(name, 0, 100, "utf8");
      header.write(`${mode.toString(8).padStart(7, "0")}\0`, 100, 8, "latin1");
      header.write("0000000\0", 108, 8, "latin1");
      header.write("0000000\0", 116, 8, "latin1");
      header.write(`${data.length.toString(8).padStart(11, "0")}\0`, 124, 12, "latin1");
      header.write("00000000000\0", 136, 12, "latin1");
      header.fill(0x20, 148, 156);
      header[156] = 0x30;
      header.write("ustar\0", 257, 6, "latin1");
      header.write("00", 263, 2, "latin1");
      let sum = 0;
      for (let i = 0; i < 512; i += 1) sum += header[i];
      header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, 8, "latin1");
      chunks.push(header);
      if (data.length > 0) {
        chunks.push(data);
        const pad = (512 - (data.length % 512)) % 512;
        if (pad > 0) chunks.push(Buffer.alloc(pad));
      }
    }
    chunks.push(Buffer.alloc(1024));
    return gzipSync(Buffer.concat(chunks));
  }

  it("names both Linux headless bundles and excludes them from updater signing", () => {
    expect(HEADLESS_BINARIES).toContain("waylode-rustc");
    expect(expectedHeadlessBundleNames("0.2.6")).toEqual([
      "Waylode_0.2.6_linux_aarch64_headless.tar.gz",
      "Waylode_0.2.6_linux_x86_64_headless.tar.gz",
    ]);
    expect(Object.keys(PLATFORM_HEADLESS_BUNDLES).sort()).toEqual(["ubuntu-22.04", "ubuntu-22.04-arm"]);
    expect(expectedSignatureNames("0.2.6").some((name) => name.includes("_headless.tar.gz"))).toBe(false);
  });

  it("accepts valid x64 and arm64 headless bundles and rejects missing, wrong-arch, or GUI binaries", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-headless-"));
    tempDirs.push(dir);
    for (const [platform, arch] of [["ubuntu-22.04", "x64"], ["ubuntu-22.04-arm", "arm64"]] as const) {
      const okArchive = path.join(dir, `ok-${arch}.tar.gz`);
      writeFileSync(okArchive, buildTarGz(HEADLESS_BINARIES.map((name) => ({ name, data: makeElf(arch) }))));
      expect(inspectHeadlessBundle({ archivePath: okArchive, platform })).toEqual({ ok: true, invalid: false, violations: [] });
      const cli = await execFileAsync(process.execPath, [scriptPath, "--headless-bundle", okArchive, "--platform", platform]);
      expect(cli.stdout).toContain("holds every headless binary");
    }

    const wrongArch = path.join(dir, "wrong-arch.tar.gz");
    writeFileSync(wrongArch, buildTarGz(HEADLESS_BINARIES.map((name) => ({ name, data: makeElf("arm64") }))));
    const wrongResult = inspectHeadlessBundle({ archivePath: wrongArch, platform: "ubuntu-22.04" });
    expect(wrongResult.ok).toBe(false);
    expect(wrongResult.violations).toContain("wrong-arch: waylode-mcp");

    const withGui = path.join(dir, "with-gui.tar.gz");
    writeFileSync(withGui, buildTarGz([...HEADLESS_BINARIES, "waylode"].map((name) => ({ name, data: makeElf("x64") }))));
    const guiResult = inspectHeadlessBundle({ archivePath: withGui, platform: "ubuntu-22.04" });
    expect(guiResult.ok).toBe(false);
    expect(guiResult.violations).toContain("unexpected: waylode");

    const missingOne = path.join(dir, "missing-one.tar.gz");
    writeFileSync(missingOne, buildTarGz(HEADLESS_BINARIES.filter((n) => n !== "waylode-ptyd").map((name) => ({ name, data: makeElf("x64") }))));
    const missingResult = inspectHeadlessBundle({ archivePath: missingOne, platform: "ubuntu-22.04" });
    expect(missingResult.ok).toBe(false);
    expect(missingResult.violations).toContain("missing: waylode-ptyd");

    expect(() => inspectHeadlessBundle({ archivePath: wrongArch, platform: "macos-latest" })).toThrow(/unknown headless Linux platform/);
  });
});

describe("Windows declared-unsigned verification", () => {
  const stable = "0.2.6";
  const pe = (certOffset: number, certSize: number) => {
    const buf = Buffer.alloc(512);
    buf[0] = 0x4d;
    buf[1] = 0x5a;
    buf.writeUInt32LE(0x80, 0x3c);
    buf.write("PE\0\0", 0x80, "latin1");
    buf.writeUInt16LE(0x20b, 0x80 + 24);
    buf.writeUInt32LE(certOffset, 0x128);
    buf.writeUInt32LE(certSize, 0x12c);
    return buf;
  };
  const msi = (signed: boolean) => Buffer.concat([Buffer.alloc(64), Buffer.from(signed ? "\u0005DigitalSignature" : "\u0005SummaryInformation", "utf16le"), Buffer.alloc(64)]);
  const stage = (exe: Buffer, msiBuf: Buffer) => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-unsigned-"));
    tempDirs.push(dir);
    for (const name of [...PLATFORM_INSTALLERS["windows-latest"](stable), ...PLATFORM_INSTALLERS["windows-11-arm"](stable)]) {
      writeFileSync(path.join(dir, name), name.endsWith(".exe") ? exe : name.endsWith(".msi") ? msiBuf : Buffer.from("x"));
    }
    return dir;
  };
  const opts = { version: stable, scope: "windows" as const, windowsDeclaredUnsigned: true };

  it("classifies PE security directories: empty, signed, partial and unparseable", () => {
    expect(peSecurityDirectoryIsEmpty(pe(0, 0))).toBe(true);
    expect(peSecurityDirectoryIsEmpty(pe(0x180, 0x40))).toBe(false);
    expect(peSecurityDirectoryIsEmpty(pe(0, 8))).toBe(false);
    expect(peSecurityDirectoryIsEmpty(pe(0x1000, 0x40))).toBe(false);
    expect(peSecurityDirectoryIsEmpty(Buffer.from("not a pe"))).toBeNull();
    expect(msiHasDigitalSignatureStream(msi(true))).toBe(true);
    expect(msiHasDigitalSignatureStream(msi(false))).toBe(false);
  });

  it("passes truly unsigned installers, on any platform, without calling signtool", () => {
    const dir = stage(pe(0, 0), msi(false));
    for (const platform of ["linux", "win32"]) {
      const calls: string[] = [];
      const res = verifyOsSignatures({ dir, ...opts, platform, runner: (cmd) => { calls.push(cmd); return { status: 1 }; } });
      expect(res.violations).toEqual([]);
      expect(res.ok).toBe(true);
      expect(calls).toEqual([]);
    }
  });

  it("refuses a signed, partially signed or unparseable installer rather than calling it declared unsigned", () => {
    for (const exe of [pe(0x180, 0x40), pe(0x1000, 0x40), pe(0, 8)]) {
      const res = verifyOsSignatures({ dir: stage(exe, msi(false)), ...opts, platform: "linux" });
      expect(res.ok).toBe(false);
      expect(res.violations.join("\n")).toContain("declared unsigned");
    }
    const signedMsi = verifyOsSignatures({ dir: stage(pe(0, 0), msi(true)), ...opts, platform: "linux" });
    expect(signedMsi.ok).toBe(false);
    expect(signedMsi.violations.join("\n")).toContain("digital signature stream");
    const garbage = verifyOsSignatures({ dir: stage(Buffer.from("garbage".repeat(64)), msi(false)), ...opts, platform: "linux" });
    expect(garbage.ok).toBe(false);
    expect(garbage.violations.join("\n")).toContain("cannot parse PE headers");
  });

  it("still requires every Windows asset to be present and refuses mixing with --require-authenticode", () => {
    const dir = stage(pe(0, 0), msi(false));
    rmSync(path.join(dir, PLATFORM_INSTALLERS["windows-latest"](stable)[0]));
    expect(verifyOsSignatures({ dir, ...opts, platform: "linux" }).ok).toBe(false);
    const both = verifyOsSignatures({ dir: stage(pe(0, 0), msi(false)), ...opts, platform: "linux", requireAuthenticode: true });
    expect(both.ok).toBe(false);
    expect(both.violations.join("\n")).toContain("mutually exclusive");
  });

  it("the CLI flag passes an unsigned set and fails a signed one", async () => {
    const run = (dir: string) => execFileAsync(process.execPath, [scriptPath, "--verify-signatures", dir, "--tag", `v${stable}`, "--scope", "windows", "--windows-declared-unsigned"]).then(() => 0, (e: { code: number }) => e.code);
    expect(await run(stage(pe(0, 0), msi(false)))).toBe(0);
    expect(await run(stage(pe(0x180, 0x40), msi(false)))).toBe(1);
  });
});
