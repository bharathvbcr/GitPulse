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
  PLATFORM_INSTALLERS,
  UNIX_ONLY_BINARIES,
  bundleArgs,
  bundleSpecs,
  cargoArgs,
  checkSevenZipListing,
  createBudget,
  credentialFreeEnv,
  declaredBinaryNames,
  extractWithRpm2Cpio,
  extractWithSevenZip,
  extractWithUnsquashfs,
  expectedAssetNames,
  expectedInstallerNames,
  findAppImageSquashfsOffset,
  inspectAppBundle,
  inspectBundleContents,
  inspectBundles,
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

  it("requires the Cosign signature bundle supplement alongside SHA256SUMS.txt", () => {
    const supplements = supplementNames("1.2.3");
    expect(supplements.checksumsBundle).toBe("Waylode_1.2.3_SHA256SUMS.txt.sigstore.json");
    expect(expectedAssetNames("1.2.3")).toContain(supplements.checksumsBundle);

    const withoutBundle = expectedAssetNames("1.2.3").filter((name) => name !== supplements.checksumsBundle);
    const result = inspectReleaseAssets({
      tag: "v1.2.3",
      json: payload("1.2.3", withoutBundle),
    });
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(false);
    expect(result.violations).toEqual([`missing: ${supplements.checksumsBundle}`]);
  });

  it("rejects stale, wrong-version, missing, and unexpected assets", async () => {
    const names = expectedAssetNames("0.0.3").filter((name) => !name.endsWith(".dmg"));
    names.push("Waylode_0.0.2_universal.dmg", "old-release.deb");
    const result = inspectReleaseAssets({
      tag: "v0.0.3",
      json: payload("0.0.3", names),
    });
    expect(result.ok).toBe(false);
    expect(result.violations.join("\n")).toMatch(/missing: Waylode_0\.0\.3_universal\.dmg/);
    expect(result.violations.join("\n")).toMatch(/unexpected: Waylode_0\.0\.2_universal\.dmg/);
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
    // That release predates the ARM legs, the Linux CLI tarballs, and the
    // attest/sign stages, so its seven names must all still be expected, and
    // what it lacks must be exactly the five ARM desktop installers, two Linux
    // CLI tarballs, and four supplements added since — no renamed x64 or
    // universal asset may hide in either list.
    const result = inspectReleaseAssets({ tag: "v0.0.3", json: payload });
    expect(result.invalid).toBe(false);
    expect(result.violations.filter((violation) => !violation.startsWith("missing: "))).toEqual([]);
    const supplements = Object.values(supplementNames("0.0.3"));
    const added = expectedInstallerNames("0.0.3").filter((name) => /aarch64|arm64|^waylode-cli_/.test(name));
    expect(added).toHaveLength(7);
    expect(result.violations.map((violation) => violation.slice("missing: ".length)).sort())
      .toEqual([...added, ...supplements].sort());
    expect(result.actual).toEqual(expectedInstallerNames("0.0.3").filter((name) => !added.includes(name)));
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
    expect(result.violations).toContain("missing: Waylode_0.0.2_universal.app.tar.gz");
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
  it("names exactly the runners release.yml builds on", () => {
    // Every build job uploads its installers as `release-assets-<runner>`: the
    // desktop matrix legs under their own label, macOS under macos-latest, and
    // the headless Linux CLI matrix legs under cli-linux-<arch>.
    const workflow = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
    const desktop = workflow.slice(workflow.indexOf("\n  release:"), workflow.indexOf("\n  macos-frontend:"));
    const cli = workflow.slice(workflow.indexOf("\n  cli-linux:"), workflow.indexOf("\n  publish:"));
    const builds = workflow.slice(workflow.indexOf("\n  release:"), workflow.indexOf("\n  publish:"));
    const legs = [...desktop.matchAll(/- platform: '([^']+)'/g)].map((match) => match[1]);
    const cliArches = [...cli.matchAll(/arch: '([^']+)'/g)].map((match) => `cli-linux-${match[1]}`);
    const named = [...builds.matchAll(/^ {10}name: release-assets-([a-z0-9-]+)$/gm)].map((match) => match[1]);
    expect(builds).toContain("          name: release-assets-${{ matrix.platform }}\n");
    expect(cli).toContain("          name: release-assets-cli-linux-${{ matrix.arch }}\n");
    expect(legs).toHaveLength(4);
    expect(cliArches).toEqual(["cli-linux-x86_64", "cli-linux-aarch64"]);
    expect(named).toEqual(["macos-latest"]);
    expect([...legs, ...cliArches, ...named].sort()).toEqual(Object.keys(PLATFORM_INSTALLERS).sort());
  });

  it("names exactly the ARM runners ci.yml's arm-bundle job proves", () => {
    const ci = readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8");
    const job = ci.slice(ci.indexOf("\n  arm-bundle:"), ci.indexOf("\n  gusset:"));
    const legs = /platform: \[([^\]]+)\]/.exec(job)?.[1].split(",").map((leg) => leg.trim()).sort();
    const arm = Object.keys(PLATFORM_INSTALLERS).filter((platform) => platform.endsWith("-arm")).sort();
    expect(arm).toHaveLength(2);
    expect(legs).toEqual(arm);
    expect(job).toContain("node scripts/check-release-assets.mjs --bundles");
  });

  it("passes each runner's bundle args to tauri build, in release.yml and in ci.yml's arm-bundle job", () => {
    // The targets bundled and the names this manifest expects come from one
    // rule (bundleArgs): a workflow that bundled all targets for a beta would
    // fail on the rpm, and one that dropped the args would never reach it.
    const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
    const ci = readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8");
    const jobs = [
      release.slice(release.indexOf("\n  release:"), release.indexOf("\n  attest:")),
      ci.slice(ci.indexOf("\n  arm-bundle:"), ci.indexOf("\n  gusset:")),
    ];
    for (const job of jobs) {
      const step = job.indexOf("id: bundle_args");
      const build = job.indexOf("uses: tauri-apps/tauri-action@");
      expect(step).toBeGreaterThan(0);
      expect(build).toBeGreaterThan(step);
      expect(job).toContain('node scripts/check-release-assets.mjs --bundle-args "$PLATFORM"');
      expect(job).toContain("PLATFORM: ${{ matrix.platform }}");
      // Further `--config` overlays (the sidecar bundle) may sit between the
      // bundle args and the `--` that hands the rest to cargo.
      expect(job.slice(build)).toMatch(/args: [^\n]*\$\{\{ steps\.bundle_args\.outputs\.args \}\}[^\n]* -- --locked/);
    }
  });
});

