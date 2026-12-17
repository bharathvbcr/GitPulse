import { execFile } from "node:child_process";
import { chmod, mkdtemp, mkdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it } from "vitest";
import {
  BETA_BUNDLE_TARGETS,
  CRATE_NAME,
  PACKAGING_MANIFESTS,
  checkPackagingManifests,
  discoverPluginPackages,
  msiVersion,
  parseCargoLockVersion,
  parseCargoTomlVersion,
  parseTag,
} from "./check-release-version.mjs";
import { PLATFORM_INSTALLERS, supplementNames } from "./check-release-assets.mjs";
import { appVersion } from "./app-version.mjs";

const execFileAsync = promisify(execFile);
const scriptPath = fileURLToPath(new URL("./check-release-version.mjs", import.meta.url));

const tempDirs: string[] = [];

afterAll(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

async function runScript(args: string[]) {
  try {
    const { stdout } = await execFileAsync(process.execPath, [scriptPath, ...args], {
      cwd: path.dirname(scriptPath),
    });
    return { code: 0, stdout };
  } catch (err) {
    const failure = err as { code?: number | null; stdout?: string; stderr?: string };
    return { code: failure.code ?? 1, stdout: (failure.stdout ?? "") + (failure.stderr ?? "") };
  }
}

/**
 * Build a synthetic repo root carrying all app and plugin version sources, so
 * drift can be seeded without ever touching the tracked tree.
 */
async function scratchTree(
  prefix: string,
  versions: Partial<{
    pkg: string;
    tauri: string;
    cargoToml: string;
    cargoLock: string;
    plugin: string;
    pluginClaude: string;
    pluginCodex: string;
    /** `bundle.windows.wix.version`; omitted when undefined. */
    wix: string;
    /** `bundle.targets`; omitted when undefined unless defaulted for a beta. */
    targets: "all" | readonly string[];
  }> = {},
) {
  const base = "0.4.2";
  const v = {
    pkg: base,
    tauri: base,
    cargoToml: base,
    cargoLock: base,
    plugin: base,
    pluginClaude: base,
    pluginCodex: base,
    ...versions,
  };
  const dir = await mkdtemp(path.join(tmpdir(), `waylode-relver-${prefix}-`));
  tempDirs.push(dir);
  await mkdir(path.join(dir, "src-tauri"), { recursive: true });
  await mkdir(path.join(dir, "plugins", "waylode", ".claude-plugin"), { recursive: true });
  await mkdir(path.join(dir, "plugins", "waylode", ".codex-plugin"), { recursive: true });

  await writeFile(
    path.join(dir, "package.json"),
    JSON.stringify({ name: CRATE_NAME, version: v.pkg }, null, 2),
  );
  const bundle: Record<string, unknown> = {};
  if (v.wix !== undefined) bundle.windows = { wix: { version: v.wix } };
  if (v.targets !== undefined) bundle.targets = v.targets;
  await writeFile(
    path.join(dir, "src-tauri", "tauri.conf.json"),
    JSON.stringify(
      {
        productName: "Waylode",
        version: v.tauri,
        ...(Object.keys(bundle).length === 0 ? {} : { bundle }),
      },
      null,
      2,
    ),
  );
  await writeFile(
    path.join(dir, "src-tauri", "Cargo.toml"),
    // A dependency pinned to a *different* version sits above the package
    // version on purpose: a section-blind parser would read this one.
    `[dependencies]\nserde = { version = "1.0.203" }\n\n[package]\nname = "${CRATE_NAME}"\nversion = "${v.cargoToml}"\nedition = "2021"\n`,
  );
  await writeFile(
    path.join(dir, "src-tauri", "Cargo.lock"),
    `version = 3\n\n[[package]]\nname = "serde"\nversion = "1.0.203"\n\n[[package]]\nname = "${CRATE_NAME}"\nversion = "${v.cargoLock}"\ndependencies = [\n "serde",\n]\n`,
  );
  await writeFile(
    path.join(dir, "plugins", "waylode", "plugin.json"),
    JSON.stringify({ name: CRATE_NAME, version: v.plugin }, null, 2),
  );
  await writeFile(
    path.join(dir, "plugins", "waylode", ".claude-plugin", "plugin.json"),
    JSON.stringify({ name: CRATE_NAME, version: v.pluginClaude }, null, 2),
  );
  await writeFile(
    path.join(dir, "plugins", "waylode", ".codex-plugin", "plugin.json"),
    JSON.stringify({ name: CRATE_NAME, version: v.pluginCodex }, null, 2),
  );
  return dir;
}

describe("release version gate", () => {
  it("passes on the current tree and lists every version source", async () => {
    const { code, stdout } = await runScript([]);
    expect(code).toBe(0);
    expect(stdout).toMatch(/OK: all version sources agree on \d+\.\d+\.\d+/);
    for (const label of [
      "package.json",
      "src-tauri/tauri.conf.json",
      "src-tauri/Cargo.toml",
      `src-tauri/Cargo.lock (${CRATE_NAME})`,
      `crates/waylode-worktree/Cargo.lock (${CRATE_NAME})`,
      "crates/waylode-worktree/Cargo.toml",
      "crates/waylode-worktree/Cargo.lock (waylode-worktree)",
      "crates/waylode-gate-proxy/Cargo.toml",
      "crates/waylode-gate-proxy/Cargo.lock (waylode-gate-proxy)",
      "plugins/waylode/plugin.json",
      "plugins/waylode/.claude-plugin/plugin.json",
      "plugins/waylode/.codex-plugin/plugin.json",
      "packaging/homebrew/waylode.rb",
      "packaging/winget/vbcr.Waylode.installer.yaml",
      "distribution/install.sh",
      "distribution/install.ps1",
    ]) {
      expect(stdout).toContain(label);
    }
  });

  it("passes a synthetic tree whose sources agree, and accepts the matching tag", async () => {
    const dir = await scratchTree("agree");
    const { code, stdout } = await runScript(["--root", dir, "--tag", "v0.4.2"]);
    expect(code).toBe(0);
    expect(stdout).toMatch(/match tag v0\.4\.2/);
  });

  it("fails when tauri.conf.json drifts from the other manifests", async () => {
    // The exact shape that ships a release named for one version with assets
    // built at another.
    const dir = await scratchTree("tauri-drift", { tauri: "0.4.1" });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/manifest versions disagree: "0\.4\.2" vs "0\.4\.1"/);
    expect(stdout).toMatch(/src-tauri\/tauri\.conf\.json = "0\.4\.1"/);
    expect(stdout).toMatch(/FAIL: release version gate violated/);
  });

  it("fails when Cargo.lock lags Cargo.toml", async () => {
    const dir = await scratchTree("lock-lag", { cargoLock: "0.4.1" });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(new RegExp(`src-tauri/Cargo\\.lock \\(${CRATE_NAME}\\) = "0\\.4\\.1"`));
  });

  it("fails when a crates/<name>/Cargo.lock that records the app crate lags", async () => {
    // crates/waylode-worktree depends on the app crate by path, so its own
    // lock records the app version too. Bumping only src-tauri left it at the
    // old version and every `--locked` build of that crate refused to start.
    const dir = await scratchTree("crate-lock-lag");
    await mkdir(path.join(dir, "crates", "waylode-worktree"), { recursive: true });
    await writeFile(
      path.join(dir, "crates", "waylode-worktree", "Cargo.lock"),
      `version = 4\n\n[[package]]\nname = "${CRATE_NAME}"\nversion = "0.4.1"\n\n[[package]]\nname = "waylode-worktree"\nversion = "9.9.9"\n`,
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(new RegExp(`crates/waylode-worktree/Cargo\\.lock \\(${CRATE_NAME}\\) = "0\\.4\\.1"`));
  });

  it("ignores a crate's Cargo.lock that does not record the app crate", async () => {
    const dir = await scratchTree("crate-lock-unrelated");
    await mkdir(path.join(dir, "crates", "standalone"), { recursive: true });
    await writeFile(
      path.join(dir, "crates", "standalone", "Cargo.lock"),
      `version = 4\n\n[[package]]\nname = "standalone"\nversion = "3.0.0"\n`,
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(0);
    expect(stdout).not.toContain("crates/standalone");
  });

  it("fails when a companion crate's Cargo.toml or lock entry drifts from the app version", async () => {
    const dir = await scratchTree("companion-crate-drift");
    await mkdir(path.join(dir, "crates", "waylode-worktree"), { recursive: true });
    await writeFile(
      path.join(dir, "crates", "waylode-worktree", "Cargo.toml"),
      `[package]\nname = "waylode-worktree"\nversion = "9.9.9"\n`,
    );
    await writeFile(
      path.join(dir, "crates", "waylode-worktree", "Cargo.lock"),
      `version = 4\n\n[[package]]\nname = "${CRATE_NAME}"\nversion = "0.4.2"\n\n[[package]]\nname = "waylode-worktree"\nversion = "9.9.9"\n`,
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/crates\/waylode-worktree\/Cargo\.toml = "9\.9\.9"/);
    expect(stdout).toMatch(/crates\/waylode-worktree\/Cargo\.lock \(waylode-worktree\) = "9\.9\.9"/);
  });

  it("fails when waylode-gate-proxy drifts from the app version although its lock never records the app crate", async () => {
    // The gate proxy depends on nothing in the app, so lock-based discovery
    // alone skipped it and it shipped at a stale 1.5.0.
    const dir = await scratchTree("gate-proxy-drift");
    await mkdir(path.join(dir, "crates", "waylode-gate-proxy"), { recursive: true });
    await writeFile(
      path.join(dir, "crates", "waylode-gate-proxy", "Cargo.toml"),
      `[package]\nname = "waylode-gate-proxy"\nversion = "1.5.0"\n`,
    );
    await writeFile(
      path.join(dir, "crates", "waylode-gate-proxy", "Cargo.lock"),
      `version = 4\n\n[[package]]\nname = "waylode-gate-proxy"\nversion = "1.5.0"\n`,
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/crates\/waylode-gate-proxy\/Cargo\.toml = "1\.5\.0"/);
    expect(stdout).toMatch(/crates\/waylode-gate-proxy\/Cargo\.lock \(waylode-gate-proxy\) = "1\.5\.0"/);
  });

  // Root reads past mode 000, and Windows ignores it, so neither can make the manifest unreadable.
  it.skipIf(process.getuid?.() === 0 || process.platform === "win32")(
    "fails, rather than skipping the crate, when a crates/<name>/Cargo.toml exists but cannot be read",
    async () => {
      const dir = await scratchTree("unreadable-manifest");
      await mkdir(path.join(dir, "crates", "waylode-gate-proxy"), { recursive: true });
      const manifest = path.join(dir, "crates", "waylode-gate-proxy", "Cargo.toml");
      await writeFile(manifest, `[package]\nname = "waylode-gate-proxy"\nversion = "0.4.2"\n`);
      await writeFile(
        path.join(dir, "crates", "waylode-gate-proxy", "Cargo.lock"),
        `version = 4\n\n[[package]]\nname = "waylode-gate-proxy"\nversion = "0.4.2"\n`,
      );
      await chmod(manifest, 0o000);
      const { code, stdout } = await runScript(["--root", dir]);
      expect(code).toBe(1);
      expect(stdout).toMatch(/crates\/waylode-gate-proxy\/Cargo\.toml/);
      expect(stdout).toMatch(/EACCES|permission denied/i);
    },
  );

  it("fails when an internal crate under src-tauri/crates/ disagrees with its lockfile or src-tauri/Cargo.lock", async () => {
    const dir = await scratchTree("internal-crate-lock-drift");
    await mkdir(path.join(dir, "src-tauri", "crates", "waylode-protocol"), { recursive: true });
    await writeFile(
      path.join(dir, "src-tauri", "crates", "waylode-protocol", "Cargo.toml"),
      `[package]\nname = "waylode-protocol"\nversion = "0.2.0"\n`,
    );
    await writeFile(
      path.join(dir, "src-tauri", "crates", "waylode-protocol", "Cargo.lock"),
      `version = 4\n\n[[package]]\nname = "waylode-protocol"\nversion = "0.1.0"\n`,
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/internal crate lock drift: src-tauri\/crates\/waylode-protocol\/Cargo\.lock \(waylode-protocol\) = "0\.1\.0"/);
  });

  it("checks optional version fields in root marketplace manifests when present", async () => {
    const dir = await scratchTree("marketplace-drift");
    await mkdir(path.join(dir, ".claude-plugin"), { recursive: true });
    await writeFile(
      path.join(dir, ".claude-plugin", "marketplace.json"),
      JSON.stringify({ name: "waylode", plugins: [{ name: "waylode", version: "0.4.1" }] }, null, 2),
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/\.claude-plugin\/marketplace\.json \(waylode\) = "0\.4\.1"/);
  });

  it("reports MSI and bundle-target violations even when another manifest disagrees", async () => {
    const dir = await scratchTree("drift-plus-wix", {
      tauri: "0.4.2-beta.1",
      wix: "0.4.2.99",
      targets: "all",
    });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/manifest versions disagree/);
    expect(stdout).toMatch(/needs bundle\.windows\.wix\.version = "0\.4\.2\.1"/);
    expect(stdout).toMatch(/needs bundle\.targets/);
  });

  it("does not gate on a package-lock.json, which Bun neither writes nor reads", async () => {
    // bun.lock records no root version, so package.json is the only frontend
    // version source. A stale npm lockfile left on disk must not fail the gate.
    const dir = await scratchTree("stale-npm-lock");
    await writeFile(
      path.join(dir, "package-lock.json"),
      JSON.stringify({ name: CRATE_NAME, version: "0.4.1", packages: { "": { version: "0.4.1" } } }),
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(0);
    expect(stdout).not.toContain("package-lock.json");
  });

  it("fails when the Agent Plugins manifest lags the app manifests", async () => {
    // The shape found in the tree at v0.0.5: every build manifest had been
    // bumped and the Agent Plugins package still advertised the prior version,
    // so agents installed 0.0.4 metadata against an 0.0.5 binary.
    const dir = await scratchTree("plugin-drift", { plugin: "0.4.1" });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/plugins\/waylode\/plugin\.json = "0\.4\.1"/);
    expect(stdout).toMatch(/FAIL: release version gate violated/);
  });

  it("fails when the Claude Code plugin manifest drifts from the Agent Plugins one", async () => {
    // Two manifests describing one package: whichever client reads the stale
    // one records an install version the MCP handshake will not corroborate.
    const dir = await scratchTree("plugin-claude-drift", { pluginClaude: "0.4.1" });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/plugins\/waylode\/\.claude-plugin\/plugin\.json = "0\.4\.1"/);
  });

  it("fails when the native Codex manifest drifts from the package", async () => {
    const dir = await scratchTree("plugin-codex-drift", { pluginCodex: "0.4.1" });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/plugins\/waylode\/\.codex-plugin\/plugin\.json = "0\.4\.1"/);
  });

  it("reports a missing plugin manifest rather than passing on the remaining sources", async () => {
    // Discovery must not turn a deleted manifest into "nothing to check":
    // plugin.json is required per package for exactly this reason.
    const dir = await scratchTree("plugin-missing");
    await rm(path.join(dir, "plugins", "waylode", "plugin.json"));
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/unreadable: plugins\/waylode\/plugin\.json yielded no version/);
  });

  it("discovers a second package under plugins/ without being told about it", async () => {
    // A newly added package must be covered the moment it exists.
    const dir = await scratchTree("plugins-dir");
    await mkdir(path.join(dir, "plugins", "extra", ".codex-plugin"), { recursive: true });
    await writeFile(
      path.join(dir, "plugins", "extra", "plugin.json"),
      JSON.stringify({ name: CRATE_NAME, version: "0.4.2" }, null, 2),
    );
    await writeFile(
      path.join(dir, "plugins", "extra", ".codex-plugin", "plugin.json"),
      JSON.stringify({ name: CRATE_NAME, version: "0.4.1" }, null, 2),
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toContain("plugins/extra/plugin.json");
    expect(stdout).toMatch(/plugins\/extra\/\.codex-plugin\/plugin\.json = "0\.4\.1"/);
  });

  it("requires plugin.json in a package directory that only carries client manifests", async () => {
    const dir = await scratchTree("plugins-no-base");
    await mkdir(path.join(dir, "plugins", "orphan", ".claude-plugin"), { recursive: true });
    await writeFile(
      path.join(dir, "plugins", "orphan", ".claude-plugin", "plugin.json"),
      JSON.stringify({ name: CRATE_NAME, version: "0.4.2" }, null, 2),
    );
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/unreadable: plugins\/orphan\/plugin\.json yielded no version/);
  });

  it("fails closed when the repo carries no plugin package at all", async () => {
    const dir = await scratchTree("no-package");
    await rm(path.join(dir, "plugins"), { recursive: true, force: true });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/no plugins\/<name>\/ package directory found/);
  });

  it("fails when the tag names a version the manifests do not carry", async () => {
    const dir = await scratchTree("tag-mismatch");
    const { code, stdout } = await runScript(["--root", dir, "--tag", "v0.5.0"]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/tag v0\.5\.0 declares version "0\.5\.0" but package\.json = "0\.4\.2"/);
  });

  it("rejects malformed tags instead of guessing at them", async () => {
    const dir = await scratchTree("bad-tags");
    const noPrefix = await runScript(["--root", dir, "--tag", "0.4.2"]);
    expect(noPrefix.code).toBe(1);
    expect(noPrefix.stdout).toMatch(/must start with "v"/);

    const suffixed = await runScript(["--root", dir, "--tag", "v0.4.2-rc.1"]);
    expect(suffixed.code).toBe(1);
    expect(suffixed.stdout).toMatch(/must be v<major>\.<minor>\.<patch> or v<major>\.<minor>\.<patch>-beta\.<n>/);
  });

  it("passes a beta tree whose MSI version and bundle targets match the beta rules", async () => {
    const beta = "0.2.0-beta.3";
    const dir = await scratchTree("beta", {
      pkg: beta,
      tauri: beta,
      cargoToml: beta,
      cargoLock: beta,
      plugin: beta,
      pluginClaude: beta,
      pluginCodex: beta,
      wix: "0.2.0.3",
      targets: BETA_BUNDLE_TARGETS,
    });
    const { code, stdout } = await runScript(["--root", dir, "--tag", "v0.2.0-beta.3"]);
    expect(code).toBe(0);
    expect(stdout).toMatch(/agree on 0\.2\.0-beta\.3 and match tag v0\.2\.0-beta\.3/);
  });

  it("fails a beta whose MSI version is missing or names another beta", async () => {
    // Tauri's MSI bundler refuses a -beta.N app version, so a missing or stale
    // override would only surface as a failed Windows leg mid-release.
    const beta = "0.2.0-beta.3";
    const all = {
      pkg: beta,
      tauri: beta,
      cargoToml: beta,
      cargoLock: beta,
      plugin: beta,
      pluginClaude: beta,
      pluginCodex: beta,
      targets: BETA_BUNDLE_TARGETS,
    };
    const missing = await runScript(["--root", await scratchTree("beta-no-wix", all)]);
    expect(missing.code).toBe(1);
    expect(missing.stdout).toMatch(/beta 0\.2\.0-beta\.3 needs bundle\.windows\.wix\.version = "0\.2\.0\.3".*found null/);
    const stale = await runScript(["--root", await scratchTree("beta-stale-wix", { ...all, wix: "0.2.0.2" })]);
    expect(stale.code).toBe(1);
    expect(stale.stdout).toMatch(/found "0\.2\.0\.2"/);
  });

  it("fails a beta whose bundle.targets is 'all' or includes 'rpm', and a stable left on beta targets", async () => {
    const beta = "0.2.0-beta.3";
    const betaBase = {
      pkg: beta,
      tauri: beta,
      cargoToml: beta,
      cargoLock: beta,
      plugin: beta,
      pluginClaude: beta,
      pluginCodex: beta,
      wix: "0.2.0.3",
    };
    const allTargets = await runScript(["--root", await scratchTree("beta-all-targets", { ...betaBase, targets: "all" })]);
    expect(allTargets.code).toBe(1);
    expect(allTargets.stdout).toMatch(/beta 0\.2\.0-beta\.3 needs bundle\.targets.*RPM/);
    const withRpm = await runScript(["--root", await scratchTree("beta-rpm-targets", { ...betaBase, targets: [...BETA_BUNDLE_TARGETS, "rpm"] })]);
    expect(withRpm.code).toBe(1);
    expect(withRpm.stdout).toMatch(/RPM/);
    const stableBetaTargets = await runScript(["--root", await scratchTree("stable-beta-targets", { targets: BETA_BUNDLE_TARGETS })]);
    expect(stableBetaTargets.code).toBe(1);
    expect(stableBetaTargets.stdout).toMatch(/stable 0\.4\.2 must set bundle\.targets = "all"/);
  });

  it("fails a stable release that still carries a beta's MSI version", async () => {
    const dir = await scratchTree("stable-wix", { wix: "0.4.2.1", targets: "all" });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/stable 0\.4\.2 must not set bundle\.windows\.wix\.version/);
  });

  it("fails a manifest version that is neither release shape, even with no tag", async () => {
    const odd = "0.4.2-rc.1";
    const dir = await scratchTree("odd-suffix", {
      pkg: odd, tauri: odd, cargoToml: odd, cargoLock: odd, plugin: odd, pluginClaude: odd, pluginCodex: odd,
    });
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/version "0\.4\.2-rc\.1" is neither/);
  });

  it("rejects an explicitly empty tag; branch CI omits the flag", async () => {
    const dir = await scratchTree("empty-tag");
    const { code, stdout } = await runScript(["--root", dir, "--tag", ""]);
    expect(code).toBe(2);
    expect(stdout).toContain("--tag requires a non-empty value");
  });

  it("reports a missing or unreadable manifest rather than letting the rest agree", async () => {
    const dir = await scratchTree("missing");
    await rm(path.join(dir, "src-tauri", "tauri.conf.json"));
    const { code, stdout } = await runScript(["--root", dir]);
    expect(code).toBe(1);
    expect(stdout).toMatch(/unreadable: src-tauri\/tauri\.conf\.json yielded no version/);
  });

  it("exits 2 on an unknown flag", async () => {
    const { code, stdout } = await runScript(["--nope"]);
    expect(code).toBe(2);
    expect(stdout).toMatch(/unknown argument: --nope/);
  });
});

