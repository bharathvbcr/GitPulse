import { execFileSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { supplementNames } from "./check-release-assets.mjs";
import {
  DEFAULT_PUBKEY_PATH,
  parseManifestPrivateKey,
  parseManifestPublicKey,
  signManifestBuffer,
  signReleaseManifests,
  verifyManifestSignature,
} from "./sign-release-manifests.mjs";

const EXPECTED_PINNED_FINGERPRINT =
  "5fb232ccc2694be323f98aafd8722f9bc79d10d92e18f2c4686234fa937aeb06";

const scratch: string[] = [];
afterAll(() => {
  for (const dir of scratch) rmSync(dir, { recursive: true, force: true });
});

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), prefix));
  scratch.push(dir);
  return dir;
}

describe("sign-release-manifests", () => {
  it("pins the committed public key PEM with the documented SHA-256 DER fingerprint", () => {
    const pem = readFileSync(DEFAULT_PUBKEY_PATH, "utf8");
    expect(pem).toContain("-----BEGIN PUBLIC KEY-----");
    expect(parseManifestPublicKey(pem).fingerprintSha256).toBe(EXPECTED_PINNED_FINGERPRINT);
  });

  it("signs and verifies bytes with unencrypted and passphrase-encrypted ECDSA P-256 keys", () => {
    const plain = generateKeyPairSync("ec", {
      namedCurve: "prime256v1",
      publicKeyEncoding: { type: "spki", format: "pem" },
      privateKeyEncoding: { type: "pkcs8", format: "pem" },
    });
    const encrypted = generateKeyPairSync("ec", {
      namedCurve: "prime256v1",
      publicKeyEncoding: { type: "spki", format: "pem" },
      privateKeyEncoding: {
        type: "pkcs8",
        format: "pem",
        cipher: "aes-256-cbc",
        passphrase: "test-passphrase-123",
      },
    });
    const payload = Buffer.from("a".repeat(64) + "  Waylode_1.2.3_universal.dmg\n", "utf8");

    const plainPriv = parseManifestPrivateKey(plain.privateKey);
    const plainPub = parseManifestPublicKey(plain.publicKey);
    const encPriv = parseManifestPrivateKey(encrypted.privateKey, "test-passphrase-123");
    const encPub = parseManifestPublicKey(encrypted.publicKey);

    const sig1 = signManifestBuffer(payload, plainPriv);
    expect(() => verifyManifestSignature({ content: payload, signature: sig1, publicKey: plainPub })).not.toThrow();
    expect(() => verifyManifestSignature({ content: Buffer.from("tampered"), signature: sig1, publicKey: plainPub })).toThrow(/does not verify/);
    expect(() => verifyManifestSignature({ content: payload, signature: sig1, publicKey: encPub })).toThrow(/does not verify/);

    const sig2 = signManifestBuffer(payload, encPriv);
    expect(() => verifyManifestSignature({ content: payload, signature: sig2, publicKey: encPub })).not.toThrow();
  });

  it.skipIf(process.platform === "win32")("produces ASN.1 DER signatures verifiable offline by OpenSSL", () => {
    const kp = generateKeyPairSync("ec", {
      namedCurve: "prime256v1",
      publicKeyEncoding: { type: "spki", format: "pem" },
      privateKeyEncoding: { type: "pkcs8", format: "pem" },
    });
    const dir = makeTempDir("waylode-openssl-interop-");
    const msgPath = path.join(dir, "Waylode_1.2.3_SHA256SUMS.txt");
    const sigPath = `${msgPath}.sig`;
    const pubPath = path.join(dir, "pubkey.pem");
    const data = Buffer.from(`${"b".repeat(64)}  Waylode_1.2.3_universal.dmg\n`, "utf8");
    writeFileSync(msgPath, data);
    writeFileSync(sigPath, signManifestBuffer(data, parseManifestPrivateKey(kp.privateKey)));
    writeFileSync(pubPath, kp.publicKey);

    const out = execFileSync(
      "openssl",
      ["dgst", "-sha256", "-verify", pubPath, "-signature", sigPath, msgPath],
      { encoding: "utf8" },
    );
    expect(out).toContain("Verified OK");
  });

  it("signs and verifies all three manifest/SBOM files and fails closed on tampering or key mismatch", () => {
    const kp = generateKeyPairSync("ec", {
      namedCurve: "prime256v1",
      publicKeyEncoding: { type: "spki", format: "pem" },
      privateKeyEncoding: { type: "pkcs8", format: "pem" },
    });
    const otherKp = generateKeyPairSync("ec", {
      namedCurve: "prime256v1",
      publicKeyEncoding: { type: "spki", format: "pem" },
      privateKeyEncoding: { type: "pkcs8", format: "pem" },
    });

    const dir = makeTempDir("waylode-sign-dir-");
    const sup = supplementNames("1.2.3");
    writeFileSync(path.join(dir, sup.checksums), `${"c".repeat(64)}  Waylode_1.2.3_universal.dmg\n`);
    writeFileSync(path.join(dir, sup.spdx), '{"spdxVersion":"SPDX-2.3"}');
    writeFileSync(path.join(dir, sup.cargo), '{"bomFormat":"CycloneDX"}');

    // Mismatched private/public keypair is refused before writing any .sig
    expect(() =>
      signReleaseManifests({
        dir,
        version: "1.2.3",
        pubkeyPem: kp.publicKey,
        env: { RELEASE_MANIFEST_SIGNING_KEY: otherKp.privateKey },
      }),
    ).toThrow(/does not match/);

    const signed = signReleaseManifests({
      dir,
      version: "1.2.3",
      pubkeyPem: kp.publicKey,
      env: { RELEASE_MANIFEST_SIGNING_KEY: kp.privateKey },
    });
    expect(signed.signatures).toEqual([sup.checksumsSig, sup.cargoSig, sup.spdxSig].sort());

    const pub = parseManifestPublicKey(kp.publicKey);
    for (const file of [sup.checksums, sup.spdx, sup.cargo]) {
      expect(() =>
        verifyManifestSignature({
          content: readFileSync(path.join(dir, file)),
          signature: readFileSync(path.join(dir, `${file}.sig`)),
          publicKey: pub,
          name: file,
        }),
      ).not.toThrow();
    }

    // Tampering with a signed file causes verification to fail closed
    writeFileSync(path.join(dir, sup.spdx), '{"spdxVersion":"SPDX-2.3","tampered":true}');
    expect(() =>
      verifyManifestSignature({
        content: readFileSync(path.join(dir, sup.spdx)),
        signature: readFileSync(path.join(dir, sup.spdxSig)),
        publicKey: pub,
        name: sup.spdx,
      }),
    ).toThrow(/does not verify/);
  });
});
