// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { expectedSignatureNames, signedInstallerNames } from "./check-release-assets.mjs";
import {
  ACTIONS, ROLLING_TAG, WITHDRAWN_ASSET, ReleaseRejected, buildManifest, downloadUrl, parseArgs, parseHaltReason, parseRolloutPercent, platformAssets,
  publishChannelManifests, validateManifest,
} from "./publish-channel-manifests.mjs";
import { addSignedRelease, fakeGitHub, makeKey, minisign, type ReleaseSpec, type TestKey } from "./release-fakes";

const noSleep = () => {};
const key = makeKey();

function setup(options: Parameters<typeof fakeGitHub>[0] = {}) {
  return fakeGitHub(options);
}

type G = ReturnType<typeof fakeGitHub>;
const run = (g: G, options: Record<string, unknown> = {}, k: TestKey = key) =>
  publishChannelManifests({ gh: g.gh, sleep: noSleep, pubkey: k.pubkey, ...options } as Parameters<typeof publishChannelManifests>[0]);
const add = (g: G, spec: ReleaseSpec, k: TestKey = key) => addSignedRelease(g, k, spec);
const publish = (g: G, tag: string, extra: Record<string, unknown> = {}) => run(g, { action: "publish", tag, ...extra });
const NIGHT = "0.2.7-nightly.20261202";

describe("the body of an upload", () => {
  type Upload = { input?: string; file?: string; bytes?: string; mode?: number; directoryMode?: number };

  /** Publishes while noting how each upload handed over its body, at the time of the call. */
  function publishWatched(respond?: () => { status: number; body: string }) {
    const g = setup();
    add(g, { version: "0.2.6" });
    const uploads: Upload[] = [];
    const gh: typeof g.gh = (method, endpoint, opts = {}) => {
      if (!endpoint.startsWith("https://uploads.github.com/")) return g.gh(method, endpoint, opts);
      const file = opts.inputFile;
      uploads.push({
        input: opts.input, file,
        ...(file === undefined ? {} : { bytes: readFileSync(file, "utf8"), mode: statSync(file).mode & 0o777, directoryMode: statSync(path.dirname(file)).mode & 0o777 }),
      });
      return respond ? respond() : g.gh(method, endpoint, opts);
    };
    const go = () => publishChannelManifests({ gh, sleep: noSleep, pubkey: key.pubkey, action: "publish", tag: "v0.2.6" });
    return { g, uploads, go };
  }

  const gone = (uploads: Upload[]) => {
    for (const { file } of uploads) {
      expect(existsSync(file!)).toBe(false);
      expect(existsSync(path.dirname(file!))).toBe(false);
    }
  };

  it("is a private file, never stdin, and is removed afterwards", () => {
    const { g, uploads, go } = publishWatched();
    go();
    expect(uploads.length).toBeGreaterThan(0);
    for (const upload of uploads) {
      expect(upload.input).toBeUndefined();
      expect(upload.file).toEqual(expect.any(String));
      if (process.platform !== "win32") expect([upload.mode, upload.directoryMode]).toEqual([0o600, 0o700]);
    }
    expect(uploads.map((upload) => JSON.parse(upload.bytes!).version)).toContain("0.2.6");
    expect(g.channelVersion("stable")).toBe("0.2.6");
    gone(uploads);
  });

  it("is removed when every attempt fails", () => {
    const { uploads, go } = publishWatched(() => ({ status: 500, body: "" }));
    expect(go).toThrow(/upload /);
    expect(uploads.length).toBeGreaterThan(1);
    expect(uploads.every((upload) => upload.file !== undefined)).toBe(true);
    gone(uploads);
  });
});

describe("platform keys", () => {
  it("are installer-suffixed only, name every signed installer including ARM and Linux headless suites on non-nightly, with the MSI keys on stable releases alone", () => {
    expect(Object.keys(platformAssets("0.2.6")).sort()).toEqual([
      "darwin-aarch64-app", "linux-aarch64-appimage", "linux-aarch64-headless-suite",
      "linux-x86_64-appimage", "linux-x86_64-headless-suite",
      "windows-aarch64-msi", "windows-aarch64-nsis", "windows-x86_64-msi", "windows-x86_64-nsis",
    ]);
    expect(Object.keys(platformAssets("0.2.6-beta.1")).sort()).toEqual([
      "darwin-aarch64-app", "linux-aarch64-appimage", "linux-aarch64-headless-suite",
      "linux-x86_64-appimage", "linux-x86_64-headless-suite",
      "windows-aarch64-nsis", "windows-x86_64-nsis",
    ]);
    expect(Object.keys(platformAssets(NIGHT)).sort()).toEqual([
      "darwin-aarch64-app", "linux-aarch64-appimage", "linux-x86_64-appimage", "windows-aarch64-nsis", "windows-x86_64-nsis",
    ]);
  });

  it("leave no signed payload without a platform key, and no key without a signature", () => {
    for (const v of ["0.2.6", "0.2.6-beta.1", NIGHT]) {
      expect([...new Set(Object.values(platformAssets(v)))].sort()).toEqual(signedInstallerNames(v));
      const signed = new Set(expectedSignatureNames(v));
      for (const asset of Object.values(platformAssets(v))) expect(signed.has(`${asset}.sig`), asset).toBe(true);
    }
  });
});

