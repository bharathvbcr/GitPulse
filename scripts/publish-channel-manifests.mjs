#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Publish the Tauri updater's static manifests: stable.json, beta.json and
 * nightly.json, rolling assets of the `update-channels` release, and run the
 * channel controls (halt, resume, staged rollout, withdraw).
 *
 * An installed app's updater GETs one of those files, compares its `version`
 * with its own, and applies the `url` + `signature` of its platform's entry.
 * A release is eligible for the channels its SIGNED metadata lists:
 *
 *   stable vX.Y.Z           -> stable.json, beta.json, nightly.json
 *   beta   vX.Y.Z-beta.N    ->              beta.json, nightly.json
 *   nightly nightly-YYYYMMDD ->                         nightly.json
 *
 * so a nightly user moves onto a beta or stable that passes them, and a stable
 * user is never offered a pre-release.
 *
 * A Labs build is offered only from a repository GitHub confirms is private.
 * Anywhere else it cannot be published, resumed or widened, and it is never
 * picked as a channel's head. `halt` and `withdraw` work everywhere: they only
 * stop a build from being served. `halt` alone needs no answer from GitHub about
 * the repository's visibility.
 *
 * Every channel is RECOMPUTED, on every run, as the highest published,
 * signature-valid, non-withdrawn release eligible for it; the files already
 * there are not trusted as a source. "Valid" means: the update metadata and
 * every platform signature carry this release's file name and version and were
 * made by the key in tauri.conf.json (scripts/sign-updater-assets.mjs
 * verifyUpdaterSignature, one owner), the metadata's channels, platforms and
 * notes hash match, and every installer and signature is uploaded. Nothing is
 * written for a release that fails, and a rerun heals an interrupted write.
 *
 * Only `withdraw` may lower a channel. Every other action refuses to write a
 * version below what the channel file, or a leftover staging file of an
 * interrupted write, already holds.
 *
 * The plugin ignores unknown fields, so every extension lives under ONE key,
 * `waylode` (halted, rollout, notes_url and the signed metadata); no top-level
 * name, url or signature is ever emitted beyond what the plugin defines.
 *
 * Platform keys are the installer-suffixed spellings tauri-plugin-updater 2.x
 * tries first (`{os}-{arch}-{installer}`; see platformAssets in
 * check-release-assets.mjs). Every URL points at a download of this
 * repository's GitHub releases.
 *
 * Exit codes: 0 done (or nothing to change) · 1 refused or failed · 2 bad arguments.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { CHANNELS_WRITTEN, channelOf, compareReleaseVersions, parseLabsTag, parseNightlyTag, parseReleaseVersion, parseTag, tagForVersion } from "./check-release-version.mjs";
import { platformAssets, updateMetaName } from "./check-release-assets.mjs";
import { notesFor, readTagAnnotation } from "./release-inputs.mjs";
import { ALLOWED_RELEASE_REPOS, DEFAULT_RELEASE_REPO, loadUpdaterPubkey, parseUpdaterPublicKey, validateUpdateMeta, verifyUpdaterSignature } from "./sign-updater-assets.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

export { ALLOWED_RELEASE_REPOS, CHANNELS_WRITTEN, platformAssets };

/** Default public release repository whose releases a manifest points at. */
export const RELEASE_REPO = DEFAULT_RELEASE_REPO;

/**
 * Returns `true` only for explicitly allowlisted Waylode release repositories.
 *
 * @param {unknown} repo
 * @returns {boolean}
 */
export function isAllowedReleaseRepo(repo) {
  return typeof repo === "string" && ALLOWED_RELEASE_REPOS.includes(repo);
}

/**
 * Asserts that `repo` is in {@link ALLOWED_RELEASE_REPOS}.
 *
 * @param {string} repo
 */
function assertAllowedRepo(repo) {
  if (!isAllowedReleaseRepo(repo)) {
    throw new Error(
      `refusing to publish manifests for ${repo}: they may only point at ${ALLOWED_RELEASE_REPOS.join(" or ")}`,
    );
  }
}

/**
 * Strict per-repo regex for GitHub release download URLs.
 *
 * @param {string} repo
 * @returns {RegExp}
 */
function downloadUrlPatternFor(repo) {
  assertAllowedRepo(repo);
  const escaped = repo.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return new RegExp(
    `^https://github\\.com/${escaped}/releases/download/[A-Za-z0-9._-]+/[A-Za-z0-9._%+-]+$`,
  );
}

/**
 * Strict per-repo regex for GitHub release tag notes URLs.
 *
 * @param {string} repo
 * @returns {RegExp}
 */
function notesUrlPatternFor(repo) {
  assertAllowedRepo(repo);
  const escaped = repo.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return new RegExp(`^https://github\\.com/${escaped}/releases/tag/[A-Za-z0-9._-]+$`);
}

/** The rolling release whose assets are the manifests. */
export const ROLLING_TAG = "update-channels";

/** The rolling release's list of withdrawn release tags. */
export const WITHDRAWN_ASSET = "withdrawn.json";

export const CHANNELS = Object.freeze(["stable", "beta", "labs", "nightly"]);
export const CANONICAL_CHANNELS = Object.freeze(["oss-stable", "oss-beta", "labs-stable", "labs-beta"]);
export const CHANNEL_TO_CANONICAL = Object.freeze({
  stable: "oss-stable",
  beta: "oss-beta",
  labs: "labs-stable",
  nightly: "labs-beta",
});
export const CANONICAL_TO_CHANNEL = Object.freeze({
  "oss-stable": "stable",
  "oss-beta": "beta",
  "labs-stable": "labs",
  "labs-beta": "nightly",
});
export const ACCEPTED_CHANNELS = Object.freeze([...CHANNELS, ...CANONICAL_CHANNELS]);
export const ACTIONS = Object.freeze(["publish", "halt", "resume", "set-rollout", "withdraw"]);

/**
 * Normalizes either a legacy (`stable`, `beta`, `labs`, `nightly`) or canonical
 * (`oss-stable`, `oss-beta`, `labs-stable`, `labs-beta`) channel name to the
 * internal legacy key used for release eligibility.
 *
 * @param {string} raw
 * @returns {string | null}
 */
export function normalizeChannelArg(raw) {
  if (CHANNELS.includes(raw)) return raw;
  return /** @type {Record<string, string>} */ (CANONICAL_TO_CHANNEL)[raw] ?? null;
}

/** The manifest's extension block carries this schema number. */
export const WAYLODE_SCHEMA = 1;

/**
 * @param {string} version
 * @param {string} asset
 * @param {string} [repo]
 */
