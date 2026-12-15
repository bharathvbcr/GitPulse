#!/usr/bin/env node
/**
 * Publish the native Rust updater's static manifests: `stable.json` and
 * `labs.json`, rolling assets of the `update-channels` release, and run the
 * channel controls (halt, resume, staged rollout, withdraw).
 *
 * Canonical channel schema: `stable` and `labs` only. Legacy `beta`, `preview`,
 * and `nightly` channel names are rejected in newly generated manifests.
 *
 *   stable vX.Y.Z        -> stable.json, labs.json
 *   labs   vX.Y.Z-beta.N ->              labs.json
 *
 * Exit codes: 0 done (or nothing to change) · 1 refused or failed · 2 bad arguments.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  CHANNELS,
  CHANNELS_WRITTEN,
  channelOf,
  compareReleaseVersions,
  parseReleaseVersion,
  parseTag,
  tagForVersion,
} from "./check-release-version.mjs";
import { platformAssets, updateMetaName } from "./check-release-assets.mjs";
import { notesFor, readTagAnnotation } from "./release-inputs.mjs";
import { loadUpdaterPubkey, parseUpdaterPublicKey, validateUpdateMeta, verifyUpdaterSignature } from "./sign-updater-assets.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

export { CHANNELS, CHANNELS_WRITTEN, platformAssets };

/** The only repository whose releases a manifest may point at. */
export const RELEASE_REPO = "bharathvbcr/GitPulse";

/** The rolling release whose assets are the manifests. */
export const ROLLING_TAG = "update-channels";

/** The rolling release's list of withdrawn release tags. */
export const WITHDRAWN_ASSET = "withdrawn.json";

export const ACTIONS = Object.freeze(["publish", "halt", "resume", "set-rollout", "withdraw"]);

/** The manifest's extension block carries this schema number. */
export const WAYLODE_SCHEMA = 1;

const DOWNLOAD_URL = new RegExp(
  `^https://github\\.com/${RELEASE_REPO.replace("/", "\\/")}/releases/download/[A-Za-z0-9._-]+/[A-Za-z0-9._%+-]+$`,
);
const NOTES_URL = new RegExp(`^https://github\\.com/${RELEASE_REPO.replace("/", "\\/")}/releases/tag/[A-Za-z0-9._-]+$`);

/** A tauri .sig file is base64 text of a minisign signature: short, printable. */
const SIGNATURE = /^[A-Za-z0-9+/=]{40,2048}$/;
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;

/** A release that fails verification: skippable when choosing a channel's head, fatal for a requested publish. */
export class ReleaseRejected extends Error {}

/**
 * @param {string} version
 * @param {string} asset
 */
