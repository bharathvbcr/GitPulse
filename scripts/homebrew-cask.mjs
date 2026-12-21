#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Render distribution/homebrew/waylode.rb for one release into Casks/waylode.rb.
 * This repository is the tap; the file appears with the first notarized release.
 *
 * The digest comes from the release's own `Waylode_<version>_SHA256SUMS.txt`.
 * The tap has one cask, so it only moves forward: a version older than the one
 * it holds is skipped, and so is a beta once the tap holds a stable release.
 *
 * Exit codes: 0 written, unchanged or skipped · 2 usage or invalid input.
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { PLATFORM_INSTALLERS } from "./check-release-assets.mjs";
import { compareReleaseVersions, parseReleaseVersion } from "./check-release-version.mjs";
import { parseChecksumsManifest } from "./release-state.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const TEMPLATE = fileURLToPath(new URL("../distribution/homebrew/waylode.rb", import.meta.url));
const VERSION_LINE = /^(\s*version\s+)"([^"]*)"$/m;
const SHA_LINE = /^(\s*sha256\s+)"[^"]*"$/m;

/** @param {string} version */
function channel(version) {
  const parsed = parseReleaseVersion(version);
  if (!parsed) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  return parsed.channel;
}

/**
 * @param {string} template
 * @param {string} version
 * @param {string} checksumsText
 */
export function renderCask(template, version, checksumsText) {
  if (!["stable", "beta"].includes(channel(version))) throw new Error(`the cask ships stable and beta releases, not ${version}`);
  const dmg = PLATFORM_INSTALLERS["macos-latest"](version).find((name) => name.endsWith(".dmg"));
  if (!dmg) throw new Error("PLATFORM_INSTALLERS names no macOS DMG");
  const digest = parseChecksumsManifest(checksumsText).get(dmg)?.replace(/^sha256:/i, "").toLowerCase();
  if (!digest || !/^[a-f0-9]{64}$/.test(digest)) throw new Error(`SHA256SUMS has no digest for ${dmg}`);
  if (!VERSION_LINE.test(template) || !SHA_LINE.test(template)) throw new Error("the cask template needs one version and one sha256 line");
  const url = /^\s*url\s+"([^"]+)"/m.exec(template)?.[1].replaceAll("#{version}", version);
  if (!url?.endsWith(`/releases/download/v${version}/${dmg}`)) throw new Error(`the cask url does not name ${dmg}: ${url}`);
  return template.replace(VERSION_LINE, `$1"${version}"`).replace(SHA_LINE, `$1"${digest}"`);
}

/**
 * Why `next` must not replace the tap's current cask, or null when it may.
 *
 * @param {string | null} current the cask the tap holds, or null for a new tap
 * @param {string} next
 */
export function skipReason(current, next) {
  if (current === null) return null;
  const held = VERSION_LINE.exec(current)?.[2];
  if (!held) throw new Error("the tap's cask has no version line");
  if (channel(held) === "stable" && channel(next) !== "stable") return `the tap holds stable ${held}; ${next} is a pre-release`;
  if (compareReleaseVersions(next, held) < 0) return `the tap already holds ${held}, newer than ${next}`;
  return null;
}

/**
 * @param {{ version: string, checksums: string, tap: string }} options
 * @returns {string} what was done
 */
export function publishCask({ version, checksums, tap }) {
  const target = path.join(tap, "Casks", "waylode.rb");
  const current = existsSync(target) ? readFileSync(target, "utf8") : null;
  const rendered = renderCask(readFileSync(TEMPLATE, "utf8"), version, readFileSync(checksums, "utf8"));
  const reason = skipReason(current, version);
  if (reason) return `skipped: ${reason}`;
  if (rendered === current) return `unchanged: Casks/waylode.rb is already ${version}`;
  mkdirSync(path.dirname(target), { recursive: true });
  writeFileSync(target, rendered);
  return `wrote Casks/waylode.rb for ${version}`;
}

export function usage() {
  return formatUsage({
    name: "homebrew-cask",
    summary: "Render the Waylode Homebrew cask for a release into a tap checkout.",
    flags: [
      { flag: "--version <ver>", description: "release version, without a leading v" },
      { flag: "--checksums <path>", description: "the release's Waylode_<version>_SHA256SUMS.txt" },
      { flag: "--tap <dir>", description: "tap checkout; Casks/waylode.rb is written there" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 written, unchanged or skipped · 2 usage or invalid input",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  try {
    /** @type {Record<string, string>} */
    const args = {};
    for (let i = 0; i < argv.length; i += 2) {
      const flag = argv[i];
      const value = argv[i + 1];
      if (!["--version", "--checksums", "--tap"].includes(flag)) throw new Error(`unknown argument: ${flag}`);
      if (value === undefined) throw new Error(`${flag} requires a value`);
      args[flag.slice(2)] = value;
    }
    const { version, checksums, tap } = args;
    if (!version || !checksums || !tap) throw new Error("--version, --checksums and --tap are required");
    console.log(publishCask({ version, checksums, tap }));
    return 0;
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    return 2;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