describe("the manifest", () => {
  const signatures = (v: string) => Object.fromEntries(Object.values(platformAssets(v)).map((a) => [a, "A".repeat(60)]));
  const build = (over: Record<string, unknown> = {}) => buildManifest({
    version: "0.2.6", signatures: signatures("0.2.6"), pubDate: "2026-12-01T00:00:00Z", notes: "Notes", channel: "stable", metaText: "{}\n", metaSig: "B".repeat(60), ...over,
  });

  it("keeps every extension under ONE waylode key and never emits a top-level name, url or signature of its own", () => {
    const manifest = build();
    expect(Object.keys(manifest).sort()).toEqual(["notes", "platforms", "pub_date", "version", "waylode"]);
    const walk = (value: unknown, where: string): void => {
      if (value && typeof value === "object") {
        for (const [k, v] of Object.entries(value)) {
          expect(["name", "url", "signature"], `${where}.${k}`).not.toContain(k);
          walk(v, `${where}.${k}`);
        }
      }
    };
    walk(manifest.waylode, "waylode");
    expect(Object.keys(manifest.waylode).sort()).toEqual(["channel", "halt_reason", "halted", "meta", "meta_sig", "notes_url", "rollout", "schema"]);
    expect(manifest.waylode).toMatchObject({ schema: 1, channel: "stable", halted: false, halt_reason: "", rollout: { percent: 100 }, notes_url: "https://github.com/bharathvbcr/WayLode/releases/tag/v0.2.6" });
    expect(Buffer.from(manifest.waylode.meta, "base64").toString()).toBe("{}\n");
  });

  it("still deserializes under the plugin's RemoteRelease shape (the fields tauri-plugin-updater 2.x parses)", () => {
    // RemoteRelease: version (semver), notes?, pub_date? (RFC 3339), and a platforms map of { url, signature }.
    // Unknown fields (waylode) are ignored; there is no bare url/signature at the top level.
    const parsed = JSON.parse(JSON.stringify(build())) as Record<string, unknown>;
    expect(parsed.version).toMatch(/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/);
    expect(typeof parsed.notes).toBe("string");
    expect(Number.isNaN(Date.parse(parsed.pub_date as string))).toBe(false);
    for (const [target, entry] of Object.entries(parsed.platforms as Record<string, { url: unknown; signature: unknown }>)) {
      expect(target).toMatch(/^(darwin|windows|linux)-(x86_64|aarch64)(-[a-z-]+)?$/);
      expect(new URL(entry.url as string).protocol).toBe("https:");
      expect(typeof entry.signature).toBe("string");
    }
    expect(parsed).not.toHaveProperty("url");
    expect(parsed).not.toHaveProperty("signature");
    expect(() => validateManifest(parsed)).not.toThrow();
  });

  it("bounds the rollout percent, the halt reason and the notes", () => {
    for (const bad of [-1, 101, 1.5, "abc", "", "1e2", "0x10", NaN, undefined, null]) expect(() => parseRolloutPercent(bad), String(bad)).toThrow(/integer from 0 to 100/);
    for (const good of [0, 1, 10, 25, 50, 100, "100", " 7 "]) expect(() => parseRolloutPercent(good), String(good)).not.toThrow();
    expect(() => build({ state: { halted: false, haltReason: "", percent: 101 } })).toThrow(/0 to 100/);
    expect(() => parseHaltReason("")).toThrow(/required/);
    expect(() => parseHaltReason("a\nb")).toThrow(/required/);
    expect(() => parseHaltReason("x".repeat(201))).toThrow(/required/);
    expect(parseHaltReason("  crash on launch  ")).toBe("crash on launch");
    expect(() => build({ notes: "é".repeat(4097) })).toThrow(/notes must be/);
    expect(() => build({ notes: "" })).toThrow(/notes must be/);
  });

  it("refuses an incomplete or foreign manifest", () => {
    const sigs = signatures("0.2.6");
    delete sigs["Waylode_0.2.6_x64-setup.exe"];
    expect(() => build({ signatures: sigs })).toThrow(/no signature for Waylode_0.2.6_x64-setup.exe/);
    expect(() => build({ pubDate: "yesterday" })).toThrow(/RFC 3339/);
    expect(() => build({ channel: "weekly" })).toThrow(/unknown channel/);
    expect(downloadUrl("0.2.6", "a.exe")).toBe("https://github.com/bharathvbcr/WayLode/releases/download/v0.2.6/a.exe");
    const doc = JSON.parse(JSON.stringify(build()));
    doc.platforms["darwin-aarch64-app"].url = "https://evil.example/a.tar.gz";
    expect(() => validateManifest(doc)).toThrow(/not a download of/);
    const noBlock = JSON.parse(JSON.stringify(build()));
    delete noBlock.waylode;
    expect(() => validateManifest(noBlock)).toThrow(/no waylode block/);
    const badPercent = JSON.parse(JSON.stringify(build()));
    badPercent.waylode.rollout.percent = 200;
    expect(() => validateManifest(badPercent)).toThrow(/percent/);
    const nonLinuxSuite = JSON.parse(JSON.stringify(build()));
    nonLinuxSuite.platforms["darwin-aarch64-headless-suite"] = nonLinuxSuite.platforms["linux-aarch64-headless-suite"];
    expect(() => validateManifest(nonLinuxSuite)).toThrow(/not an installer-suffixed key/);
    const nightlyWithSuite = JSON.parse(JSON.stringify(build({ version: NIGHT, signatures: signatures(NIGHT), channel: "nightly" })));
    nightlyWithSuite.platforms["linux-x86_64-headless-suite"] = {
      url: downloadUrl(NIGHT, `waylode-suite-${NIGHT}-x86_64-unknown-linux-musl.tar.gz`),
      signature: "A".repeat(60),
    };
    expect(() => validateManifest(nightlyWithSuite)).toThrow(/not allowed on nightly releases/);
  });
});

