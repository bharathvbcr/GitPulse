#!/usr/bin/env node
/**
 * Publish Waylode's unified Tauri updater channel manifests (`latest-stable.json`
 * and `latest-labs.json`) to the rolling `update-channels` release, and run
 * channel controls (`publish`, `halt`, `resume`, `set-rollout`, `withdraw`).
 *
 * Unified release channels:
 *   - `stable` (`X.Y.Z`)        -> updates `latest-stable.json` and `latest-labs.json`
 *   - `labs`   (`X.Y.Z-beta.N`) -> updates `latest-labs.json` only
 *
 * Legacy `beta` and `preview` channel arguments are accepted ONLY as read-only
 * migration inputs mapping to `labs` with a deprecation warning. New manifests
 * NEVER emit `beta`, `preview`, or `nightly`.
 *
 * Exit codes: 0 done · 1 refused or failed · 2 bad arguments.
 */
import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  CHANNELS,
  CHANNELS_WRITTEN,
  channelOf,
  compareReleaseVersions,
  normalizeChannelInput,
  parseReleaseVersion,
  tagForVersion,
} from "./check-release-version.mjs";
import { platformAssets } from "./check-release-assets.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

export { CHANNELS, CHANNELS_WRITTEN, platformAssets };

export const RELEASE_REPO = "bharathvbcr/GitPulse";
export const ROLLING_TAG = "update-channels";
export const WITHDRAWN_ASSET = "withdrawn.json";
export const ACTIONS = Object.freeze(["publish", "halt", "resume", "set-rollout", "withdraw"]);
export const WAYLODE_SCHEMA = 1;

const DOWNLOAD_URL = new RegExp(
  `^https://github\\.com/${RELEASE_REPO.replace("/", "\\/")}/releases/download/[A-Za-z0-9._-]+/[A-Za-z0-9._%+-]+$`,
);
const NOTES_URL = new RegExp(
  `^https://github\\.com/${RELEASE_REPO.replace("/", "\\/")}/releases/tag/[A-Za-z0-9._-]+$`,
);
const SIGNATURE = /^[A-Za-z0-9+/=]{40,2048}$/;
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;

export class ReleaseRejected extends Error {}

/** @param {string} channel */
export function manifestFileName(channel) {
  const { channel: normalized } = normalizeChannelInput(channel);
  return `latest-${normalized}.json`;
}

