// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { expectedLinuxHeadlessSuiteNames, expectedSignatureNames, expectedSigningStageNames } from "./check-release-assets.mjs";
import { makeKey, minisign as rawMinisign } from "./release-fakes";
import { buildUpdateMeta, loadUpdaterPubkey, parseArgs, parseUpdaterPublicKey, serializeUpdateMeta, signUpdaterAssets, validateUpdateMeta, verifyUpdaterSignature, type Signer } from "./sign-updater-assets.mjs";

const env = { TAURI_SIGNING_PRIVATE_KEY: "key" };
const notes = "Release notes";

/** Signs the file's current bytes unless told otherwise. */
const minisign = (
  signer: Parameters<typeof rawMinisign>[0],
  file: string,
  version: string,
  options: { algorithm?: "Ed" | "ED"; trusted?: string; data?: Buffer } = {},
) => rawMinisign(signer, file, version, { ...options, data: options.data ?? readFileSync(file) });

const key = makeKey();
const pubkey = key.pubkey;
const dirs: string[] = [];
afterAll(() => dirs.forEach((dir) => rmSync(dir, { recursive: true, force: true })));

function staged(version: string, drop: string[] = []) {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-sign-"));
  dirs.push(dir);
  for (const name of expectedSigningStageNames(version)) if (!drop.includes(name)) writeFileSync(path.join(dir, name), "installer");
  return dir;
}

/** A signer that writes the .sig the real CLI would, recording what it was asked. */
function fakeSigner(calls: { file: string; version: string }[] = [], body?: string | ((file: string, version: string) => string)): Signer {
  return (file, version) => {
    calls.push({ file: path.basename(file), version });
    const text = typeof body === "function" ? body(file, version) : body ?? minisign(key, file, version);
    writeFileSync(`${file}.sig`, `${text}\n`);
    return { status: 0, stderr: "" };
  };
}

