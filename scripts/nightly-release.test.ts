// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { expectedUploadNames } from "./check-release-assets.mjs";
import { DEFAULT_KEEP, checkRemoteTag, cleanupNightly, parseArgs, pruneNightlies, publishNightly } from "./nightly-release.mjs";
import { RELEASE_REPO, type Gh } from "./publish-channel-manifests.mjs";

const version = "0.2.6-nightly.20261202";
const tag = "nightly-20261202";
const commit = "c".repeat(40);
const noSleep = () => {};
const dirs: string[] = [];
afterAll(() => dirs.forEach((dir) => rmSync(dir, { recursive: true, force: true })));

function staged(drop: string[] = [], extra: string[] = []) {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-nightly-rel-"));
  dirs.push(dir);
  for (const name of [...expectedUploadNames(version).filter((n) => !drop.includes(n)), ...extra]) writeFileSync(path.join(dir, name), "bytes");
  return dir;
}

type Asset = { id: number; name: string; size: number; state: string };
type Rel = { id: number; tag_name: string; draft: boolean; prerelease: boolean; assets: Asset[] };

/** An in-memory GitHub with the release endpoints the nightly lifecycle uses. */
function fakeGitHub(options: { uploadFailures?: number; uploadStatus?: number; preload?: Rel[]; tags?: string[] } = {}) {
  let nextId = 500;
  const releases: Rel[] = options.preload ?? [];
  const calls: string[] = [];
  const deletedTags: string[] = [];
  let failures = options.uploadFailures ?? 0;
  const view = (r: Rel) => ({ ...r, upload_url: `https://uploads.github.com/repos/${RELEASE_REPO}/releases/${r.id}/assets{?name,label}` });
  const ok = (body: unknown, status = 200) => ({ status, body: JSON.stringify(body) });
  const gh: Gh = (method, endpoint, opts = {}) => {
    calls.push(`${method} ${endpoint}`);
    let m: RegExpExecArray | null;
    if (method === "GET" && /git\/matching-refs\/tags\/nightly-\?per_page=100&page=1$/.test(endpoint)) return ok((options.tags ?? []).map((name) => ({ ref: `refs/tags/${name}` })));
    if (method === "GET" && /git\/matching-refs\//.test(endpoint)) return ok([]);
    if (method === "GET" && /releases\?per_page=100&page=1$/.test(endpoint)) return ok(releases.map(view));
    if (method === "GET" && /releases\?per_page=100&page=\d+$/.test(endpoint)) return ok([]);
    if (method === "GET" && (m = /releases\/(\d+)$/.exec(endpoint))) return ok(view(releases.find((r) => r.id === Number(m![1]))!));
    if (method === "POST" && /\/releases$/.test(endpoint)) {
      const body = JSON.parse(opts.input!);
      const r = { id: nextId++, tag_name: body.tag_name, draft: body.draft, prerelease: body.prerelease, assets: [] as Asset[] };
      releases.push(r);
      return ok(view(r), 201);
    }
    if (method === "POST" && (m = /releases\/(\d+)\/assets\?name=(.+)$/.exec(endpoint))) {
      if (options.uploadStatus) return { status: options.uploadStatus, body: "" };
      const r = releases.find((x) => x.id === Number(m![1]))!;
      const name = decodeURIComponent(m[2]);
      if (failures > 0) {
        failures -= 1;
        r.assets.push({ id: nextId++, name, size: 1, state: "starter" }); // a partial leftover
        return { status: 502, body: "" };
      }
      if (r.assets.some((a) => a.name === name)) return { status: 422, body: "" };
      r.assets.push({ id: nextId++, name, size: 5, state: "uploaded" });
      return ok({ name }, 201);
    }
    if (method === "PATCH" && (m = /releases\/(\d+)$/.exec(endpoint))) {
      const r = releases.find((x) => x.id === Number(m![1]))!;
      Object.assign(r, JSON.parse(opts.input!));
      return ok(view(r));
    }
    if (method === "DELETE" && (m = /releases\/assets\/(\d+)$/.exec(endpoint))) {
      for (const r of releases) r.assets = r.assets.filter((a) => a.id !== Number(m![1]));
      return { status: 204, body: "" };
    }
    if (method === "DELETE" && (m = /releases\/(\d+)$/.exec(endpoint))) {
      releases.splice(releases.findIndex((r) => r.id === Number(m![1])), 1);
      return { status: 204, body: "" };
    }
    if (method === "DELETE" && (m = /git\/refs\/tags\/(.+)$/.exec(endpoint))) {
      deletedTags.push(m[1]);
      if (options.tags) options.tags = options.tags.filter((name) => name !== m![1]);
      return { status: 204, body: "" };
    }
    throw new Error(`unmodelled call ${method} ${endpoint}`);
  };
  return { gh, releases, calls, deletedTags };
}

const gitAt = (sha: string) => () => ({ status: 0, stdout: `${sha}\trefs/tags/${tag}\n` });
const publish = (g: ReturnType<typeof fakeGitHub>, extra: object = {}) =>
  publishNightly({ tag, version, commit, dir: staged(), gh: g.gh, git: gitAt(commit), sleep: noSleep, ...extra });

describe("remote tag identity", () => {
  it("accepts a tag naming the built commit, lightweight or annotated", () => {
    expect(() => checkRemoteTag(tag, commit, gitAt(commit))).not.toThrow();
    const annotated = () => ({ status: 0, stdout: `${"d".repeat(40)}\trefs/tags/${tag}\n${commit}\trefs/tags/${tag}^{}\n` });
    expect(() => checkRemoteTag(tag, commit, annotated)).not.toThrow();
  });

  it("refuses a moved, missing or unverifiable tag", () => {
    expect(() => checkRemoteTag(tag, commit, gitAt("e".repeat(40)))).toThrow(/not the built commit/);
    expect(() => checkRemoteTag(tag, commit, () => ({ status: 2, stdout: "" }))).toThrow(/could not be verified/);
    expect(() => checkRemoteTag(tag, commit, () => ({ status: 0, stdout: "" }))).toThrow(/does not exist/);
  });
});

describe("publishNightly", () => {
  it("uploads installers and signatures to a draft prerelease and publishes it as a prerelease, never latest", () => {
    const g = fakeGitHub();
    const result = publish(g);
    expect(result.assets).toEqual(expectedUploadNames(version));
    const release = g.releases[0];
    expect(release).toMatchObject({ tag_name: tag, draft: false, prerelease: true });
    expect(release.assets.map((a) => a.name).sort()).toEqual(expectedUploadNames(version));
    const create = g.calls.find((c) => c.startsWith("POST") && c.endsWith("/releases"));
    expect(create).toBeDefined();
    // Published only after every upload, so a draft is all the updater ever sees of a partial one.
    const lastUpload = g.calls.map((c, i) => [c, i] as const).filter(([c]) => c.includes("/assets?name=")).pop()![1];
    const patch = g.calls.findIndex((c) => c.startsWith("PATCH"));
    expect(patch).toBeGreaterThan(lastUpload);
  });

  it("refuses a staged set that is not exact: a missing signature or a stray file", () => {
    const g = fakeGitHub();
    expect(() => publish(g, { dir: staged([`Waylode_${version}_x64-setup.exe.sig`]) })).toThrow(/staged set is not exact/);
    expect(() => publish(g, { dir: staged([], ["stray.txt"]) })).toThrow(/staged set is not exact/);
    expect(g.releases).toEqual([]);
  });

  it("refuses a moved tag before it creates anything", () => {
    const g = fakeGitHub();
    expect(() => publish(g, { git: gitAt("e".repeat(40)) })).toThrow(/not the built commit/);
    expect(g.calls).toEqual([]);
  });

  it("refuses an already published nightly, a stable version, and a tag that is not the version's", () => {
    const published = fakeGitHub({ preload: [{ id: 1, tag_name: tag, draft: false, prerelease: true, assets: [] }] });
    expect(() => publish(published)).toThrow(/already published/);
    const g = fakeGitHub();
    expect(() => publish(g, { version: "0.2.6" })).toThrow(/not a nightly version/);
    expect(() => publish(g, { tag: "nightly-20261203" })).toThrow(/not the tag of/);
    expect(() => publish(g, { commit: "abc" })).toThrow(/full SHA/);
  });

  it("resumes a draft from nothing: leftover assets are deleted first", () => {
    const g = fakeGitHub({ preload: [{ id: 7, tag_name: tag, draft: true, prerelease: true, assets: [{ id: 70, name: `Waylode_${version}_x64-setup.exe`, size: 1, state: "starter" }] }] });
    publish(g);
    expect(g.releases[0]).toMatchObject({ id: 7, draft: false });
    expect(g.releases[0].assets.every((a) => a.state === "uploaded")).toBe(true);
  });

  it("retries a transient upload failure after removing the partial asset, and gives up after the bound", () => {
    const flaky = fakeGitHub({ uploadFailures: 2 });
    publish(flaky);
    expect(flaky.releases[0].draft).toBe(false);
    expect(flaky.releases[0].assets).toHaveLength(expectedUploadNames(version).length);
    const down = fakeGitHub({ uploadStatus: 503 });
    expect(() => publish(down)).toThrow(/upload of .* failed \(HTTP 503, attempt 3\)/);
    expect(down.releases[0].draft).toBe(true); // left a draft, never published
    const forbidden = fakeGitHub({ uploadStatus: 403 });
    expect(() => publish(forbidden)).toThrow(/attempt 1\)/);
  });
});