describe("publish", () => {
  it("writes the channels a stable release is eligible for, with the signed meta and a default rollout of 100", () => {
    const g = setup();
    add(g, { version: "0.2.6", minSupported: "0.2.0", critical: true });
    const result = publish(g, "v0.2.6");
    expect(result.plan.map((p) => [p.channel, p.write])).toEqual([["stable", true], ["beta", true], ["labs", true], ["nightly", true]]);
    for (const channel of ["stable", "beta", "labs", "nightly"]) {
      const file = g.channelFile(channel);
      expect(file.version).toBe("0.2.6");
      expect(file.waylode).toMatchObject({ channel, halted: false, rollout: { percent: 100 } });
      const meta = JSON.parse(Buffer.from(file.waylode.meta, "base64").toString());
      expect(meta).toMatchObject({ schema: 1, version: "0.2.6", channels: ["stable", "beta", "labs", "nightly"], min_supported: "0.2.0", critical: true });
    }
    expect(g.asset("stable.json.next")).toBeUndefined();
  });

  it("starts a stable release at the Waylode-Rollout annotation, and never a beta or nightly", () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    add(g, { version: "0.2.7-beta.1" });
    publish(g, "v0.2.6", { readAnnotation: () => ({ rollout: 10 }) });
    expect(g.channelFile("stable").waylode.rollout.percent).toBe(10);
    publish(g, "v0.2.7-beta.1", { readAnnotation: () => ({ rollout: 10 }) });
    expect(g.channelFile("beta").waylode.rollout.percent).toBe(100);
  });

  it("writes only the channels a beta and a nightly reach, deriving a nightly's version from its signed meta", () => {
    const g = setup();
    add(g, { version: "0.2.7-beta.1" });
    publish(g, "v0.2.7-beta.1");
    expect(g.channelVersion("stable")).toBeNull();
    expect(g.channelVersion("beta")).toBe("0.2.7-beta.1");
    add(g, { version: "0.2.7-nightly.20261203" });
    publish(g, "nightly-20261203");
    // SemVer: beta.1 < nightly.20261203, so a nightly user moves onto the nightly; a beta user stays.
    expect(g.channelVersion("nightly")).toBe("0.2.7-nightly.20261203");
    expect(g.channelVersion("beta")).toBe("0.2.7-beta.1");
  });

  it("is idempotent: a rerun writes nothing", () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    publish(g, "v0.2.6");
    const writes = g.calls.filter((c) => c.startsWith("POST https://uploads")).length;
    const again = publish(g, "v0.2.6");
    expect(again.plan.every((p) => !p.write)).toBe(true);
    expect(g.calls.filter((c) => c.startsWith("POST https://uploads")).length).toBe(writes);
  });

  it("refuses a draft, a withdrawn tag, a bad tag, an unset pubkey and a foreign repository, writing nothing", () => {
    const g = setup();
    add(g, { version: "0.2.6", draft: true });
    expect(() => publish(g, "v0.2.6")).toThrow(/publish it first|HTTP 404|still failing/);
    expect(() => publish(g, "v9.9.9-nightly.1")).toThrow(/not a release tag/);
    expect(() => publish(g, "main")).toThrow(/not a release tag/);
    expect(() => run(g, { action: "publish", tag: "v0.2.6", pubkey: "" })).toThrow(/updater public key missing from tauri.conf.json/);
    expect(() => publish(g, "v0.2.6", { repo: "someone/else" })).toThrow(/may only point at/);
    expect(() => publish(g, "v0.2.6", { action: "explode" })).toThrow(/unknown action/);
    expect(g.releases.has(ROLLING_TAG)).toBe(false);
  });

  it("retries a 404 on the just-published release (bounded) before failing", () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    let lag = 2;
    g.state.hook = (method, endpoint) => {
      if (method === "GET" && endpoint.endsWith("releases/tags/v0.2.6") && lag > 0) {
        lag -= 1;
        g.releases.get("v0.2.6")!.draft = true; // invisible to releases/tags
        setTimeout(() => {}, 0);
      } else if (g.releases.get("v0.2.6")) g.releases.get("v0.2.6")!.draft = false;
    };
    expect(() => publish(g, "v0.2.6")).not.toThrow();
    const never = setup();
    add(never, { version: "0.2.6", draft: true });
    expect(() => publish(never, "v0.2.6")).toThrow(/HTTP 404|still failing after 3 attempts/);
    expect(never.calls.filter((c) => c.endsWith("releases/tags/v0.2.6"))).toHaveLength(3);
  });
});

describe("a bogus signature is refused before any write", () => {
  const expectRefused = (g: G, tag: string, message: RegExp) => {
    expect(() => publish(g, tag)).toThrow(message);
    expect(() => publish(g, tag)).toThrow(ReleaseRejected);
    expect(g.releases.has(ROLLING_TAG)).toBe(false);
    expect(g.calls.some((c) => c.startsWith("POST") || c.startsWith("DELETE") || c.startsWith("PATCH"))).toBe(false);
  };

  it("when the release carries another release's .sig files (the sticky three-channel poisoning)", () => {
    const g = setup();
    add(g, { version: "0.2.5" });
    const stolen = g.releases.get("v0.2.5")!.assets.filter((a) => a.name.endsWith(".sig"));
    const bytes = new Map(stolen.map((a) => [a.name.replace("0.2.5", "0.2.6"), a.bytes]));
    g.releases.delete("v0.2.5");
    add(g, { version: "0.2.6", mutate: (assets) => { for (const [name, content] of bytes) assets.set(name, content); } });
    expectRefused(g, "v0.2.6", /does not carry version:0.2.6|does not name file/);
  });

  it("when a signature names another file of the same release", () => {
    const g = setup();
    add(g, { version: "0.2.6", mutate: (assets) => {
      assets.set("Waylode_0.2.6_x64-setup.exe.sig", assets.get("Waylode_0.2.6_arm64-setup.exe.sig")!);
    } });
    expectRefused(g, "v0.2.6", /does not name file:Waylode_0.2.6_x64-setup.exe/);
  });

  it("when the signing key is not the app's key", () => {
    const g = setup();
    add(g, { version: "0.2.6" }, makeKey());
    expectRefused(g, "v0.2.6", /different key than the updater public key/);
  });

  it("when a field of the signed meta is tampered after signing", () => {
    const g = setup();
    add(g, { version: "0.2.6", mutate: (assets) => assets.set("Waylode_0.2.6_update-meta.json", assets.get("Waylode_0.2.6_update-meta.json")!.replace('"critical": false', '"critical": true')) });
    expectRefused(g, "v0.2.6", /does not verify/);
  });

  it("when the notes no longer match the signed hash, or the meta names other channels or files", () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    g.releases.get("v0.2.6")!.body = "Edited after signing";
    expectRefused(g, "v0.2.6", /do not match the signed notes_sha256/);
    const h = setup();
    add(h, { version: "0.2.6", mutate: (assets) => {
      const name = "Waylode_0.2.6_update-meta.json";
      const text = assets.get(name)!.replace('"nightly"\n  ],', '"nightly",\n    "weekly"\n  ],');
      assets.set(name, text);
      assets.set(`${name}.sig`, minisign(key, name, "0.2.6", { data: Buffer.from(text) }));
    } });
    expectRefused(h, "v0.2.6", /channels/);
  });

  it("when an installer or its signature is missing, or the pinned digest disagrees", () => {
    const g = setup();
    add(g, { version: "0.2.6", mutate: (assets) => assets.delete("Waylode_0.2.6_x64-setup.exe.sig") });
    expectRefused(g, "v0.2.6", /no uploaded Waylode_0.2.6_x64-setup.exe.sig/);
    const h = setup();
    add(h, { version: "0.2.6" });
    h.state.hook = () => {};
    const installer = h.releases.get("v0.2.6")!.assets.find((a) => a.name === "Waylode_0.2.6_x64-setup.exe")! as { name: string; digest?: string };
    installer.digest = `sha256:${"0".repeat(64)}`;
    const origGh = h.gh;
    const withDigest: typeof h.gh = (method, endpoint, opts) => {
      const res = origGh(method, endpoint, opts);
      if (method === "GET" && /assets\?per_page/.test(endpoint)) {
        return { status: res.status, body: JSON.stringify(JSON.parse(res.body).map((a: { name: string }) => (a.name === installer.name ? { ...a, digest: installer.digest } : a))) };
      }
      return res;
    };
    expect(() => publishChannelManifests({ gh: withDigest, sleep: noSleep, pubkey: key.pubkey, action: "publish", tag: "v0.2.6" })).toThrow(/pins sha256/);
  });

  it("but a bogus release at the head of a channel is skipped, not served, when another valid one exists", () => {
    const g = setup();
    add(g, { version: "0.2.5" });
    add(g, { version: "0.2.6" }, makeKey());
    const result = publish(g, "v0.2.5");
    expect(g.channelVersion("stable")).toBe("0.2.5");
    expect(result.skipped.map((s) => s.tag)).toEqual(["v0.2.6"]);
  });
});

