// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { expectedInstallerNames } from "./check-release-assets.mjs";
import { main, publishCask, renderCask, skipReason } from "./homebrew-cask.mjs";

const read = (rel: string) => readFileSync(new URL(`../${rel}`, import.meta.url), "utf8");
const template = read("distribution/homebrew/waylode.rb");
const digest = "ab".repeat(32);
const sums = (version: string) =>
  `${expectedInstallerNames(version)
    .map((name) => `${name.endsWith(".dmg") ? digest : "cd".repeat(32)}  ${name}`)
    .join("\n")}\n`;

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

function release(version: string) {
  const tap = mkdtempSync(path.join(tmpdir(), "waylode-tap-"));
  dirs.push(tap);
  const checksums = path.join(tap, "sums.txt");
  writeFileSync(checksums, sums(version));
  return { version, checksums, tap };
}

describe("the cask", () => {
  it("takes the version and the DMG's digest from the release", () => {
    const cask = renderCask(template, "0.3.0-beta.1", sums("0.3.0-beta.1"));
    expect(cask).toContain('version "0.3.0-beta.1"');
    expect(cask).toContain(`sha256 "${digest}"`);
    expect(cask.split("\n")).toHaveLength(template.split("\n").length);
  });

  it("refuses a release without the DMG, a channel with no cask, and a bad version", () => {
    expect(() => renderCask(template, "0.3.0", sums("0.2.9"))).toThrow(/no digest for Waylode_0\.3\.0_aarch64\.dmg/);
    expect(() => renderCask(template, "0.3.0-nightly.20261221", sums("0.3.0"))).toThrow(/stable and beta/);
    expect(() => renderCask(template, "latest", sums("0.3.0"))).toThrow(/not a release version/);
  });

  it("links only binaries the app crate builds", () => {
    const cargo = read("src-tauri/Cargo.toml");
    const linked = [...template.matchAll(/Contents\/MacOS\/([\w-]+)"/g)].map((m) => m[1]);
    expect(linked.length).toBeGreaterThan(0);
    for (const name of linked) expect(cargo).toContain(`name = "${name}"`);
  });
});

describe("moving the tap", () => {
  const held = (version: string) => renderCask(template, version, sums(version));

  it("only moves forward, and never from a stable release to a beta", () => {
    expect(skipReason(null, "0.2.0-beta.2")).toBeNull();
    expect(skipReason(held("0.2.0-beta.2"), "0.2.0-beta.10")).toBeNull();
    expect(skipReason(held("0.2.0-beta.2"), "0.2.0")).toBeNull();
    expect(skipReason(held("0.2.0-beta.10"), "0.2.0-beta.2")).toMatch(/newer than/);
    expect(skipReason(held("0.2.0"), "0.3.0-beta.1")).toMatch(/pre-release/);
  });

  it("writes a new tap, reports a rerun as unchanged, and leaves a newer cask alone", () => {
    const first = release("0.3.0");
    expect(publishCask(first)).toMatch(/^wrote/);
    expect(publishCask(first)).toMatch(/^unchanged/);
    const older = { ...release("0.2.0"), tap: first.tap };
    expect(publishCask(older)).toMatch(/^skipped/);
    expect(readFileSync(path.join(first.tap, "Casks/waylode.rb"), "utf8")).toContain('version "0.3.0"');
  });

  it("exits 2 and writes nothing on bad input", () => {
    const { tap } = release("0.3.0");
    expect(main(["--version", "0.3.0", "--tap", tap])).toBe(2);
    expect(main(["--version", "0.3.0", "--tap", tap, "--checksums", path.join(tap, "absent")])).toBe(2);
    expect(readdirSync(tap)).toEqual(["sums.txt"]);
  });
});

describe("the cask template", () => {
  it("lets a plain `brew upgrade` install a newer release", () => {
    // The app checks the stable channel until told otherwise, so it does not move a beta on by itself.
    expect(template).not.toMatch(/^\s*auto_updates\b/m);
  });

  it("removes every agent the app can install, and only when zapped", () => {
    const zap = template.slice(template.indexOf("  zap launchctl:"), template.indexOf("  caveats"));
    for (const label of ["dev.vbcr.waylode.awake", "dev.vbcr.waylode.hygiene", "Waylode"]) {
      expect(zap).toContain(`"${label}",`);
      expect(zap).toContain(`"~/Library/LaunchAgents/${label}.plist",`);
    }
    expect(template).not.toMatch(/^\s*uninstall\b/m);
  });
});

describe("publish-homebrew.yml", () => {
  const workflow = read(".github/workflows/publish-homebrew.yml");
  const [verify, publish] = workflow.split("\n  publish:\n");

  it("checks notarization of the DMG and the app before the job that can write to the repository", () => {
    expect(verify).toContain('xcrun stapler validate "$dmg"');
    expect(verify).toContain("spctl --assess --type execute --verbose=2 mnt/Waylode.app");
    expect(verify).not.toMatch(/(contents|pull-requests): write/);
    expect(verify).not.toContain("continue-on-error");
    expect(publish).toContain("needs: [verify]");
    expect(publish).not.toMatch(/if: .*always\(\)/);
  });

  it("changes the cask through a pull request, never a push to main", () => {
    expect(publish).toContain("ref: main");
    expect(publish).toContain('gh pr create --base main --head "$branch"');
    expect(publish.match(/\bpush\b.*origin.*/g)).toEqual(['push --force origin "HEAD:refs/heads/${branch}"']);
    expect(workflow).not.toMatch(/secrets\.(?!GITHUB_TOKEN)/);
  });

  it("is the only workflow that writes the cask", () => {
    expect(read(".github/workflows/channel-manifests.yml")).not.toMatch(/packaging\/|update-package-manifests/);
  });
});
