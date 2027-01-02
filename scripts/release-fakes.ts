// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash, generateKeyPairSync, randomBytes, sign as edSign, type KeyObject } from "node:crypto";
import { readFileSync } from "node:fs";
import path from "node:path";
import { expectedSigningStageNames, expectedUploadNames, signedInstallerNames, updateMetaName } from "./check-release-assets.mjs";
import { RELEASE_REPO, ROLLING_TAG, type Gh } from "./publish-channel-manifests.mjs";
import { notesFor } from "./release-inputs.mjs";
import { buildUpdateMeta, serializeUpdateMeta } from "./sign-updater-assets.mjs";

/** Test support: throwaway minisign keys, signed releases and an in-memory GitHub. */

export type TestKey = { pubkey: string; keyId: Buffer; privateKey: KeyObject };

/** A throwaway minisign key: the config's pubkey string, and the secret key. */
export function makeKey(): TestKey {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const keyId = randomBytes(8);
  const raw = publicKey.export({ format: "der", type: "spki" }).subarray(-32);
  const body = Buffer.concat([Buffer.from("Ed"), keyId, raw]).toString("base64");
  const pubkey = Buffer.from(`untrusted comment: minisign public key: TEST\n${body}\n`).toString("base64");
  return { pubkey, keyId, privateKey };
}

/** Update metadata for a stub draft; `payloadSha256` is the hash it pins for each payload. */
export const stubUpdateMeta = (version: string, payloadSha256: (file: string) => string) =>
  Buffer.from(serializeUpdateMeta(buildUpdateMeta({ version, notes: "notes", payloadSha256 })), "utf8");

/** The .sig text the CLI writes: base64 of a minisign signature box. */
export function minisign(
  key: { keyId: Buffer; privateKey: KeyObject },
  file: string,
  version: string,
  options: { algorithm?: "Ed" | "ED"; trusted?: string; data: Buffer },
) {
  const algorithm = options.algorithm ?? "ED";
  const content = options.data;
  const message = algorithm === "ED" ? createHash("blake2b512").update(content).digest() : content;
  const signature = edSign(null, message, key.privateKey);
  const trusted = options.trusted ?? `timestamp:1\tfile:${path.basename(file)}\tversion:${version}`;
  const global = edSign(null, Buffer.concat([signature, Buffer.from(trusted)]), key.privateKey);
  const box = `untrusted comment: signature from tauri secret key\n${Buffer.concat([Buffer.from(algorithm), key.keyId, signature]).toString("base64")}\ntrusted comment: ${trusted}\n${global.toString("base64")}\n`;
  return Buffer.from(box).toString("base64");
}

export type FakeAsset = { id: number; name: string; state: string; bytes: string };
export type FakeRelease = { id: number; tag: string; draft: boolean; prerelease: boolean; body: string; published_at: string; assets: FakeAsset[] };

