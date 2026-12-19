// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { bumpReleaseVersion } from "./bump-release-version.mjs";
import {
  NIGHTLY_BUNDLE_TARGETS,
  channelOf,
  checkBundleTargets,
  checkMsiVersion,
  compareReleaseVersions,
  isCalendarDate,
  isPrerelease,
  msiVersion,
  nightlyVersionFor,
  parseLabsTag,
  parseNightlyTag,
  parseReleaseVersion,
  parseTag,
  runVersionCheck,
  tagForVersion,
  defaultSources,
} from "./check-release-version.mjs";

/**
 * The release-version grammar, driven by the one fixture the Rust and TypeScript
 * updater lanes read too (scripts/fixtures/release-versions.json). A grammar
 * edit that is not made in that file is not made in every language.
 */
const fixture = JSON.parse(readFileSync(new URL("./fixtures/release-versions.json", import.meta.url), "utf8")) as {
  valid: string[];
  invalid: string[];
  ordered: string[];
  channels: Record<string, string>;
  tags: { valid: string[]; invalid: string[] };
  nightlyBase: { base: string; date: string; expected: string }[];
};

describe("release version grammar (shared fixture)", () => {
  it.each(fixture.valid)("accepts %s", (version) => {
    expect(parseReleaseVersion(version)).not.toBeNull();
  });

  it.each(fixture.invalid)("rejects %j", (version) => {
    expect(parseReleaseVersion(version)).toBeNull();
    expect(channelOf(version)).toBeNull();
  });

  it("orders every adjacent pair of the ordered list strictly ascending, in both directions", () => {
    for (let i = 0; i < fixture.ordered.length - 1; i += 1) {
      const [older, newer] = [fixture.ordered[i], fixture.ordered[i + 1]];
      expect(compareReleaseVersions(older, newer), `${older} < ${newer}`).toBeLessThan(0);
      expect(compareReleaseVersions(newer, older), `${newer} > ${older}`).toBeGreaterThan(0);
    }
    expect(compareReleaseVersions("0.2.6-nightly.20261202", "0.2.6-nightly.20261202")).toBe(0);
  });

  it("puts beta.N below nightly.D below X.Y.Z for one X.Y.Z, whatever N and D are", () => {
    expect(compareReleaseVersions("0.2.6-beta.65535", "0.2.6-nightly.20000101")).toBeLessThan(0);
    expect(compareReleaseVersions("0.2.6-nightly.99991231", "0.2.6")).toBeLessThan(0);
  });

  it("refuses to order a string that is not a release version", () => {
    expect(() => compareReleaseVersions("0.2.6", "0.2.6-rc.1")).toThrow(/not a release version/);
  });

  it.each(Object.entries(fixture.channels))("names the channel of %s as %s", (version, channel) => {
    expect(channelOf(version)).toBe(channel);
    expect(isPrerelease(version)).toBe(channel !== "stable");
  });

  it("derives each nightly version from its base", () => {
    for (const { base, date, expected } of fixture.nightlyBase) {
      expect(nightlyVersionFor(base, date), `${base} on ${date}`).toBe(expected);
      expect(parseReleaseVersion(expected)?.channel).toBe("nightly");
    }
  });

  it("refuses a nightly for a base that is no release version or a date that is no day", () => {
    expect(() => nightlyVersionFor("0.2", "20261202")).toThrow(/not a release version/);
    expect(() => nightlyVersionFor("0.2.5", "20261340")).toThrow(/calendar day/);
  });

  it("knows leap days and rejects the impossible ones", () => {
    expect(isCalendarDate("20240229")).toBe(true);
    expect(isCalendarDate("20230229")).toBe(false);
    expect(isCalendarDate("20261301")).toBe(false);
    expect(isCalendarDate("2026120")).toBe(false);
  });

  it.each(fixture.tags.valid)("accepts the tag %s", (tag) => {
    const parsed = tag.startsWith("nightly-") ? parseNightlyTag(tag) : tag.startsWith("labs-") ? parseLabsTag(tag) : parseTag(tag);
    expect(parsed.ok).toBe(true);
  });

  it.each(fixture.tags.invalid)("rejects the tag %j", (tag) => {
    // Neither tag grammar takes it: parseTag is v*, parseLabsTag is labs-*, parseNightlyTag is nightly-*.
    expect(parseTag(tag).ok || parseLabsTag(tag).ok || parseNightlyTag(tag).ok).toBe(false);
  });

  it("keeps the v* tag parser closed to nightly tags, so release-state never drafts one", () => {
    expect(parseTag("nightly-20261202").ok).toBe(false);
    expect(parseTag("v0.2.6-nightly.20261202").ok).toBe(false);
    expect(tagForVersion("0.2.6-nightly.20261202")).toBe("nightly-20261202");
    expect(tagForVersion("0.2.6-beta.1")).toBe("v0.2.6-beta.1");
    expect(tagForVersion("0.2.6")).toBe("v0.2.6");
    expect(tagForVersion("nope")).toBeNull();
  });
});

const tempDirs: string[] = [];
afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

/** A scratch copy of the manifests a bump touches, taken from this checkout. */
function scratchRoot(): string {
  const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-nightly-"));
  tempDirs.push(dir);
  const files = execFileSync("git", ["-C", repo, "ls-files", "package.json", "src-tauri/tauri.conf.json", "src-tauri/Cargo.toml", "src-tauri/Cargo.lock", "plugins", "crates/*/Cargo.toml", "crates/*/Cargo.lock", ".claude-plugin", ".agents", "README.md", "docs/README.md", "docs/INSTALLATION.md", "wiki/Installation.md", "src-tauri/crates/*/Cargo.toml"], { encoding: "utf8" })
    .split("\n").filter(Boolean);
  for (const rel of files) {
    const dest = path.join(dir, rel);
    cpSync(path.join(repo, rel), dest, { recursive: true });
  }
  return dir;
}