describe("pruneNightlies", () => {
  const rel = (day: string, over: Partial<Rel> = {}): Rel => ({ id: Number(day), tag_name: `nightly-${day}`, draft: false, prerelease: true, assets: [], ...over });

  it("keeps the newest N nightly releases and deletes older ones with their tags", () => {
    const preload = ["20261125", "20261126", "20261127", "20261128", "20261129", "20261130", "20261201", "20261202"].map((d) => rel(d));
    const g = fakeGitHub({ preload });
    const result = pruneNightlies({ keep: 7, gh: g.gh, sleep: noSleep });
    expect(result.deleted).toEqual(["nightly-20261125"]);
    expect(result.kept).toHaveLength(7);
    expect(g.deletedTags).toEqual(["nightly-20261125"]);
  });

  it("never touches stable, beta, the rolling release, a non-prerelease or a malformed nightly tag", () => {
    const keepers: Rel[] = [
      { id: 1, tag_name: "v0.2.5", draft: false, prerelease: false, assets: [] },
      { id: 2, tag_name: "v0.2.6-beta.1", draft: false, prerelease: true, assets: [] },
      { id: 3, tag_name: "update-channels", draft: false, prerelease: true, assets: [] },
      { id: 4, tag_name: "nightly-20260101", draft: false, prerelease: false, assets: [] },
      { id: 5, tag_name: "nightly-latest", draft: false, prerelease: true, assets: [] },
    ];
    const g = fakeGitHub({ preload: [...keepers, rel("20261201"), rel("20261202")] });
    const result = pruneNightlies({ keep: 1, gh: g.gh, sleep: noSleep });
    expect(result.deleted).toEqual(["nightly-20261201"]);
    expect(g.releases.map((r) => r.tag_name).sort()).toEqual(["nightly-20260101", "nightly-20261202", "nightly-latest", "update-channels", "v0.2.5", "v0.2.6-beta.1"]);
  });

  it("removes an old incomplete draft as an orphan, and refuses a non-positive keep", () => {
    const g = fakeGitHub({ preload: [rel("20261201", { draft: true }), rel("20261202")] });
    const result = pruneNightlies({ keep: 1, gh: g.gh, sleep: noSleep });
    expect(result.deleted).toEqual([]);
    expect(result.orphans).toEqual(["nightly-20261201"]);
    expect(g.releases.map((r) => r.tag_name)).toEqual(["nightly-20261202"]);
    expect(() => pruneNightlies({ keep: 0, gh: g.gh })).toThrow(/positive integer/);
  });

  it("deletes orphan nightly tags with no release that are older than the newest published one, and only those", () => {
    const g = fakeGitHub({
      preload: [rel("20261202")],
      tags: ["nightly-20261130", "nightly-20261202", "nightly-20261203", "nightly-latest"],
    });
    const result = pruneNightlies({ keep: 7, gh: g.gh, sleep: noSleep });
    // 20261203 is newer than the newest published nightly: it may be a run in flight.
    expect(result.orphans).toEqual(["nightly-20261130"]);
    expect(g.deletedTags).toEqual(["nightly-20261130"]);
  });

  it("deletes no orphan when no nightly was ever published", () => {
    const g = fakeGitHub({ preload: [], tags: ["nightly-20261130"] });
    expect(pruneNightlies({ keep: 7, gh: g.gh, sleep: noSleep }).orphans).toEqual([]);
    expect(g.deletedTags).toEqual([]);
  });
});