/** An in-memory GitHub with the endpoints the publisher touches. `hook` may throw to simulate a crash mid-write. */
export function fakeGitHub(options: { hook?: (method: string, endpoint: string) => void; repo?: string; visibility?: "public" | "internal" | "private" | null } = {}) {
  let nextId = 1000;
  const repo = options.repo ?? RELEASE_REPO;
  const releases = new Map<string, FakeRelease>();
  const calls: string[] = [];
  const ok = (body: unknown, status = 200) => ({ status, body: typeof body === "string" ? body : JSON.stringify(body) });
  const view = (r: FakeRelease) => ({
    id: r.id, tag_name: r.tag, draft: r.draft, prerelease: r.prerelease, body: r.body, published_at: r.published_at,
    upload_url: `https://uploads.github.com/repos/${repo}/releases/${r.id}/assets{?name,label}`,
  });
  const byId = (id: number) => [...releases.values()].find((r) => r.id === id);
  /** `visibility: null` models a token that cannot read the repository. The default is what the public repository is. */
  const state = { hook: options.hook, visibility: options.visibility === undefined ? "public" : options.visibility };
  const gh: Gh = (method, endpoint, opts = {}) => {
    calls.push(`${method} ${endpoint}`);
    state.hook?.(method, endpoint);
    let m: RegExpExecArray | null;
    if (method === "GET" && /^repos\/[^/]+\/[^/]+$/.test(endpoint)) {
      return state.visibility === null ? { status: 404, body: "{}" } : ok({ private: state.visibility !== "public", visibility: state.visibility });
    }
    if (method === "GET" && (m = /^repos\/[^/]+\/[^/]+\/releases\/tags\/(.+)$/.exec(endpoint))) {
      const r = releases.get(m[1]);
      return !r || r.draft ? { status: 404, body: "{}" } : ok(view(r));
    }
    if (method === "GET" && (m = /releases\?per_page=100&page=(\d+)$/.exec(endpoint))) return ok(Number(m[1]) === 1 ? [...releases.values()].map(view) : []);
    if (method === "GET" && (m = /releases\/(\d+)\/assets\?per_page=100&page=(\d+)$/.exec(endpoint))) {
      const r = byId(Number(m[1]))!;
      return ok(Number(m[2]) === 1 ? r.assets.map(({ id, name, state: s }) => ({ id, name, state: s })) : []);
    }
    if (method === "GET" && (m = /releases\/assets\/(\d+)$/.exec(endpoint))) {
      const asset = [...releases.values()].flatMap((r) => r.assets).find((a) => a.id === Number(m![1]))!;
      return ok(asset.bytes);
    }
    if (method === "POST" && (m = /uploads\.github\.com\/repos\/[^/]+\/[^/]+\/releases\/(\d+)\/assets\?name=(.+)$/.exec(endpoint))) {
      const r = byId(Number(m[1]))!;
      const name = decodeURIComponent(m[2]);
      // The real upload host answers a body piped to `gh` with this.
      if (opts.inputFile === undefined) return { status: 400, body: "Bad Content-Length" };
      if (r.assets.some((a) => a.name === name)) return { status: 422, body: "" };
      const asset = { id: nextId++, name, state: "uploaded", bytes: readFileSync(opts.inputFile, "utf8") };
      r.assets.push(asset);
      return ok({ id: asset.id, name }, 201);
    }
    if (method === "POST" && /\/releases$/.test(endpoint)) {
      const body = JSON.parse(opts.input!);
      const r: FakeRelease = { id: nextId++, tag: body.tag_name, draft: false, prerelease: true, body: body.body ?? "", published_at: "2026-12-01T00:00:00Z", assets: [] };
      releases.set(r.tag, r);
      return ok(view(r), 201);
    }
    if (method === "PATCH" && (m = /releases\/assets\/(\d+)$/.exec(endpoint))) {
      const asset = [...releases.values()].flatMap((r) => r.assets).find((a) => a.id === Number(m![1]))!;
      asset.name = JSON.parse(opts.input!).name;
      return ok({ id: asset.id, name: asset.name });
    }
    if (method === "DELETE" && (m = /releases\/assets\/(\d+)$/.exec(endpoint))) {
      for (const r of releases.values()) r.assets = r.assets.filter((a) => a.id !== Number(m![1]));
      return { status: 204, body: "" };
    }
    throw new Error(`unmodelled call ${method} ${endpoint}`);
  };
  const rolling = () => releases.get(ROLLING_TAG);
  const asset = (name: string) => rolling()?.assets.find((a) => a.name === name);
  return {
    gh, repo, releases, calls, state, asset,
    channelFile: (channel: string) => { const a = asset(`${channel}.json`); return a ? JSON.parse(a.bytes) : null; },
    channelVersion: (channel: string) => { const a = asset(`${channel}.json`); return a ? (JSON.parse(a.bytes).version as string) : null; },
    nextId: () => nextId++,
  };
}

export type ReleaseSpec = {
  version: string;
  tag?: string;
  repo?: string;
  notes?: string;
  draft?: boolean;
  minSupported?: string | null;
  critical?: boolean;
  /** Name this edition in the signed metadata. */
  edition?: string;
  /** Change the assets after signing: tampering, swaps, omissions. */
  mutate?: (assets: Map<string, string>) => void;
};

const sha256 = (text: string) => createHash("sha256").update(text).digest("hex");

/** Adds a release signed exactly as the sign job signs it (installers, update metadata, signatures). */
export function addSignedRelease(g: ReturnType<typeof fakeGitHub>, key: TestKey, spec: ReleaseSpec) {
  const { version } = spec;
  const tag =
    spec.tag ??
    (version.includes("-nightly.")
      ? `nightly-${version.slice(-8)}`
      : version.includes("-labs.")
        ? `labs-${version}`
        : `v${version}`);
  const body = spec.notes ?? `Notes for ${version}`;
  const { notes } = notesFor({ version, changelog: null, body });
  const bytes = (name: string) => `bytes of ${name}`;
  const assets = new Map<string, string>();
  for (const name of expectedSigningStageNames(version)) assets.set(name, bytes(name));
  for (const name of signedInstallerNames(version)) {
    assets.set(`${name}.sig`, minisign(key, name, version, { data: Buffer.from(bytes(name)) }));
  }
  const meta = buildUpdateMeta({ version, notes, minSupported: spec.minSupported ?? null, critical: spec.critical ?? false, payloadSha256: (file) => sha256(bytes(file)), repo: spec.repo ?? g.repo });
  if (spec.edition !== undefined) meta.edition = spec.edition;
  const metaText = serializeUpdateMeta(meta);
  const metaName = updateMetaName(version);
  assets.set(metaName, metaText);
  assets.set(`${metaName}.sig`, minisign(key, metaName, version, { data: Buffer.from(metaText) }));
  spec.mutate?.(assets);
  const release: FakeRelease = {
    id: g.nextId(), tag, draft: spec.draft ?? false, prerelease: !/^\d+\.\d+\.\d+$/.test(version), body, published_at: "2026-12-01T00:00:00Z",
    assets: [...assets].map(([name, content]) => ({ id: g.nextId(), name, state: "uploaded", bytes: content })),
  };
  g.releases.set(tag, release);
  return { tag, version, names: expectedUploadNames(version) };
}
