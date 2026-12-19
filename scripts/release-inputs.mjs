#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The optional per-release inputs of the update pipeline, read in ONE place.
 *
 * Tag annotation lines (the message of an annotated `vX.Y.Z[-beta.N]` tag; a
 * lightweight tag carries none, and a nightly ignores them all):
 *
 *   Waylode-Min-Supported: x.y.z   installs older than this are told the update is required
 *   Waylode-Critical: true         the release fixes something users must not skip
 *   Waylode-Rollout: N             initial staged-rollout percent, 0-100 (stable default 100)
 *
 * and the release notes the manifest carries: the CHANGELOG.md section for the
 * version (else the release body), as plain text capped at 8 KB on a character
 * boundary. The sign job hashes them into the signed update metadata; the
 * manifest publisher recomputes them and refuses a mismatch.
 *
 * A malformed or repeated line fails the run: an input that cannot be read must
 * never look like an input that was absent.
 *
 * Exit codes of the CLI: 0 printed the inputs as JSON · 1 refused · 2 bad arguments.
 */
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { channelOf, parseReleaseVersion } from "./check-release-version.mjs";
import { extractNotes } from "./release-notes.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

/** The manifest's notes are capped at this many UTF-8 bytes. */
export const NOTES_MAX_BYTES = 8 * 1024;

/**
 * @typedef {{ minSupported: string | null, critical: boolean, rollout: number | null }} ReleaseAnnotation
 */

/**
 * @param {string} text the annotation (tag message)
 * @returns {ReleaseAnnotation}
 */
export function parseAnnotation(text) {
  /** @type {ReleaseAnnotation} */
  const out = { minSupported: null, critical: false, rollout: null };
  const seen = new Set();
  for (const raw of text.replace(/\r\n/g, "\n").split("\n")) {
    const line = raw.trim();
    const match = /^Waylode-(Min-Supported|Critical|Rollout):(.*)$/i.exec(line);
    if (!match) {
      if (/^Waylode-/i.test(line)) throw new Error(`unknown release annotation line: ${JSON.stringify(line)}`);
      continue;
    }
    const key = match[1].toLowerCase();
    if (seen.has(key)) throw new Error(`release annotation repeats Waylode-${match[1]}`);
    seen.add(key);
    const value = match[2].trim();
    if (key === "min-supported") {
      if (parseReleaseVersion(value) === null) throw new Error(`Waylode-Min-Supported ${JSON.stringify(value)} is not a release version`);
      out.minSupported = value;
    } else if (key === "critical") {
      if (value !== "true" && value !== "false") throw new Error(`Waylode-Critical must be true or false, got ${JSON.stringify(value)}`);
      out.critical = value === "true";
    } else {
      if (!/^\d{1,3}$/.test(value) || Number(value) > 100) throw new Error(`Waylode-Rollout must be an integer 0-100, got ${JSON.stringify(value)}`);
      out.rollout = Number(value);
    }
  }
  return out;
}

/**
 * The annotation of `tag` from the local clone, or the defaults for a
 * lightweight tag (whose "contents" would be the commit message, not an
 * annotation) and for a nightly.
 *
 * @param {string} tag
 * @param {(program: string, args: string[]) => { status: number | null, stdout: string }} [git]
 * @returns {ReleaseAnnotation}
 */
export function readTagAnnotation(tag, git = runGit) {
  if (tag.startsWith("nightly-")) return parseAnnotation("");
  const result = git("git", ["for-each-ref", `refs/tags/${tag}`, "--format=%(objecttype)%0a%(contents)"]);
  if (result.status !== 0) throw new Error(`could not read tag ${tag}`);
  const out = result.stdout;
  if (out.trim() === "") throw new Error(`tag ${tag} is not in this clone (fetch tags first)`);
  if (!out.startsWith("tag\n")) return parseAnnotation("");
  return parseAnnotation(out.slice("tag\n".length));
}