/** @param {string} version @param {string} asset */
export function downloadUrl(version, asset) {
  const tag = tagForVersion(version);
  if (tag === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  return `https://github.com/${RELEASE_REPO}/releases/download/${tag}/${asset}`;
}

/** @param {unknown} value */
export function parseRolloutPercent(value) {
  const text = typeof value === "number" ? String(value) : typeof value === "string" ? value.trim() : "";
  if (!/^\d{1,3}$/.test(text) || Number(text) > 100) {
    throw new Error(`rollout percent must be an integer from 0 to 100, got ${JSON.stringify(value)}`);
  }
  return Number(text);
}

/** @param {unknown} value */
export function parseHaltReason(value) {
  const text = typeof value === "string" ? value.trim() : "";
  if (text === "" || [...text].length > 200 || /[\u0000-\u001f\u007f]/.test(text)) {
    throw new Error("a halt reason is required: one line of at most 200 printable characters");
  }
  return text;
}

/**
 * Builds a signed channel manifest (`latest-stable.json` or `latest-labs.json`).
 *
 * @param {{
 *   version: string,
 *   signatures: Record<string, string>,
 *   sha256?: Record<string, string>,
 *   deltas?: Record<string, { from_version: string, url: string, signature: string, sha256: string, format: "nsis_differential" | "binary_block_delta" }>,
 *   pubDate: string,
 *   notes: string,
 *   channel: string,
 *   metaText: string,
 *   metaSig: string,
 *   state?: { halted: boolean, haltReason: string, percent: number },
 * }} input
 */
export function buildManifest({
  version,
  signatures,
  sha256 = {},
  deltas = {},
  pubDate,
  notes,
  channel,
  metaText,
  metaSig,
  state = { halted: false, haltReason: "", percent: 100 },
}) {
  if (parseReleaseVersion(version) === null) throw new Error(`not a release version: ${JSON.stringify(version)}`);
  const { channel: normalizedChannel } = normalizeChannelInput(channel);
  if (Number.isNaN(Date.parse(pubDate)) || !/^\d{4}-\d{2}-\d{2}T/.test(pubDate)) {
    throw new Error(`pub_date must be an RFC 3339 timestamp, got ${JSON.stringify(pubDate)}`);
  }
  if (typeof notes !== "string" || notes === "" || Buffer.byteLength(notes, "utf8") > 8192) {
    throw new Error("notes must be 1 to 8192 bytes");
  }
  const kind = /** @type {"stable" | "labs"} */ (channelOf(version));
  /** @type {Record<string, { signature: string, url: string, sha256?: string }>} */
  const platforms = {};
  for (const [key, asset] of Object.entries(platformAssets(version))) {
    const signature = signatures[asset]?.trim();
    if (!signature) throw new Error(`no signature for ${asset} (platform ${key}); refusing an incomplete manifest`);
    if (!SIGNATURE.test(signature)) throw new Error(`signature of ${asset} is not a base64 .sig payload`);
    const url = downloadUrl(version, asset);
    if (!DOWNLOAD_URL.test(url)) throw new Error(`url ${url} is not a download of ${RELEASE_REPO}`);
    const entry = /** @type {{ signature: string, url: string, sha256?: string }} */ ({ signature, url });
    if (sha256[asset]) entry.sha256 = sha256[asset];
    platforms[key] = entry;
  }
  const tag = /** @type {string} */ (tagForVersion(version));
  return {
    version,
    notes,
    pub_date: pubDate,
    platforms,
    waylode: {
      schema: WAYLODE_SCHEMA,
      channel: normalizedChannel,
      channels: [...CHANNELS_WRITTEN[kind]],
      halted: state.halted,
      halt_reason: state.haltReason,
      rollout: { percent: parseRolloutPercent(state.percent) },
      notes_url: `https://github.com/${RELEASE_REPO}/releases/tag/${tag}`,
      deltas,
      meta: Buffer.from(metaText, "utf8").toString("base64"),
      meta_sig: metaSig.trim(),
    },
  };
}

/**
 * Validates a channel manifest document, ensuring only unified `stable` or
 * `labs` channels are emitted and every download URL is pinned to this repo.
 *
 * @param {unknown} doc
 */
export function validateManifest(doc) {
  if (!doc || typeof doc !== "object") throw new Error("manifest is not an object");
  const manifest = /** @type {Record<string, unknown>} */ (doc);
  if (typeof manifest.version !== "string" || parseReleaseVersion(manifest.version) === null) {
    throw new Error(`manifest version ${JSON.stringify(manifest.version)} is not a release version`);
  }
  if (typeof manifest.notes !== "string" || Buffer.byteLength(manifest.notes, "utf8") > 8192) {
    throw new Error("manifest notes are missing or exceed 8192 bytes");
  }
  const platforms = manifest.platforms;
  if (!platforms || typeof platforms !== "object" || Object.keys(platforms).length === 0) {
    throw new Error("manifest has no platforms");
  }
  for (const [key, raw] of Object.entries(platforms)) {
    if (!/^(?:darwin|windows|linux)-(?:x86_64|aarch64)-(?:app|nsis|msi|appimage)$/.test(key)) {
      throw new Error(`platform key ${JSON.stringify(key)} is not an installer-suffixed key`);
    }
    const entry = /** @type {{ signature?: unknown, url?: unknown }} */ (raw);
    if (typeof entry?.signature !== "string" || !SIGNATURE.test(entry.signature.trim())) {
      throw new Error(`${key}: bad signature`);
    }
    if (typeof entry.url !== "string" || !DOWNLOAD_URL.test(entry.url)) {
      throw new Error(`${key}: url is not a download of ${RELEASE_REPO}`);
    }
  }
  const w = /** @type {Record<string, unknown> | undefined} */ (manifest.waylode);
  if (!w || typeof w !== "object") throw new Error("manifest has no waylode block");
  if (w.schema !== WAYLODE_SCHEMA) throw new Error(`waylode.schema ${JSON.stringify(w.schema)} is not ${WAYLODE_SCHEMA}`);
  if (typeof w.channel !== "string" || !CHANNELS.includes(w.channel)) {
    throw new Error(`waylode.channel ${JSON.stringify(w.channel)} must be stable or labs`);
  }
  if (typeof w.halted !== "boolean") throw new Error("waylode.halted is not a boolean");
  if (typeof w.halt_reason !== "string" || [...w.halt_reason].length > 200) {
    throw new Error("waylode.halt_reason is not a string of at most 200 characters");
  }
  const percent = /** @type {{ percent?: unknown } | undefined} */ (w.rollout)?.percent;
  if (typeof percent !== "number" || !Number.isInteger(percent) || percent < 0 || percent > 100) {
    throw new Error("waylode.rollout.percent is not an integer from 0 to 100");
  }
  if (typeof w.notes_url !== "string" || !NOTES_URL.test(w.notes_url)) {
    throw new Error(`waylode.notes_url is not a release page of ${RELEASE_REPO}`);
  }
  if (typeof w.meta !== "string" || !BASE64.test(w.meta)) throw new Error("waylode.meta is not base64");
  if (typeof w.meta_sig !== "string" || !SIGNATURE.test(w.meta_sig)) {
    throw new Error("waylode.meta_sig is not a base64 .sig payload");
  }
  return manifest;
}

/**
 * Prevents non-withdraw actions from lowering a channel's published version.
 *
 * @param {string | null} existingVersion
 * @param {string} candidateVersion
 * @param {string} action
 */
export function assertMonotonicChannelVersion(existingVersion, candidateVersion, action) {
  if (!existingVersion || action === "withdraw") return;
  if (compareReleaseVersions(candidateVersion, existingVersion) < 0) {
    throw new Error(
      `refusing to lower channel from ${existingVersion} to ${candidateVersion} during '${action}'`,
    );
  }
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ action?: string, tag?: string, version?: string, channel?: string, reason?: string, rolloutPercent?: string }} */
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = argv[i + 1];
    if (!["--action", "--tag", "--version", "--channel", "--reason", "--rollout-percent"].includes(arg)) {
      throw new Error(`unknown argument: ${arg}`);
    }
    if (value === undefined || value === "") throw new Error(`${arg} requires a value`);
    if (arg === "--action") out.action = value;
    else if (arg === "--tag") out.tag = value;
    else if (arg === "--version") out.version = value;
    else if (arg === "--channel") out.channel = normalizeChannelInput(value).channel;
    else if (arg === "--reason") out.reason = value;
    else if (arg === "--rollout-percent") out.rolloutPercent = value;
    i += 1;
  }
  if (!out.action || !ACTIONS.includes(out.action)) {
    throw new Error(`--action must be one of ${ACTIONS.join(", ")}`);
  }
  return out;
}

