// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  SYNTHETIC_PLACEHOLDER_KEY_ID_HEX,
  buildUpdateMeta,
  loadUpdaterConfig,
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

function makeMinisignSignature(payload: Buffer, keyId: Buffer, privateKey: ReturnType<typeof generateKeyPairSync>["privateKey"], prehash = true) {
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