describe("no rollback", () => {
  it("never writes an older release over a newer one, from any dispatch", () => {
    const g = setup();
    add(g, { version: "0.2.5" });
    add(g, { version: "0.2.6" });
    publish(g, "v0.2.6");
    const result = publish(g, "v0.2.5");
    expect(result.plan.every((p) => !p.write)).toBe(true);
    for (const channel of ["stable", "beta", "nightly"]) expect(g.channelVersion(channel)).toBe("0.2.6");
  });

  it("heals to the newest release when only nightly.json.next is left and an OLDER tag is re-dispatched", () => {
    const g = setup();
    add(g, { version: NIGHT });
    add(g, { version: "0.2.7-nightly.20261203" });
    publish(g, "nightly-20261203");
    // A later write of the channel died between "delete the old file" and "rename the staged one".
    g.releases.get(ROLLING_TAG)!.assets.find((a) => a.name === "nightly.json")!.name = "nightly.json.next";
    expect(g.asset("nightly.json")).toBeUndefined();
    publish(g, "nightly-20261202");
    // The channel is recomputed from the published releases, never from the dispatched tag.
    expect(g.channelVersion("nightly")).toBe("0.2.7-nightly.20261203");
    expect(g.asset("nightly.json.next")).toBeUndefined();
  });

  it("holds the floor, .next included, when the newest release can no longer be served: an older one is refused", () => {
    const g = setup();
    add(g, { version: NIGHT });
    add(g, { version: "0.2.7-nightly.20261203" });
    publish(g, "nightly-20261203");
    g.releases.get(ROLLING_TAG)!.assets.find((a) => a.name === "nightly.json")!.name = "nightly.json.next";
    g.releases.get("nightly-20261203")!.draft = true; // unpublished behind our back
    expect(() => publish(g, "nightly-20261202")).toThrow(/only withdraw may lower a channel/);
    expect(g.asset("nightly.json")).toBeUndefined();
    // With the old file intact the same refusal holds.
    const h = setup();
    add(h, { version: NIGHT });
    add(h, { version: "0.2.7-nightly.20261203" });
    publish(h, "nightly-20261203");
    h.releases.get("nightly-20261203")!.draft = true;
    expect(() => publish(h, "nightly-20261202")).toThrow(/only withdraw may lower a channel/);
    expect(h.channelVersion("nightly")).toBe("0.2.7-nightly.20261203");
  });

  it("heals an interrupted write on a rerun of the same publish", () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    let renames = 0;
    g.state.hook = (method, endpoint) => {
      if (method === "PATCH" && /assets\/\d+$/.test(endpoint) && ++renames === 2) throw new Error("runner lost");
    };
    expect(() => publish(g, "v0.2.6")).toThrow(/runner lost/);
    expect(g.asset("beta.json")).toBeUndefined();
    expect(g.asset("beta.json.next")).toBeDefined();
    g.state.hook = undefined;
    publish(g, "v0.2.6");
    for (const channel of ["stable", "beta", "labs", "nightly"]) expect(g.channelVersion(channel)).toBe("0.2.6");
    expect(g.releases.get(ROLLING_TAG)!.assets.some((a) => a.name.endsWith(".next"))).toBe(false);
  });

  it("heals a missing channel file to the newest release even when an OLDER tag is the one dispatched", () => {
    const g = setup();
    add(g, { version: "0.2.5" });
    add(g, { version: "0.2.6" });
    publish(g, "v0.2.5");
    publish(g, "v0.2.6");
    const rolling = g.releases.get(ROLLING_TAG)!;
    rolling.assets.find((a) => a.name === "stable.json")!.name = "stable.json.next";
    publish(g, "v0.2.5");
    expect(g.channelVersion("stable")).toBe("0.2.6");
    expect(rolling.assets.some((a) => a.name.endsWith(".next"))).toBe(false);
  });
});

