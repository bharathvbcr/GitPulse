import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildMobileAppConfig,
  PLACEHOLDER_UPDATES_URL_UUID,
  validateMobileAppConfig,
  WAYLODE_CODE_SIGNING_CERT_PATH,
} from "../app.config";
import {
  assertSecureRelayUrl,
  setActiveRelayMdmPolicy,
} from "../src/client/noiseRelayTransport";

const MOBILE_ROOT = path.resolve(__dirname, "..");

afterEach(() => {
  setActiveRelayMdmPolicy(null);
});

describe("OTA X.509 certificate provisioning and release validation", () => {
  it("commits a valid public X.509 PEM certificate with zero private key material", () => {
    const certPath = path.resolve(MOBILE_ROOT, WAYLODE_CODE_SIGNING_CERT_PATH);
    expect(fs.existsSync(certPath)).toBe(true);
    const pem = fs.readFileSync(certPath, "utf8");
    expect(pem).toContain("-----BEGIN CERTIFICATE-----");
    expect(pem).toContain("-----END CERTIFICATE-----");
    expect(pem).not.toContain("PRIVATE KEY");
  });

  it("rejects missing, malformed, or private-key-bearing OTA certificates", () => {
    const base = buildMobileAppConfig({});
    expect(() =>
      validateMobileAppConfig({
        ...base,
        updates: {
          ...base.updates,
          codeSigningCertificate: "./certificates/does-not-exist.pem",
        },
      }),
    ).toThrow(/not found/i);

    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "waylode-ota-cert-"));
    try {
      const badPem = path.join(tmpDir, "bad.pem");
      fs.writeFileSync(badPem, "not a certificate\n", "utf8");
      expect(() =>
        validateMobileAppConfig({
          ...base,
          updates: { ...base.updates, codeSigningCertificate: badPem },
        }),
      ).toThrow(/not a valid PEM X\.509 certificate/i);

      const leakedKey = path.join(tmpDir, "cert-with-key.pem");
      fs.writeFileSync(
        leakedKey,
        "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----\nBBB\n-----END PRIVATE KEY-----\n",
        "utf8",
      );
      expect(() =>
        validateMobileAppConfig({
          ...base,
          updates: { ...base.updates, codeSigningCertificate: leakedKey },
        }),
      ).toThrow(/private key/i);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("rejects zero-UUID placeholder updates.url in release builds and accepts real https:// URLs", () => {
    const base = buildMobileAppConfig({});
    expect(base.updates.url).toContain(PLACEHOLDER_UPDATES_URL_UUID);

    expect(() => validateMobileAppConfig(base, { release: true })).toThrow(
      /zero-UUID updates\.url/i,
    );

    expect(() =>
      validateMobileAppConfig(
        {
          ...base,
          updates: {
            ...base.updates,
            url: "https://u.expo.dev/11111111-2222-3333-4444-555555555555",
          },
        },
        { release: true },
      ),
    ).not.toThrow();
  });
});

describe("MDM relay-only mode and allowed_relay_origins in assertSecureRelayUrl", () => {
  it("allows corporate relay origins (https:// and wss://) and blocks non-allowlisted relays", () => {
    const policy = {
      relay_only_mode: true,
      allowed_relay_origins: ["https://relay.corp.example.com"],
    };

    expect(
      assertSecureRelayUrl("https://relay.corp.example.com/v1/devices/enroll", policy).hostname,
    ).toBe("relay.corp.example.com");
    expect(
      assertSecureRelayUrl("wss://relay.corp.example.com/v1/tunnel/ws", policy).hostname,
    ).toBe("relay.corp.example.com");

    expect(() =>
      assertSecureRelayUrl("https://rogue.example.net/v1/tunnel/ws", policy),
    ).toThrow(/MDM.*allowed_relay_origins/i);
    expect(() =>
      assertSecureRelayUrl("wss://relay.waylode.dev/v1/tunnel/ws", policy),
    ).toThrow(/MDM.*allowed_relay_origins/i);
  });

  it("forbids cleartext loopback relays when relay_only_mode is active", () => {
    setActiveRelayMdmPolicy({
      relay_only_mode: true,
      allowed_relay_origins: ["https://relay.corp.example.com"],
    });

    expect(() => assertSecureRelayUrl("http://127.0.0.1:8787")).toThrow(/MDM.*Cleartext/i);
    expect(() => assertSecureRelayUrl("ws://localhost:8787/v1/tunnel/ws")).toThrow(
      /MDM.*Cleartext/i,
    );
  });

  it("preserves unmanaged loopback dev behavior when no MDM policy is active", () => {
    setActiveRelayMdmPolicy(null);
    expect(assertSecureRelayUrl("http://127.0.0.1:8787").hostname).toBe("127.0.0.1");
    expect(assertSecureRelayUrl("https://relay.example.com").hostname).toBe("relay.example.com");
  });
});