describe("a beta ships no rpm", () => {
  // RPM forbids `-` in a version and Tauri has no rpm-only version setting, so
  // the bundler cannot build an rpm for X.Y.Z-beta.N (CI's ARM Bundle failed
  // with `invalid version "0.2.0-beta.1": contains invalid character`).
  const beta = "0.2.0-beta.1";
  const rpms = (names: string[]) => names.filter((name) => name.endsWith(".rpm"));

  it("expects twelve installers and no rpm for a beta, fourteen with both rpms for a stable release", () => {
    expect(expectedInstallerNames(beta)).toHaveLength(12);
    expect(rpms(expectedInstallerNames(beta))).toEqual([]);
    expect(expectedInstallerNames("0.2.0")).toHaveLength(14);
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
    // Built from the stable set minus its rpms, not from the manifest under
    // test, so a manifest that still wanted rpms for a beta fails here.
    const betaDraft = expectedAssetNames("0.2.0").filter((name) => !name.endsWith(".rpm")).map((name) => name.replace("0.2.0", beta));
    expect(betaDraft).toHaveLength(16);
    expect(inspectReleaseAssets({ tag: `v${beta}`, json: payload(beta, betaDraft) })).toMatchObject({ ok: true, violations: [] });
    const stable = expectedAssetNames("0.2.0").filter((name) => !name.endsWith(".rpm"));
    const result = inspectReleaseAssets({ tag: "v0.2.0", json: payload("0.2.0", stable) });
    expect(result.ok).toBe(false);
    expect(result.violations.sort()).toEqual(["missing: Waylode-0.2.0-1.aarch64.rpm", "missing: Waylode-0.2.0-1.x86_64.rpm"]);
  });

  it("bundles Linux legs explicitly (deb,appimage on beta; deb,appimage,rpm on stable), omits waylode-ptyd on Windows legs, and leaves macOS to the config's targets", () => {
    for (const platform of ["ubuntu-22.04", "ubuntu-22.04-arm"]) {
      expect(bundleArgs(platform, beta)).toEqual(["--bundles", "deb,appimage"]);
      expect(bundleArgs(platform, "0.2.0")).toEqual(["--bundles", "deb,appimage,rpm"]);
      expect(cargoArgs(platform)).toEqual([]);
      // The formats selected are exactly the ones the manifest expects.
      for (const version of [beta, "0.2.0"]) {
        const formats = PLATFORM_INSTALLERS[platform](version).map((name) => name.slice(name.lastIndexOf(".") + 1).toLowerCase()).sort();
        expect(formats).toEqual(bundleArgs(platform, version)[1].split(",").sort());
      }
    }
    expect(bundleArgs("macos-latest", beta)).toEqual([]);
    expect(bundleArgs("macos-latest", "0.2.0")).toEqual([]);
    expect(cargoArgs("macos-latest")).toEqual([]);
    for (const platform of ["windows-latest", "windows-11-arm"]) {
      expect(bundleArgs(platform, beta)).toEqual(["--features", "gui"]);
      expect(bundleArgs(platform, "0.2.0")).toEqual(["--features", "gui"]);
      expect(cargoArgs(platform)).toEqual(["--no-default-features"]);
    }
    expect(() => bundleArgs("solaris", beta)).toThrow(/unknown release platform/);
    expect(() => cargoArgs("solaris")).toThrow(/unknown release platform/);
  });

  it("opens all eleven non-dmg installers for a beta and all thirteen for a stable release", () => {
    expect(bundleSpecs(beta)).toHaveLength(11);
    expect(bundleSpecs(beta).some((spec) => spec.format === "rpm")).toBe(false);
    expect(bundleSpecs("1.2.3")).toHaveLength(13);
    expect(bundleSpecs(beta).map((spec) => spec.asset.replace(beta, "1.2.3")).sort())
      .toEqual(bundleSpecs("1.2.3").filter((spec) => spec.format !== "rpm").map((spec) => spec.asset).sort());
    const result = inspectBundleContents({ version: beta, binaries: BINS, files: {} });
    expect(result.coverage).toBe("opened 0 of 12 installers; dmg is not opened");
  });

  it("prints a runner's bundle args and cargo args at tauri.conf.json's version from the CLI", async () => {
    const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8")) as { version: string };
    for (const platform of ["ubuntu-22.04-arm", "windows-11-arm"]) {
      const printed = await execFileAsync(process.execPath, [scriptPath, "--bundle-args", platform]);
      expect(printed.stdout).toBe(`${bundleArgs(platform, config.version).join(" ")}\n`);
      const printedCargo = await execFileAsync(process.execPath, [scriptPath, "--cargo-args", platform]);
      expect(printedCargo.stdout).toBe(`${cargoArgs(platform).join(" ")}\n`);
    }
    await expect(execFileAsync(process.execPath, [scriptPath, "--bundle-args", "solaris"])).rejects.toMatchObject({ code: 2 });
    await expect(execFileAsync(process.execPath, [scriptPath, "--cargo-args", "solaris"])).rejects.toMatchObject({ code: 2 });
    await expect(execFileAsync(process.execPath, [scriptPath, "--bundle-args", "ubuntu-22.04", "--tag", "v1.0.0"]))
      .rejects.toMatchObject({ code: 2 });
    await expect(execFileAsync(process.execPath, [scriptPath, "--cargo-args", "windows-latest", "--bundle-args", "windows-latest"]))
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
    expect(expectedInstallerNames(beta)).toHaveLength(12);
    expect(expectedInstallerNames(beta).some((name) => name.endsWith(".rpm"))).toBe(false);
    expect(expectedInstallerNames("0.2.0")).toHaveLength(14);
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
    expect(declaredBinaryNames(cargo).sort()).toEqual([
      "waylode",
      "waylode-browserd",
      "waylode-github-app",
      "waylode-hook",
      "waylode-mcp",
      "waylode-ptyd",
      "wayloded",
    ]);
  });
});

