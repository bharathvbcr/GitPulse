// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash, generateKeyPairSync, sign, type KeyObject } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  SYNTHETIC_PLACEHOLDER_KEY_ID_HEX,
  buildUpdateMeta,
  loadUpdaterConfig,
  main,
  parseUpdaterPublicKey,
  verifyMinisignBox,
} from "./sign-manifest.mjs";

function makeMinisignKeypair(keyIdHex = "0c51567f0dc7f1cd") {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const spki = publicKey.export({ format: "der", type: "spki" });
  const rawPub = spki.subarray(spki.length - 32);
  const keyId = Buffer.from(keyIdHex, "hex");
  const pubPayload = Buffer.concat([Buffer.from("Ed", "ascii"), keyId, rawPub]);
  const pubText = `untrusted comment: minisign public key: ${keyIdHex.toUpperCase()}\n${pubPayload.toString("base64")}\n`;
  return {
    pubkeyBase64: Buffer.from(pubText, "utf8").toString("base64"),
    keyId,
    privateKey,
  };
}

function makeMinisignSignature(payload: Buffer, keyId: Buffer, privateKey: KeyObject, prehash = true) {
  const alg = Buffer.from(prehash ? "ED" : "Ed", "ascii");
  const msg = prehash ? createHash("blake2b512").update(payload).digest() : payload;
  const sig = sign(null, msg, privateKey);
  const sigBox = Buffer.concat([alg, keyId, sig]);
  const trustedComment = "timestamp:1760000000\tfile:Waylode_0.2.0_update-meta.json";
  const globalSig = sign(null, Buffer.concat([sig, Buffer.from(trustedComment, "utf8")]), privateKey);
  return [
    "untrusted comment: signature from tauri secret key",
    sigBox.toString("base64"),
    `trusted comment: ${trustedComment}`,
    globalSig.toString("base64"),
  ].join("\n");
}

// Written by `tauri signer sign --app-version 0.2.6` (tauri-cli 2.13.1) with a key
// made for this fixture by `tauri signer generate` and then discarded.
const CLI_PAYLOAD = '{\n  "version": "0.2.6",\n  "channel": "stable"\n}\n';
const CLI_PUBKEY = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDJFNzdGNUQ1QkNBQTRDNUEKUldSYVRLcTgxZlYzTGgvc3FqVFJPZXhtZEJWNEsvenczNnM0SENzM1JLdmhvSWJEeUNjWDRZemcK";
const CLI_SIG = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVSYVRLcTgxZlYzTHZwR2tSblhjZFVHQ2g4djk3NElZL2ZwR2wrcWVpN1pXa21CMUZJQ3RHd3BRK3VJcGJQVXBhNlUrRlEzcTNvNE1HYlpHalVnRDBJTU5GNWR0QlZuTkFjPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MzYzNTY4CWZpbGU6V2F5bG9kZV8wLjIuNl91cGRhdGUtbWV0YS5qc29uCXZlcnNpb246MC4yLjYKS0pPRzJvRlZTUjQ2c3ZscXFqMnVLRlNXK2VhOWhGUGhkeDBDcGFUa1hRY2lhempTN3RrQjcrOEdwdkx4NTNkNzRPSzlVMncvUlg3bWU0VkZYOU5TQ0E9PQo=";