/** @type {(program: string, args: string[]) => { status: number | null, stdout: string }} */
function runGit(program, args) {
  const result = spawnSync(program, args, { encoding: "utf8", timeout: 60_000, maxBuffer: 4 * 1024 * 1024 });
  return { status: result.error ? null : result.status, stdout: result.stdout ?? "" };
}

/**
 * Markdown to plain text, enough for an update dialog: heading marks, emphasis,
 * code ticks and link syntax go; text, list bullets and line breaks stay.
 *
 * @param {string} markdown
 */
export function plainText(markdown) {
  return markdown
    .replace(/\r\n/g, "\n")
    .replace(/\[([^\]]+)\]\(([^)]*)\)/g, "$1 ($2)")
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/(\*\*|__)(.*?)\1/g, "$2")
    .replace(/`+/g, "")
    .replace(/[ \t]+$/gm, "")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/**
 * Caps text at `maxBytes` UTF-8 bytes without splitting a character.
 *
 * @param {string} text
 * @param {number} [maxBytes]
 */
export function capNotes(text, maxBytes = NOTES_MAX_BYTES) {
  if (Buffer.byteLength(text, "utf8") <= maxBytes) return text;
  let bytes = 0;
  let end = 0;
  for (const char of text) {
    const size = Buffer.byteLength(char, "utf8");
    if (bytes + size > maxBytes) break;
    bytes += size;
    end += char.length;
  }
  return text.slice(0, end);
}

/**
 * The notes of a nightly that has no changelog section: a pure function of the
 * version, so the sign job (which cannot see the release) and the publisher
 * (which can) agree on its hash. nightly-release.mjs uses it as the release body.
 *
 * @param {string} version
 */
export function nightlyNotes(version) {
  return `Waylode ${version}: an automated, unreviewed build of main.`;
}

/**
 * @param {{ version: string, changelog?: string | null, body?: string | null }} input
 * @returns {{ notes: string, source: "changelog" | "release-body" | "nightly-default" }}
 */
export function notesFor({ version, changelog = null, body = null }) {
  if (parseReleaseVersion(version) === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (changelog) {
    const section = extractNotes(changelog, version);
    if (section.found) return { notes: capNotes(plainText(section.body)), source: "changelog" };
  }
  if (body && body.trim() !== "") return { notes: capNotes(plainText(body)), source: "release-body" };
  if (channelOf(version) === "nightly") return { notes: nightlyNotes(version), source: "nightly-default" };
  throw new Error(`no release notes for ${version}: CHANGELOG.md has no section and the release has no body`);
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ tag?: string, version?: string, changelog: string }} */
  const options = { changelog: path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "CHANGELOG.md") };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = argv[i + 1];
    if (arg !== "--tag" && arg !== "--version" && arg !== "--changelog") throw new Error(`unknown argument: ${arg}`);
    if (value === undefined || value === "") throw new Error(`${arg} requires a value`);
    options[arg === "--tag" ? "tag" : arg === "--version" ? "version" : "changelog"] = arg === "--changelog" ? path.resolve(value) : value;
    i += 1;
  }
  if (!options.tag) throw new Error("--tag is required");
  if (!options.version) throw new Error("--version is required");
  return { tag: options.tag, version: options.version, changelog: options.changelog };
}

export function usage() {
  return formatUsage({
    name: "release-inputs",
    summary: "Print a release's optional inputs (tag annotation lines) and its notes as JSON.",
    flags: [
      { flag: "--tag <tag>", description: "the release tag (annotation lines are read from the local clone)" },
      { flag: "--version <version>", description: "the release version" },
      { flag: "--changelog <file>", description: "CHANGELOG.md (default: the repository's)" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 printed · 1 refused (malformed annotation, no notes) · 2 bad arguments",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let options;
  try {
    options = parseArgs(argv);
  } catch (err) {
    console.error(`release-inputs: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  try {
    const annotation = readTagAnnotation(options.tag);
    const { notes, source } = notesFor({ version: options.version, changelog: readFileSync(options.changelog, "utf8") });
    console.log(JSON.stringify({ ...annotation, notes, source }, null, 2));
    return 0;
  } catch (err) {
    console.error(`release-inputs: refused: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