describe("halt, resume and set-rollout", () => {
  const setupStable = () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    publish(g, "v0.2.6");
    return g;
  };

  it("halts at the SAME version and keeps platforms and meta byte for byte; resume round-trips to the original bytes", () => {
    const g = setupStable();
    const before = g.asset("stable.json")!.bytes;
    const beta = g.asset("beta.json")!.bytes;
    run(g, { action: "halt", channel: "stable", reason: "crash on launch" });
    const halted = g.channelFile("stable");
    const original = JSON.parse(before);
    expect(halted.waylode).toMatchObject({ halted: true, halt_reason: "crash on launch" });
    expect(halted.version).toBe("0.2.6");
    expect(JSON.stringify(halted.platforms)).toBe(JSON.stringify(original.platforms));
    expect(halted.waylode.meta).toBe(original.waylode.meta);
    expect(halted.waylode.meta_sig).toBe(original.waylode.meta_sig);
    expect(g.asset("beta.json")!.bytes).toBe(beta); // only the named channel changes
    run(g, { action: "resume", channel: "stable" });
    expect(g.asset("stable.json")!.bytes).toBe(before);
  });

  it("stages a rollout 10, 25, 50, 100 and refuses an out-of-range percent before touching anything", () => {
    const g = setupStable();
    for (const percent of [10, 25, 50, 100]) {
      run(g, { action: "set-rollout", channel: "stable", rolloutPercent: percent });
      expect(g.channelFile("stable").waylode.rollout.percent).toBe(percent);
    }
    const bytes = g.asset("stable.json")!.bytes;
    for (const bad of [101, -1, 1.5, "abc"]) expect(() => run(g, { action: "set-rollout", channel: "stable", rolloutPercent: bad })).toThrow(/0 to 100/);
    expect(g.asset("stable.json")!.bytes).toBe(bytes);
  });

  it("is a no-op when the state is already that, requires a reason to halt, and needs an existing channel file", () => {
    const g = setupStable();
    run(g, { action: "halt", channel: "stable", reason: "bad" });
    const writes = g.calls.filter((c) => c.startsWith("POST https://uploads")).length;
    expect(run(g, { action: "halt", channel: "stable", reason: "bad" }).plan[0].write).toBe(false);
    expect(g.calls.filter((c) => c.startsWith("POST https://uploads")).length).toBe(writes);
    expect(() => run(g, { action: "halt", channel: "stable" })).toThrow(/halt reason is required/);
    expect(() => run(g, { action: "halt", channel: "weekly", reason: "x" })).toThrow(/--channel must be/);
    const empty = setup();
    add(empty, { version: "0.2.6" });
    expect(() => run(empty, { action: "halt", channel: "stable", reason: "x" })).toThrow(/no update-channels release yet/);
  });

  it("finishes an interrupted halt: a rerun is done only when both of the channel's files are halted", () => {
    const g = setupStable();
    let renames = 0;
    g.state.hook = (method, endpoint) => {
      if (method === "PATCH" && /assets\/\d+$/.test(endpoint) && ++renames === 1) {
        g.state.hook = (m) => { if (m === "POST") throw new Error("runner lost"); };
      }
    };
    expect(() => run(g, { action: "halt", channel: "stable", reason: "bad" })).toThrow(/runner lost/);
    g.state.hook = undefined;
    expect(g.channelFile("stable").waylode.halted).toBe(true);
    expect(g.channelFile("oss-stable").waylode.halted).toBe(false);
    expect(run(g, { action: "halt", channel: "stable", reason: "bad" }).plan[0].write).toBe(true);
    expect(g.channelFile("oss-stable").waylode).toMatchObject({ channel: "oss-stable", halted: true, halt_reason: "bad" });
    expect(run(g, { action: "halt", channel: "stable", reason: "bad" }).plan[0].write).toBe(false);
  });

  it("halts the file that is left when a write lost the other, each at the version it holds", () => {
    const g = setupStable();
    const rolling = g.releases.get(ROLLING_TAG)!;
    const stable = g.asset("stable.json")!;
    rolling.assets = rolling.assets.filter((a) => a !== stable);
    run(g, { action: "halt", channel: "stable", reason: "bad" });
    expect(g.channelFile("oss-stable").waylode.halted).toBe(true);
    expect(g.asset("stable.json")).toBeUndefined();
    expect(() => run(g, { action: "resume", channel: "stable" })).toThrow(/stable.json does not exist/);

    const h = setupStable();
    const older = h.asset("oss-stable.json")!.bytes;
    add(h, { version: "0.2.7" });
    publish(h, "v0.2.7");
    h.asset("oss-stable.json")!.bytes = older; // the canonical write of 0.2.7 was lost
    run(h, { action: "halt", channel: "stable", reason: "bad" });
    expect([h.channelVersion("stable"), h.channelVersion("oss-stable")]).toEqual(["0.2.7", "0.2.6"]);
    expect(h.channelFile("oss-stable").waylode.halted).toBe(true);
  });

  it.each([["stable", "oss-stable"], ["oss-stable", "stable"]])("still halts the other file when %s.json cannot be, and then fails naming it", (broken, sound) => {
    const g = setupStable();
    g.asset(`${broken}.json`)!.bytes = "{";
    expect(() => run(g, { action: "halt", channel: "stable", reason: "bad" })).toThrow(new RegExp(`not halted: ${broken}\\.json`));
    expect(g.channelFile(sound).waylode.halted).toBe(true);

    const h = setupStable();
    add(h, { version: "0.2.5" });
    const old = JSON.parse(h.asset(`${broken}.json`)!.bytes.replaceAll("0.2.6", "0.2.5")); // a version its release does not back
    h.asset(`${broken}.json`)!.bytes = `${JSON.stringify(old, null, 2)}\n`;
    expect(() => run(h, { action: "halt", channel: "stable", reason: "bad" })).toThrow(new RegExp(`not halted: ${broken}\\.json`));
    expect(h.channelFile(sound).waylode.halted).toBe(true);
  });

  it("refuses to change a channel whose file no longer matches its release, and a wrong tag", () => {
    const g = setupStable();
    const file = g.channelFile("stable");
    file.platforms["windows-x86_64-nsis"].signature = "C".repeat(60);
    g.asset("stable.json")!.bytes = `${JSON.stringify(file, null, 2)}\n`;
    expect(() => run(g, { action: "halt", channel: "stable", reason: "x" })).toThrow(/no longer matches release v0.2.6/);
    expect(() => run(g, { action: "set-rollout", channel: "stable", tag: "v0.2.5", rolloutPercent: 10 })).toThrow(/holds 0.2.6 \(v0.2.6\), not v0.2.5/);
  });

  it("keeps a halt through a republish of the same version, and resets it for a new version", () => {
    const g = setupStable();
    run(g, { action: "halt", channel: "stable", reason: "bad" });
    run(g, { action: "set-rollout", channel: "stable", rolloutPercent: 25 });
    publish(g, "v0.2.6");
    expect(g.channelFile("stable").waylode).toMatchObject({ halted: true, rollout: { percent: 25 } });
    add(g, { version: "0.2.7" });
    publish(g, "v0.2.7");
    expect(g.channelFile("stable").waylode).toMatchObject({ halted: false, halt_reason: "", rollout: { percent: 100 } });
  });
});