describe("discoverPluginPackages", () => {
  /**
   * These build their own trees rather than reusing scratchTree: the walker's
   * contract is "every plugins/<name>/", independent of which packages the
   * repo happens to ship.
   */
  async function bareTree(prefix: string, dirs: string[]) {
    const dir = await mkdtemp(path.join(tmpdir(), `gitpulse-discover-${prefix}-`));
    tempDirs.push(dir);
    for (const rel of dirs) await mkdir(path.join(dir, rel), { recursive: true });
    return dir;
  }

  it("returns every plugins/<name>/ in a stable order", async () => {
    const dir = await bareTree("order", ["plugins/beta", "plugins/alpha"]);
    expect(discoverPluginPackages(dir).map((p: string) => path.relative(dir, p))).toEqual([
      path.join("plugins", "alpha"),
      path.join("plugins", "beta"),
    ]);
  });

  it("does not resurrect the retired top-level plugin/ directory", async () => {
    // The package moved to plugins/<name>/; a leftover plugin/ on someone's
    // disk must not be picked up as a second package and gate the release.
    const dir = await bareTree("retired", ["plugin", "plugins/waylode"]);
    expect(discoverPluginPackages(dir).map((p: string) => path.relative(dir, p))).toEqual([
      path.join("plugins", "waylode"),
    ]);
  });

  it("ignores loose files beside the packages", async () => {
    const dir = await bareTree("files", ["plugins/waylode"]);
    await writeFile(path.join(dir, "plugins", "README.md"), "not a package");
    expect(discoverPluginPackages(dir).map((p: string) => path.relative(dir, p))).toEqual([
      path.join("plugins", "waylode"),
    ]);
  });

  it("returns an empty list for a tree with no packages, rather than throwing", async () => {
    const dir = await bareTree("none", ["src"]);
    expect(discoverPluginPackages(dir)).toEqual([]);
  });
});