/** Builders for the installer layouts the bundle check opens. */
const VERSION = "1.2.3";
const BINS = ["waylode", "waylode-browserd", "waylode-github-app", "waylode-hook", "waylode-mcp", "waylode-ptyd", "wayloded"];
const WINDOWS_BINS = BINS.filter((bin) => !UNIX_ONLY_BINARIES.has(bin));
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

type Extracted = Record<string, Buffer | { data: Buffer; mode?: number } | { symlink: string } | { hardlink: string }>;

/** A scratch dir holding all thirteen bundled installers, with per-asset overrides. */
async function bundles(overrides: Record<string, Buffer | Extracted> = {}, bins = BINS) {
  const dir = await mkdtemp(path.join(tmpdir(), "waylode-bundles-"));
  tempDirs.push(dir);
  const files: Record<string, string> = {};
  const extracted = new Map<string, Extracted>();
  for (const spec of bundleSpecs(VERSION)) {
    const target = path.join(dir, spec.asset);
    files[spec.asset] = target;
    const override = overrides[spec.asset];
    if (spec.format === "app-tar") {
      const body = override instanceof Buffer ? override
        : gzipSync(tarball(
          tarEntry("./Waylode.app/Contents/Info.plist", infoPlist(), { mode: 0o644 }),
          ...bins.map((bin) => tarEntry(`./Waylode.app/Contents/MacOS/${bin}`, universal())),
        ));
      writeFileSync(target, body);
    } else if (spec.format === "cli-tar") {
      const machine = spec.arch === "arm64" ? 0xb7 : 0x3e;
      const body = override instanceof Buffer ? override
        : gzipSync(tarball(
          tarEntry("waylode-mcp", elf(machine)),
          tarEntry("waylode-hook", elf(machine)),
          tarEntry("LICENSE", Buffer.from("MIT OR Apache-2.0\n"), { mode: 0o644 }),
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
    } else if (spec.format === "rpm" || spec.format === "appimage") {
      writeFileSync(target, override instanceof Buffer ? override : "installer");
      const machine = spec.arch === "arm64" ? 0xb7 : 0x3e;
      const layout = override === undefined || Buffer.isBuffer(override) ? undefined : override;
      extracted.set(target, layout ?? Object.fromEntries(bins.map((bin) => [`usr/bin/${bin}`, { data: elf(machine), mode: 0o755 }])));
    } else {
      writeFileSync(target, "installer");
      const machine = spec.arch === "arm64" ? 0xaa64 : 0x8664;
      const id = (bin: string) => (spec.format === "msi" ? (bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`) : `${bin}.exe`);
      const layout = override === undefined || Buffer.isBuffer(override) ? undefined : override;
      const winBins = bins.filter((bin) => !UNIX_ONLY_BINARIES.has(bin));
      extracted.set(target, layout ?? Object.fromEntries(winBins.map((bin) => [id(bin), pe(machine)])));
    }
  }
  const extract = (archive: string, outDir: string) => {
    const layout = extracted.get(archive);
    if (!layout) throw new Error(`unexpected archive ${archive}`);
    // Reported as well as written: Windows keeps no permission bits on disk.
    const modes = new Map<string, number>();
    for (const [name, content] of Object.entries(layout)) {
      const dest = path.join(outDir, name);
      mkdirSync(path.dirname(dest), { recursive: true });
      if (Buffer.isBuffer(content)) writeFileSync(dest, content);
      else if ("data" in content) {
        writeFileSync(dest, content.data, content.mode === undefined ? undefined : { mode: content.mode });
        if (content.mode !== undefined) modes.set(name, content.mode);
      } else if ("symlink" in content) symlinkSync(content.symlink, dest);
      else linkSync(path.join(outDir, content.hardlink), dest);
    }
    return { modes };
  };
  return { files, extract, dir };
}
const check = (made: Awaited<ReturnType<typeof bundles>>, binaries = BINS, extra: Record<string, unknown> = {}) =>
  inspectBundleContents({ version: VERSION, binaries, files: made.files, extract: made.extract, ...extra });
const MAC = `Waylode_${VERSION}_universal.app.tar.gz`;
const DEB = `Waylode_${VERSION}_amd64.deb`;
const DEB_ARM = `Waylode_${VERSION}_arm64.deb`;
const RPM = `Waylode-${VERSION}-1.x86_64.rpm`;
const RPM_ARM = `Waylode-${VERSION}-1.aarch64.rpm`;
const APPIMAGE = `Waylode_${VERSION}_amd64.AppImage`;
const APPIMAGE_ARM = `Waylode_${VERSION}_aarch64.AppImage`;
const MSI = `Waylode_${VERSION}_x64_en-US.msi`;
const MSI_ARM = `Waylode_${VERSION}_arm64_en-US.msi`;
const NSIS = `Waylode_${VERSION}_x64-setup.exe`;
const NSIS_ARM = `Waylode_${VERSION}_arm64-setup.exe`;
const CLI_X64 = `waylode-cli_${VERSION}_linux_x86_64.tar.gz`;
const CLI_ARM = `waylode-cli_${VERSION}_linux_aarch64.tar.gz`;
const macTar = (...entries: Buffer[]) => gzipSync(tarball(...entries));
const macBin = (bin: string, data = universal(), opts = {}) => tarEntry(`Waylode.app/Contents/MacOS/${bin}`, data, opts);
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
      extract: (archive, outDir) => { const unpacked = outside.extract(archive, outDir); symlinkSync("/etc", path.join(outDir, "escape")); return unpacked; },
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
        return made.extract(archive, outDir);
      },
    });
    // The app.tar.gz runs in-process (1), then RPM x64 takes 300ms (2), deb x64
    // runs in-process (3), AppImage x64 takes 300ms (4), and the next extracted
    // installer (RPM arm64) finds nothing left in the 500ms budget.
    expect(granted).toEqual([500, 200]);
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(true);
    expect(result.opened).toHaveLength(4);
    expect(result.violations).toEqual(["bundle check budget exhausted after 4 of 13 bundles"]);
  });

  it("calls an extractor killed by a budget-clamped timeout the budget running out, not an unreadable installer", async () => {
    const made = await bundles();
    const result = inspectBundleContents({
      version: VERSION, binaries: BINS, files: made.files,
      extract: () => { throw new BudgetExhausted(); },
    });
    expect(result.violations).toEqual(["bundle check budget exhausted after 1 of 13 bundles"]);
  });
});

describe("bundle contents", () => {
  it("opens all thirteen non-dmg bundled installers, derived from the release matrix", () => {
    const specs = bundleSpecs(VERSION);
    expect(specs.map((spec) => spec.asset).sort()).toEqual([MAC, DEB, DEB_ARM, RPM, RPM_ARM, APPIMAGE, APPIMAGE_ARM, MSI, MSI_ARM, NSIS, NSIS_ARM, CLI_X64, CLI_ARM].sort());
    for (const spec of specs) expect(expectedInstallerNames(VERSION)).toContain(spec.asset);
    expect(specs.filter((spec) => spec.arch === "arm64")).toHaveLength(6);
  });

  it("passes when every installer holds every binary, and states what was not opened", async () => {
    const result = check(await bundles());
    expect(result.violations).toEqual([]);
    expect(result.ok).toBe(true);
    expect(result.opened).toHaveLength(13);
    expect(result.coverage).toBe("opened 13 of 14 installers; dmg is not opened");
  });

  it("names the binary and the installer when one is missing from each format", async () => {
    const made = await bundles({
      [MAC]: macTar(...allMacBins("waylode-hook")),
      [DEB]: debOf("data.tar.gz", gzipSync(tarball(...BINS.filter((bin) => bin !== "waylode-hook").map((bin) => tarEntry(`./usr/bin/${bin}`, elf(0x3e)))))),
      [RPM]: Object.fromEntries(BINS.filter((bin) => bin !== "waylode-hook").map((bin) => [`usr/bin/${bin}`, { data: elf(0x3e), mode: 0o755 }])),
      [APPIMAGE_ARM]: Object.fromEntries(BINS.filter((bin) => bin !== "waylode-hook").map((bin) => [`usr/bin/${bin}`, { data: elf(0xb7), mode: 0o755 }])),
      [MSI]: Object.fromEntries(WINDOWS_BINS.filter((bin) => bin !== "waylode-hook").map((bin) => [bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`, pe(0x8664)])),
      [NSIS_ARM]: Object.fromEntries(WINDOWS_BINS.filter((bin) => bin !== "waylode-hook").map((bin) => [`${bin}.exe`, pe(0xaa64)])),
    });
    const result = check(made);
    expect(result.ok).toBe(false);
    expect(result.invalid).toBe(false);
    expect(result.violations).toEqual([
      `${MAC}: missing: waylode-hook`,
      `${RPM}: missing: waylode-hook`,
      `${DEB}: missing: waylode-hook`,
      `${APPIMAGE_ARM}: missing: waylode-hook`,
      `${MSI}: missing: waylode-hook`,
      `${NSIS_ARM}: missing: waylode-hook`,
    ]);
  });

  it("requires a sixth [[bin]] the moment one is declared", async () => {
    const result = check(await bundles(), [...BINS, "waylode-newtool"]);
    expect(result.violations).toHaveLength(11);
    expect(result.violations.every((violation) => violation.endsWith(": missing: waylode-newtool"))).toBe(true);
  });

  it("refuses an installer that was not provided rather than skipping it", async () => {
    const made = await bundles();
    const { [DEB]: _omitted, ...rest } = made.files;
    const result = inspectBundleContents({ version: VERSION, binaries: BINS, files: rest, extract: made.extract });
    expect(result.ok).toBe(false);
    expect(result.violations).toEqual([`missing: ${DEB} was not provided for inspection`]);
    expect(result.opened).toHaveLength(12);
  });

  describe("Linux CLI tarballs", () => {
    it("verifies executable ELF headers, matching architecture, LICENSE, safe paths, and no source maps", async () => {
      const wrongArch = check(await bundles({
        [CLI_X64]: gzipSync(tarball(
          tarEntry("waylode-mcp", elf(0xb7)),
          tarEntry("waylode-hook", elf(0x3e)),
          tarEntry("LICENSE", Buffer.from("MIT\n"), { mode: 0o644 }),
        )),
        [CLI_ARM]: gzipSync(tarball(
          tarEntry("waylode-mcp", elf(0xb7), { mode: 0o644 }),
          tarEntry("waylode-hook", elf(0x3e)),
          tarEntry("LICENSE", Buffer.from("MIT\n"), { mode: 0o644 }),
        )),
      }));
      expect(wrongArch.ok).toBe(false);
      expect(wrongArch.violations).toEqual([
        `${CLI_X64}: wrong-arch: waylode-mcp`,
        `${CLI_ARM}: not-executable: waylode-mcp`,
        `${CLI_ARM}: wrong-arch: waylode-hook`,
      ]);

      const missingAndLeaky = check(await bundles({
        [CLI_X64]: gzipSync(tarball(
          tarEntry("waylode-mcp", elf(0x3e)),
          tarEntry("../escape", Buffer.from("x"), { mode: 0o644 }),
          tarEntry("leak.js.map", Buffer.from("{}"), { mode: 0o644 }),
        )),
      }));
      expect(missingAndLeaky.ok).toBe(false);
      expect(missingAndLeaky.violations).toEqual([
        `${CLI_X64}: unsafe-path: ../escape`,
        `${CLI_X64}: missing: LICENSE`,
        `${CLI_X64}: sourcemap: leak.js.map`,
        `${CLI_X64}: missing: waylode-hook`,
      ]);
    });
  });

  describe("architecture", () => {
    it("fails a thin Mach-O in the universal archive, in either arch", async () => {
      for (const thin of [fat([ARM64]), fat([X86_64]), fat([ARM64, X86_64, 7]), fat([ARM64, ARM64]), elf(0x3e)]) {
        const result = check(await bundles({ [MAC]: macTar(...allMacBins("wayloded"), macBin("wayloded", thin)) }));
        expect(result.violations, String(thin.subarray(0, 12).toString("hex"))).toEqual([`${MAC}: wrong-arch: wayloded`]);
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
      const layout = (machine: number, msi: boolean, bad: number) => Object.fromEntries(WINDOWS_BINS.map((bin) =>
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
        ["not-executable", macBin("waylode-hook", universal(), { mode: 0o644 })],
        ["not-regular", tarEntry("Waylode.app/Contents/MacOS/waylode-hook", Buffer.alloc(0), { type: "5" })],
      ];
      for (const [violation, entry] of cases) {
        expect(check(await bundles({ [MAC]: only(entry) })).violations, violation).toEqual([`${MAC}: ${violation}: waylode-hook`]);
      }
    });

    it("fails a binary listed twice, however the second copy is spelled", async () => {
      const dup = check(await bundles({ [MAC]: macTar(...allMacBins(), tarEntry("./Waylode.app/Contents/MacOS/waylode-hook", universal())) }));
      expect(dup.violations).toEqual([`${MAC}: duplicate: waylode-hook`]);
    });

    it("fails a path that climbs out of the archive", async () => {
      const result = check(await bundles({ [MAC]: macTar(...allMacBins(), tarEntry("Waylode.app/../../evil", universal())) }));
      expect(result.violations).toEqual([`${MAC}: unsafe-path: Waylode.app/../../evil`]);
    });

    it("counts the path an extractor would write: a pax path counts, and a decoy header name does not", async () => {
      const smuggled = paxEntry({ path: "Waylode.app/Contents/MacOS/waylode-hook" }, "decoy", universal());
      expect(check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), smuggled) })).violations).toEqual([]);
      const redirected = paxEntry({ path: "somewhere/else" }, "Waylode.app/Contents/MacOS/waylode-hook", universal());
      expect(check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), redirected) })).violations).toEqual([`${MAC}: missing: waylode-hook`]);
    });

    it("reads a GNU long name", async () => {
      const longName = `Waylode.app/Contents/MacOS/${"x".repeat(120)}`;
      const entry = Buffer.concat([
        tarEntry("././@LongLink", Buffer.from(`Waylode.app/Contents/MacOS/waylode-hook\0`), { type: "L", mode: 0o644 }),
        tarEntry(longName.slice(0, 100), universal()),
      ]);
      expect(check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), entry) })).violations).toEqual([]);
    });

    it("refuses an archive whose sizes lie, whose checksum is wrong, or that never ends", async () => {
      const lying = macTar(...allMacBins("waylode-hook"), tarEntry("Waylode.app/Contents/MacOS/waylode-hook", universal(), { declaredSize: 4_000_000 }));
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
      const layout: Extracted = Object.fromEntries(WINDOWS_BINS.map((bin) => [bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`, pe(0x8664)]));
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

    it("finds NSIS binaries by their own file names, fails a duplicate, and rejects waylode-ptyd in Windows installers", async () => {
      const layout = (extra: Extracted = {}): Extracted => ({ ...Object.fromEntries(WINDOWS_BINS.map((bin) => [`${bin}.exe`, pe(0x8664)])), ...extra });
      expect(check(await bundles({ [NSIS]: layout() })).violations).toEqual([]);
      expect(check(await bundles({ [NSIS]: layout({ "waylode-mcp_1.exe": pe(0x8664) }) })).violations).toEqual([`${NSIS}: duplicate: waylode-mcp`]);
      const { "waylode-hook.exe": _gone, ...without } = layout();
      expect(check(await bundles({ [NSIS]: without })).violations).toEqual([`${NSIS}: missing: waylode-hook`]);
      expect(check(await bundles({ [NSIS]: layout({ "waylode-ptyd.exe": pe(0x8664) }) })).violations).toEqual([`${NSIS}: unexpected: waylode-ptyd`]);
      expect(check(await bundles({ [MSI]: msiLayout((l) => { l.Bin_waylode_ptyd = pe(0x8664); }) })).violations).toEqual([`${MSI}: unexpected: waylode-ptyd`]);
    });

    it("exits through a thrown error, never a pass, when an extraction tool is missing", async () => {
      const made = await bundles();
      const missing = Object.assign(new Error("spawn 7z ENOENT"), { code: "ENOENT" });
      const result = inspectBundleContents({ version: VERSION, binaries: BINS, files: made.files, extract: () => { throw missing; } });
      expect(result.ok).toBe(false);
      expect(result.invalid).toBe(true);
      expect(result.violations).toHaveLength(8);
      expect(result.violations[0]).toContain("cannot be opened: spawn 7z ENOENT");
    });
  });

  describe("rpm and AppImage installers", () => {
    it("fails wrong-arch, non-executable, symlink, empty, and sourcemap violations in RPM and AppImage", async () => {
      const linuxLayout = (machine: number, mutate: (layout: Extracted) => void): Extracted => {
        const layout: Extracted = Object.fromEntries(BINS.map((bin) => [`usr/bin/${bin}`, { data: elf(machine), mode: 0o755 }]));
        mutate(layout);
        return layout;
      };
      const result = check(await bundles({
        [RPM]: linuxLayout(0x3e, (layout) => {
          layout["usr/bin/wayloded"] = { data: elf(0xb7), mode: 0o755 };
          layout["usr/bin/waylode-mcp"] = { data: elf(0x3e), mode: 0o644 };
          layout["usr/share/waylode/leak.js.map"] = Buffer.from("{}");
        }),
        [APPIMAGE_ARM]: linuxLayout(0xb7, (layout) => {
          layout["usr/bin/waylode-hook"] = { symlink: "waylode" };
          layout["usr/bin/waylode-ptyd"] = { data: Buffer.alloc(0), mode: 0o755 };
          layout["usr/share/waylode/app.js"] = Buffer.from("console.log(1);\n//# sourceMappingURL=app.js.map\n");
        }),
      }));
      expect(result.ok).toBe(false);
      expect(result.invalid).toBe(false);
      expect(result.violations).toEqual([
        `${RPM}: not-executable: waylode-mcp`,
        `${RPM}: wrong-arch: wayloded`,
        `${RPM}: sourcemap: usr/share/waylode/leak.js.map`,
        `${APPIMAGE_ARM}: symlink: waylode-hook`,
        `${APPIMAGE_ARM}: empty: waylode-ptyd`,
        `${APPIMAGE_ARM}: sourcemap-ref: usr/share/waylode/app.js`,
      ]);
    });

    it("finds the SquashFS offset of a Type 2 AppImage without executing it", () => {
      const dir = mkdtempSync(path.join(tmpdir(), "waylode-appimage-offset-"));
      tempDirs.push(dir);
      const makeElfWithSquashfs = (elfEnd: number, padding = 0): string => {
        const file = path.join(dir, `test-${elfEnd}-${padding}.AppImage`);
        const header = Buffer.alloc(elfEnd + padding + 64);
        header.writeUInt32BE(0x7f454c46, 0);
        header[4] = 2;
        header[5] = 1;
        header.writeBigUInt64LE(BigInt(elfEnd - 64), 40);
        header.writeUInt16LE(64, 58);
        header.writeUInt16LE(1, 60);
        header.write("hsqs", elfEnd + padding, "ascii");
        header.writeUInt16LE(4, elfEnd + padding + 28);
        header.writeUInt16LE(0, elfEnd + padding + 30);
        writeFileSync(file, header);
        return file;
      };
      expect(findAppImageSquashfsOffset(makeElfWithSquashfs(256, 0))).toBe(256);
      expect(findAppImageSquashfsOffset(makeElfWithSquashfs(256, 48))).toBe(304);

      const noSquash = path.join(dir, "no-squash.AppImage");
      const rawElf = Buffer.alloc(256);
      rawElf.writeUInt32BE(0x7f454c46, 0);
      rawElf[4] = 2;
      rawElf[5] = 1;
      rawElf.writeBigUInt64LE(128n, 40);
      rawElf.writeUInt16LE(64, 58);
      rawElf.writeUInt16LE(1, 60);
      writeFileSync(noSquash, rawElf);
      expect(() => findAppImageSquashfsOffset(noSquash)).toThrow(/no SquashFS payload/);

      const notElf = path.join(dir, "not-elf.AppImage");
      writeFileSync(notElf, Buffer.alloc(128));
      expect(() => findAppImageSquashfsOffset(notElf)).toThrow(/not a 64-bit little-endian ELF/);
    });

    it.skipIf(process.platform === "win32")("runs rpm2cpio + cpio with credentialFreeEnv and blocks unsafe cpio paths before extraction", () => {
      const dir = mkdtempSync(path.join(tmpdir(), "waylode-stub-rpm-"));
      tempDirs.push(dir);
      const envFile = path.join(dir, "env.txt");
      const extractedMark = path.join(dir, "extracted");
      writeFileSync(path.join(dir, "rpm2cpio"), `#!/bin/bash\nenv >> "${envFile}"\nprintf 'fake-cpio'\n`, { mode: 0o755 });
      writeFileSync(
        path.join(dir, "cpio"),
        `#!/bin/bash\nenv >> "${envFile}"\nif [ "$1" = "-t" ]; then cat "$FAKE_CPIO_LIST"; exit 0; fi\ntouch "${extractedMark}"\n`,
        { mode: 0o755 },
      );
      const outDir = path.join(dir, "out");
      mkdirSync(outDir, { recursive: true });
      const prev = { path: process.env.PATH, list: process.env.FAKE_CPIO_LIST, token: process.env.GH_TOKEN };
      process.env.PATH = `${dir}${path.delimiter}${process.env.PATH ?? ""}`;
      process.env.GH_TOKEN = "ghs_must_not_reach_rpm_tools";
      try {
        writeFileSync(path.join(dir, "list.txt"), "./usr/bin/waylode\n../escape\n");
        process.env.FAKE_CPIO_LIST = path.join(dir, "list.txt");
        expect(() => extractWithRpm2Cpio(path.join(dir, "a.rpm"), outDir)).toThrow(/unsafe path/);
        expect(existsSync(extractedMark)).toBe(false);

        writeFileSync(path.join(dir, "list.txt"), "./usr/bin/waylode\n");
        extractWithRpm2Cpio(path.join(dir, "a.rpm"), outDir);
        expect(existsSync(extractedMark)).toBe(true);
        const env = readFileSync(envFile, "utf8");
        expect(env).not.toContain("ghs_must_not_reach_rpm_tools");
      } finally {
        process.env.PATH = prev.path;
        for (const [key, val] of [["FAKE_CPIO_LIST", prev.list], ["GH_TOKEN", prev.token]] as const) {
          if (val === undefined) delete process.env[key];
          else process.env[key] = val;
        }
      }
    });

    it.skipIf(process.platform === "win32")("runs unsquashfs with -offset and credentialFreeEnv and blocks unsafe SquashFS paths before extraction", () => {
      const dir = mkdtempSync(path.join(tmpdir(), "waylode-stub-squash-"));
      tempDirs.push(dir);
      const appImage = path.join(dir, "test.AppImage");
      const buf = Buffer.alloc(320);
      buf.writeUInt32BE(0x7f454c46, 0);
      buf[4] = 2;
      buf[5] = 1;
      buf.writeBigUInt64LE(192n, 40);
      buf.writeUInt16LE(64, 58);
      buf.writeUInt16LE(1, 60);
      buf.write("hsqs", 256, "ascii");
      writeFileSync(appImage, buf);

      const envFile = path.join(dir, "env.txt");
      const argsFile = path.join(dir, "args.txt");
      const extractedMark = path.join(dir, "extracted");
      writeFileSync(
        path.join(dir, "unsquashfs"),
        `#!/bin/bash\nenv >> "${envFile}"\necho "$@" >> "${argsFile}"\nfor a in "$@"; do if [ "$a" = "-l" ]; then cat "$FAKE_SQUASH_LIST"; exit 0; fi; done\ntouch "${extractedMark}"\n`,
        { mode: 0o755 },
      );
      const outDir = path.join(dir, "out");
      mkdirSync(outDir, { recursive: true });
      const prev = { path: process.env.PATH, list: process.env.FAKE_SQUASH_LIST, token: process.env.GH_TOKEN };
      process.env.PATH = `${dir}${path.delimiter}${process.env.PATH ?? ""}`;
      process.env.GH_TOKEN = "ghs_must_not_reach_unsquashfs";
      try {
        writeFileSync(path.join(dir, "list.txt"), "squashfs-root/usr/bin/waylode\nsquashfs-root/../../escape\n");
        process.env.FAKE_SQUASH_LIST = path.join(dir, "list.txt");
        expect(() => extractWithUnsquashfs(appImage, outDir)).toThrow(/unsafe path/);
        expect(existsSync(extractedMark)).toBe(false);

        writeFileSync(path.join(dir, "list.txt"), "squashfs-root/usr/bin/waylode\n");
        extractWithUnsquashfs(appImage, outDir);
        expect(existsSync(extractedMark)).toBe(true);
        expect(readFileSync(argsFile, "utf8")).toContain("-o 256");
        expect(readFileSync(envFile, "utf8")).not.toContain("ghs_must_not_reach_unsquashfs");
      } finally {
        process.env.PATH = prev.path;
        for (const [key, val] of [["FAKE_SQUASH_LIST", prev.list], ["GH_TOKEN", prev.token]] as const) {
          if (val === undefined) delete process.env[key];
          else process.env[key] = val;
        }
      }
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
          ...Object.fromEntries(WINDOWS_BINS.map((bin) => [`${bin}.exe`, pe(0x8664)])),
          "plugin/leak.js.map": Buffer.from("{}"),
          "plugin/app.js": Buffer.from("export {};\n//# sourceMappingURL=app.js.map\n"),
        },
        [MSI]: {
          ...Object.fromEntries(WINDOWS_BINS.map((bin) => [bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`, pe(0x8664)])),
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
    const noTools = await execFileAsync(process.execPath, [scriptPath, ...args], { env }).catch((error) => error);
    expect(noTools.code).toBe(2);
    expect(String(noTools.stderr)).toContain("7z could not run");
    expect(String(noTools.stderr)).toContain("rpm2cpio could not run");
    for (const asset of [RPM, RPM_ARM, APPIMAGE, APPIMAGE_ARM, MSI, MSI_ARM, NSIS, NSIS_ARM]) await rm(path.join(made.dir, asset));
    const absent = await execFileAsync(process.execPath, [scriptPath, ...args], { env }).catch((error) => error);
    expect(absent.code).toBe(1);
    expect(String(absent.stderr)).toContain(`missing: ${MSI} was not provided`);
    expect(String(absent.stdout)).toContain("opened 5 of 14 installers");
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
    if (archive.endsWith(".rpm") || archive.endsWith(".AppImage")) {
      const machine = archive.includes("aarch64") ? 0xb7 : 0x3e;
      for (const bin of BINS) {
        const dest = path.join(outDir, "usr", "bin", bin);
        mkdirSync(path.dirname(dest), { recursive: true });
        writeFileSync(dest, elf(machine), { mode: 0o755 });
      }
      // Reported as well as written: Windows keeps no permission bits on disk.
      return { modes: new Map(BINS.map((bin) => [`usr/bin/${bin}`, 0o755])) };
    }
    const msi = archive.endsWith(".msi");
    const machine = archive.includes("arm64") ? 0xaa64 : 0x8664;
    for (const bin of WINDOWS_BINS) {
      const id = msi ? (bin === "waylode" ? "Path" : `Bin_${bin.replaceAll("-", "_")}`) : `${bin}.exe`;
      const dest = path.join(outDir, place(bin, id));
      mkdirSync(path.dirname(dest), { recursive: true });
      writeFileSync(dest, pe(machine));
    }
    extraFile?.(outDir);
  };
  const runWindows = async (extract: (archive: string, outDir: string) => void | { modes?: Map<string, number> }, extra: Record<string, unknown> = {}) =>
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
        tarEntry("Waylode.app/Contents/Resources/waylode-hook", universal()),
        tarEntry("Waylode.app//Contents/MacOS/waylode-hook", universal()),
      ]) {
        const result = check(await bundles({ [MAC]: macTar(...allMacBins("waylode-hook"), entry) }));
        expect(result.violations).toEqual([`${MAC}: missing: waylode-hook`]);
      }
    });

    it("HOLDS: a path with spaces and non-ASCII names, and a ustar prefix split, are read", async () => {
      const body = macTar(
        ...allMacBins("waylode-hook"),
        prefixedEntry("Waylode.app/Contents", "MacOS/waylode-hook", universal()),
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
      expect(result.violations.filter((violation) => violation.startsWith(NSIS))).toHaveLength(WINDOWS_BINS.length);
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
  function thinMachO(cpu = ARM64): Buffer {
    const out = Buffer.alloc(32);
    out.writeUInt32LE(0xfeedfacf, 0);
    out.writeUInt32LE(cpu, 4);
    out.writeUInt32LE(2, 12);
    return out;
  }

  function makeApp(mutate?: (appDir: string) => void, bins = BINS, machO: () => Buffer = thinMachO): string {
    const parent = mkdtempSync(path.join(tmpdir(), "waylode-app-"));
    tempDirs.push(parent);
    const appDir = path.join(parent, "Waylode.app");
    mkdirSync(path.join(appDir, "Contents", "MacOS"), { recursive: true });
    mkdirSync(path.join(appDir, "Contents", "Resources", "plugin"), { recursive: true });
    const conf = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8")) as {
      version: string;
      bundle?: { macOS?: { bundleVersion?: string } };
    };
    writeFileSync(
      path.join(appDir, "Contents", "Info.plist"),
      infoPlist(
        conf.version,
        "dev.vbcr.waylode",
        conf.bundle?.macOS?.bundleVersion ?? conf.version,
      ),
    );
    writeFileSync(path.join(appDir, "Contents", "Resources", "plugin", "plugin.json"), '{"name":"waylode"}');
    for (const bin of bins) {
      writeFileSync(path.join(appDir, "Contents", "MacOS", bin), machO(), { mode: 0o755 });
    }
    mutate?.(appDir);
    return appDir;
  }

  it("passes on a clean thin or universal .app bundle and checks universal mode when requested", () => {
    const thinApp = makeApp(undefined, BINS, () => thinMachO(ARM64));
    expect(inspectAppBundle({ appPath: thinApp, binaries: BINS })).toEqual({ ok: true, invalid: false, violations: [] });
    const thinAsUniversal = inspectAppBundle({ appPath: thinApp, binaries: BINS, universal: true });
    expect(thinAsUniversal.ok).toBe(false);
    expect(thinAsUniversal.violations).toEqual(BINS.map((bin) => `wrong-arch: ${bin}`));

    const fatApp = makeApp(undefined, BINS, universal);
    expect(inspectAppBundle({ appPath: fatApp, binaries: BINS, universal: true })).toEqual({ ok: true, invalid: false, violations: [] });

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
        "plist-bundle-version: expected 1.2.3.1, found 8.8.8",
        "plist-identifier: expected dev.vbcr.waylode, found com.legacy.app",
      ],
    });

    const betaApp = makeApp((appDir) => {
      writeFileSync(path.join(appDir, "Contents", "Info.plist"), infoPlist("1.2.3-beta.1", "dev.vbcr.waylode", "1.2.3.1"));
    });
    expect(
      inspectAppBundle({ appPath: betaApp, binaries: BINS, expectedVersion: "1.2.3-beta.1", expectedIdentifier: "dev.vbcr.waylode" }),
    ).toEqual({ ok: true, invalid: false, violations: [] });
  });

  // Info.plist shape for a notarized 0.2.0-beta.2 universal bundle:
  // CFBundleShortVersionString carries the prerelease SemVer while CFBundleVersion
  // carries period-separated integers from bundle.macOS.bundleVersion ("0.2.0.2").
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
    "\t<string>0.2.0.2</string>",
    "</dict>",
    "</plist>",
  ].join("\n");

  it("accepts a prerelease bundle plist with numeric CFBundleVersion and rejects a suffixed CFBundleVersion", () => {
    const real = makeApp((appDir) => {
      writeFileSync(path.join(appDir, "Contents", "Info.plist"), REAL_BETA2_PLIST);
    });
    expect(
      inspectAppBundle({ appPath: real, binaries: BINS, expectedVersion: "0.2.0-beta.2", expectedIdentifier: "dev.vbcr.waylode" }),
    ).toEqual({ ok: true, invalid: false, violations: [] });

    const suffixedBundleVersion = makeApp((appDir) => {
      writeFileSync(
        path.join(appDir, "Contents", "Info.plist"),
        REAL_BETA2_PLIST.replace("<string>0.2.0.2</string>", "<string>0.2.0-beta.2</string>"),
      );
    });
    expect(
      inspectAppBundle({ appPath: suffixedBundleVersion, binaries: BINS, expectedVersion: "0.2.0-beta.2", expectedIdentifier: "dev.vbcr.waylode" }).violations,
    ).toEqual(["plist-bundle-version: expected 0.2.0.2, found 0.2.0-beta.2"]);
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
      "plist-bundle-version: expected 0.2.0, found 0.2.0.2",
    ]);
    expect(check(REAL_BETA2_PLIST, "0.2.0-beta.3")).toEqual([
      "plist-version: expected 0.2.0-beta.3, found 0.2.0-beta.2",
      "plist-bundle-version: expected 0.2.0.3, found 0.2.0.2",
    ]);
    expect(check(REAL_BETA2_PLIST.replace("<string>0.2.0.2</string>\n</dict>", "<string>0.2.0</string>\n</dict>"), "0.2.0-beta.2")).toEqual([
      "plist-bundle-version: expected 0.2.0.2, found 0.2.0",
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

    const universalOnlyErr = await execFileAsync(process.execPath, [scriptPath, "--universal"]).catch((error) => error);
    expect(universalOnlyErr.code).toBe(2);

    const verifySigOnlyErr = await execFileAsync(process.execPath, [scriptPath, "--verify-signature"]).catch((error) => error);
    expect(verifySigOnlyErr.code).toBe(2);
  });

  it("verifies code signatures on macOS when verifySignature is requested", () => {
    const fatApp = makeApp(undefined, BINS, universal);
    const seen: string[] = [];
    const passed = inspectAppBundle({
      appPath: fatApp,
      binaries: BINS,
      universal: true,
      verifySignature: true,
      platform: "darwin",
      codesignVerify: (target) => {
        seen.push(target);
        return { status: 0, stdout: "", stderr: "" };
      },
    });
    expect(passed).toEqual({ ok: true, invalid: false, violations: [] });
    expect(seen).toEqual([fatApp]);

    const badSig = inspectAppBundle({
      appPath: fatApp,
      binaries: BINS,
      universal: true,
      verifySignature: true,
      platform: "darwin",
      codesignVerify: () => ({ status: 1, stdout: "", stderr: "code object is not signed at all\n" }),
    });
    expect(badSig).toEqual({
      ok: false,
      invalid: false,
      violations: ["codesign: code object is not signed at all"],
    });

    const missingTool = inspectAppBundle({
      appPath: fatApp,
      binaries: BINS,
      universal: true,
      verifySignature: true,
      platform: "darwin",
      codesignVerify: () => ({ status: null, stdout: "", stderr: "", error: new Error("spawnSync codesign ENOENT") }),
    });
    expect(missingTool).toEqual({
      ok: false,
      invalid: true,
      violations: ["cannot be opened: codesign could not run: spawnSync codesign ENOENT"],
    });

    const nonDarwin = inspectAppBundle({
      appPath: fatApp,
      binaries: BINS,
      universal: true,
      verifySignature: true,
      platform: "linux",
    });
    expect(nonDarwin.ok).toBe(false);
    expect(nonDarwin.invalid).toBe(true);
    expect(nonDarwin.violations[0]).toContain("requires macOS");
  });
});