describe("withdraw", () => {
  const twoReleases = () => {
    const g = setup();
    add(g, { version: "0.2.5" });
    add(g, { version: "0.2.6" });
    publish(g, "v0.2.5");
    publish(g, "v0.2.6");
    return g;
  };

  it("recomputes all four channels to the highest valid non-withdrawn release, lowering them", () => {
    const g = twoReleases();
    const result = run(g, { action: "withdraw", tag: "v0.2.6", reason: "data loss" });
    for (const channel of ["stable", "beta", "labs", "nightly"]) expect(g.channelVersion(channel), channel).toBe("0.2.5");
    expect(result.plan.map((p) => p.write)).toEqual([true, true, true, true]);
    expect(JSON.parse(g.asset(WITHDRAWN_ASSET)!.bytes)).toEqual({ schema: 1, withdrawn: [{ tag: "v0.2.6", reason: "data loss" }] });
  });

  it("blocks a re-dispatch of the withdrawn tag, and never lets a later publish raise it back", () => {
    const g = twoReleases();
    run(g, { action: "withdraw", tag: "v0.2.6" });
    expect(() => publish(g, "v0.2.6")).toThrow(/withdrawn/);
    publish(g, "v0.2.5");
    expect(g.channelVersion("stable")).toBe("0.2.5");
    add(g, { version: "0.2.7" });
    publish(g, "v0.2.7");
    expect(g.channelVersion("stable")).toBe("0.2.7");
  });

  it("is idempotent, and a rerun heals an interrupted withdraw", () => {
    const g = twoReleases();
    let patches = 0;
    g.state.hook = (method, endpoint) => {
      if (method === "PATCH" && /assets\/\d+$/.test(endpoint) && ++patches === 2) throw new Error("runner lost");
    };
    expect(() => run(g, { action: "withdraw", tag: "v0.2.6" })).toThrow(/runner lost/);
    g.state.hook = undefined;
    run(g, { action: "withdraw", tag: "v0.2.6" });
    for (const channel of ["stable", "beta", "nightly"]) expect(g.channelVersion(channel)).toBe("0.2.5");
    expect(JSON.parse(g.asset(WITHDRAWN_ASSET)!.bytes).withdrawn).toHaveLength(1);
  });

  it("lowers only the channels the withdrawn release reached, and removes a channel with no eligible release", () => {
    const g = setup();
    add(g, { version: "0.2.7-beta.1" });
    add(g, { version: "0.2.7-nightly.20261203" });
    publish(g, "v0.2.7-beta.1");
    publish(g, "nightly-20261203");
    run(g, { action: "withdraw", tag: "nightly-20261203" });
    expect(g.channelVersion("nightly")).toBe("0.2.7-beta.1");
    expect(g.channelVersion("beta")).toBe("0.2.7-beta.1");
    run(g, { action: "withdraw", tag: "v0.2.7-beta.1" });
    expect(g.channelVersion("beta")).toBeNull();
    expect(g.channelVersion("nightly")).toBeNull();
  });

  it("does not let a publish pass over an interrupted withdraw that left a file behind", () => {
    const g = setup();
    add(g, { version: "0.2.6-beta.1" });
    publish(g, "v0.2.6-beta.1");
    const left = g.asset("oss-beta.json")!;
    run(g, { action: "withdraw", tag: "v0.2.6-beta.1" });
    g.releases.get(ROLLING_TAG)!.assets.push(left);
    add(g, { version: "0.2.7-nightly.20261203" });
    expect(() => publish(g, "nightly-20261203")).toThrow(/oss-beta.json holds 0.2.6-beta.1/);
    run(g, { action: "withdraw", tag: "v0.2.6-beta.1" });
    expect(g.asset("oss-beta.json")).toBeUndefined();
    publish(g, "nightly-20261203");
  });

  it("refuses a tag that is not a release tag and an unreadable withdrawn.json", () => {
    const g = twoReleases();
    expect(() => run(g, { action: "withdraw", tag: "update-channels" })).toThrow(/not a release tag/);
    g.asset("stable.json")!; // present
    g.releases.get(ROLLING_TAG)!.assets.push({ id: g.nextId(), name: WITHDRAWN_ASSET, state: "uploaded", bytes: "{" });
    expect(() => run(g, { action: "withdraw", tag: "v0.2.6" })).toThrow();
  });
});

describe("arguments", () => {
  it("parses every action's flags and validates them", () => {
    expect(ACTIONS).toEqual(["publish", "halt", "resume", "set-rollout", "withdraw"]);
    expect(parseArgs(["--tag", "v0.2.6"])).toMatchObject({ action: "publish", tag: "v0.2.6" });
    expect(parseArgs(["--action", "halt", "--channel", "stable", "--reason", "bad"])).toMatchObject({ action: "halt", channel: "stable", reason: "bad" });
    expect(parseArgs(["--action", "set-rollout", "--channel", "beta", "--rollout-percent", "25"])).toMatchObject({ rolloutPercent: "25" });
    expect(parseArgs(["--action", "withdraw", "--tag", "v0.2.6"])).toMatchObject({ action: "withdraw" });
    expect(() => parseArgs([])).toThrow(/--tag is required/);
    expect(() => parseArgs(["--action", "halt", "--channel", "stable"])).toThrow(/--reason is required/);
    expect(() => parseArgs(["--action", "resume"])).toThrow(/--channel is required/);
    expect(() => parseArgs(["--action", "set-rollout", "--channel", "beta"])).toThrow(/--rollout-percent is required/);
    expect(() => parseArgs(["--action", "nuke", "--tag", "v1.0.0"])).toThrow(/--action must be one of/);
    expect(() => parseArgs(["--tag"])).toThrow(/requires a value/);
    expect(() => parseArgs(["--bogus"])).toThrow(/unknown argument/);
  });
});