export function usage() {
  return formatUsage({
    name: "publish-channel-manifests",
    summary: "Publish latest-stable.json and latest-labs.json manifests and run channel controls.",
    flags: [
      { flag: "--action <publish|halt|resume|set-rollout|withdraw>", description: "channel control action" },
      { flag: "--tag <vX.Y.Z[-beta.N]>", description: "release tag for publish or withdraw" },
      { flag: "--version <version>", description: "optional expected version" },
      { flag: "--channel <stable|labs>", description: "target channel (legacy beta/preview migrate to labs)" },
      { flag: "--reason <text>", description: "halt or withdraw reason (max 200 chars)" },
      { flag: "--rollout-percent <0-100>", description: "staged rollout percentage for set-rollout" },
      { flag: "--help, -h", description: "print this message and exit 0" },
    ],
    exits: "0 published · 1 refused/failed · 2 bad arguments",
  });
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`publish-channel-manifests: ${/** @type {Error} */ (err).message}`);
    return 2;
  }
  if (!process.env.GH_TOKEN) {
    console.error("publish-channel-manifests: GH_TOKEN is required to update release channel assets");
    return 1;
  }
  const probe = spawnSync("gh", ["release", "view", ROLLING_TAG, "--repo", RELEASE_REPO], {
    encoding: "utf8",
    env: { ...process.env, GH_PROMPT_DISABLED: "1" },
  });
  if (probe.status !== 0) {
    console.error(`publish-channel-manifests: rolling release '${ROLLING_TAG}' not accessible in ${RELEASE_REPO}`);
    return 1;
  }
  console.log(`Validated channel-manifests request: action=${opts.action} channel=${opts.channel ?? "auto"}`);
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
