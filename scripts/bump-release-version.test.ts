import { execFile } from "node:child_process";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";
import {
  bumpReleaseVersion,
  main,
  parseArgs,
  promoteChangelog,
  rewriteCargoLockVersion,
  rewriteCargoTomlVersion,
  usage,
  validateTargetVersion,
} from "./bump-release-version.mjs";
import {
  BETA_BUNDLE_TARGETS,
  CRATE_NAME,
  defaultSources,
  runVersionCheck,
} from "./check-release-version.mjs";

const execFileAsync = promisify(execFile);
const scriptPath = fileURLToPath(new URL("./bump-release-version.mjs", import.meta.url));
const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

async function scratchRepo(prefix: string, initial = "0.4.0-beta.1") {
  const dir = await mkdtemp(path.join(tmpdir(), `waylode-bump-${prefix}-`));
  tempDirs.push(dir);
  const isBeta = initial.includes("-beta.");
  const betaNum = isBeta ? initial.split("-beta.")[1] : null;
  const core = initial.split("-")[0];

  await mkdir(path.join(dir, "src-tauri", "crates", "waylode-protocol"), { recursive: true });
  await mkdir(path.join(dir, "src-tauri", "crates", "waylode-vt"), { recursive: true });
  await mkdir(path.join(dir, "apps", "mobile", "plugins", "templates", "ios"), { recursive: true });
  await mkdir(path.join(dir, "packages", "waylode-core"), { recursive: true });
  await mkdir(path.join(dir, "crates", "waylode-worktree"), { recursive: true });
  await mkdir(path.join(dir, "crates", "waylode-gate-proxy"), { recursive: true });
  await mkdir(path.join(dir, "plugins", "waylode", ".claude-plugin"), { recursive: true });
  await mkdir(path.join(dir, "plugins", "waylode", ".codex-plugin"), { recursive: true });
  await mkdir(path.join(dir, "plugins", "waylode", ".cursor-plugin"), { recursive: true });
  await mkdir(path.join(dir, ".claude-plugin"), { recursive: true });
  await mkdir(path.join(dir, "docs"), { recursive: true });

  await writeFile(
    path.join(dir, "package.json"),
    `${JSON.stringify({ name: CRATE_NAME, version: initial }, null, 2)}\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "tauri.conf.json"),
    `${JSON.stringify(
      {
        productName: "Waylode",
        version: initial,
        identifier: "dev.vbcr.waylode",
        bundle: {
          windows: {
            wix: {
              ...(betaNum ? { version: `${core}.${betaNum}` } : {}),
              upgradeCode: "b6ba8858-9476-58c2-a749-8f985b9a9d0a",
            },
          },
          targets: isBeta ? [...BETA_BUNDLE_TARGETS] : "all",
        },
      },
      null,
      2,
    )}\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "Cargo.toml"),
    `[package]\nname = "${CRATE_NAME}"\nversion = "${initial}"\nedition = "2021"\n\n[dependencies]\nserde = "1.0"\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "Cargo.lock"),
    `version = 4\n\n[[package]]\nname = "${CRATE_NAME}"\nversion = "${initial}"\ndependencies = [\n "waylode-protocol",\n]\n\n[[package]]\nname = "waylode-protocol"\nversion = "${initial}"\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "crates", "waylode-protocol", "Cargo.toml"),
    `[package]\nname = "waylode-protocol"\nversion = "${initial}"\nedition = "2021"\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "crates", "waylode-protocol", "Cargo.lock"),
    `version = 4\n\n[[package]]\nname = "waylode-protocol"\nversion = "${initial}"\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "crates", "waylode-vt", "Cargo.toml"),
    `[package]\nname = "waylode-vt"\nversion = "${initial}"\nedition = "2021"\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "crates", "waylode-vt", "Cargo.lock"),
    `version = 4\n\n[[package]]\nname = "waylode-vt"\nversion = "${initial}"\n`,
  );
  await writeFile(
    path.join(dir, "apps", "mobile", "package.json"),
    `${JSON.stringify({ name: "@waylode/mobile", version: initial }, null, 2)}\n`,
  );
  await writeFile(
    path.join(dir, "apps", "mobile", "app.config.ts"),
    `export const WAYLODE_OTA_RUNTIME_VERSION = "expo-sdk-58";\nexport const config = {\n  version: "${initial}",\n  runtimeVersion: WAYLODE_OTA_RUNTIME_VERSION,\n};\n`,
  );
  await writeFile(
    path.join(dir, "apps", "mobile", "plugins", "templates", "ios", "Info.plist"),
    `<plist><dict>\n  <key>CFBundleShortVersionString</key>\n  <string>${core}</string>\n</dict></plist>\n`,
  );
  await writeFile(
    path.join(dir, "packages", "waylode-core", "package.json"),
    `${JSON.stringify({ name: "@waylode/core", version: initial }, null, 2)}\n`,
  );
  await writeFile(
    path.join(dir, "crates", "waylode-worktree", "Cargo.toml"),
    `[package]\nname = "waylode-worktree"\nversion = "${initial}"\nedition = "2021"\n`,
  );
  await writeFile(
    path.join(dir, "crates", "waylode-worktree", "Cargo.lock"),
    `version = 4\n\n[[package]]\nname = "${CRATE_NAME}"\nversion = "${initial}"\n\n[[package]]\nname = "waylode-protocol"\nversion = "${initial}"\n\n[[package]]\nname = "waylode-worktree"\nversion = "${initial}"\n`,
  );
  // Its lock never records the app crate, so only its name finds it.
  await writeFile(
    path.join(dir, "crates", "waylode-gate-proxy", "Cargo.toml"),
    `[package]\nname = "waylode-gate-proxy"\nversion = "${initial}"\nedition = "2021"\n`,
  );
  await writeFile(
    path.join(dir, "crates", "waylode-gate-proxy", "Cargo.lock"),
    `version = 4\n\n[[package]]\nname = "waylode-gate-proxy"\nversion = "${initial}"\n`,
  );
  for (const rel of [
    "plugins/waylode/plugin.json",
    "plugins/waylode/.claude-plugin/plugin.json",
    "plugins/waylode/.codex-plugin/plugin.json",
    "plugins/waylode/.cursor-plugin/plugin.json",
  ]) {
    await writeFile(
      path.join(dir, rel),
      `${JSON.stringify({ name: CRATE_NAME, version: initial }, null, 2)}\n`,
    );
  }
  await writeFile(
    path.join(dir, ".claude-plugin", "marketplace.json"),
    `${JSON.stringify({ name: "waylode", plugins: [{ name: "waylode", source: "./plugins/waylode" }] }, null, 2)}\n`,
  );
  await writeFile(
    path.join(dir, "CHANGELOG.md"),
    `# Changelog\n\n## [Unreleased]\n\n### Added\n\n- New release tooling\n\n## [${initial}] - 2026-11-18\n\n- Initial beta\n`,
  );
  await writeFile(
    path.join(dir, "README.md"),
    `Download [v${initial}](https://github.com/bharathvbcr/GitPulse/releases/tag/v${initial}).\n`,
  );
  return dir;
}