export function downloadUrl(version, asset) {
  const tag = tagForVersion(version);
  if (tag === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  return `https://github.com/${RELEASE_REPO}/releases/download/${tag}/${asset}`;
}

/**
 * @param {unknown} value
 * @returns {number}
 */
export function parseRolloutPercent(value) {
  const text = typeof value === "number" ? String(value) : typeof value === "string" ? value.trim() : "";
  if (!/^\d{1,3}$/.test(text) || Number(text) > 100) throw new Error(`rollout percent must be an integer from 0 to 100, got ${JSON.stringify(value)}`);
  return Number(text);
}

/** @param {unknown} value */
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

/**
 * Builds the manifest of one release for one canonical channel (`stable` or `labs`).
 *
 * @param {{
 *   version: string, signatures: Record<string, string>, pubDate: string, notes: string, channel: string,
 *   metaText: string, metaSig: string, state?: ChannelState,
 * }} input
 * @returns {Manifest}
 */
export function buildManifest({ version, signatures, pubDate, notes, channel, metaText, metaSig, state = { halted: false, haltReason: "", percent: 100 } }) {
  if (parseReleaseVersion(version) === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  if (!CHANNELS.includes(channel)) throw new Error(`unknown channel ${JSON.stringify(channel)} (expected one of ${CHANNELS.join(", ")})`);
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
    const url = downloadUrl(version, asset);
    if (!DOWNLOAD_URL.test(url)) throw new Error(`url ${url} is not a download of ${RELEASE_REPO}`);
    platforms[key] = { signature, url };
  }
  const tag = /** @type {string} */ (tagForVersion(version));
  return {
    version, notes, pub_date: pubDate, platforms,
    waylode: {
      schema: WAYLODE_SCHEMA, channel, halted: state.halted, halt_reason: state.haltReason, rollout: { percent: parseRolloutPercent(state.percent) },
      notes_url: `https://github.com/${RELEASE_REPO}/releases/tag/${tag}`, meta: Buffer.from(metaText, "utf8").toString("base64"), meta_sig: metaSig.trim(),
    },
  };
}

/**
 * Validates a manifest strictly against the canonical `stable` / `labs` schema.
 *
 * @param {unknown} doc
 * @returns {Manifest}
 */
export function validateManifest(doc) {
  if (!doc || typeof doc !== "object") throw new Error("manifest is not an object");
  const manifest = /** @type {Record<string, unknown>} */ (doc);
  if (typeof manifest.version !== "string" || parseReleaseVersion(manifest.version) === null) {
    throw new Error(`manifest version ${JSON.stringify(manifest.version)} is not a release version`);
  }
  if (typeof manifest.notes !== "string" || Buffer.byteLength(manifest.notes, "utf8") > 8192) throw new Error("manifest notes are missing or exceed 8192 bytes");
  const platforms = manifest.platforms;
  if (!platforms || typeof platforms !== "object" || Object.keys(platforms).length === 0) throw new Error("manifest has no platforms");
  for (const [key, raw] of Object.entries(platforms)) {
    if (!/^(?:darwin|windows|linux)-(?:x86_64|aarch64)-(?:app|nsis|msi|appimage)$/.test(key)) {
      throw new Error(`platform key ${JSON.stringify(key)} is not an installer-suffixed key`);
    }
    const entry = /** @type {{ signature?: unknown, url?: unknown }} */ (raw);
    if (typeof entry?.signature !== "string" || !SIGNATURE.test(entry.signature.trim())) throw new Error(`${key}: bad signature`);
    if (typeof entry.url !== "string" || !DOWNLOAD_URL.test(entry.url)) throw new Error(`${key}: url is not a download of ${RELEASE_REPO}`);
  }
  const w = /** @type {Record<string, unknown> | undefined} */ (manifest.waylode);
  if (!w || typeof w !== "object") throw new Error("manifest has no waylode block");
  if (w.schema !== WAYLODE_SCHEMA) throw new Error(`waylode.schema ${JSON.stringify(w.schema)} is not ${WAYLODE_SCHEMA}`);
  if (typeof w.channel !== "string" || !CHANNELS.includes(w.channel)) throw new Error(`waylode.channel must be one of ${CHANNELS.join(", ")}`);
  if (typeof w.halted !== "boolean") throw new Error("waylode.halted is not a boolean");
  if (typeof w.halt_reason !== "string" || [...w.halt_reason].length > 200) throw new Error("waylode.halt_reason is not a string of at most 200 characters");
  const percent = /** @type {{ percent?: unknown } | undefined} */ (w.rollout)?.percent;
  if (typeof percent !== "number" || !Number.isInteger(percent) || percent < 0 || percent > 100) throw new Error("waylode.rollout.percent is not an integer from 0 to 100");
  if (typeof w.notes_url !== "string" || !NOTES_URL.test(w.notes_url)) throw new Error(`waylode.notes_url is not a release page of ${RELEASE_REPO}`);
  if (typeof w.meta !== "string" || !BASE64.test(w.meta)) throw new Error("waylode.meta is not base64");
  if (typeof w.meta_sig !== "string" || !SIGNATURE.test(w.meta_sig)) throw new Error("waylode.meta_sig is not a base64 .sig payload");
  return /** @type {Manifest} */ (manifest);
}

/**
 * @typedef {{ status: number, body: string }} GhResponse
 * @typedef {(method: string, endpoint: string, opts?: { input?: string, inputFile?: string, headers?: string[], timeoutMs?: number }) => GhResponse} Gh
 */

export const GH_TIMEOUT_MS = 60_000;
export const MAX_ATTEMPTS = 3;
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

/** @param {number} status */
function isTransient(status) {
  return status === 0 || status === 429 || status >= 500;
}

/**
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

/** @typedef {{ id: number, name: string, state?: string, digest?: string | null }} Asset */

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
 * }} Context
 * @typedef {{
 *   tag: string, version: string, kind: "stable" | "labs", publishedAt: string, notes: string,
 *   metaText: string, metaSig: string, channels: string[], signatures: Record<string, string>, defaultPercent: number,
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
 * Reads and verifies one published release against `tauri.conf.json`'s pubkey.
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
  const kind = /** @type {"stable" | "labs"} */ (channelOf(version));
  if (!parseTag(tag).ok) throw new ReleaseRejected(`tag ${tag} is not a release tag`);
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
  const meta = verified(metaName, () => validateUpdateMeta(metaText, version));

  /** @type {Record<string, string>} */
  const signatures = {};
  for (const [key, installer] of Object.entries(platformAssets(version))) {
    const installerAsset = uploaded(installer);
    const sigText = readAsset(gh, repo, uploaded(`${installer}.sig`), sleep).trim();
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
  return {
    tag, version, kind, publishedAt: typeof release.published_at === "string" ? release.published_at : "", notes,
    metaText, metaSig, channels: meta.channels, signatures, defaultPercent: rollout ?? 100,
  };
}

/**
 * @param {LoadedRelease} release
 * @param {string} channel
 * @param {ChannelState} [state]
 */
function manifestFor(release, channel, state) {
  return buildManifest({
    version: release.version, signatures: release.signatures, pubDate: release.publishedAt, notes: release.notes, channel,
    metaText: release.metaText, metaSig: release.metaSig, state: state ?? { halted: false, haltReason: "", percent: release.defaultPercent },
  });
}

/**
 * @param {Release[]} releases
 * @param {Set<string>} withdrawn
 */
function candidateTags(releases, withdrawn) {
  return releases
    .filter((release) => release.draft === false && release.tag_name !== ROLLING_TAG && !withdrawn.has(release.tag_name))
    .map((release) => release.tag_name)
    .filter((tag) => parseTag(tag).ok);
}

/**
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
  const versioned = tags.sort((a, b) => compareReleaseVersions(b.slice(1), a.slice(1)));
  /** @type {Record<string, LoadedRelease | null>} */
  const heads = {};
  for (const channel of CHANNELS) {
    let found = null;
    for (const tag of versioned) {
      const loaded = load(tag);
      if (loaded && loaded.channels.includes(channel)) {
        found = loaded;
        break;
      }
    }
    heads[channel] = found;
  }
  return { heads, skipped };
}

/**
 * @param {Gh} gh
 * @param {string} repo
 * @param {Asset[]} existing
 * @param {string} name
 * @param {(ms: number) => void} sleep
 */
function readJsonAsset(gh, repo, existing, name, sleep) {
  const asset = existing.find((candidate) => candidate.name === name);
  if (!asset) return null;
  return JSON.parse(readAsset(gh, repo, asset, sleep));
}

/**
 * @param {Gh} gh
 * @param {string} repo
 * @param {Asset[]} existing
 * @param {string} channel
 * @param {(ms: number) => void} sleep
 * @returns {{ current: Manifest | null, floor: string | null }}
 */
function channelFloor(gh, repo, existing, channel, sleep) {
  const currentRaw = readJsonAsset(gh, repo, existing, `${channel}.json`, sleep);
  const current = currentRaw === null ? null : validateManifest(currentRaw);
  /** @type {string | null} */
  let floor = current?.version ?? null;
  const staged = existing.find((asset) => asset.name === `${channel}.json.next` && asset.state === "uploaded");
  if (staged) {
    try {
      const next = validateManifest(JSON.parse(readAsset(gh, repo, staged, sleep)));
      if (floor === null || compareReleaseVersions(next.version, floor) > 0) floor = next.version;
    } catch {
      // Unreadable staging file is replaced below.
    }
  }
  return { current, floor };
}

/**
 * @param {{ gh: Gh, repo: string, rolling: { id: number, upload_url: string }, name: string, body: string, sleep: (ms: number) => void }} input
 */
function writeAsset({ gh, repo, rolling, name, body, sleep }) {
  const prefix = `https://uploads.github.com/repos/${repo}/releases/${rolling.id}/assets`;
  if (rolling.upload_url !== `${prefix}{?name,label}`) throw new Error("rolling release upload URL names another release");
  const staging = `${name}.next`;
  for (const stray of listAssets(gh, repo, rolling.id, sleep).filter((asset) => asset.name === staging)) {
    withRetry(() => gh("DELETE", `repos/${repo}/releases/assets/${stray.id}`), { what: `delete stray ${staging}`, ok: [204], sleep });
  }
  const upload = withRetry(() => gh("POST", `${prefix}?name=${encodeURIComponent(staging)}`, { headers: ["Content-Type: application/json"], input: body }), { what: `upload ${staging}`, sleep });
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
    if (typeof entry?.tag !== "string" || !parseTag(entry.tag).ok) throw new Error(`${WITHDRAWN_ASSET} names a non-release tag: ${JSON.stringify(entry?.tag)}`);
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

/** @param {PublishOptions} options */
export function publishChannelManifests(options) {
  const {
    action = "publish", tag, version: expectedVersion, channel, reason, rolloutPercent, repo = RELEASE_REPO,
    gh = ghApi, dryRun = false, sleep = sleepSync, pubkey, readChangelog = () => null, readAnnotation = () => ({ rollout: null }),
  } = options;
  if (repo !== RELEASE_REPO) throw new Error(`refusing to publish manifests for ${repo}: they may only point at ${RELEASE_REPO}`);
  if (!ACTIONS.includes(action)) throw new Error(`unknown action ${JSON.stringify(action)} (one of ${ACTIONS.join(", ")})`);
  if (typeof pubkey !== "string" || pubkey.trim() === "") throw new Error("updater public key missing from tauri.conf.json");
  parseUpdaterPublicKey(pubkey);
  /** @type {Context} */
  const context = { gh, repo, pubkey, sleep, readChangelog, readAnnotation };

  if (action === "publish" || action === "withdraw") {
    if (!tag || !parseTag(tag).ok) throw new Error(`tag ${JSON.stringify(tag)} is not a release tag (vX.Y.Z or vX.Y.Z-beta.N)`);
  }
  if (action === "halt" || action === "resume" || action === "set-rollout") {
    if (!channel || !CHANNELS.includes(channel)) throw new Error(`--channel must be one of ${CHANNELS.join(", ")}`);
  }
  const haltReason = action === "halt" ? parseHaltReason(reason) : "";
  const percent = action === "set-rollout" ? parseRolloutPercent(rolloutPercent) : null;
  if (action === "withdraw" && reason !== undefined && reason !== "") parseHaltReason(reason);

  const rollingRes = withRetry(() => gh("GET", `repos/${repo}/releases/tags/${ROLLING_TAG}`), { what: `read release ${ROLLING_TAG}`, ok: [200, 404], sleep });
  /** @type {{ id: number, upload_url: string } | null} */
  let rolling = rollingRes.status === 200 ? JSON.parse(rollingRes.body) : null;
  let created = false;
  if (rolling === null && action !== "publish" && action !== "withdraw") throw new Error(`${action}: there is no ${ROLLING_TAG} release yet, so no channel to change`);
  const ensureRolling = () => {
    if (rolling !== null || dryRun) return;
    const res = withRetry(() => gh("POST", `repos/${repo}/releases`, {
      input: JSON.stringify({ tag_name: ROLLING_TAG, name: "Update channels", body: "Rolling updater manifests (stable.json, labs.json, withdrawn.json). Not a release; do not edit by hand.", prerelease: true, make_latest: "false" }),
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
    const chan = /** @type {string} */ (channel);
    const { current } = channelFloor(gh, repo, existing, chan, sleep);
    if (current === null) throw new Error(`${chan}.json does not exist; there is nothing to ${action}`);
    const currentTag = /** @type {string} */ (tagForVersion(current.version));
    if (tag !== undefined && tag !== currentTag) throw new Error(`${chan} holds ${current.version} (${currentTag}), not ${tag}`);
    if (withdrawn.some((entry) => entry.tag === currentTag)) throw new Error(`${currentTag} is withdrawn; run withdraw again to recompute ${chan}`);
    const release = loadRelease(context, currentTag, current.version);
    const rebuilt = manifestFor(release, chan);
    if (JSON.stringify(rebuilt.platforms) !== JSON.stringify(current.platforms) || rebuilt.waylode.meta !== current.waylode.meta || rebuilt.waylode.meta_sig !== current.waylode.meta_sig) {
      throw new Error(`${chan}.json no longer matches release ${currentTag} (platforms or meta differ); refusing to change it in place`);
    }
    const next = /** @type {Manifest} */ (structuredClone(current));
    if (action === "halt") { next.waylode.halted = true; next.waylode.halt_reason = haltReason; }
    else if (action === "resume") { next.waylode.halted = false; next.waylode.halt_reason = ""; }
    else next.waylode.rollout = { percent: /** @type {number} */ (percent) };
    validateManifest(next);
    const body = `${JSON.stringify(next, null, 2)}\n`;
    const same = body === `${JSON.stringify(current, null, 2)}\n`;
    result.plan.push({ channel: chan, write: !same, reason: same ? `${chan} already has this ${action}` : `${action} at ${current.version}`, version: current.version });
    if (!same && !dryRun && rolling) writeAsset({ gh, repo, rolling, name: `${chan}.json`, body, sleep });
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
    cache.set(/** @type {string} */ (tag), loadRelease(context, /** @type {string} */ (tag), expectedVersion));
    ensureRolling();
  }

  const set = new Set(withdrawn.map((item) => item.tag));
  const { heads, skipped } = recomputeHeads(context, listReleases(gh, repo, sleep), set, cache);
  result.skipped = skipped;
  result.createdRollingRelease = created;
  for (const chan of CHANNELS) {
    const { current, floor } = channelFloor(gh, repo, existing, chan, sleep);
    const head = heads[chan];
    const stray = existing.find((asset) => asset.name === `${chan}.json.next`);
    if (head === null) {
      if (action !== "withdraw") {
        if (current === null && floor === null) { result.plan.push({ channel: chan, write: false, reason: "no eligible release" }); continue; }
        throw new Error(`${chan}: no eligible release, but ${chan}.json holds ${floor}; only withdraw may lower a channel`);
      }
      result.plan.push({ channel: chan, write: current !== null, reason: "no eligible release: removing the channel file" });
      if (!dryRun) for (const asset of existing.filter((candidate) => candidate.name === `${chan}.json` || candidate.name === `${chan}.json.next`)) deleteAsset(gh, repo, asset, sleep);
      continue;
    }
    if (action !== "withdraw" && floor !== null && compareReleaseVersions(head.version, floor) < 0) {
      throw new Error(`${chan}: the highest valid release is ${head.version} but the channel (or its interrupted write) holds ${floor}; only withdraw may lower a channel`);
    }
    let state = undefined;
    if (current !== null && current.version === head.version) {
      const probe = manifestFor(head, chan);
      if (JSON.stringify(probe.platforms) !== JSON.stringify(current.platforms) || probe.waylode.meta !== current.waylode.meta || probe.waylode.meta_sig !== current.waylode.meta_sig) {
        throw new Error(`${chan}.json holds ${current.version} but its platforms or meta differ from release ${head.tag}; refusing to overwrite`);
      }
      state = { halted: current.waylode.halted, haltReason: current.waylode.halt_reason, percent: current.waylode.rollout.percent };
    }
    const manifest = manifestFor(head, chan, state);
    const body = `${JSON.stringify(manifest, null, 2)}\n`;
    const upToDate = current !== null && body === `${JSON.stringify(current, null, 2)}\n`;
    if (upToDate) {
      result.plan.push({ channel: chan, write: false, reason: `already at ${head.version}`, version: head.version });
      if (stray && !dryRun) deleteAsset(gh, repo, stray, sleep);
      continue;
    }
    result.plan.push({ channel: chan, write: true, reason: current === null ? "absent" : `${current.version} -> ${head.version}`, version: head.version });
    if (!dryRun && rolling) writeAsset({ gh, repo, rolling, name: `${chan}.json`, body, sleep });
  }
  return result;
}

/** @param {string} program @param {string[]} args */
function gitRun(program, args) {
  const result = spawnSync(program, args, { encoding: "utf8", timeout: 60_000, maxBuffer: 8 * 1024 * 1024 });
  return { status: result.error ? null : result.status, stdout: result.stdout ?? "" };
}

/** @param {string} tag */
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
    summary: "Verify published releases and write the updater's stable/labs manifests to the rolling update-channels release; halt, resume, stage a rollout of, or withdraw a release.",
    flags: [
      { flag: "--action <a>", description: `${ACTIONS.join(" | ")} (default publish)` },
      { flag: "--tag <tag>", description: "publish/withdraw: the release (vX.Y.Z or vX.Y.Z-beta.N)" },
      { flag: "--version <version>", description: "optional: the version the tag must be" },
      { flag: "--channel <c>", description: "halt/resume/set-rollout: stable | labs" },
      { flag: "--reason <text>", description: "halt (required) / withdraw: one line, at most 200 characters" },
      { flag: "--rollout-percent <n>", description: "set-rollout: an integer from 0 to 100" },
      { flag: "--repo <owner/name>", description: `must be ${RELEASE_REPO} (default GH_REPO)` },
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