describe("the .sig file the Tauri CLI writes", () => {
  const payload = Buffer.from(CLI_PAYLOAD, "utf8");

  it("is one base64 line, and verifies", () => {
    expect(CLI_SIG).toMatch(/^[A-Za-z0-9+/]+={0,2}$/);
    const parsed = parseUpdaterPublicKey(CLI_PUBKEY);
    expect(verifyMinisignBox(payload, CLI_SIG, parsed)).toBe(true);
    expect(verifyMinisignBox(payload, `${CLI_SIG}\n`, parsed)).toBe(true);
    expect(verifyMinisignBox(Buffer.from("something else"), CLI_SIG, parsed)).toBe(false);
  });

  it("verifies through --verify, the way release.yml calls it", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-manifest-sig-"));
    try {
      const manifest = path.join(dir, "Waylode_0.2.6_update-meta.json");
      const conf = path.join(dir, "tauri.conf.json");
      writeFileSync(manifest, payload);
      writeFileSync(`${manifest}.sig`, CLI_SIG);
      writeFileSync(conf, JSON.stringify({ plugins: { updater: { pubkey: CLI_PUBKEY, endpoints: ["https://example.invalid/a.json"] } } }));
      expect(main(["--verify", "--manifest", manifest, "--sig", `${manifest}.sig`, "--tauri-conf", conf])).toBe(0);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("refuses every other shape", () => {
    const parsed = parseUpdaterPublicKey(CLI_PUBKEY);
    const box = Buffer.from(CLI_SIG, "base64").toString("utf8").trim();
    const line = (text: string) => Buffer.from(text, "utf8").toString("base64");
    const lines = box.split("\n");
    for (const [what, text] of Object.entries({
      "empty": "",
      "not base64": "not a signature",
      "base64 with stray characters": `${CLI_SIG.slice(0, 40)}!!!!${CLI_SIG.slice(40)}`,
      "encoded twice": line(CLI_SIG),
      "encoded text that is no box": line("hello\nworld\n"),
      "a fifth line": `${box}\nextra`,
      "a fifth line, encoded": line(`${box}\nextra\n`),
      "a blank line inside": [lines[0], "", ...lines.slice(1)].join("\n"),
      "no untrusted comment": ["note:", ...lines.slice(1)].join("\n"),
      "stray characters on the signature line": [lines[0], `${lines[1]}!`, lines[2], lines[3]].join("\n"),
    })) {
      expect(() => verifyMinisignBox(payload, text, parsed), what).toThrow();
    }
  });
});

describe("sign-manifest updater signing and verification", () => {
  it("loads the committed tauri.conf.json updater config and rejects synthetic WAYLODE1 key", () => {
    const config = loadUpdaterConfig();
    expect(config.pubkey.keyIdHex).not.toBe(SYNTHETIC_PLACEHOLDER_KEY_ID_HEX);
    expect(config.endpoints.length).toBeGreaterThan(0);
    for (const endpoint of config.endpoints) {
      expect(endpoint.startsWith("https://")).toBe(true);
    }

    const synthetic = makeMinisignKeypair(SYNTHETIC_PLACEHOLDER_KEY_ID_HEX);
    expect(() => parseUpdaterPublicKey(synthetic.pubkeyBase64)).toThrow(/WAYLODE1/i);
  });

  it("verifies valid Ed25519 minisign boxes (both ED prehashed and Ed legacy) and rejects tampering", () => {
    const { pubkeyBase64, keyId, privateKey } = makeMinisignKeypair();
    const parsed = parseUpdaterPublicKey(pubkeyBase64);
    const payload = Buffer.from('{"version":"0.2.0","channel":"stable"}\n', "utf8");

    const prehashedSig = makeMinisignSignature(payload, keyId, privateKey, true);
    expect(verifyMinisignBox(payload, prehashedSig, parsed)).toBe(true);

    const legacySig = makeMinisignSignature(payload, keyId, privateKey, false);
    expect(verifyMinisignBox(payload, legacySig, parsed)).toBe(true);

    // Tampered payload must fail verification.
    const tampered = Buffer.from('{"version":"0.2.1","channel":"stable"}\n', "utf8");
    expect(verifyMinisignBox(tampered, prehashedSig, parsed)).toBe(false);

    // Mismatched keypair must fail.
    const other = makeMinisignKeypair("1122334455667788");
    const otherSig = makeMinisignSignature(payload, other.keyId, other.privateKey, true);
    expect(() => verifyMinisignBox(payload, otherSig, parsed)).toThrow(/key ID/i);
  });

  it("builds deterministic update-meta JSON from SHA256SUMS.txt", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-meta-"));
    try {
      const sumsPath = path.join(dir, "Waylode_0.2.0_SHA256SUMS.txt");
      writeFileSync(sumsPath, "deadbeef  Waylode_0.2.0_x64.dmg\n", "utf8");
      const meta = buildUpdateMeta({
        version: "v0.2.0",
        channel: "stable",
        checksumsPath: sumsPath,
        pubDate: "2026-12-19T00:00:00Z",
      });
      expect(meta.version).toBe("0.2.0");
      expect(meta.channel).toBe("stable");
      expect(meta.sha256).toHaveLength(64);
      expect(meta.url).toBe(
        "https://github.com/bharathvbcr/GitPulse/releases/download/v0.2.0/Waylode_0.2.0_SHA256SUMS.txt",
      );
      expect(readFileSync(sumsPath, "utf8")).toContain("Waylode_0.2.0_x64.dmg");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
