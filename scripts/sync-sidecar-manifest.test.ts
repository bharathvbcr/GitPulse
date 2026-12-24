import crypto from "node:crypto";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  assertRequestedRelease,
  buildDistManifest,
  canonicalSidecarManifestPayload,
  parseVerifyingKey,
  readVendoredSchemas,
  trustedKeys,
  validateDistManifest,
  verifyAndConvertSignedManifest,
} from "./sync-sidecar-manifest.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function makeEd25519Pair() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync("ed25519");
  const publicPem = publicKey.export({ type: "spki", format: "pem" }).toString();
  const spkiDer = publicKey.export({ type: "spki", format: "der" });
  const rawPublic = spkiDer.subarray(spkiDer.length - 32);
  return {
    privateKey,
    publicPem,
    publicHex: rawPublic.toString("hex"),
    publicBase64: rawPublic.toString("base64"),
  };
}

function signManifest<
  T extends Parameters<typeof canonicalSidecarManifestPayload>[0],
>(manifest: T, privateKey: crypto.KeyObject): T & { signature: string } {
  const payload = canonicalSidecarManifestPayload(manifest);
  const sig = crypto.sign(null, payload, privateKey);
  return { ...manifest, signature: sig.toString("base64") };
}

describe("sync-sidecar-manifest", () => {
  const vendored = readVendoredSchemas(REPO_ROOT);

  it("validates the committed waylode-dist-manifest.json against vendored schemas", () => {
    const committed = JSON.parse(
      readFileSync(path.join(REPO_ROOT, "waylode-dist-manifest.json"), "utf8"),
    );
    expect(() => validateDistManifest(committed, vendored)).not.toThrow();
    expect(committed.expected_schemas).toEqual({
      devmap_store_schema: vendored.devmap_store_schema,
      dc_store_schema: vendored.dc_store_schema,
      workbench_schema: vendored.workbench_schema,
    });
  });

  it("verifies signed devmap and manvi manifests (PEM, base64, and hex keys) and writes lockfile", () => {
    const { privateKey, publicPem, publicHex, publicBase64 } = makeEd25519Pair();
    const shaA = "a".repeat(64);
    const shaB = "b".repeat(64);

    const devmapSigned = signManifest(
      {
        schema_version: 1,
        tool: "devmap",
        version: "v0.3.0",
        devmap_store_schema: vendored.devmap_store_schema,
        dc_store_schema: vendored.dc_store_schema,
        workbench_schema: vendored.workbench_schema,
        assets: [
          {
            target: "x86_64-pc-windows-msvc",
            asset_name: "devmap-cli-x86_64-pc-windows-msvc.zip",
            asset_url:
              "https://github.com/bharathvbcr/DevCouncil/releases/download/v0.3.0/devmap-cli-x86_64-pc-windows-msvc.zip",
            format: "zip",
            sha256: shaA,
          },
          {
            target: "aarch64-apple-darwin",
            asset_name: "devmap-cli-aarch64-apple-darwin.tar.xz",
            asset_url:
              "https://github.com/bharathvbcr/DevCouncil/releases/download/v0.3.0/devmap-cli-aarch64-apple-darwin.tar.xz",
            format: "tar.xz",
            sha256: shaB,
          },
        ],
      },
      privateKey,
    );

    const manviSigned = signManifest(
      {
        schema_version: 1,
        tool: "manvi",
        version: "v0.1.0",
        devmap_store_schema: vendored.devmap_store_schema,
        dc_store_schema: vendored.dc_store_schema,
        workbench_schema: vendored.workbench_schema,
        assets: [
          {
            target: "x86_64-unknown-linux-musl",
            asset_name: "manvi-v0.1.0-linux-amd64",
            asset_url:
              "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-linux-amd64",
            format: "raw",
            sha256: shaA,
          },
          {
            target: "aarch64-apple-darwin",
            asset_name: "manvi-v0.1.0-darwin-arm64",
            asset_url:
              "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-darwin-arm64",
            format: "raw",
            sha256: shaB,
          },
        ],
      },
      privateKey,
    );

    for (const keyRaw of [publicPem, publicHex, publicBase64]) {
      expect(parseVerifyingKey(keyRaw).asymmetricKeyType).toBe("ed25519");
      const dist = buildDistManifest({
        devmapSigned,
        manviSigned,
        publicKeyRaw: keyRaw,
        vendored,
      });
      expect(dist.sidecars.devmap?.version).toBe("v0.3.0");
      expect(dist.sidecars.devmap?.assets.map((a) => a.target)).toEqual([
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
      ]);
      expect(dist.sidecars.manvi?.version).toBe("v0.1.0");
      expect(dist.sidecars.manvi?.assets.map((a) => a.target)).toEqual([
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-musl",
      ]);
    }
  });

  it("refuses tampered payloads, wrong workbench_schema, non-HTTPS URLs, and Windows manvi", () => {
    const { privateKey, publicPem } = makeEd25519Pair();
    const goodSha = "c".repeat(64);
    const validManvi = signManifest(
      {
        schema_version: 1,
        tool: "manvi",
        version: "v0.1.0",
        devmap_store_schema: vendored.devmap_store_schema,
        dc_store_schema: vendored.dc_store_schema,
        workbench_schema: vendored.workbench_schema,
        assets: [
          {
            target: "x86_64-unknown-linux-musl",
            asset_name: "manvi-v0.1.0-linux-amd64",
            asset_url:
              "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-linux-amd64",
            format: "raw",
            sha256: goodSha,
          },
        ],
      },
      privateKey,
    );

    // Tampering with workbench_schema invalidates the Ed25519 signature.
    expect(() =>
      verifyAndConvertSignedManifest(
        { ...validManvi, workbench_schema: vendored.workbench_schema + 1 },
        { expectedTool: "manvi", publicKeyRaw: publicPem, vendored },
      ),
    ).toThrow(/signature verification failed/i);

    // Even properly signed, a mismatched workbench_schema is rejected.
    const badWbSigned = signManifest(
      { ...validManvi, workbench_schema: vendored.workbench_schema - 1 },
      privateKey,
    );
    expect(() =>
      verifyAndConvertSignedManifest(badWbSigned, {
        expectedTool: "manvi",
        publicKeyRaw: publicPem,
        vendored,
      }),
    ).toThrow(/workbench_schema/i);

    // Even properly signed, a Windows manvi entry is rejected.
    const winManviSigned = signManifest(
      {
        ...validManvi,
        assets: [
          {
            target: "x86_64-pc-windows-msvc",
            asset_name: "manvi-v0.1.0-windows-amd64.exe",
            asset_url:
              "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-windows-amd64.exe",
            format: "raw",
            sha256: goodSha,
          },
        ],
      },
      privateKey,
    );
    expect(() =>
      verifyAndConvertSignedManifest(winManviSigned, {
        expectedTool: "manvi",
        publicKeyRaw: publicPem,
        vendored,
      }),
    ).toThrow(/Windows manvi/i);

    // Non-HTTPS URL is rejected even if signed.
    const httpSigned = signManifest(
      {
        ...validManvi,
        assets: [
          {
            ...validManvi.assets[0],
            asset_url: validManvi.assets[0].asset_url.replace("https://", "http://"),
          },
        ],
      },
      privateKey,
    );
    expect(() =>
      verifyAndConvertSignedManifest(httpSigned, {
        expectedTool: "manvi",
        publicKeyRaw: publicPem,
        vendored,
      }),
    ).toThrow(/asset_url/i);
  });

  it("refuses a manifest of another release than the one asked for", () => {
    expect(() => assertRequestedRelease("manvi", { version: "v0.2.0" }, "v0.2.0")).not.toThrow();
    for (const manifest of [{ version: "v0.1.0" }, { version: "v0.2.0-rc.1" }, {}]) {
      expect(() => assertRequestedRelease("manvi", manifest, "v0.2.0")).toThrow(/not for the requested v0\.2\.0/);
    }
    const script = readFileSync(path.join(REPO_ROOT, "scripts/sync-sidecar-manifest.mjs"), "utf8");
    for (const tool of ["devmap", "manvi"]) {
      expect(script).toMatch(new RegExp(`${tool}Signed = await fetchHttpsJson\\(url\\);\\s+assertRequestedRelease\\("${tool}", ${tool}Signed, opts\\.${tool}Tag\\)`));
    }
  });

  it("accepts a manifest signed with either key while two are trusted, and with no other", () => {
    const keyA = makeEd25519Pair();
    const keyB = makeEd25519Pair();
    const publicKeys = [keyA.publicHex, keyB.publicHex].map((hex) => parseVerifyingKey(hex));

    const signedByB = signManifest(
      {
        schema_version: 1,
        tool: "manvi",
        version: "v0.1.0",
        devmap_store_schema: vendored.devmap_store_schema,
        dc_store_schema: vendored.dc_store_schema,
        workbench_schema: vendored.workbench_schema,
        assets: [
          {
            target: "x86_64-unknown-linux-musl",
            asset_name: "manvi-v0.1.0-linux-amd64",
            asset_url:
              "https://github.com/bharathvbcr/Manvi/releases/download/v0.1.0/manvi-v0.1.0-linux-amd64",
            format: "raw",
            sha256: "d".repeat(64),
          },
        ],
      },
      keyB.privateKey,
    );

    const pin = verifyAndConvertSignedManifest(signedByB, {
      expectedTool: "manvi",
      publicKeys,
      vendored,
    });
    expect(pin.version).toBe("v0.1.0");
    expect(() =>
      verifyAndConvertSignedManifest(signedByB, { expectedTool: "manvi", publicKeys: publicKeys.slice(0, 1), vendored }),
    ).toThrow(/signature verification failed/);

    // The same with the keys written as a list, as `--verifying-keys` takes them.
    const check = (list: string) =>
      verifyAndConvertSignedManifest(signedByB, { expectedTool: "manvi", publicKeys: trustedKeys(list), vendored });
    expect(check(`a=${keyA.publicHex},b=${keyB.publicBase64}`).version).toBe("v0.1.0");
    expect(() => check(`a=${keyA.publicHex}`)).toThrow(/signature verification failed/);
    expect(() => check(`a=${keyA.publicHex},a=${keyB.publicHex}`)).toThrow(/--verifying-keys cannot be read/);
    expect(() => check("-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----")).toThrow(/private key/i);
  });
});