describe("signUpdaterAssets", () => {
  it.each(["0.2.6", "0.2.6-beta.1", "0.2.6-nightly.20261202"])("signs exactly the updater payloads of %s, each bound to the version", (version) => {
    const dir = staged(version);
    const calls: { file: string; version: string }[] = [];
    const { signed } = signUpdaterAssets({ notes, dir, version, pubkey, sign: fakeSigner(calls), env });
    expect(signed).toEqual(expectedSignatureNames(version));
    expect(calls.every((call) => call.version === version)).toBe(true);
    expect(readdirSync(dir).filter((name) => name.endsWith(".sig")).sort()).toEqual(expectedSignatureNames(version));
    // dmg, deb, rpm and headless Linux bundles are never signed by the updater.
    expect(calls.some((call) => /\.(dmg|deb|rpm)$|_headless\.tar\.gz$/.test(call.file))).toBe(false);
    // Non-nightly releases sign both Linux headless suite archives; nightly signs neither.
    const suites = expectedLinuxHeadlessSuiteNames(version);
    if (version.includes("nightly")) {
      expect(suites).toEqual([]);
      expect(calls.some((call) => call.file.startsWith("waylode-suite-"))).toBe(false);
    } else {
      expect(suites).toHaveLength(2);
      for (const suite of suites) {
        expect(calls.some((call) => call.file === suite)).toBe(true);
        expect(signed).toContain(`${suite}.sig`);
      }
    }
  });

  it("refuses a missing Linux headless suite archive on stable/beta and refuses an unexpected one on nightly", () => {
    const missingSuite = "waylode-suite-0.2.6-x86_64-unknown-linux-musl.tar.gz";
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6", [missingSuite]), version: "0.2.6", pubkey, sign: fakeSigner(), env })).toThrow(/missing waylode-suite-0\.2\.6-x86_64-unknown-linux-musl\.tar\.gz/);
    const nightly = "0.2.6-nightly.20261202";
    const nightlyDir = staged(nightly);
    writeFileSync(path.join(nightlyDir, `waylode-suite-${nightly}-x86_64-unknown-linux-musl.tar.gz`), "suite");
    expect(() => signUpdaterAssets({ notes, dir: nightlyDir, version: nightly, pubkey, sign: fakeSigner(), env })).toThrow(/unexpected files waylode-suite-/);
  });

  it("refuses without the key, before it signs anything", () => {
    const dir = staged("0.2.6");
    const calls: { file: string; version: string }[] = [];
    expect(() => signUpdaterAssets({ notes, dir, version: "0.2.6", pubkey, sign: fakeSigner(calls), env: {} })).toThrow(/TAURI_SIGNING_PRIVATE_KEY is not set/);
    expect(() => signUpdaterAssets({ notes, dir, version: "0.2.6", pubkey, sign: fakeSigner(calls), env: { TAURI_SIGNING_PRIVATE_KEY: "" } })).toThrow(/not set/);
    expect(calls).toEqual([]);
  });

  it("refuses a missing installer, a stale signature, and a bad version", () => {
    const gone = "Waylode_0.2.6_x64-setup.exe";
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6", [gone]), version: "0.2.6", pubkey, sign: fakeSigner(), env })).toThrow(/missing Waylode_0.2.6_x64-setup.exe/);
    const stale = staged("0.2.6");
    writeFileSync(path.join(stale, "Waylode_0.2.6_x64-setup.exe.sig"), "x");
    expect(() => signUpdaterAssets({ notes, dir: stale, version: "0.2.6", pubkey, sign: fakeSigner(), env })).toThrow(/already holds signatures/);
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6"), version: "0.2", pubkey, sign: fakeSigner(), env })).toThrow(/not a release version/);
    expect(() => signUpdaterAssets({ notes, dir: "/nonexistent/waylode", version: "0.2.6", pubkey, sign: fakeSigner(), env })).toThrow(/not a directory/);
  });

  it("fails when the CLI fails, writes nothing, or writes something that is not a signature", () => {
    const failing: Signer = () => ({ status: 1, stderr: "wrong password" });
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6"), version: "0.2.6", pubkey, sign: failing, env })).toThrow(/failed \(exit 1\): wrong password/);
    const killed: Signer = () => ({ status: null, stderr: "" });
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6"), version: "0.2.6", pubkey, sign: killed, env })).toThrow(/exit null/);
    const silent: Signer = () => ({ status: 0, stderr: "" });
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6"), version: "0.2.6", pubkey, sign: silent, env })).toThrow(/produced no/);
    expect(() => signUpdaterAssets({ notes, dir: staged("0.2.6"), version: "0.2.6", pubkey, sign: fakeSigner([], "<html>"), env })).toThrow(/not base64/);
  });

  it("refuses an extra signature the CLI wrote", () => {
    const dir = staged("0.2.6");
    const sloppy: Signer = (file, version) => {
      writeFileSync(`${file}.sig`, minisign(key, file, version));
      writeFileSync(path.join(path.dirname(file), "stray.sig"), "x");
      return { status: 0, stderr: "" };
    };
    expect(() => signUpdaterAssets({ notes, dir, version: "0.2.6", pubkey, sign: sloppy, env })).toThrow(/unexpected signature files: stray.sig/);
  });
});