describe("bump-release-version", () => {
  it("validates release versions and enforces MSI numeric limits", () => {
    expect(validateTargetVersion("0.4.0-beta.2")).toEqual({ ok: true, version: "0.4.0-beta.2", beta: 2 });
    expect(validateTargetVersion("v1.2.3")).toEqual({ ok: true, version: "1.2.3", beta: null });
    expect(validateTargetVersion("1.2.3-rc.1").ok).toBe(false);
    expect(validateTargetVersion("256.0.0").ok).toBe(false);
    expect(validateTargetVersion("1.256.0").ok).toBe(false);
    expect(validateTargetVersion("1.2.65536").ok).toBe(false);
    expect(validateTargetVersion("1.2.3-beta.65536").ok).toBe(false);
    expect(validateTargetVersion("1.2.3-beta.0").ok).toBe(false);
  });

  it("bumps beta -> beta across every manifest, companion crate, lockfile, and WiX version", async () => {
    const dir = await scratchRepo("beta-to-beta", "0.4.0-beta.1");
    const result = bumpReleaseVersion({ root: dir, version: "0.4.0-beta.2" });
    expect(result.ok).toBe(true);
    expect(result.channel).toBe("beta");
    expect(result.wixVersion).toBe("0.4.0.2");
    expect(result.bundleTargets).toEqual([...BETA_BUNDLE_TARGETS]);
    expect(result.docReferences).toEqual([{ file: "README.md", line: 1, tag: "v0.4.0-beta.1" }]);

    const tauri = JSON.parse(await readFile(path.join(dir, "src-tauri", "tauri.conf.json"), "utf8"));
    expect(tauri.version).toBe("0.4.0-beta.2");
    expect(tauri.bundle.windows.wix.version).toBe("0.4.0.2");
    expect(tauri.bundle.windows.wix.upgradeCode).toBe("b6ba8858-9476-58c2-a749-8f985b9a9d0a");
    expect(tauri.bundle.targets).toEqual([...BETA_BUNDLE_TARGETS]);

    expect(await readFile(path.join(dir, "crates", "waylode-gate-proxy", "Cargo.toml"), "utf8")).toContain(
      'version = "0.4.0-beta.2"',
    );
    expect(await readFile(path.join(dir, "crates", "waylode-gate-proxy", "Cargo.lock"), "utf8")).toContain(
      'name = "waylode-gate-proxy"\nversion = "0.4.0-beta.2"',
    );
    expect(JSON.parse(await readFile(path.join(dir, "apps", "mobile", "package.json"), "utf8")).version).toBe("0.4.0-beta.2");
    expect(JSON.parse(await readFile(path.join(dir, "packages", "waylode-core", "package.json"), "utf8")).version).toBe("0.4.0-beta.2");
    const appConfig = await readFile(path.join(dir, "apps", "mobile", "app.config.ts"), "utf8");
    expect(appConfig).toContain('version: "0.4.0-beta.2"');
    expect(appConfig).toContain("runtimeVersion: WAYLODE_OTA_RUNTIME_VERSION");
    expect(await readFile(path.join(dir, "apps", "mobile", "plugins", "templates", "ios", "Info.plist"), "utf8")).toContain(
      "<string>0.4.0</string>",
    );
    expect(await readFile(path.join(dir, "src-tauri", "crates", "waylode-protocol", "Cargo.toml"), "utf8")).toContain(
      'version = "0.4.0-beta.2"',
    );
    expect(await readFile(path.join(dir, "src-tauri", "crates", "waylode-vt", "Cargo.toml"), "utf8")).toContain(
      'version = "0.4.0-beta.2"',
    );
    expect(runVersionCheck({ sources: defaultSources(dir), tag: "v0.4.0-beta.2" }).ok).toBe(true);
  });

  it("bumps beta -> stable, removing wix.version while preserving upgradeCode and restoring bundle.targets = 'all'", async () => {
    const dir = await scratchRepo("beta-to-stable", "0.4.0-beta.2");
    const result = bumpReleaseVersion({
      root: dir,
      version: "v0.4.0",
      promoteChangelog: true,
      date: "2026-12-01",
    });
    expect(result.ok).toBe(true);
    expect(result.channel).toBe("stable");
    expect(result.wixVersion).toBeNull();
    expect(result.bundleTargets).toBe("all");
    expect(result.updated).toContain("CHANGELOG.md");

    const tauri = JSON.parse(await readFile(path.join(dir, "src-tauri", "tauri.conf.json"), "utf8"));
    expect(tauri.version).toBe("0.4.0");
    expect(tauri.bundle.windows.wix.version).toBeUndefined();
    expect(tauri.bundle.windows.wix.upgradeCode).toBe("b6ba8858-9476-58c2-a749-8f985b9a9d0a");
    expect(tauri.bundle.targets).toBe("all");

    const changelog = await readFile(path.join(dir, "CHANGELOG.md"), "utf8");
    expect(changelog).toContain("## [Unreleased]\n\n## [0.4.0] - 2026-12-01\n\n### Added\n\n- New release tooling");

    expect(runVersionCheck({ sources: defaultSources(dir), tag: "v0.4.0" }).ok).toBe(true);
  });

  it("bumps stable -> beta, adding wix.version and switching bundle.targets to BETA_BUNDLE_TARGETS", async () => {
    const dir = await scratchRepo("stable-to-beta", "0.4.0");
    const result = bumpReleaseVersion({ root: dir, version: "0.5.0-beta.1" });
    expect(result.ok).toBe(true);
    expect(result.wixVersion).toBe("0.5.0.1");
    expect(result.bundleTargets).toEqual([...BETA_BUNDLE_TARGETS]);

    const tauri = JSON.parse(await readFile(path.join(dir, "src-tauri", "tauri.conf.json"), "utf8"));
    expect(tauri.bundle.windows.wix.version).toBe("0.5.0.1");
    expect(tauri.bundle.windows.wix.upgradeCode).toBe("b6ba8858-9476-58c2-a749-8f985b9a9d0a");
    expect(tauri.bundle.targets).toEqual([...BETA_BUNDLE_TARGETS]);

    expect(runVersionCheck({ sources: defaultSources(dir), tag: "v0.5.0-beta.1" }).ok).toBe(true);
  });

  it("leaves every file untouched under --dry-run", async () => {
    const dir = await scratchRepo("dry-run", "0.4.0-beta.1");
    const beforePkg = await readFile(path.join(dir, "package.json"), "utf8");
    const result = bumpReleaseVersion({ root: dir, version: "0.4.0", dryRun: true });
    expect(result.ok).toBe(true);
    expect(result.dryRun).toBe(true);
    expect(result.updated.length).toBeGreaterThanOrEqual(8);
    expect(await readFile(path.join(dir, "package.json"), "utf8")).toBe(beforePkg);
  });

  it("refuses empty or duplicate changelog promotion", () => {
    expect(() =>
      promoteChangelog("# Changelog\n\n## [Unreleased]\n\n## [0.4.0] - 2026-11-18\n\n- x\n", "0.5.0", "2026-12-01"),
    ).toThrow(/empty/);
    expect(() =>
      promoteChangelog("# Changelog\n\n## [Unreleased]\n\n- y\n\n## [0.5.0] - 2026-11-18\n\n- x\n", "0.5.0", "2026-12-01"),
    ).toThrow(/already has a section/);
  });

  it("rewrites only the targeted [package] / [[package]] versions in Cargo files", () => {
    const toml = '[dependencies]\nserde = { version = "1.0.0" }\n\n[package]\nname = "waylode"\nversion = "0.4.0"\n';
    expect(rewriteCargoTomlVersion(toml, "0.5.0")).toBe(
      '[dependencies]\nserde = { version = "1.0.0" }\n\n[package]\nname = "waylode"\nversion = "0.5.0"\n',
    );
    const lock = 'version = 4\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\n\n[[package]]\nname = "waylode"\nversion = "0.4.0"\n';
    expect(rewriteCargoLockVersion(lock, "waylode", "0.5.0")).toBe(
      'version = 4\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\n\n[[package]]\nname = "waylode"\nversion = "0.5.0"\n',
    );
  });

  it("updates CHANGELOG.md footer compare links and stops before footer links when Unreleased is the only heading", () => {
    const withFooter = [
      "# Changelog",
      "",
      "## [Unreleased]",
      "",
      "### Added",
      "",
      "- Feature A",
      "",
      "## [0.4.0-beta.1] - 2026-11-18",
      "",
      "- Initial",
      "",
      "[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.4.0-beta.1...HEAD",
      "[0.4.0-beta.1]: https://github.com/bharathvbcr/GitPulse/releases/tag/v0.4.0-beta.1",
      "",
    ].join("\n");
    const promoted = promoteChangelog(withFooter, "0.4.0", "2026-12-01");
    expect(promoted).toContain("[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.4.0...HEAD");
    expect(promoted).toContain("[0.4.0]: https://github.com/bharathvbcr/GitPulse/compare/v0.4.0-beta.1...v0.4.0");
    expect(promoted).toContain("[0.4.0-beta.1]: https://github.com/bharathvbcr/GitPulse/releases/tag/v0.4.0-beta.1");

    // When ## [Unreleased] is the last heading before footer links, footer links must not be swallowed.
    const unreleasedOnly = [
      "# Changelog",
      "",
      "## [Unreleased]",
      "",
      "- First note",
      "",
      "[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.4.0-beta.1...HEAD",
      "",
    ].join("\n");
    const promotedOnly = promoteChangelog(unreleasedOnly, "0.4.0", "2026-12-01");
    expect(promotedOnly).toContain(
      "## [Unreleased]\n\n## [0.4.0] - 2026-12-01\n\n- First note\n\n[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.4.0...HEAD\n[0.4.0]: https://github.com/bharathvbcr/GitPulse/compare/v0.4.0-beta.1...v0.4.0",
    );
  });

  it("preserves CRLF line endings in JSON manifests", async () => {
    const dir = await scratchRepo("crlf-json", "0.4.0-beta.1");
    const pkgPath = path.join(dir, "package.json");
    const crlf = (await readFile(pkgPath, "utf8")).replace(/\n/g, "\r\n");
    await writeFile(pkgPath, crlf);

    const result = bumpReleaseVersion({ root: dir, version: "0.4.0" });
    expect(result.ok).toBe(true);
    const after = await readFile(pkgPath, "utf8");
    expect(after).toContain("\r\n");
    expect(after.replace(/\r\n/g, "")).not.toContain("\n");
  });

  // A read-only mode bit does not stop a write on Windows, so the failure this
  // test needs cannot be made there.
  it.skipIf(process.platform === "win32")("rolls back all earlier edits and cleans up temp files if a later write fails", async () => {
    const dir = await scratchRepo("rollback", "0.4.0-beta.1");
    const pkgBefore = await readFile(path.join(dir, "package.json"), "utf8");
    const tauriBefore = await readFile(path.join(dir, "src-tauri", "tauri.conf.json"), "utf8");
    // Make a later plugin manifest directory read-only so writing its temp file fails mid-bump.
    const targetPlugin = path.join(dir, "plugins", "waylode", ".cursor-plugin", "plugin.json");
    const parentDir = path.dirname(targetPlugin);
    const { chmod, readdir } = await import("node:fs/promises");
    await chmod(parentDir, 0o555);
    try {
      expect(() => bumpReleaseVersion({ root: dir, version: "0.4.0" })).toThrow();
    } finally {
      await chmod(parentDir, 0o755);
    }
    expect(await readFile(path.join(dir, "package.json"), "utf8")).toBe(pkgBefore);
    expect(await readFile(path.join(dir, "src-tauri", "tauri.conf.json"), "utf8")).toBe(tauriBefore);
    const leftover = (await readdir(dir)).filter((name) => name.includes(".tmp."));
    expect(leftover).toEqual([]);
  });

  it("answers --help with exit 0 and emits valid --json on CLI dry-run", async () => {
    const help = await execFileAsync(process.execPath, [scriptPath, "--help"]);
    expect(help.stdout).toContain("Usage:");

    const dir = await scratchRepo("cli-json", "0.4.0-beta.1");
    const dry = await execFileAsync(process.execPath, [scriptPath, "0.4.0", "--root", dir, "--dry-run", "--json"]);
    const parsed = JSON.parse(dry.stdout);
    expect(parsed.ok).toBe(true);
    expect(parsed.dryRun).toBe(true);
    expect(parsed.version).toBe("0.4.0");

    expect(main(["--bogus"])).toBe(2);
  });

  it("names no concrete version in its usage or missing-version error", () => {
    // A concrete example version equals the real one the moment a release is
    // bumped to it, and version-source-contract.test.ts then fails the bump
    // commit. The shape (X.Y.Z) is the example; a real number never is.
    const semver = /\d+\.\d+\.\d+/;
    let message = "";
    try {
      parseArgs([]);
    } catch (err) {
      message = (err as Error).message;
    }
    expect(message).toContain("missing target version");
    expect(message).not.toMatch(semver);
    expect(usage()).not.toMatch(semver);
  });
});