describe("manifest parsers", () => {
  it("reads Cargo.toml's [package] version, not a dependency's", () => {
    const toml = [
      "[dependencies]",
      'serde = { version = "1.0.203" }',
      "",
      "[package]",
      'name = "gitpulse"',
      'version = "0.9.9"',
      "",
      "[dev-dependencies]",
      'tempfile = "3.10"',
    ].join("\n");
    expect(parseCargoTomlVersion(toml)).toBe("0.9.9");
  });

  it("ignores a commented-out Cargo.toml version", () => {
    const toml = ['[package]', '# version = "9.9.9"', 'version = "1.2.3"'].join("\n");
    expect(parseCargoTomlVersion(toml)).toBe("1.2.3");
  });

  it("returns null when Cargo.toml has no [package] version", () => {
    expect(parseCargoTomlVersion('[dependencies]\nserde = "1.0"\n')).toBeNull();
  });

  it("picks the named crate out of Cargo.lock's package blocks", () => {
    const lock = [
      "version = 3",
      "",
      "[[package]]",
      'name = "aho-corasick"',
      'version = "1.1.3"',
      "",
      "[[package]]",
      'name = "gitpulse"',
      'version = "0.3.0"',
      "dependencies = [",
      ' "serde",',
      "]",
      "",
      "[[package]]",
      'name = "zerocopy"',
      'version = "0.7.35"',
    ].join("\n");
    expect(parseCargoLockVersion(lock, "gitpulse")).toBe("0.3.0");
    expect(parseCargoLockVersion(lock, "zerocopy")).toBe("0.7.35");
    expect(parseCargoLockVersion(lock, "absent-crate")).toBeNull();
  });

  it("parses well-formed tags and refuses the rest", () => {
    expect(parseTag("v1.2.3")).toEqual({ ok: true, version: "1.2.3", prerelease: false });
    expect(parseTag("v0.2.0-beta.1")).toEqual({ ok: true, version: "0.2.0-beta.1", prerelease: true });
    expect(parseTag("v0.2.0-beta.65535").ok).toBe(true);
    expect(parseTag("v0.2.0-beta.65536").ok).toBe(false);
    expect(parseTag("v0.2.0-beta.0").ok).toBe(false);
    expect(parseTag("v0.2.0-beta.01").ok).toBe(false);
    expect(parseTag("v0.2.0-beta").ok).toBe(false);
    expect(parseTag("v0.2.0-rc.1").ok).toBe(false);
    expect(parseTag("v0.2.0-1").ok).toBe(false);
    expect(parseTag("v1.2").ok).toBe(false);
    expect(parseTag("release-1.2.3").ok).toBe(false);
    expect(parseTag("v1.2.3+build").ok).toBe(false);
  });
});