describe("nightly bump", () => {
  it("bumps every manifest to the nightly version, drops wix and msi, and verifies the nightly tag", () => {
    const root = scratchRoot();
    const result = bumpReleaseVersion({ root, nightly: "20261202" });
    expect(result.violations).toEqual([]);
    expect(result.ok).toBe(true);
    if (!("channel" in result)) throw new Error(`the bump was refused: ${result.violations.join("; ")}`);
    expect(result.channel).toBe("nightly");
    expect(result.tag).toBe(`nightly-20261202`);
    expect(result.wixVersion).toBeNull();
    expect(result.bundleTargets).toEqual([...NIGHTLY_BUNDLE_TARGETS]);
    const version = result.version as string;
    expect(version).toMatch(/^\d+\.\d+\.\d+-nightly\.20261202$/);
    const conf = JSON.parse(readFileSync(path.join(root, "src-tauri/tauri.conf.json"), "utf8"));
    expect(conf.bundle.targets).toEqual([...NIGHTLY_BUNDLE_TARGETS]);
    expect(conf.bundle.windows?.wix?.version).toBeUndefined();
    const check = runVersionCheck({ sources: defaultSources(root), tag: "nightly-20261202" });
    expect(check.violations).toEqual([]);
    expect(check.version).toBe(version);
  });

  it("refuses a nightly tag whose date is not the manifests' date", () => {
    const root = scratchRoot();
    bumpReleaseVersion({ root, nightly: "20261202" });
    const check = runVersionCheck({ sources: defaultSources(root), tag: "nightly-20261203" });
    expect(check.ok).toBe(false);
    expect(check.violations.join("\n")).toMatch(/declares nightly date 20261203/);
    expect(runVersionCheck({ sources: defaultSources(root), tag: "nightly-2026" }).ok).toBe(false);
    expect(runVersionCheck({ sources: defaultSources(root), tag: "v0.0.1" }).ok).toBe(false);
  });

  it("refuses --nightly with a version, with a changelog promotion, or with a bad date, and writes nothing", () => {
    const root = scratchRoot();
    const before = readFileSync(path.join(root, "package.json"), "utf8");
    expect(bumpReleaseVersion({ root, nightly: "20261202", version: "0.9.9" }).ok).toBe(false);
    expect(bumpReleaseVersion({ root, nightly: "20261202", promoteChangelog: true }).ok).toBe(false);
    expect(bumpReleaseVersion({ root, nightly: "20261340" }).violations.join()).toMatch(/calendar day/);
    expect(readFileSync(path.join(root, "package.json"), "utf8")).toBe(before);
  });

  it("exempts a nightly from EVERY MSI field limit (operator precedence), while stable and beta keep them", () => {
    const conf = path.join(scratchRoot(), "src-tauri/tauri.conf.json");
    for (const version of ["300.0.0-nightly.20270101", "0.300.0-nightly.20270101", "0.0.70000-nightly.20270101"]) {
      expect(checkMsiVersion(version, conf).join(), version).not.toMatch(/cannot be an MSI version/);
    }
    for (const version of ["300.0.0", "0.300.0", "0.0.70000"]) {
      expect(checkMsiVersion(version, conf).join(), version).toMatch(/cannot be an MSI version/);
    }
  });

  it("accepts an explicit nightly version and gives its MSI and bundle rules", () => {
    const root = scratchRoot();
    const result = bumpReleaseVersion({ root, version: "0.9.0-nightly.20270101" });
    expect(result.ok).toBe(true);
    if (!("channel" in result)) throw new Error(`the bump was refused: ${result.violations.join("; ")}`);
    expect(result.tag).toBe("nightly-20270101");
    const conf = path.join(root, "src-tauri/tauri.conf.json");
    expect(checkMsiVersion("0.9.0-nightly.20270101", conf)).toEqual([]);
    expect(checkBundleTargets("0.9.0-nightly.20270101", conf)).toEqual([]);
    expect(msiVersion("0.9.0-nightly.20270101")).toBeNull();
    // A nightly carrying the stable "all" or the beta list is a violation.
    const confJson = JSON.parse(readFileSync(conf, "utf8"));
    writeFileSync(conf, JSON.stringify({ ...confJson, bundle: { ...confJson.bundle, targets: "all" } }));
    expect(checkBundleTargets("0.9.0-nightly.20270101", conf).join()).toMatch(/nightly 0\.9\.0-nightly\.20270101 needs bundle\.targets/);
    writeFileSync(conf, JSON.stringify({ ...confJson, bundle: { ...confJson.bundle, targets: ["app", "dmg", "deb", "appimage", "nsis", "msi"] } }));
    expect(checkBundleTargets("0.9.0-nightly.20270101", conf).join()).toMatch(/nightly/);
  });

  it("supports labs channel version and labs-* tag grammar", () => {
    expect(parseReleaseVersion("0.2.6-labs.1")).toMatchObject({
      major: 0,
      minor: 2,
      patch: 6,
      labs: 1,
      channel: "labs",
    });
    expect(channelOf("0.2.6-labs.1")).toBe("labs");
    expect(isPrerelease("0.2.6-labs.1")).toBe(true);
    expect(tagForVersion("0.2.6-labs.1")).toBe("labs-0.2.6-labs.1");
    expect(compareReleaseVersions("0.2.6-beta.2", "0.2.6-labs.1")).toBeLessThan(0);
    expect(compareReleaseVersions("0.2.6-labs.1", "0.2.6-nightly.20261202")).toBeLessThan(0);
    expect(compareReleaseVersions("0.2.6-labs.1", "0.2.6")).toBeLessThan(0);
  });
});