export function downloadUrl(version, asset, repo = RELEASE_REPO) {
  assertAllowedRepo(repo);
  const tag = tagForVersion(version);
  if (tag === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  return `https://github.com/${repo}/releases/download/${tag}/${asset}`;
}

/**
 * A rollout percent: an integer from 0 to 100.
 *
 * @param {unknown} value
 * @returns {number}
 */
export function parseRolloutPercent(value) {
  const text = typeof value === "number" ? String(value) : typeof value === "string" ? value.trim() : "";
  if (!/^\d{1,3}$/.test(text) || Number(text) > 100) throw new Error(`rollout percent must be an integer from 0 to 100, got ${JSON.stringify(value)}`);
  return Number(text);
}

/**
 * A halt reason: one line, 1 to 200 printable characters.
 *
 * @param {unknown} value
 */
export function parseHaltReason(value) {
  const text = typeof value === "string" ? value.trim() : "";
  if (text === "" || [...text].length > 200 || /[\u0000-\u001f\u007f]/.test(text)) throw new Error("a halt reason is required: one line of at most 200 printable characters");
  return text;
}

/**
 * @typedef {{ halted: boolean, haltReason: string, percent: number }} ChannelState
 * @typedef {{ signature: string, url: string }} PlatformEntry
 * @typedef {{
 *   schema: 1, channel: string, halted: boolean, halt_reason: string, rollout: { percent: number },
 *   notes_url: string, meta: string, meta_sig: string,
 * }} WaylodeBlock
 * @typedef {{ version: string, notes: string, pub_date: string, platforms: Record<string, PlatformEntry>, waylode: WaylodeBlock }} Manifest
 */

/** A tauri .sig file is base64 text of a minisign signature: short, printable. */
const SIGNATURE = /^[A-Za-z0-9+/=]{40,2048}$/;
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;

/** A release that fails verification: skippable when choosing a channel's head, fatal for a requested publish. */
export class ReleaseRejected extends Error {}

/**
 * Builds the manifest of one release for one channel. `signatures` maps
 * installer asset name to the contents of its `.sig` asset; `metaText` and
 * `metaSig` are the signed update metadata and its signature, carried
 * verbatim under `waylode`. Throws on anything that would make the manifest
 * incomplete or point outside the allowlisted repository's releases.
 *
 * @param {{
 *   version: string, signatures: Record<string, string>, pubDate: string, notes: string, channel: string,
 *   metaText: string, metaSig: string, state?: ChannelState, repo?: string,
 * }} input
 * @returns {Manifest}
 */
export function buildManifest({ version, signatures, pubDate, notes, channel, metaText, metaSig, state = { halted: false, haltReason: "", percent: 100 }, repo = RELEASE_REPO }) {
  assertAllowedRepo(repo);
  const downloadPattern = downloadUrlPatternFor(repo);
  if (parseReleaseVersion(version) === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (!ACCEPTED_CHANNELS.includes(channel)) throw new Error(`unknown channel ${JSON.stringify(channel)}`);
  if (Number.isNaN(Date.parse(pubDate)) || !/^\d{4}-\d{2}-\d{2}T/.test(pubDate)) {
    throw new Error(`pub_date must be an RFC 3339 timestamp, got ${JSON.stringify(pubDate)}`);
  }
  if (typeof notes !== "string" || notes === "" || Buffer.byteLength(notes, "utf8") > 8192) throw new Error("notes must be 1 to 8192 bytes");
  /** @type {Record<string, PlatformEntry>} */
  const platforms = {};
  for (const [key, asset] of Object.entries(platformAssets(version))) {
    const signature = signatures[asset]?.trim();
    if (!signature) throw new Error(`no signature for ${asset} (platform ${key}); refusing an incomplete manifest`);
    if (!SIGNATURE.test(signature)) throw new Error(`signature of ${asset} is not a base64 .sig payload`);
    const url = downloadUrl(version, asset, repo);
    if (!downloadPattern.test(url)) throw new Error(`url ${url} is not a download of ${repo}`);
    platforms[key] = { signature, url };
  }
  const tag = /** @type {string} */ (tagForVersion(version));
  const notesUrl = `https://github.com/${repo}/releases/tag/${tag}`;
  const notesPattern = notesUrlPatternFor(repo);
  if (!notesPattern.test(notesUrl)) throw new Error(`waylode.notes_url ${notesUrl} is not a release page of ${repo}`);
  let parsedMeta = null;
  try {
    parsedMeta = JSON.parse(metaText);
  } catch {
    parsedMeta = null;
  }
  if (parsedMeta && typeof parsedMeta === "object" && /** @type {Record<string, unknown>} */ (parsedMeta).notes_url !== undefined) {
    const signedNotesUrl = /** @type {Record<string, unknown>} */ (parsedMeta).notes_url;
    if (signedNotesUrl !== notesUrl) {
      throw new Error(`waylode.notes_url ${JSON.stringify(notesUrl)} disagrees with signed meta.notes_url ${JSON.stringify(signedNotesUrl)}`);
    }
  }
  return {
    version, notes, pub_date: pubDate, platforms,
    waylode: {
      schema: WAYLODE_SCHEMA, channel, halted: state.halted, halt_reason: state.haltReason, rollout: { percent: parseRolloutPercent(state.percent) },
      notes_url: notesUrl, meta: Buffer.from(metaText, "utf8").toString("base64"), meta_sig: metaSig.trim(),
    },
  };
}

/**
 * Validates a manifest read back from the rolling release (or about to be
 * written): the shape the updater requires, every URL pinned to `repo`, and
 * the `waylode` block's fields.
 *
 * @param {unknown} doc
 * @param {string} [repo]
 * @returns {Manifest}
 */
export function validateManifest(doc, repo = RELEASE_REPO) {
  assertAllowedRepo(repo);
  const downloadPattern = downloadUrlPatternFor(repo);
  const notesPattern = notesUrlPatternFor(repo);
  if (!doc || typeof doc !== "object") throw new Error("manifest is not an object");
  const manifest = /** @type {Record<string, unknown>} */ (doc);
  if (typeof manifest.version !== "string" || parseReleaseVersion(manifest.version) === null) {
    throw new Error(`manifest version ${JSON.stringify(manifest.version)} is not a release version`);
  }
  if (typeof manifest.notes !== "string" || Buffer.byteLength(manifest.notes, "utf8") > 8192) throw new Error("manifest notes are missing or exceed 8192 bytes");
  const platforms = manifest.platforms;
  if (!platforms || typeof platforms !== "object" || Object.keys(platforms).length === 0) throw new Error("manifest has no platforms");
  const isNightlyVersion = channelOf(manifest.version) === "nightly";
  for (const [key, raw] of Object.entries(platforms)) {
    const isDesktopKey = /^(?:darwin|windows|linux)-(?:x86_64|aarch64)-(?:app|nsis|msi|appimage)$/.test(key);
    const isLinuxHeadlessSuiteKey = /^linux-(?:x86_64|aarch64)-headless-suite$/.test(key);
    if (!isDesktopKey && !isLinuxHeadlessSuiteKey) {
      throw new Error(`platform key ${JSON.stringify(key)} is not an installer-suffixed key`);
    }
    if (isLinuxHeadlessSuiteKey && isNightlyVersion) {
      throw new Error(`platform key ${JSON.stringify(key)} is not allowed on nightly releases`);
    }
    const entry = /** @type {{ signature?: unknown, url?: unknown }} */ (raw);
    if (typeof entry?.signature !== "string" || !SIGNATURE.test(entry.signature.trim())) throw new Error(`${key}: bad signature`);
    if (typeof entry.url !== "string" || !downloadPattern.test(entry.url)) throw new Error(`${key}: url is not a download of ${repo}`);
  }
  const w = /** @type {Record<string, unknown> | undefined} */ (manifest.waylode);
  if (!w || typeof w !== "object") throw new Error("manifest has no waylode block");
  if (w.schema !== WAYLODE_SCHEMA) throw new Error(`waylode.schema ${JSON.stringify(w.schema)} is not ${WAYLODE_SCHEMA}`);
  if (typeof w.channel !== "string" || !ACCEPTED_CHANNELS.includes(w.channel)) throw new Error("waylode.channel is not a channel");
  if (typeof w.halted !== "boolean") throw new Error("waylode.halted is not a boolean");
  if (typeof w.halt_reason !== "string" || [...w.halt_reason].length > 200) throw new Error("waylode.halt_reason is not a string of at most 200 characters");
  const percent = /** @type {{ percent?: unknown } | undefined} */ (w.rollout)?.percent;
  if (typeof percent !== "number" || !Number.isInteger(percent) || percent < 0 || percent > 100) throw new Error("waylode.rollout.percent is not an integer from 0 to 100");
  if (typeof w.notes_url !== "string" || !notesPattern.test(w.notes_url)) throw new Error(`waylode.notes_url is not a release page of ${repo}`);
  const expectedTag = tagForVersion(manifest.version);
  if (expectedTag === null || w.notes_url !== `https://github.com/${repo}/releases/tag/${expectedTag}`) {
    throw new Error(`waylode.notes_url ${JSON.stringify(w.notes_url)} does not match ${repo} release tag ${String(expectedTag)}`);
  }
  if (typeof w.meta !== "string" || !BASE64.test(w.meta)) throw new Error("waylode.meta is not base64");
  let decodedMeta = null;
  try {
    decodedMeta = JSON.parse(Buffer.from(w.meta, "base64").toString("utf8"));
  } catch {
    decodedMeta = null;
  }
  if (decodedMeta && typeof decodedMeta === "object" && /** @type {Record<string, unknown>} */ (decodedMeta).notes_url !== undefined) {
    const signedNotesUrl = /** @type {Record<string, unknown>} */ (decodedMeta).notes_url;
    if (signedNotesUrl !== w.notes_url) {
      throw new Error(`waylode.notes_url ${JSON.stringify(w.notes_url)} disagrees with signed meta.notes_url ${JSON.stringify(signedNotesUrl)}`);
    }
  }
  if (typeof w.meta_sig !== "string" || !SIGNATURE.test(w.meta_sig)) throw new Error("waylode.meta_sig is not a base64 .sig payload");
  return /** @type {Manifest} */ (manifest);
}

/**
 * @typedef {{ status: number, body: string }} GhResponse
 * @typedef {(method: string, endpoint: string, opts?: { input?: string, inputFile?: string, headers?: string[], timeoutMs?: number }) => GhResponse} Gh
 */

/** One `gh api` call is killed after this long. */
export const GH_TIMEOUT_MS = 60_000;
/** Bounded attempts for a transient read or write. */
export const MAX_ATTEMPTS = 3;
/** Bounded pages when listing the rolling release's assets. */
export const MAX_PAGES = 10;

/** @type {Gh} */
export function ghApi(method, endpoint, opts = {}) {
  const args = ["api", "--include", "--method", method, endpoint];
  for (const header of opts.headers ?? []) args.push("-H", header);
  if (opts.inputFile !== undefined) args.push("--input", opts.inputFile);
  else if (opts.input !== undefined) args.push("--input", "-");
  const result = spawnSync("gh", args, {
    input: opts.input, encoding: "utf8", timeout: opts.timeoutMs ?? GH_TIMEOUT_MS, maxBuffer: 8 * 1024 * 1024,
    env: { ...process.env, GH_PROMPT_DISABLED: "1" },
  });
  const out = result.stdout ?? "";
  const status = Number(/^HTTP\/[\d.]+ (\d{3})\b/.exec(out)?.[1] ?? 0);
  const split = /\r?\n\r?\n([\s\S]*)$/.exec(out);
  return { status: result.error || result.signal ? 0 : status, body: split ? split[1] : "" };
}

/** @param {number} ms */
export function sleepSync(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

/**
 * @param {number} status
 * @returns {boolean} true when retrying could change the answer
 */
function isTransient(status) {
  return status === 0 || status === 429 || status >= 500;
}

/**
 * Runs `attempt` until it returns a response whose status `accept` takes,
 * retrying only transient statuses (and, for `also`, statuses the caller
 * names transient for this call), at most MAX_ATTEMPTS times.
 *
 * @param {() => GhResponse} attempt
 * @param {{ what: string, ok?: number[], also?: number[], sleep?: (ms: number) => void }} spec
 * @returns {GhResponse}
 */
export function withRetry(attempt, { what, ok = [200, 201], also = [], sleep = sleepSync }) {
  /** @type {GhResponse | null} */
  let last = null;
  for (let n = 1; n <= MAX_ATTEMPTS; n += 1) {
    last = attempt();
    if (ok.includes(last.status)) return last;
    if (!isTransient(last.status) && !also.includes(last.status)) {
      throw new Error(`${what}: HTTP ${last.status}`);
    }
    if (n < MAX_ATTEMPTS) sleep(1000 * n);
  }
  throw new Error(`${what}: still failing after ${MAX_ATTEMPTS} attempts (HTTP ${last?.status ?? 0})`);
}

/**
 * @typedef {{ id: number, name: string, state?: string, digest?: string | null }} Asset
 */

/**
 * @param {Gh} gh
 * @param {string} repo
 * @param {number} releaseId
 * @param {(ms: number) => void} sleep
 * @returns {Asset[]}
 */
export function listAssets(gh, repo, releaseId, sleep) {
  /** @type {Asset[]} */
  const assets = [];
  for (let page = 1; page <= MAX_PAGES; page += 1) {
    const res = withRetry(() => gh("GET", `repos/${repo}/releases/${releaseId}/assets?per_page=100&page=${page}`), { what: `list assets of release ${releaseId}`, sleep });
    const batch = JSON.parse(res.body);
    if (!Array.isArray(batch)) throw new Error("asset list is not an array");
    assets.push(...batch);
    if (batch.length < 100) return assets;
  }
  throw new Error(`asset list of release ${releaseId} exceeds ${MAX_PAGES} pages; cannot prove an asset is absent`);
}

/**
 * Downloads one asset's bytes by id. A 404 on an asset that was just listed is
 * not "absent": it is a transient read, so it is retried and then fails loud.
 *
 * @param {Gh} gh
 * @param {string} repo
 * @param {Asset} asset
 * @param {(ms: number) => void} sleep
 */
export function readAsset(gh, repo, asset, sleep) {
  return withRetry(
    () => gh("GET", `repos/${repo}/releases/assets/${asset.id}`, { headers: ["Accept: application/octet-stream"] }),
    { what: `read ${asset.name}`, also: [404], sleep },
  ).body;
}

/**
 * Every release of the repository, drafts included, newest first. Refuses a
 * truncated listing: "not in the list" must mean "does not exist".
 *
 * @typedef {{ id: number, tag_name: string, draft: boolean, prerelease: boolean, upload_url: string, published_at?: string | null, body?: string | null, assets?: { id: number, name: string, size: number, state: string }[] }} Release
 * @param {Gh} gh
 * @param {string} repo
 * @param {(ms: number) => void} sleep
 * @returns {Release[]}
 */
export function listReleases(gh, repo, sleep) {
  /** @type {Release[]} */
  const releases = [];
  for (let page = 1; page <= MAX_PAGES; page += 1) {
    const res = withRetry(() => gh("GET", `repos/${repo}/releases?per_page=100&page=${page}`), { what: "list releases", sleep });
    const batch = JSON.parse(res.body);
    if (!Array.isArray(batch)) throw new Error("release list is not an array");
    releases.push(...batch);
    if (batch.length < 100) return releases;
  }
  throw new Error(`release list exceeds ${MAX_PAGES} pages; cannot prove a release is absent`);
}

/**
 * @typedef {{
 *   gh: Gh, repo: string, pubkey: string, sleep: (ms: number) => void,
 *   readChangelog: (tag: string) => string | null,
 *   readAnnotation: (tag: string) => { rollout: number | null },
 *   labsAllowed?: boolean,
 * }} Context `labsAllowed` is true only for a repository confirmed private.
 * @typedef {{
 *   tag: string, version: string, kind: "stable" | "beta" | "labs" | "nightly", publishedAt: string, notes: string,
 *   metaText: string, metaSig: string, labsBuild: boolean, channels: string[], signatures: Record<string, string>, defaultPercent: number,
 * }} LoadedRelease
 */

/** @template T @param {string} what @param {() => T} fn @returns {T} */
function verified(what, fn) {
  try {
    return fn();
  } catch (err) {
    throw new ReleaseRejected(`${what}: ${/** @type {Error} */ (err).message}`);
  }
}

/**
 * Reads one published release and VERIFIES it: the update metadata and every
 * platform signature against the app's public key, each bound to its exact
 * asset name and this version; the metadata against the version's channels,
 * platforms and notes. Infrastructure failures throw plain errors (the run
 * fails); a release that does not verify throws ReleaseRejected.
 *
 * @param {Context} context
 * @param {string} tag
 * @param {string} [expectedVersion]
 * @returns {LoadedRelease}
 */
export function loadRelease(context, tag, expectedVersion) {
  const { gh, repo, sleep } = context;
  const res = withRetry(() => gh("GET", `repos/${repo}/releases/tags/${tag}`), { what: `read release ${tag} (a draft is invisible here: publish it first)`, also: [404], sleep });
  const release = JSON.parse(res.body);
  if (release.draft !== false || typeof release.id !== "number" || release.tag_name !== tag) throw new ReleaseRejected(`release ${tag} is not published`);
  const assets = listAssets(gh, repo, release.id, sleep);
  const byName = new Map(assets.map((asset) => [asset.name, asset]));
  const metas = assets.filter((asset) => /^Waylode_.+_update-meta\.json$/.test(asset.name));
  if (metas.length !== 1) throw new ReleaseRejected(`release ${tag} has ${metas.length} update-meta assets, expected exactly one`);
  const version = /^Waylode_(.+)_update-meta\.json$/.exec(metas[0].name)?.[1] ?? "";
  if (parseReleaseVersion(version) === null) throw new ReleaseRejected(`release ${tag}: ${metas[0].name} does not name a release version`);
  if (expectedVersion !== undefined && expectedVersion !== version) throw new ReleaseRejected(`release ${tag} is version ${version}, not ${expectedVersion}`);
  if (tagForVersion(version) !== tag) throw new ReleaseRejected(`tag ${tag} is not the tag of version ${version} (${tagForVersion(version)})`);
  const kind = /** @type {"stable" | "labs" | "beta" | "nightly"} */ (channelOf(version));
  if (kind === "labs" && !parseLabsTag(tag).ok) throw new ReleaseRejected(`tag ${tag} is not a labs release tag`);
  if ((kind === "stable" || kind === "beta") && !parseTag(tag).ok) throw new ReleaseRejected(`tag ${tag} is not a release tag`);
  const publicKey = parseUpdaterPublicKey(context.pubkey);

  /** @param {string} name */
  const uploaded = (name) => {
    const asset = byName.get(name);
    if (!asset || asset.state !== "uploaded") throw new ReleaseRejected(`release ${tag} has no uploaded ${name}`);
    return asset;
  };
  const metaName = updateMetaName(version);
  const metaText = readAsset(gh, repo, uploaded(metaName), sleep);
  const metaSig = readAsset(gh, repo, uploaded(`${metaName}.sig`), sleep).trim();
  verified(`${metaName}.sig`, () => verifyUpdaterSignature({ content: Buffer.from(metaText, "utf8"), name: metaName, version, sigText: metaSig, publicKey }));
  const meta = verified(metaName, () => validateUpdateMeta(metaText, version, { repo }));

  /** @type {Record<string, string>} */
  const signatures = {};
  for (const [key, installer] of Object.entries(platformAssets(version))) {
    const installerAsset = uploaded(installer);
    const sigText = readAsset(gh, repo, uploaded(`${installer}.sig`), sleep).trim();
    // The installer bytes are not fetched here: the signature's global signature
    // authenticates the signature box (and so the file name and version it
    // carries) under the app's key, and the metadata pins the payload's hash.
    verified(`${installer}.sig (${key})`, () => verifyUpdaterSignature({ contentless: true, name: installer, version, sigText, publicKey }));
    const pinned = meta.platforms[key].sha256;
    if (typeof installerAsset.digest === "string" && installerAsset.digest !== `sha256:${pinned}`) {
      throw new ReleaseRejected(`${installer} (${key}) has digest ${installerAsset.digest}, but the signed metadata pins sha256:${pinned}`);
    }
    signatures[installer] = sigText;
  }

  const { notes } = verified(`notes of ${tag}`, () => notesFor({ version, changelog: context.readChangelog(tag), body: release.body ?? null }));
  if (createHash("sha256").update(notes, "utf8").digest("hex") !== meta.notes_sha256) throw new ReleaseRejected(`notes of ${tag} do not match the signed notes_sha256`);
  const rollout = kind === "stable" ? context.readAnnotation(tag).rollout : null;
  // The signed metadata decides, not only the tag: any edition it names other than oss counts.
  const labsBuild = kind === "labs" || (meta.edition !== undefined && meta.edition !== "oss");
  return {
    tag, version, kind, publishedAt: typeof release.published_at === "string" ? release.published_at : "", notes,
    metaText, metaSig, labsBuild, channels: meta.channels, signatures, defaultPercent: rollout ?? 100,
  };
}

/**
 * @param {LoadedRelease} release
 * @param {string} channel
 * @param {ChannelState} [state]
 */
function manifestFor(release, channel, state, repo = RELEASE_REPO) {
  return buildManifest({
    version: release.version, signatures: release.signatures, pubDate: release.publishedAt, notes: release.notes, channel,
    metaText: release.metaText, metaSig: release.metaSig, state: state ?? { halted: false, haltReason: "", percent: release.defaultPercent }, repo,
  });
}

/** @param {string} tag */
function isReleaseTag(tag) {
  return parseTag(tag).ok || parseLabsTag(tag).ok || parseNightlyTag(tag).ok;
}

/** @param {string} tag */
function versionFromVersionedTag(tag) {
  if (tag.startsWith("labs-")) return tag.slice("labs-".length);
  return tag.slice(1);
}

/**
 * The tags eligible to be a channel's head: published, of this repository's
 * tag grammar, not the rolling release, not withdrawn.
 *
 * @param {Release[]} releases
 * @param {Set<string>} withdrawn
 */
function candidateTags(releases, withdrawn) {
  return releases
    .filter((release) => release.draft === false && release.tag_name !== ROLLING_TAG && !withdrawn.has(release.tag_name))
    .map((release) => release.tag_name)
    .filter((tag) => isReleaseTag(tag));
}

/**
 * Whether GitHub says the repository is private. A lookup that fails throws: it
 * is neither answer, and either guess could change what a channel serves.
 *
 * @param {Gh} gh
 * @param {string} repo
 * @param {(ms: number) => void} sleep
 */
function isConfirmedPrivate(gh, repo, sleep) {
  const res = withRetry(() => gh("GET", `repos/${repo}`), { what: `read visibility of ${repo}`, sleep });
  const doc = JSON.parse(res.body);
  const answers = /** @type {Record<string, boolean>} */ ({ public: false, internal: true, private: true });
  if (typeof doc?.private !== "boolean" || answers[doc.visibility] !== doc.private) throw new Error(`read visibility of ${repo}: the reply does not say whether it is private`);
  return doc.visibility === "private";
}

/**
 * @param {Context} context
 * @param {LoadedRelease} release
 * @param {string} action
 */
function assertMayServe(context, release, action) {
  if (release.labsBuild && context.labsAllowed !== true) {
    throw new Error(`${action}: ${release.tag} is a Labs build and ${context.repo} is not confirmed private; Labs builds are never offered from a public repository`);
  }
}

/**
 * Each channel's head: the highest valid candidate whose signed metadata lists
 * the channel, Labs builds only where they may be served. Releases that fail verification are skipped and reported.
 * Nightly tags are visited newest date first and only the newest valid one is
 * considered: their versions rise with their date.
 *
 * @param {Context} context
 * @param {Release[]} releases
 * @param {Set<string>} withdrawn
 * @param {Map<string, LoadedRelease | null>} cache
 * @returns {{ heads: Record<string, LoadedRelease | null>, skipped: { tag: string, reason: string }[] }}
 */
export function recomputeHeads(context, releases, withdrawn, cache) {
  const tags = candidateTags(releases, withdrawn);
  /** @type {{ tag: string, reason: string }[]} */
  const skipped = [];
  /** @param {string} tag */
  const load = (tag) => {
    if (!cache.has(tag)) {
      try {
        cache.set(tag, loadRelease(context, tag));
      } catch (err) {
        if (!(err instanceof ReleaseRejected)) throw err;
        skipped.push({ tag, reason: err.message });
        cache.set(tag, null);
      }
    }
    return cache.get(tag) ?? null;
  };
  /** @param {string[]} ordered */
  const firstValid = (ordered, wants = (/** @type {LoadedRelease} */ _r) => true) => {
    for (const tag of ordered) {
      const loaded = load(tag);
      if (loaded && wants(loaded)) return loaded;
    }
    return null;
  };
  const versioned = tags
    .filter((tag) => parseTag(tag).ok || parseLabsTag(tag).ok)
    .sort((a, b) => compareReleaseVersions(versionFromVersionedTag(b), versionFromVersionedTag(a)));
  const nightlies = tags.filter((tag) => parseNightlyTag(tag).ok).sort().reverse();
  /** @type {Record<string, LoadedRelease | null>} */
  const heads = {};
  for (const channel of CHANNELS) {
    const eligible = (/** @type {LoadedRelease} */ r) => r.channels.includes(channel) && (context.labsAllowed === true || !r.labsBuild);
    const best = firstValid(versioned, eligible);
    const night = channel === "nightly" ? firstValid(nightlies, eligible) : null;
    heads[channel] = best && night ? (compareReleaseVersions(night.version, best.version) > 0 ? night : best) : best ?? night;
  }
  return { heads, skipped };
}

/**
 * @param {Gh} gh
 * @param {string} repo
 * @param {Asset[]} existing
 * @param {string} name
 * @param {(ms: number) => void} sleep
 * @returns {unknown | null} the parsed asset, null when absent
 */
function readJsonAsset(gh, repo, existing, name, sleep) {
  const asset = existing.find((candidate) => candidate.name === name);
  if (!asset) return null;
  return JSON.parse(readAsset(gh, repo, asset, sleep));
}

/**
 * The versions a channel file and its staging file hold. The staging file of
 * an interrupted write counts as a floor too: with only `nightly.json.next`
 * left, an older release must not be written over what was about to land.
 *
 * @param {Gh} gh
 * @param {string} repo
 * @param {Asset[]} existing
 * @param {string} channel
 * @param {(ms: number) => void} sleep
 * @returns {{ current: Manifest | null, floor: string | null }}
 */
function channelFloor(gh, repo, existing, channel, sleep) {
  const currentRaw = readJsonAsset(gh, repo, existing, `${channel}.json`, sleep);
  const current = currentRaw === null ? null : validateManifest(currentRaw, repo);
  /** @type {string | null} */
  let floor = current?.version ?? null;
  const staged = existing.find((asset) => asset.name === `${channel}.json.next` && asset.state === "uploaded");
  if (staged) {
    try {
      const next = validateManifest(JSON.parse(readAsset(gh, repo, staged, sleep)), repo);
      if (floor === null || compareReleaseVersions(next.version, floor) > 0) floor = next.version;
    } catch {
      // An unreadable staging file cannot have been written by this tool; it is replaced below.
    }
  }
  return { current, floor };
}

/**
 * Replaces one asset of the rolling release. GitHub cannot overwrite an asset,
 * so the new bytes are uploaded under a staging name first, the old asset is
 * deleted and the staged one renamed: the file is absent for two API calls, and
 * a client that finds it absent offers no update (it must treat a 404 as "no
 * update", not an error). A stray staging asset from a failed earlier run is
 * removed first, and a rerun heals an interruption at any point.
 *
 * The upload's body goes to `gh` as a file, never over stdin: the upload host
 * answers a piped body, which has no Content-Length, with `400 Bad
 * Content-Length` (see `upload` in release-state.mjs). The file sits alone in a
 * directory only this user can read and is removed on every exit path.
 *
 * @param {{ gh: Gh, repo: string, rolling: { id: number, upload_url: string }, name: string, body: string, sleep: (ms: number) => void }} input
 */
function writeAsset({ gh, repo, rolling, name, body, sleep }) {
  const prefix = `https://uploads.github.com/repos/${repo}/releases/${rolling.id}/assets`;
  if (rolling.upload_url !== `${prefix}{?name,label}`) throw new Error("rolling release upload URL names another release");
  const staging = `${name}.next`;
  for (const stray of listAssets(gh, repo, rolling.id, sleep).filter((asset) => asset.name === staging)) {
    withRetry(() => gh("DELETE", `repos/${repo}/releases/assets/${stray.id}`), { what: `delete stray ${staging}`, ok: [204], sleep });
  }
  const bodyDir = mkdtempSync(path.join(tmpdir(), "waylode-channel-upload-"));
  let upload;
  try {
    const bodyFile = path.join(bodyDir, "body");
    writeFileSync(bodyFile, body, { encoding: "utf8", mode: 0o600 });
    upload = withRetry(() => gh("POST", `${prefix}?name=${encodeURIComponent(staging)}`, { headers: ["Content-Type: application/json"], inputFile: bodyFile }), { what: `upload ${staging}`, sleep });
  } finally {
    rmSync(bodyDir, { recursive: true, force: true });
  }
  const staged = /** @type {Asset} */ (JSON.parse(upload.body));
  for (const old of listAssets(gh, repo, rolling.id, sleep).filter((asset) => asset.name === name)) {
    withRetry(() => gh("DELETE", `repos/${repo}/releases/assets/${old.id}`), { what: `delete old ${name}`, ok: [204], sleep });
  }
  withRetry(() => gh("PATCH", `repos/${repo}/releases/assets/${staged.id}`, { input: JSON.stringify({ name }) }), { what: `rename ${staging}`, sleep });
  const readBack = listAssets(gh, repo, rolling.id, sleep).find((asset) => asset.name === name);
  if (!readBack) throw new Error(`${name} is missing after the write`);
  if (readAsset(gh, repo, readBack, sleep) !== body) throw new Error(`${name} does not read back as written`);
}

/**
 * @param {Gh} gh
 * @param {string} repo
 * @param {Asset} asset
 * @param {(ms: number) => void} sleep
 */
function deleteAsset(gh, repo, asset, sleep) {
  withRetry(() => gh("DELETE", `repos/${repo}/releases/assets/${asset.id}`), { what: `delete ${asset.name}`, ok: [204], sleep });
}

/**
 * @typedef {{ tag: string, reason?: string }} WithdrawnEntry
 * @param {unknown} doc
 * @returns {WithdrawnEntry[]}
 */
function parseWithdrawn(doc) {
  const list = /** @type {{ schema?: unknown, withdrawn?: unknown } | null} */ (doc);
  if (doc === null) return [];
  if (!list || list.schema !== 1 || !Array.isArray(list.withdrawn)) throw new Error(`${WITHDRAWN_ASSET} is malformed`);
  for (const entry of list.withdrawn) {
    if (typeof entry?.tag !== "string" || !isReleaseTag(entry.tag)) throw new Error(`${WITHDRAWN_ASSET} names a non-release tag: ${JSON.stringify(entry?.tag)}`);
  }
  return /** @type {WithdrawnEntry[]} */ (list.withdrawn);
}

/**
 * @typedef {{
 *   action?: string, tag?: string, version?: string, channel?: string, reason?: string, rolloutPercent?: number | string,
 *   repo?: string, gh?: Gh, dryRun?: boolean, sleep?: (ms: number) => void, pubkey?: string,
 *   readChangelog?: (tag: string) => string | null, readAnnotation?: (tag: string) => { rollout: number | null },
 * }} PublishOptions
 */

/**
 * Runs one action against the rolling release.
 *
 *   publish      verify the tag's release, then recompute and write all channels
 *   halt         set waylode.halted (with a reason) on a channel, same version
 *   resume       clear it
 *   set-rollout  set waylode.rollout.percent on a channel, same version
 *   withdraw     add the tag to withdrawn.json and recompute every channel; the
 *                one action allowed to lower a channel
 *
 * @param {PublishOptions} options
 */
export function publishChannelManifests(options) {
  const {
    action = "publish", tag, version: expectedVersion, channel, reason, rolloutPercent, repo = RELEASE_REPO,
    gh = ghApi, dryRun = false, sleep = sleepSync, pubkey, readChangelog = () => null, readAnnotation = () => ({ rollout: null }),
  } = options;
  assertAllowedRepo(repo);
  if (!ACTIONS.includes(action)) throw new Error(`unknown action ${JSON.stringify(action)} (one of ${ACTIONS.join(", ")})`);
  if (typeof pubkey !== "string" || pubkey.trim() === "") throw new Error("updater public key missing from tauri.conf.json");
  parseUpdaterPublicKey(pubkey);
  /** @type {Context} */
  const context = { gh, repo, pubkey, sleep, readChangelog, readAnnotation };

  // Validate every input of the action before any read or write.
  if (action === "publish" || action === "withdraw") {
    if (!tag || !isReleaseTag(tag)) throw new Error(`tag ${JSON.stringify(tag)} is not a release tag (vX.Y.Z, vX.Y.Z-beta.N, labs-X.Y.Z-labs.N or nightly-YYYYMMDD)`);
  }
  if (action === "halt" || action === "resume" || action === "set-rollout") {
    if (!channel || normalizeChannelArg(channel) === null) throw new Error(`--channel must be one of ${ACCEPTED_CHANNELS.join(", ")}`);
  }
  const haltReason = action === "halt" ? parseHaltReason(reason) : "";
  const percent = action === "set-rollout" ? parseRolloutPercent(rolloutPercent) : null;
  if (action === "withdraw" && reason !== undefined && reason !== "") parseHaltReason(reason);

  // Asked once, before any write. Halting never waits on it: stopping a build must work when little else does.
  if (action !== "halt") context.labsAllowed = isConfirmedPrivate(gh, repo, sleep);

  // The rolling release: absent only on first creation. It is created AFTER the
  // requested release verifies, so a refused publish leaves nothing behind.
  const rollingRes = withRetry(() => gh("GET", `repos/${repo}/releases/tags/${ROLLING_TAG}`), { what: `read release ${ROLLING_TAG}`, ok: [200, 404], sleep });
  /** @type {{ id: number, upload_url: string } | null} */
  let rolling = rollingRes.status === 200 ? JSON.parse(rollingRes.body) : null;
  let created = false;
  if (rolling === null && action !== "publish" && action !== "withdraw") throw new Error(`${action}: there is no ${ROLLING_TAG} release yet, so no channel to change`);
  const ensureRolling = () => {
    if (rolling !== null || dryRun) return;
    const res = withRetry(() => gh("POST", `repos/${repo}/releases`, {
      input: JSON.stringify({ tag_name: ROLLING_TAG, name: "Update channels", body: "Rolling updater manifests (stable.json, beta.json, nightly.json, withdrawn.json). Not a release; do not edit by hand.", prerelease: true, make_latest: "false" }),
    }), { what: "create the update-channels release", sleep });
    rolling = JSON.parse(res.body);
    created = true;
  };
  /** @type {Asset[]} */
  const existing = rolling && !created ? listAssets(gh, repo, rolling.id, sleep) : [];
  let withdrawn = parseWithdrawn(readJsonAsset(gh, repo, existing, WITHDRAWN_ASSET, sleep));
  const result = { action, tag: tag ?? null, channel: channel ?? null, dryRun, createdRollingRelease: false, plan: /** @type {{ channel: string, write: boolean, reason: string, version?: string }[]} */ ([]), skipped: /** @type {{ tag: string, reason: string }[]} */ ([]) };

  /** @type {Map<string, LoadedRelease | null>} */
  const cache = new Map();

  if (action === "halt" || action === "resume" || action === "set-rollout") {
    const chan = /** @type {string} */ (normalizeChannelArg(/** @type {string} */ (channel)));
    const canonicalChan = /** @type {Record<string, string>} */ (CHANNEL_TO_CANONICAL)[chan];
    /** @type {string[]} */
    const unhalted = [];
    /**
     * One file that cannot be halted must not keep the other from being: the run
     * halts what it can and then fails. Every other action stops at the first problem.
     *
     * @template T
     * @param {string} name
     * @param {() => T} step
     * @returns {T | null}
     */
    const perFile = (name, step) => {
      if (action !== "halt") return step();
      try {
        return step();
      } catch (err) {
        unhalted.push(`${name}.json (${/** @type {Error} */ (err).message})`);
        return null;
      }
    };
    const files = [chan, canonicalChan].map((name) => ({
      name,
      current: perFile(name, () => {
        const raw = readJsonAsset(gh, repo, existing, `${name}.json`, sleep);
        return raw === null ? null : validateManifest(raw, repo);
      }),
    }));
    // An interrupted write can leave either file alone; halting must still reach the one that is served.
    const lead = files[0].current ?? (action === "halt" ? files[1].current : null);
    if (lead === null) throw new Error(unhalted.length > 0 ? `not halted: ${unhalted.join("; ")}` : `${chan}.json does not exist; there is nothing to ${action}`);
    const leadTag = /** @type {string} */ (tagForVersion(lead.version));
    if (tag !== undefined && tag !== leadTag) throw new Error(`${chan} holds ${lead.version} (${leadTag}), not ${tag}`);
    /** @type {{ name: string, body: string }[]} */
    const edits = [];
    for (const { name, current } of files) perFile(name, () => {
      // Halting changes each file at the version it holds and creates neither: a new file would offer the build in a new place.
      const from = action === "halt" ? current : lead;
      if (from === null) return;
      const fromTag = /** @type {string} */ (tagForVersion(from.version));
      if (withdrawn.some((entry) => entry.tag === fromTag)) throw new Error(`${fromTag} is withdrawn; run withdraw again to recompute ${chan}`);
      // Same version only, and only when the release still produces byte-identical platforms and meta.
      const release = cache.get(fromTag) ?? loadRelease(context, fromTag, from.version);
      cache.set(fromTag, release);
      if (action !== "halt") assertMayServe(context, release, action);
      const rebuilt = manifestFor(release, name, undefined, repo);
      if (JSON.stringify(rebuilt.platforms) !== JSON.stringify(from.platforms) || rebuilt.waylode.meta !== from.waylode.meta || rebuilt.waylode.meta_sig !== from.waylode.meta_sig) {
        throw new Error(`${name}.json no longer matches release ${fromTag} (platforms or meta differ); refusing to change it in place`);
      }
      const next = /** @type {Manifest} */ (structuredClone(from));
      next.waylode.channel = name;
      if (action === "halt") { next.waylode.halted = true; next.waylode.halt_reason = haltReason; }
      else if (action === "resume") { next.waylode.halted = false; next.waylode.halt_reason = ""; }
      else next.waylode.rollout = { percent: /** @type {number} */ (percent) };
      validateManifest(next, repo);
      const body = `${JSON.stringify(next, null, 2)}\n`;
      if (current === null || body !== `${JSON.stringify(current, null, 2)}\n`) edits.push({ name: `${name}.json`, body });
    });
    result.plan.push({ channel: chan, write: edits.length > 0, reason: edits.length > 0 ? `${action} at ${lead.version}` : `${chan} already has this ${action}`, version: lead.version });
    if (!dryRun && rolling) {
      for (const { name, body } of edits) writeAsset({ gh, repo, rolling, name, body, sleep });
    }
    if (unhalted.length > 0) throw new Error(`not halted: ${unhalted.join("; ")}`);
    return result;
  }

  if (action === "withdraw") {
    const entry = /** @type {WithdrawnEntry} */ ({ tag: /** @type {string} */ (tag), ...(reason ? { reason: parseHaltReason(reason) } : {}) });
    if (!withdrawn.some((item) => item.tag === entry.tag)) {
      withdrawn = [...withdrawn, entry];
      ensureRolling();
      if (!dryRun && rolling) writeAsset({ gh, repo, rolling, name: WITHDRAWN_ASSET, body: `${JSON.stringify({ schema: 1, withdrawn }, null, 2)}\n`, sleep });
    }
  } else {
    if (withdrawn.some((item) => item.tag === tag)) throw new Error(`${tag} is withdrawn; publish refuses a withdrawn tag`);
    // The requested release must verify before anything is written: a bogus one is an error, never a skip.
    const requested = loadRelease(context, /** @type {string} */ (tag), expectedVersion);
    assertMayServe(context, requested, action);
    cache.set(requested.tag, requested);
    ensureRolling();
  }

  const set = new Set(withdrawn.map((item) => item.tag));
  const { heads, skipped } = recomputeHeads(context, listReleases(gh, repo, sleep), set, cache);
  result.skipped = skipped;
  result.createdRollingRelease = created;
  /** @type {Array<{ name: string, body: string }>} */
  const canonicalWrites = [];
  /** @type {string[]} */
  const canonicalDeletes = [];
  // Every channel is decided before any is written, so a refusal leaves none half updated.
  /** @type {(() => void)[]} */
  const work = [];
  for (const chan of CHANNELS) {
    const canonicalChan = /** @type {Record<string, string>} */ (CHANNEL_TO_CANONICAL)[chan];
    const { current, floor } = channelFloor(gh, repo, existing, chan, sleep);
    const head = heads[chan];
    const stray = existing.find((asset) => asset.name === `${chan}.json.next`);
    if (head === null) {
      // Nothing eligible is left (every candidate withdrawn or invalid): the file goes, and a client treats its absence as "no update".
      if (action !== "withdraw") {
        const left = readJsonAsset(gh, repo, existing, `${canonicalChan}.json`, sleep);
        if (left !== null && floor === null) {
          const { version } = validateManifest(left, repo);
          throw new Error(`${chan}: no eligible release, but ${canonicalChan}.json holds ${version}; run withdraw on ${tagForVersion(version)} to remove it`);
        }
        if (current === null && floor === null) { result.plan.push({ channel: chan, write: false, reason: "no eligible release" }); continue; }
        throw new Error(`${chan}: no eligible release, but ${chan}.json holds ${floor}; only withdraw may lower a channel (withdraw ${tagForVersion(floor ?? "")})`);
      }
      result.plan.push({ channel: chan, write: current !== null, reason: "no eligible release: removing the channel file" });
      if (!dryRun) {
        for (const asset of existing.filter((candidate) => candidate.name === `${chan}.json` || candidate.name === `${chan}.json.next`)) {
          work.push(() => deleteAsset(gh, repo, asset, sleep));
        }
        canonicalDeletes.push(canonicalChan);
      }
      continue;
    }
    if (action !== "withdraw" && floor !== null && compareReleaseVersions(head.version, floor) < 0) {
      throw new Error(`${chan}: the highest valid release is ${head.version} but the channel (or its interrupted write) holds ${floor}; only withdraw may lower a channel (withdraw ${tagForVersion(floor)})`);
    }
    let state = undefined;
    if (current !== null && current.version === head.version) {
      const probe = manifestFor(head, chan, undefined, repo);
      if (JSON.stringify(probe.platforms) !== JSON.stringify(current.platforms) || probe.waylode.meta !== current.waylode.meta || probe.waylode.meta_sig !== current.waylode.meta_sig) {
        throw new Error(`${chan}.json holds ${current.version} but its platforms or meta differ from release ${head.tag}; refusing to overwrite`);
      }
      state = { halted: current.waylode.halted, haltReason: current.waylode.halt_reason, percent: current.waylode.rollout.percent };
    }
    const manifest = manifestFor(head, chan, state, repo);
    const body = `${JSON.stringify(manifest, null, 2)}\n`;
    const canonicalManifest = manifestFor(head, canonicalChan, state, repo);
    const canonicalBody = `${JSON.stringify(canonicalManifest, null, 2)}\n`;
    const legacyUpToDate = current !== null && body === `${JSON.stringify(current, null, 2)}\n`;
    const currentCanonicalRaw = readJsonAsset(gh, repo, existing, `${canonicalChan}.json`, sleep);
    const canonicalUpToDate = currentCanonicalRaw !== null && canonicalBody === `${JSON.stringify(currentCanonicalRaw, null, 2)}\n`;
    if (legacyUpToDate && canonicalUpToDate) {
      result.plan.push({ channel: chan, write: false, reason: `already at ${head.version}`, version: head.version });
      if (stray && !dryRun) work.push(() => deleteAsset(gh, repo, stray, sleep));
      continue;
    }
    result.plan.push({ channel: chan, write: true, reason: current === null ? "absent" : `${current.version} -> ${head.version}`, version: head.version });
    if (!dryRun && rolling) {
      const target = rolling;
      if (!legacyUpToDate) {
        work.push(() => writeAsset({ gh, repo, rolling: target, name: `${chan}.json`, body, sleep }));
      }
      if (!canonicalUpToDate) {
        canonicalWrites.push({ name: `${canonicalChan}.json`, body: canonicalBody });
      }
    }
  }
  for (const step of work) step();
  if (!dryRun && rolling) {
    for (const canonicalChan of canonicalDeletes) {
      for (const asset of existing.filter((candidate) => candidate.name === `${canonicalChan}.json` || candidate.name === `${canonicalChan}.json.next`)) {
        deleteAsset(gh, repo, asset, sleep);
      }
    }
    for (const { name, body } of canonicalWrites) {
      writeAsset({ gh, repo, rolling, name, body, sleep });
    }
  }
  return result;
}

/** @param {string} program @param {string[]} args */
function gitRun(program, args) {
  const result = spawnSync(program, args, { encoding: "utf8", timeout: 60_000, maxBuffer: 8 * 1024 * 1024 });
  return { status: result.error ? null : result.status, stdout: result.stdout ?? "" };
}

/**
 * CHANGELOG.md as it was at the release tag (from the local clone, tags fetched).
 *
 * @param {string} tag
 * @returns {string | null}
 */
export function changelogAtTag(tag) {
  const result = gitRun("git", ["show", `refs/tags/${tag}:CHANGELOG.md`]);
  return result.status === 0 ? result.stdout : null;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ action: string, tag?: string, version?: string, channel?: string, reason?: string, rolloutPercent?: string, repo: string, dryRun: boolean }} */
  const options = { action: "publish", repo: process.env.GH_REPO ?? RELEASE_REPO, dryRun: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const value = argv[++i];
      if (value === undefined || value === "") throw new Error(`${arg} requires a value`);
      return value;
    };
    if (arg === "--action") options.action = next();
    else if (arg === "--tag") options.tag = next();
    else if (arg === "--version") options.version = next();
    else if (arg === "--channel") options.channel = next();
    else if (arg === "--reason") options.reason = next();
    else if (arg === "--rollout-percent") options.rolloutPercent = next();
    else if (arg === "--repo") options.repo = next();
    else if (arg === "--dry-run") options.dryRun = true;
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (!ACTIONS.includes(options.action)) throw new Error(`--action must be one of ${ACTIONS.join(", ")}`);
  if ((options.action === "publish" || options.action === "withdraw") && !options.tag) throw new Error("--tag is required");
  if (options.action !== "publish" && options.action !== "withdraw" && !options.channel) throw new Error("--channel is required");
  if (options.action === "halt" && !options.reason) throw new Error("--reason is required to halt");
  if (options.action === "set-rollout" && options.rolloutPercent === undefined) throw new Error("--rollout-percent is required");
  return options;
}

export function usage() {
  return formatUsage({
    name: "publish-channel-manifests",
    summary: "Verify published releases and write the updater's stable/beta/nightly manifests to the rolling update-channels release; halt, resume, stage a rollout of, or withdraw a release.",
    flags: [
      { flag: "--action <a>", description: `${ACTIONS.join(" | ")} (default publish)` },
      { flag: "--tag <tag>", description: "publish/withdraw: the release (vX.Y.Z, vX.Y.Z-beta.N or nightly-YYYYMMDD)" },
      { flag: "--version <version>", description: "optional: the version the tag must be" },
      { flag: "--channel <c>", description: "halt/resume/set-rollout: stable | beta | nightly" },
      { flag: "--reason <text>", description: "halt (required) / withdraw: one line, at most 200 characters" },
      { flag: "--rollout-percent <n>", description: "set-rollout: an integer from 0 to 100" },
      { flag: "--repo <owner/name>", description: `must be one of ${ALLOWED_RELEASE_REPOS.join(", ")} (default GH_REPO)` },
      { flag: "--dry-run", description: "read, verify and plan; write nothing and create nothing" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 done or nothing to change · 1 refused or failed · 2 bad arguments (GH_TOKEN, and a git clone with tags, in the environment)",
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
    console.error(`publish-channel-manifests: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  try {
    const result = publishChannelManifests({ ...options, pubkey: loadUpdaterPubkey(), readChangelog: changelogAtTag, readAnnotation: readTagAnnotation });
    console.log(JSON.stringify(result, null, 2));
    return 0;
  } catch (err) {
    console.error(`publish-channel-manifests: refused: ${/** @type {Error} */ (err).message}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