it("maps a beta to its MSI version and a stable to none", () => {
  expect(msiVersion("0.2.0-beta.1")).toBe("0.2.0.1");
  expect(msiVersion("1.4.12-beta.65535")).toBe("1.4.12.65535");
  expect(msiVersion("0.2.0")).toBeNull();
  expect(msiVersion("0.2.0-rc.1")).toBeNull();
});

it.each(["v01.2.3", "v1.02.3", "v1.2.03", "v9007199254740992.0.0"])("rejects noncanonical or unsafe release tag %s", tag => {
  expect(parseTag(tag).ok).toBe(false);
});

describe("packaging manifests and install script contracts", () => {
  const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
  const INSTALL_SH = path.join(REPO_ROOT, PACKAGING_MANIFESTS.installSh);

  it("validates the repository's packaging manifests against PLATFORM_INSTALLERS and supplementNames", () => {
    const violations = checkPackagingManifests(appVersion(), REPO_ROOT);
    expect(violations).toEqual([]);
  });

  it("rejects :no_check, all-zero SHA-256 placeholders, missing arm64 Winget, and legacy waylode-cli names", async () => {
    const dir = await scratchTree("bad-packaging");
    await mkdir(path.join(dir, "packaging", "homebrew"), { recursive: true });
    await mkdir(path.join(dir, "packaging", "winget"), { recursive: true });
    await mkdir(path.join(dir, "distribution"), { recursive: true });

    await writeFile(
      path.join(dir, PACKAGING_MANIFESTS.homebrew),
      [
        'cask "waylode" do',
        '  version "0.4.2"',
        "  sha256 :no_check",
        '  url "https://github.com/bharathvbcr/GitPulse/releases/download/v#{version}/Waylode_#{version}_universal.dmg"',
        "end",
      ].join("\n"),
    );
    await writeFile(
      path.join(dir, PACKAGING_MANIFESTS.winget),
      [
        "PackageIdentifier: vbcr.Waylode",
        "PackageVersion: 0.4.2",
        "Installers:",
        "  - Architecture: x64",
        "    InstallerUrl: https://github.com/bharathvbcr/GitPulse/releases/download/v0.4.2/Waylode_0.4.2_x64-setup.exe",
        `    InstallerSha256: ${"0".repeat(64)}`,
      ].join("\n"),
    );
    await writeFile(
      path.join(dir, PACKAGING_MANIFESTS.installSh),
      [
        'VERSION="${WAYLODE_VERSION:-0.4.2}"',
        'ASSET="waylode-cli-linux-x64.tar.gz"',
        'CHECKSUMS="SHA256SUMS.txt"',
      ].join("\n"),
    );
    await writeFile(
      path.join(dir, PACKAGING_MANIFESTS.installPs1),
      [
        '[string]$Version = "0.4.2"',
        '$Asset = "waylode-cli-windows-x64.zip"',
        '$Checksums = "SHA256SUMS.txt"',
      ].join("\n"),
    );

    const violations = checkPackagingManifests("0.4.2", dir);
    expect(violations.some((e: string) => e.includes(":no_check"))).toBe(true);
    expect(violations.some((e: string) => e.includes("non-zero 64-character hex digest"))).toBe(true);
    expect(violations.some((e: string) => e.includes("arm64"))).toBe(true);
    expect(violations.some((e: string) => e.includes("waylode-cli-"))).toBe(true);
    expect(violations.some((e: string) => e.includes("Waylode_<version>_SHA256SUMS.txt"))).toBe(true);
  });

  it("resolves distribution/install.sh --dry-run URLs matching PLATFORM_INSTALLERS and supplementNames", async () => {
    const current = appVersion();
    const cases = [
      {
        args: ["--dry-run", "--os", "macos", "--arch", "arm64", "--version", current],
        version: current,
        expectedAsset: PLATFORM_INSTALLERS["macos-latest"](current).find((n: string) => n.endsWith(".dmg"))!,
        expectedChecksums: supplementNames(current).checksums,
      },
      {
        args: ["--dry-run", "--os", "linux", "--arch", "x64", "--format", "deb", "--version", current],
        version: current,
        expectedAsset: PLATFORM_INSTALLERS["ubuntu-22.04"](current).find((n: string) => n.endsWith(".deb"))!,
        expectedChecksums: supplementNames(current).checksums,
      },
      {
        args: ["--dry-run", "--os", "linux", "--arch", "arm64", "--format", "appimage", "--version", current],
        version: current,
        expectedAsset: PLATFORM_INSTALLERS["ubuntu-22.04-arm"](current).find((n: string) => n.endsWith(".AppImage"))!,
        expectedChecksums: supplementNames(current).checksums,
      },
      {
        args: ["--dry-run", "--os", "linux", "--arch", "x64", "--format", "rpm", "--version", "1.2.3"],
        version: "1.2.3",
        expectedAsset: PLATFORM_INSTALLERS["ubuntu-22.04"]("1.2.3").find((n: string) => n.endsWith(".rpm"))!,
        expectedChecksums: supplementNames("1.2.3").checksums,
      },
    ];

    for (const testCase of cases) {
      const { stdout } = await execFileAsync("bash", [INSTALL_SH, ...testCase.args]);
      expect(stdout).toContain(`ASSET_NAME=${testCase.expectedAsset}`);
      expect(stdout).toContain(
        `CHECKSUMS_URL=https://github.com/bharathvbcr/GitPulse/releases/download/v${testCase.version}/${testCase.expectedChecksums}`,
      );
    }

    // Prereleases intentionally omit .rpm; install.sh must refuse rpm on beta tags.
    let rpmFailed = false;
    try {
      await execFileAsync("bash", [INSTALL_SH, "--dry-run", "--os", "linux", "--arch", "x64", "--format", "rpm", "--version", "1.2.3-beta.1"]);
    } catch (err) {
      rpmFailed = true;
      const failure = err as { stderr?: string };
      expect(failure.stderr ?? "").toMatch(/prerelease|rpm/i);
    }
    expect(rpmFailed).toBe(true);
  });
});