describe("labs channel support", () => {
  it("publishes, halts, resumes, sets rollout, and withdraws across the labs channel of a private repository", () => {
    const g = setup({ visibility: "private" });
    add(g, { version: "0.2.6-beta.1" });
    publish(g, "v0.2.6-beta.1");
    expect(g.channelVersion("labs")).toBe("0.2.6-beta.1");
    expect(g.channelVersion("beta")).toBe("0.2.6-beta.1");

    add(g, { version: "0.2.6-labs.1" });
    publish(g, "labs-0.2.6-labs.1");
    expect(g.channelVersion("labs")).toBe("0.2.6-labs.1");
    expect(g.channelVersion("nightly")).toBe("0.2.6-labs.1");
    expect(g.channelVersion("beta")).toBe("0.2.6-beta.1");
    expect(g.channelVersion("stable")).toBeNull();

    run(g, { action: "halt", channel: "labs", reason: "labs regression" });
    expect(g.channelFile("labs").waylode).toMatchObject({
      channel: "labs",
      halted: true,
      halt_reason: "labs regression",
    });

    run(g, { action: "resume", channel: "labs" });
    expect(g.channelFile("labs").waylode.halted).toBe(false);

    run(g, { action: "set-rollout", channel: "labs", rolloutPercent: "25" });
    expect(g.channelFile("labs").waylode.rollout.percent).toBe(25);

    run(g, { action: "withdraw", tag: "labs-0.2.6-labs.1", reason: "withdraw labs" });
    expect(g.channelVersion("labs")).toBe("0.2.6-beta.1");
    expect(g.channelVersion("nightly")).toBe("0.2.6-beta.1");
  });
});

describe("dedicated release repository allowlist", () => {
  it("supports publishing to bharathvbcr/waylode-releases, the public bharathvbcr/WayLode, and bharathvbcr/WayLode-labs while blocking unauthorized repos", () => {
    const gReleases = setup({ repo: "bharathvbcr/waylode-releases" });
    add(gReleases, { version: "0.2.6" });
    const releasesRes = run(gReleases, { tag: "v0.2.6", repo: "bharathvbcr/waylode-releases" });
    expect(releasesRes.plan.some((p) => p.channel === "stable" && p.write)).toBe(true);
    const stableManifest = gReleases.channelFile("stable");
    const ossStableManifest = gReleases.channelFile("oss-stable");
    expect(stableManifest?.waylode.notes_url).toBe("https://github.com/bharathvbcr/waylode-releases/releases/tag/v0.2.6");
    expect(ossStableManifest?.waylode.notes_url).toBe("https://github.com/bharathvbcr/waylode-releases/releases/tag/v0.2.6");

    // Halt and resume on the dedicated release repo keep canonical and legacy manifests in sync.
    run(gReleases, { action: "halt", channel: "oss-stable", reason: "regression", repo: "bharathvbcr/waylode-releases" });
    expect(gReleases.channelFile("oss-stable")?.waylode.halted).toBe(true);
    run(gReleases, { action: "resume", channel: "oss-stable", repo: "bharathvbcr/waylode-releases" });
    expect(gReleases.channelFile("oss-stable")?.waylode.halted).toBe(false);

    const gPrimary = setup();
    add(gPrimary, { version: "0.2.6" });
    const primaryDry = run(gPrimary, { tag: "v0.2.6", repo: "bharathvbcr/WayLode", dryRun: true });
    expect(primaryDry.dryRun).toBe(true);
    expect(primaryDry.plan.some((p) => p.channel === "stable" && p.write)).toBe(true);

    const gLabs = setup({ visibility: "private", repo: "bharathvbcr/WayLode-labs" });
    add(gLabs, { version: "0.2.6-labs.1" });
    const labsDry = run(gLabs, { tag: "labs-0.2.6-labs.1", repo: "bharathvbcr/WayLode-labs", dryRun: true });
    expect(labsDry.dryRun).toBe(true);
    expect(labsDry.plan.some((p) => p.channel === "labs" && p.write)).toBe(true);

    // Unauthorized repository slugs must be rejected.
    expect(() => run(gLabs, { tag: "labs-0.2.6-labs.1", repo: "evil/GitPulse", dryRun: true })).toThrow(
      /refusing to publish manifests/,
    );
    expect(() => run(gLabs, { tag: "labs-0.2.6-labs.1", repo: "bharathvbcr/other", dryRun: true })).toThrow(
      /refusing to publish manifests/,
    );
    // Exactly one public address is trusted: neither the former name nor another spelling of it.
    for (const repo of ["bharathvbcr/GitPulse", "bharathvbcr/Waylode"]) {
      expect(() => run(gPrimary, { tag: "v0.2.6", repo, dryRun: true }), repo).toThrow(/refusing to publish manifests/);
    }
  });
});

