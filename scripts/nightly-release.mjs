#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Publish and prune the nightly prereleases.
 *
 *   publish --tag nightly-YYYYMMDD --version X.Y.Z-nightly.YYYYMMDD --commit <sha> --dir <staged>
 *     Creates (or resumes) a DRAFT prerelease for the tag, uploads every staged
 *     installer and signature, requires the draft to hold exactly
 *     expectedUploadNames(version), and only then publishes it. Drafts are
 *     invisible to the updater and to `releases/tags`, so a half-uploaded
 *     nightly is never offered; the manifest step (channel-manifests.yml) runs
 *     after this and requires the release to be published.
 *   prune --keep N
 *     Deletes nightly releases, and their tags, beyond the newest N, and
 *     orphans: nightly-YYYYMMDD tags (and drafts) with no published release that
 *     are older than the newest published nightly.
 *   cleanup --tag nightly-YYYYMMDD
 *     For a failed run: deletes that exact tag and its draft. A published
 *     release is never touched.
 *
 * This is the nightly's whole release lifecycle. It does not use release-state.mjs:
 * that owns the stable/beta draft (changelog notes, a green CI run for the
 * tagged commit, SBOMs, a manual publish) and its tag grammar refuses nightly
 * tags on purpose. What a nightly keeps from it is the exact asset set, the
 * remote tag identity check and bounded, idempotent uploads.
 *
 * Exit codes: 0 done · 1 refused or failed · 2 bad arguments.
 */