describe("cleanupNightly", () => {
  it("deletes this run's draft and tag", () => {
    const g = fakeGitHub({ preload: [{ id: 9, tag_name: tag, draft: true, prerelease: true, assets: [] }, { id: 8, tag_name: "nightly-20261201", draft: true, prerelease: true, assets: [] }] });
    const result = cleanupNightly({ tag, gh: g.gh, sleep: noSleep });
    expect(result).toMatchObject({ published: false, deletedDrafts: [9], deletedTag: true });
    expect(g.deletedTags).toEqual([tag]);
    expect(g.releases.map((r) => r.tag_name)).toEqual(["nightly-20261201"]);
  });

  it("deletes the bare tag when the run failed before a draft existed", () => {
    const g = fakeGitHub({ preload: [] });
    expect(cleanupNightly({ tag, gh: g.gh, sleep: noSleep })).toMatchObject({ deletedDrafts: [], deletedTag: true });
    expect(g.deletedTags).toEqual([tag]);
  });

  it("never pulls a nightly that already published", () => {
    const g = fakeGitHub({ preload: [{ id: 9, tag_name: tag, draft: false, prerelease: true, assets: [] }] });
    expect(cleanupNightly({ tag, gh: g.gh, sleep: noSleep })).toMatchObject({ published: true, deletedTag: false });
    expect(g.deletedTags).toEqual([]);
    expect(g.releases).toHaveLength(1);
  });

  it.each(["v0.2.5", "nightly-latest", "nightly-2026120", "update-channels", "nightly-20261340"])("refuses %s, not an exact nightly tag", (bad) => {
    const g = fakeGitHub({ preload: [] });
    expect(() => cleanupNightly({ tag: bad, gh: g.gh, sleep: noSleep })).toThrow(/not a nightly tag/);
    expect(g.calls).toEqual([]);
  });

  it("cleans up tags in sourceRepo as well as drafts in repo when split", () => {
    const releaseRepo = fakeGitHub({ preload: [{ id: 9, tag_name: tag, draft: true, prerelease: true, assets: [] }] });
    const sourceRepo = fakeGitHub({ tags: [tag] });
    const result = cleanupNightly({
      tag,
      repo: RELEASE_REPO,
      sourceRepo: "bharathvbcr/GitPulse",
      gh: releaseRepo.gh,
      sourceGh: sourceRepo.gh,
      sleep: noSleep,
    });
    expect(result).toMatchObject({ published: false, deletedDrafts: [9], deletedTag: true });
    expect(releaseRepo.deletedTags).toEqual([tag]);
    expect(sourceRepo.deletedTags).toEqual([tag]);
  });
});

describe("arguments", () => {
  it("parses publish and prune, defaulting to seven kept", () => {
    expect(parseArgs(["prune"])).toEqual({ command: "prune", keep: DEFAULT_KEEP });
    expect(parseArgs(["prune", "--keep", "3"])).toEqual({ command: "prune", keep: 3 });
    expect(parseArgs(["publish", "--tag", tag, "--version", version, "--commit", commit, "--dir", "d"])).toMatchObject({ command: "publish", tag, version });
    expect(() => parseArgs(["publish", "--tag", tag])).toThrow(/--version is required/);
    expect(() => parseArgs(["prune", "--tag", tag])).toThrow(/unknown argument/);
    expect(() => parseArgs([])).toThrow(/usage/);
    expect(parseArgs(["cleanup", "--tag", tag])).toEqual({ command: "cleanup", tag });
    expect(() => parseArgs(["cleanup"])).toThrow(/--tag is required/);
  });
});