describe("signatures are verified against the app's public key", () => {
  const version = "0.2.6";
  const sign = (body: (file: string, version: string) => string) => () =>
    signUpdaterAssets({ notes, dir: staged(version), version, pubkey, sign: fakeSigner([], body), env });

  it.each(["Ed", "ED"] as const)("accepts a genuine %s (minisign) signature", (algorithm) => {
    expect(sign((file, v) => minisign(key, file, v, { algorithm }))).not.toThrow();
  });

  it("refuses a tampered file", () => {
    expect(sign((file, v) => minisign(key, file, v, { data: Buffer.from("not the installer") }))).toThrow(/does not verify against the updater public key/);
    expect(sign((file, v) => minisign(key, file, v, { algorithm: "Ed", data: Buffer.from("not the installer") }))).toThrow(/does not verify/);
  });

  it("refuses a tampered trusted comment (the global signature covers it)", () => {
    const tampered = (file: string, v: string) => {
      const text = Buffer.from(minisign(key, file, v), "base64").toString();
      const comment = text.split("\n")[2];
      return Buffer.from(text.replace(comment, `${comment}\textra:1`)).toString("base64");
    };
    expect(sign(tampered)).toThrow(/trusted comment does not verify/);
  });

  it("refuses a signature that names another file or another version", () => {
    expect(sign((file, v) => minisign(key, file, v, { trusted: `timestamp:1\tfile:other.exe\tversion:${v}` }))).toThrow(/does not name file:/);
    expect(sign((file) => minisign(key, file, "0.2.5"))).toThrow(/does not carry version:0.2.6/);
    expect(sign((file) => minisign(key, file, version, { trusted: `timestamp:1\tfile:${path.basename(file)}` }))).toThrow(/does not carry version/);
  });

  it("refuses a signature made by another key, the signing secret not matching the public key", () => {
    const other = makeKey();
    expect(sign((file, v) => minisign(other, file, v))).toThrow(/different key than the updater public key/);
    // Same key id, different key: the id alone is not trusted.
    const forged = { keyId: key.keyId, privateKey: other.privateKey };
    expect(sign((file, v) => minisign(forged, file, v))).toThrow(/does not verify against the updater public key/);
  });

  it("refuses a missing or malformed public key, before it signs anything", () => {
    const calls: { file: string; version: string }[] = [];
    for (const bad of [undefined, "", "   "]) {
      expect(() => signUpdaterAssets({ notes, dir: staged(version), version, pubkey: bad, sign: fakeSigner(calls), env })).toThrow(/updater public key missing from tauri.conf.json/);
    }
    expect(() => signUpdaterAssets({ notes, dir: staged(version), version, pubkey: "not a key!", sign: fakeSigner(calls), env })).toThrow(/not base64/);
    expect(() => signUpdaterAssets({ notes, dir: staged(version), version, pubkey: Buffer.from("untrusted comment: x\nAAAA\n").toString("base64"), sign: fakeSigner(calls), env })).toThrow(/not a minisign Ed25519 key/);
    expect(calls).toEqual([]);
  });

  it("loadUpdaterPubkey reads the configured updater pubkey from tauri.conf.json and is loud when missing", () => {
    expect(() => parseUpdaterPublicKey(loadUpdaterPubkey())).not.toThrow();
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-conf-"));
    dirs.push(dir);
    const conf = path.join(dir, "tauri.conf.json");
    writeFileSync(conf, JSON.stringify({}));
    expect(() => loadUpdaterPubkey(conf)).toThrow(/updater public key missing from tauri.conf.json/);
    writeFileSync(conf, JSON.stringify({ plugins: { updater: { pubkey } } }));
    expect(loadUpdaterPubkey(conf)).toBe(pubkey);
    writeFileSync(conf, JSON.stringify({ plugins: { updater: { pubkey: "" } } }));
    expect(() => loadUpdaterPubkey(conf)).toThrow(/missing/);
  });
});