describe("Labs builds and the repository's visibility", () => {
  const LABS = "0.2.6-labs.1";
  const LABS_TAG = `labs-${LABS}`;
  const OTHER_EDITION = { version: "0.2.7-nightly.20261203", edition: "labs" };
  const writes = (g: G) => g.calls.filter((c) => !c.startsWith("GET "));
  /** Labs published while the repository was private, which was then opened. */
  const openedRepo = () => {
    const g = setup({ visibility: "private" });
    add(g, { version: "0.2.5" });
    add(g, { version: LABS });
    publish(g, LABS_TAG);
    expect(g.channelVersion("labs")).toBe(LABS);
    g.state.visibility = "public";
    g.calls.length = 0;
    return g;
  };

  it.each(["public", "internal", null] as const)("refuses to publish a Labs release when the repository is %s, writing nothing", (visibility) => {
    const g = setup({ visibility });
    add(g, { version: LABS });
    expect(() => publish(g, LABS_TAG)).toThrow(/private|visibility/);
    expect(() => publish(g, LABS_TAG, { dryRun: true })).toThrow(/private|visibility/);
    expect(writes(g)).toEqual([]);
    expect(g.releases.has(ROLLING_TAG)).toBe(false);
  });

  it("goes by the edition the metadata was signed with, not only by the tag", () => {
    const g = setup();
    add(g, OTHER_EDITION);
    expect(() => publish(g, "nightly-20261203")).toThrow(/not confirmed private/);
    expect(writes(g)).toEqual([]);
  });

  it("never picks a Labs build as a head on a public repository, whichever tag is dispatched", () => {
    const g = setup();
    add(g, { version: "0.2.5" });
    add(g, { version: LABS });
    add(g, OTHER_EDITION);
    publish(g, "v0.2.5");
    for (const channel of ["stable", "beta", "labs", "nightly", "oss-stable", "oss-beta", "labs-stable", "labs-beta"]) {
      expect(g.channelVersion(channel), channel).toBe("0.2.5");
    }
  });

  it("still publishes the public repository's own nightly", () => {
    const g = setup();
    add(g, { version: "0.2.7-nightly.20261203" });
    publish(g, "nightly-20261203");
    expect(g.channelVersion("nightly")).toBe("0.2.7-nightly.20261203");
  });

  it("refuses to resume or widen a channel holding a Labs build once the repository is public", () => {
    const g = openedRepo();
    expect(() => run(g, { action: "resume", channel: "labs" })).toThrow(/not confirmed private/);
    expect(() => run(g, { action: "set-rollout", channel: "labs-beta", rolloutPercent: "50" })).toThrow(/not confirmed private/);
    expect(writes(g)).toEqual([]);
  });

  it("can always halt and withdraw one, and halting does not wait on the visibility lookup", () => {
    const g = openedRepo();
    g.state.visibility = null;
    run(g, { action: "halt", channel: "labs", reason: "opened by mistake" });
    expect(g.channelFile("labs").waylode.halted).toBe(true);
    g.state.visibility = "public";
    run(g, { action: "withdraw", tag: LABS_TAG });
    expect(g.channelVersion("labs")).toBe("0.2.5");
    expect(g.channelVersion("labs-stable")).toBe("0.2.5");
    expect(g.channelVersion("nightly")).toBe("0.2.5");
  });

  it("does not lower a private repository's Labs channel when the visibility lookup fails", () => {
    const g = openedRepo();
    g.state.visibility = null;
    expect(() => run(g, { action: "withdraw", tag: "v0.2.5" })).toThrow(/visibility/);
    expect(writes(g)).toEqual([]);
    expect(g.channelVersion("labs")).toBe(LABS);
  });

  it("refuses a publish that would lower a channel before it writes any file, and names the tag to withdraw", () => {
    const g = openedRepo();
    add(g, { version: "0.2.6-beta.1" });
    expect(() => publish(g, "v0.2.6-beta.1")).toThrow(new RegExp(`only withdraw may lower a channel \\(withdraw ${LABS_TAG}\\)`));
    expect(writes(g)).toEqual([]);
    run(g, { action: "withdraw", tag: LABS_TAG });
    for (const channel of ["beta", "oss-beta", "labs", "labs-stable"]) expect(g.channelVersion(channel), channel).toBe("0.2.6-beta.1");
  });

  it("does not take a reply without a usable visibility for an answer", () => {
    const g = openedRepo();
    for (const body of ["null", "{}", '{"private":true}', '{"private":"true","visibility":"private"}', '{"private":true,"visibility":"public"}', "<html>"]) {
      const gh: G["gh"] = (method, endpoint, opts) => (/^repos\/[^/]+\/[^/]+$/.test(endpoint) ? { status: 200, body } : g.gh(method, endpoint, opts));
      expect(() => run(g, { action: "withdraw", tag: "v0.2.5", gh }), body).toThrow();
    }
    expect(writes(g)).toEqual([]);
  });

  it("halts only the files that exist: creating the other would offer the build in a new place", () => {
    const g = openedRepo();
    const rolling = g.releases.get(ROLLING_TAG)!;
    rolling.assets = rolling.assets.filter((a) => a.name !== "labs-stable.json");
    run(g, { action: "halt", channel: "labs", reason: "opened by mistake" });
    expect(g.channelFile("labs").waylode.halted).toBe(true);
    expect(g.asset("labs-stable.json")).toBeUndefined();
  });
});

describe("signed notes_url binding", () => {
  it("refuses manifests whose waylode.notes_url disagrees with signed meta.notes_url or allowlisted tag URL", () => {
    const g = setup();
    add(g, { version: "0.2.6" });
    publish(g, "v0.2.6");
    const valid = g.channelFile("stable");
    expect(valid.waylode.notes_url).toBe("https://github.com/bharathvbcr/WayLode/releases/tag/v0.2.6");
    expect(JSON.parse(Buffer.from(valid.waylode.meta, "base64").toString("utf8")).notes_url).toBe(valid.waylode.notes_url);
    expect(() => validateManifest(valid)).not.toThrow();

    const attackerNotes = structuredClone(valid);
    attackerNotes.waylode.notes_url = "https://evil.example/releases/tag/v0.2.6";
    expect(() => validateManifest(attackerNotes)).toThrow(/notes_url/);

    const wrongRepoNotes = structuredClone(valid);
    wrongRepoNotes.waylode.notes_url = "https://github.com/bharathvbcr/waylode-releases/releases/tag/v0.2.6";
    expect(() => validateManifest(wrongRepoNotes)).toThrow(/notes_url/);
  });

  it("refuses publishing a release whose signed meta.notes_url targets a different repository", () => {
    const g = setup({ repo: "bharathvbcr/WayLode" });
    add(g, { version: "0.2.6", repo: "bharathvbcr/waylode-releases" });
    expect(() => publish(g, "v0.2.6")).toThrow(/notes_url/);
    expect(g.releases.has(ROLLING_TAG)).toBe(false);
  });
});