import { spawnSync } from "node:child_process";
import { readdirSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { expectedUploadNames } from "./check-release-assets.mjs";
import { channelOf, parseNightlyTag, tagForVersion } from "./check-release-version.mjs";
import { MAX_ATTEMPTS, MAX_PAGES, RELEASE_REPO, ghApi, listReleases, sleepSync, withRetry } from "./publish-channel-manifests.mjs";
export { listReleases };
import { nightlyNotes } from "./release-inputs.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

/** Nightly releases kept by default. */
export const DEFAULT_KEEP = 7;
/** One installer upload may take this long. */
export const UPLOAD_TIMEOUT_MS = 10 * 60 * 1000;

/**
 * @typedef {import("./publish-channel-manifests.mjs").Gh} Gh
 * @typedef {{ id: number, tag_name: string, draft: boolean, prerelease: boolean, upload_url: string, assets?: { id: number, name: string, size: number, state: string }[] }} Release
 */

/**
 * @returns {(program: string, args: string[]) => { status: number | null, stdout: string }}
 */
function gitRunner() {
  return (program, args) => {
    const result = spawnSync(program, args, { encoding: "utf8", timeout: 60_000, env: { ...process.env, GIT_TERMINAL_PROMPT: "0" } });
    return { status: result.error ? null : result.status, stdout: result.stdout ?? "" };
  };
}

/**
 * The remote tag must name the commit that was built: a tag moved after the
 * build must not publish this tree under it.
 *
 * @param {string} tag
 * @param {string} commit
 * @param {(program: string, args: string[]) => { status: number | null, stdout: string }} git
 */
export function checkRemoteTag(tag, commit, git) {
  const result = git("git", ["ls-remote", "--exit-code", "origin", `refs/tags/${tag}`, `refs/tags/${tag}^{}`]);
  if (result.status !== 0) throw new Error(`remote tag ${tag} could not be verified`);
  const refs = result.stdout.trim().split(/\r?\n/).filter(Boolean).map((line) => line.split(/\s+/));
  const tagged = refs.find(([, ref]) => ref === `refs/tags/${tag}`);
  const peeled = refs.find(([, ref]) => ref === `refs/tags/${tag}^{}`);
  if (!tagged) throw new Error(`remote tag ${tag} does not exist`);
  if ((peeled ?? tagged)[0] !== commit) throw new Error(`remote tag ${tag} names ${(peeled ?? tagged)[0]}, not the built commit ${commit}`);
}

/**
 * @param {{
 *   tag: string, version: string, commit: string, dir: string, repo?: string, sourceRepo?: string, gh?: Gh,
 *   git?: (program: string, args: string[]) => { status: number | null, stdout: string },
 *   sleep?: (ms: number) => void,
 * }} options
 */
export function publishNightly({ tag, version, commit, dir, repo = RELEASE_REPO, sourceRepo = repo, gh = ghApi, git = gitRunner(), sleep = sleepSync }) {
  if (channelOf(version) !== "nightly") throw new Error(`${JSON.stringify(version)} is not a nightly version`);
  if (tagForVersion(version) !== tag) throw new Error(`tag ${JSON.stringify(tag)} is not the tag of ${version}`);
  if (!/^[a-f0-9]{40}$/.test(commit)) throw new Error("commit must be a full SHA");
  if (!/^[A-Za-z0-9-]+\/[A-Za-z0-9_.-]+$/.test(repo)) throw new Error("invalid repository");
  if (!/^[A-Za-z0-9-]+\/[A-Za-z0-9_.-]+$/.test(sourceRepo)) throw new Error("invalid source repository");
  const isCrossRepo = repo !== sourceRepo;
  checkRemoteTag(tag, commit, git);

  const wanted = expectedUploadNames(version);
  const staged = readdirSync(dir).sort();
  if (JSON.stringify(staged) !== JSON.stringify(wanted)) {
    throw new Error(`staged set is not exact (expected ${wanted.join(", ")}; found ${staged.join(", ")})`);
  }
  for (const name of staged) {
    if (!statSync(path.join(dir, name)).isFile() || statSync(path.join(dir, name)).size === 0) throw new Error(`${name} is empty or not a file`);
  }

  const existing = listReleases(gh, repo, sleep).filter((release) => release.tag_name === tag);
  if (existing.length > 1) throw new Error(`multiple releases for ${tag}`);
  if (existing[0] && existing[0].draft !== true) throw new Error(`release ${tag} is already published`);
  /** @type {Release} */
  const draft = existing[0] ?? JSON.parse(withRetry(() => gh("POST", `repos/${repo}/releases`, {
    input: JSON.stringify({
      tag_name: tag, ...(isCrossRepo ? {} : { target_commitish: commit }), name: `Waylode nightly ${tag.slice("nightly-".length)}`, draft: true, prerelease: true, make_latest: "false",
      body: nightlyNotes(version),
    }),
  }), { what: `create the draft for ${tag}`, sleep }).body);
  if (draft.draft !== true || draft.prerelease !== true) throw new Error(`release ${tag} is not a draft prerelease`);
  const prefix = `https://uploads.github.com/repos/${repo}/releases/${draft.id}/assets`;
  if (draft.upload_url !== `${prefix}{?name,label}`) throw new Error("draft upload URL names another release");

  // A resumed draft starts from nothing: leftovers may be partial.
  for (const asset of draft.assets ?? []) {
    withRetry(() => gh("DELETE", `repos/${repo}/releases/assets/${asset.id}`), { what: `delete leftover ${asset.name}`, ok: [204], sleep });
  }
  for (const name of staged) {
    const file = path.join(dir, name);
    for (let attempt = 1; ; attempt += 1) {
      const res = gh("POST", `${prefix}?name=${encodeURIComponent(name)}`, { headers: ["Content-Type: application/octet-stream"], inputFile: file, timeoutMs: UPLOAD_TIMEOUT_MS });
      if (res.status >= 200 && res.status < 300) break;
      const transient = res.status === 0 || res.status === 429 || res.status >= 500;
      if (!transient || attempt >= MAX_ATTEMPTS) throw new Error(`upload of ${name} failed (HTTP ${res.status}, attempt ${attempt})`);
      // A failed upload can leave a partial asset behind; the retry must not 422 on it.
      const current = JSON.parse(withRetry(() => gh("GET", `repos/${repo}/releases/${draft.id}`), { what: "re-read the draft", sleep }).body);
      for (const asset of current.assets ?? []) {
        if (asset.name === name) withRetry(() => gh("DELETE", `repos/${repo}/releases/assets/${asset.id}`), { what: `delete partial ${name}`, ok: [204], sleep });
      }
      sleep(1000 * attempt);
    }
  }

  const confirmed = JSON.parse(withRetry(() => gh("GET", `repos/${repo}/releases/${draft.id}`), { what: "re-read the draft", sleep }).body);
  const present = (confirmed.assets ?? []).map((/** @type {{ name: string }} */ asset) => asset.name).sort();
  if (JSON.stringify(present) !== JSON.stringify(wanted)) throw new Error(`draft asset set is not exact (expected ${wanted.join(", ")}; found ${present.join(", ")})`);
  for (const asset of confirmed.assets) {
    if (asset.state !== "uploaded" || !(asset.size > 0)) throw new Error(`${asset.name} is not fully uploaded (state ${asset.state}, size ${asset.size})`);
  }
  checkRemoteTag(tag, commit, git);

  const published = JSON.parse(withRetry(() => gh("PATCH", `repos/${repo}/releases/${draft.id}`, {
    input: JSON.stringify({ draft: false, prerelease: true, make_latest: "false" }),
  }), { what: `publish ${tag}`, sleep }).body);
  if (published.draft !== false || published.prerelease !== true) throw new Error(`${tag} did not publish as a prerelease`);
  return { releaseId: draft.id, tag, version, assets: wanted };
}

/**
 * Every nightly tag ref of the repository, bounded.
 *
 * @param {Gh} gh
 * @param {string} repo
 * @param {(ms: number) => void} sleep
 * @returns {string[]}
 */
export function listNightlyTags(gh, repo, sleep) {
  /** @type {string[]} */
  const tags = [];
  for (let page = 1; page <= MAX_PAGES; page += 1) {
    const res = withRetry(() => gh("GET", `repos/${repo}/git/matching-refs/tags/nightly-?per_page=100&page=${page}`), { what: "list nightly tags", sleep });
    const batch = JSON.parse(res.body);
    if (!Array.isArray(batch)) throw new Error("tag list is not an array");
    for (const ref of batch) {
      const name = String(ref.ref ?? "").replace(/^refs\/tags\//, "");
      if (parseNightlyTag(name).ok) tags.push(name);
    }
    if (batch.length < 100) return tags;
  }
  throw new Error(`tag list exceeds ${MAX_PAGES} pages; cannot prove a nightly tag is absent`);
}

/**
 * @param {Gh} gh
 * @param {string} repo
 * @param {string} tag
 * @param {(ms: number) => void} sleep
 */
function deleteTagRef(gh, repo, tag, sleep) {
  // A missing ref (already gone) is fine.
  withRetry(() => gh("DELETE", `repos/${repo}/git/refs/tags/${tag}`), { what: `delete tag ${tag}`, ok: [204, 404, 422], sleep });
}

/**
 * The failure path of a nightly run: removes THIS run's tag and draft so the
 * next plan is not blocked by a tag that shipped nothing. Only an exact
 * `nightly-YYYYMMDD` is accepted, and a published release is left alone (the
 * run got as far as shipping; deleting it would pull a live nightly).
 *
 * @param {{ tag: string, repo?: string, sourceRepo?: string, gh?: Gh, sourceGh?: Gh, sleep?: (ms: number) => void }} options
 * @returns {{ tag: string, published: boolean, deletedDrafts: number[], deletedTag: boolean }}
 */
export function cleanupNightly({ tag, repo = RELEASE_REPO, sourceRepo = repo, gh = ghApi, sourceGh = gh, sleep = sleepSync }) {
  if (!parseNightlyTag(tag).ok) throw new Error(`not a nightly tag: ${JSON.stringify(tag)}`);
  const releases = listReleases(gh, repo, sleep).filter((release) => release.tag_name === tag);
  if (releases.some((release) => release.draft !== true)) return { tag, published: true, deletedDrafts: [], deletedTag: false };
  const deletedDrafts = [];
  for (const release of releases) {
    withRetry(() => gh("DELETE", `repos/${repo}/releases/${release.id}`), { what: `delete draft ${tag}`, ok: [204, 404], sleep });
    deletedDrafts.push(release.id);
  }
  deleteTagRef(gh, repo, tag, sleep);
  if (sourceRepo !== repo) deleteTagRef(sourceGh, sourceRepo, tag, sleep);
  return { tag, published: false, deletedDrafts, deletedTag: true };
}

/**
 * Deletes nightly releases beyond the newest `keep`, with their tags. Only a
 * release whose tag is exactly `nightly-YYYYMMDD` and which is a prerelease can
 * be touched, so no stable, beta or rolling release is ever in reach.
 *
 * @param {{ keep: number, repo?: string, sourceRepo?: string, gh?: Gh, sourceGh?: Gh, sleep?: (ms: number) => void }} options
 * @returns {{ kept: string[], deleted: string[], orphans: string[] }}
 */
export function pruneNightlies({ keep, repo = RELEASE_REPO, sourceRepo = repo, gh = ghApi, sourceGh = gh, sleep = sleepSync }) {
  if (!Number.isSafeInteger(keep) || keep < 1) throw new Error("--keep must be a positive integer");
  const all = listReleases(gh, repo, sleep).filter((release) => parseNightlyTag(release.tag_name).ok && release.prerelease === true);
  const nightlies = all.filter((release) => release.draft === false).sort((a, b) => (a.tag_name < b.tag_name ? 1 : -1));
  const kept = nightlies.slice(0, keep).map((release) => release.tag_name);
  const deleted = [];
  for (const release of nightlies.slice(keep)) {
    withRetry(() => gh("DELETE", `repos/${repo}/releases/${release.id}`), { what: `delete release ${release.tag_name}`, ok: [204], sleep });
    // Deleting a release leaves its tag.
    deleteTagRef(gh, repo, release.tag_name, sleep);
    if (sourceRepo !== repo) deleteTagRef(sourceGh, sourceRepo, release.tag_name, sleep);
    deleted.push(release.tag_name);
  }
  // Orphans: a nightly tag (or draft) with no published release, older than the
  // newest published nightly. Newer ones may be a run still in flight.
  const orphans = [];
  const newest = nightlies[0]?.tag_name;
  if (newest) {
    const publishedTags = new Set(nightlies.map((release) => release.tag_name));
    const repoTags = listNightlyTags(gh, repo, sleep);
    const sourceTags = sourceRepo !== repo ? listNightlyTags(sourceGh, sourceRepo, sleep) : [];
    const names = new Set([...repoTags, ...sourceTags, ...all.filter((release) => release.draft === true).map((release) => release.tag_name)]);
    for (const name of [...names].sort()) {
      if (publishedTags.has(name) || name >= newest) continue;
      for (const draft of all.filter((release) => release.draft === true && release.tag_name === name)) {
        withRetry(() => gh("DELETE", `repos/${repo}/releases/${draft.id}`), { what: `delete draft ${name}`, ok: [204, 404], sleep });
      }
      deleteTagRef(gh, repo, name, sleep);
      if (sourceRepo !== repo) deleteTagRef(sourceGh, sourceRepo, name, sleep);
      orphans.push(name);
    }
  }
  return { kept, deleted, orphans };
}

/**
 * @param {string[]} argv
 * @returns {{ command: "publish", tag: string, version: string, commit: string, dir: string } | { command: "cleanup", tag: string } | { command: "prune", keep: number }}
 */
export function parseArgs(argv) {
  const [command, ...rest] = argv;
  if (command !== "publish" && command !== "prune" && command !== "cleanup") throw new Error("usage: nightly-release.mjs publish|prune|cleanup [options]");
  /** @type {Record<string, string>} */
  const values = {};
  const allowed = command === "publish" ? ["--tag", "--version", "--commit", "--dir"] : command === "cleanup" ? ["--tag"] : ["--keep"];
  for (let i = 0; i < rest.length; i += 1) {
    const flag = rest[i];
    if (!allowed.includes(flag)) throw new Error(`unknown argument: ${flag}`);
    const value = rest[++i];
    if (value === undefined || value === "") throw new Error(`${flag} requires a value`);
    values[flag] = value;
  }
  if (command === "cleanup") {
    if (!values["--tag"]) throw new Error("--tag is required");
    return { command, tag: values["--tag"] };
  }
  if (command === "prune") return { command, keep: values["--keep"] === undefined ? DEFAULT_KEEP : Number(values["--keep"]) };
  for (const flag of allowed) if (!values[flag]) throw new Error(`${flag} is required`);
  return { command, tag: values["--tag"], version: values["--version"], commit: values["--commit"], dir: path.resolve(values["--dir"]) };
}

export function usage() {
  return formatUsage({
    name: "nightly-release",
    summary: "Publish a nightly as a verified prerelease, and prune old nightly releases and tags.",
    flags: [
      { flag: "publish --tag <t> --version <v> --commit <sha> --dir <d>", description: "upload the staged installers and signatures to a draft prerelease, require the exact set, then publish" },
      { flag: "prune [--keep <n>]", description: `delete nightly releases and tags beyond the newest n (default ${DEFAULT_KEEP})` },
      { flag: "cleanup --tag <nightly-YYYYMMDD>", description: "after a failed run, delete that tag and its draft (a published release is never touched)" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 done · 1 refused or failed · 2 bad arguments (GH_TOKEN and GH_REPO in the environment)",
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
    console.error(`nightly-release: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  try {
    const repo = process.env.GH_REPO ?? RELEASE_REPO;
    const sourceRepo = process.env.SOURCE_REPO ?? repo;
    /** @type {Gh} */
    const sourceGh = process.env.SOURCE_GH_TOKEN
      ? (method, endpoint, opts = {}) => ghApi(method, endpoint, { ...opts, env: { ...opts.env, GH_TOKEN: process.env.SOURCE_GH_TOKEN } })
      : ghApi;
    const result = options.command === "publish" ? publishNightly({ ...options, repo, sourceRepo })
      : options.command === "cleanup" ? cleanupNightly({ tag: options.tag, repo, sourceRepo, sourceGh })
        : pruneNightlies({ keep: options.keep, repo, sourceRepo, sourceGh });
    console.log(JSON.stringify(result, null, 2));
    return 0;
  } catch (err) {
    console.error(`nightly-release: refused: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