describe("the signed update metadata", () => {
  it.each(["0.2.6", "0.2.6-beta.1", "0.2.6-nightly.20261202"])("is written, signed and verified for %s, hashing the payloads and the notes", (version) => {
    const dir = staged(version);
    const { meta } = signUpdaterAssets({ notes, dir, version, pubkey, sign: fakeSigner(), env, minSupported: "0.1.0", critical: true });
    const text = readFileSync(path.join(dir, `Waylode_${version}_update-meta.json`), "utf8");
    expect(text).toBe(serializeUpdateMeta(meta));
    expect(validateUpdateMeta(text, version)).toEqual(meta);
    expect(meta.notes_sha256).toBe(createHash("sha256").update(notes).digest("hex"));
    const installer = `Waylode_${version}_x64-setup.exe`;
    expect(meta.platforms["windows-x86_64-nsis"]).toEqual({ file: installer, sha256: createHash("sha256").update("installer").digest("hex") });
    if (version.includes("nightly")) {
      expect(meta.platforms["linux-x86_64-headless-suite"]).toBeUndefined();
      expect(meta.platforms["linux-aarch64-headless-suite"]).toBeUndefined();
    } else {
      expect(meta.platforms["linux-x86_64-headless-suite"]).toEqual({
        file: `waylode-suite-${version}-x86_64-unknown-linux-musl.tar.gz`,
        sha256: createHash("sha256").update("installer").digest("hex"),
      });
      expect(meta.platforms["linux-aarch64-headless-suite"]).toEqual({
        file: `waylode-suite-${version}-aarch64-unknown-linux-musl.tar.gz`,
        sha256: createHash("sha256").update("installer").digest("hex"),
      });
    }
    const kind = version.includes("nightly") ? "nightly" : version.includes("labs") ? "labs" : version.includes("beta") ? "beta" : "stable";
    expect(meta.channels).toEqual({ stable: ["stable", "beta", "labs", "nightly"], beta: ["beta", "labs", "nightly"], labs: ["labs", "nightly"], nightly: ["nightly"] }[kind]);
    // A nightly can never be critical or raise the floor; the inputs are ignored there.
    expect(meta.critical).toBe(kind !== "nightly");
    expect(meta.min_supported).toBe(kind === "nightly" ? null : "0.1.0");
    expect(readdirSync(dir)).toContain(`Waylode_${version}_update-meta.json.sig`);
  });

  it("fails verification when any meta field is tampered after signing", () => {
    const version = "0.2.6";
    const dir = staged(version);
    signUpdaterAssets({ notes, dir, version, pubkey, sign: fakeSigner(), env });
    const name = `Waylode_${version}_update-meta.json`;
    const sigText = readFileSync(path.join(dir, `${name}.sig`), "utf8");
    const text = readFileSync(path.join(dir, name), "utf8");
    const publicKey = parseUpdaterPublicKey(pubkey);
    expect(() => verifyUpdaterSignature({ content: Buffer.from(text), name, version, sigText, publicKey })).not.toThrow();
    for (const [field, from, to] of [
      ["critical", '"critical": false', '"critical": true'],
      ["min_supported", '"min_supported": null', '"min_supported": "9.9.9"'],
      ["channels", '"stable",', ""],
      ["notes_sha256", /"notes_sha256": "(.)/, '"notes_sha256": "0'],
      ["notes_url", '"notes_url": "https://github.com/bharathvbcr/WayLode/releases/tag/v0.2.6"', '"notes_url": "https://evil.example/notes"'],
    ] as const) {
      const bad = text.replace(from as string, to as string);
      expect(bad, field).not.toBe(text);
      expect(() => verifyUpdaterSignature({ content: Buffer.from(bad), name, version, sigText, publicKey }), field).toThrow(/does not verify/);
    }
  });

  it("validateUpdateMeta refuses a field that does not belong to the version", () => {
    const meta = buildUpdateMeta({ version: "0.2.6", notes, payloadSha256: () => "a".repeat(64) });
    expect(meta.notes_url).toBe("https://github.com/bharathvbcr/WayLode/releases/tag/v0.2.6");
    const text = serializeUpdateMeta(meta);
    expect(() => validateUpdateMeta(text, "0.2.7")).toThrow(/is for "0.2.6"/);
    expect(() => validateUpdateMeta(text.replace('"schema": 1', '"schema": 2'), "0.2.6")).toThrow(/schema/);
    expect(() => validateUpdateMeta(text.replace('"critical": false', '"critical": "no"'), "0.2.6")).toThrow(/critical/);
    expect(() => validateUpdateMeta(text.replace('"min_supported": null', '"min_supported": "x"'), "0.2.6")).toThrow(/min_supported/);
    expect(() => validateUpdateMeta(text.replace("windows-x86_64-nsis", "windows-x86_64-exe"), "0.2.6")).toThrow(/platform keys/);
    expect(() => validateUpdateMeta(text.replace(meta.notes_url!, "https://evil.example/releases/tag/v0.2.6"), "0.2.6")).toThrow(/notes_url/);
    expect(() => validateUpdateMeta(text.replace(meta.notes_url!, "https://github.com/bharathvbcr/WayLode/releases/tag/v0.2.7"), "0.2.6")).toThrow(/notes_url/);
    expect(() => validateUpdateMeta(text, "0.2.6", { repo: "bharathvbcr/waylode-releases" })).toThrow(/notes_url/);
    expect(() => validateUpdateMeta("{", "0.2.6")).toThrow(/not JSON/);
  });

  it("refuses an extra or missing file in the staging directory before it signs anything", () => {
    const calls: { file: string; version: string }[] = [];
    const extra = staged("0.2.6");
    writeFileSync(path.join(extra, "notes.txt"), "stray");
    expect(() => signUpdaterAssets({ notes, dir: extra, version: "0.2.6", pubkey, sign: fakeSigner(calls), env })).toThrow(/unexpected files notes.txt/);
    const preMeta = staged("0.2.6");
    writeFileSync(path.join(preMeta, "Waylode_0.2.6_update-meta.json"), "{}");
    expect(() => signUpdaterAssets({ notes, dir: preMeta, version: "0.2.6", pubkey, sign: fakeSigner(calls), env })).toThrow(/unexpected files Waylode_0.2.6_update-meta.json/);
    expect(() => signUpdaterAssets({ notes: "", dir: staged("0.2.6"), version: "0.2.6", pubkey, sign: fakeSigner(calls), env })).toThrow(/notes are empty/);
    expect(calls).toEqual([]);
  });

  it("verifies the signature box without the installer only when told to", () => {
    const version = "0.2.6";
    const dir = staged(version);
    const file = path.join(dir, "Waylode_0.2.6_x64-setup.exe");
    const sigText = minisign(key, file, version);
    const publicKey = parseUpdaterPublicKey(pubkey);
    const name = path.basename(file);
    expect(() => verifyUpdaterSignature({ name, version, sigText, publicKey })).toThrow(/needs the signed bytes/);
    expect(() => verifyUpdaterSignature({ contentless: true, name, version, sigText, publicKey })).not.toThrow();
    // Still authenticates the box: another key, another name, a tampered comment are refused.
    expect(() => verifyUpdaterSignature({ contentless: true, name, version, sigText: minisign(makeKey(), file, version), publicKey })).toThrow(/different key/);
    expect(() => verifyUpdaterSignature({ contentless: true, name: "other.exe", version, sigText, publicKey })).toThrow(/does not name file/);
    const lines = Buffer.from(sigText, "base64").toString().split("\n");
    lines[2] += "\textra:1";
    const tampered = Buffer.from(lines.join("\n")).toString("base64");
    expect(() => verifyUpdaterSignature({ contentless: true, name, version, sigText: tampered, publicKey })).toThrow(/trusted comment does not verify/);
  });
});

describe("sign-updater-assets arguments", () => {
  it("needs both flags and nothing else", () => {
    expect(parseArgs(["--dir", "x", "--version", "0.2.6", "--tag", "v0.2.6"]).version).toBe("0.2.6");
    expect(() => parseArgs(["--dir", "x", "--version", "0.2.6"])).toThrow(/--tag is required/);
    expect(() => parseArgs(["--dir", "x", "--tag", "v1.0.0"])).toThrow(/--version is required/);
    expect(() => parseArgs(["--version", "1.0.0", "--tag", "v1.0.0"])).toThrow(/--dir is required/);
    expect(() => parseArgs(["--dir"])).toThrow(/requires a value/);
    expect(() => parseArgs(["--key", "secret"])).toThrow(/unknown argument/);
  });
});
