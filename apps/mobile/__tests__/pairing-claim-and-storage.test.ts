import crypto from "node:crypto";
import { describe, expect, it } from "vitest";
import type { DevicePublicKeys } from "@waylode/crypto";
import {
  PAIRING_CLAIM_PATH,
  claimDesktopPairing,
  type PairingClaimCryptoFacade,
} from "../src/client/pairingClaim";
import {
  utf8ToBase64,
  type PairedRelayHost,
  type RelayFetchImpl,
} from "../src/client/noiseRelayTransport";
import {
  PAIRING_QR_MAX_TTL_MS,
  deriveSafetyCodeFromHostKey,
  parsePairingQrPayload,
  type DeviceCertificateV2,
  type PairingQrPayload,
} from "../src/protocol/types";
import {
  createPairedHostStorage,
  validatePairedRelayHost,
} from "../src/state/pairedHostStorage";

const NOW_MS = 1_800_000_000_000;
const NOW_SEC = Math.floor(NOW_MS / 1000);

const HOST_X25519_PUB_B64 = Buffer.alloc(32, 0x3a).toString("base64");
const HOST_ED25519_PUB_B64 = Buffer.alloc(32, 0x1b).toString("base64");

const MOCK_DEVICE_KEYS: DevicePublicKeys = {
  device_id: "mob-iphone-16",
  ed25519_pub_b64: Buffer.alloc(32, 0x2c).toString("base64"),
  x25519_pub_b64: Buffer.alloc(32, 0x4d).toString("base64"),
  approval_pub_p256_b64: Buffer.alloc(65, 0x04).toString("base64"),
  hardware_backed: true,
  key_storage_backend: "ios_secure_enclave",
};

function makeQr(overrides: Partial<PairingQrPayload> = {}): PairingQrPayload {
  const hostKey = overrides.host_x25519_pub_b64 ?? HOST_X25519_PUB_B64;
  return {
    v: 1,
    host_id: "host-macbook-pro",
    relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    host_x25519_pub_b64: hostKey,
    pairing_token: Buffer.alloc(24, 0x5e).toString("base64url"),
    safety_code: deriveSafetyCodeFromHostKey(hostKey),
    expires_at_ms: NOW_MS + 5 * 60_000,
    ...overrides,
  };
}

function makeHostCert(overrides: Partial<DeviceCertificateV2> = {}): DeviceCertificateV2 {
  return {
    version: 2,
    device_id: "host-macbook-pro",
    kind: "desktop",
    name: "MacBook Pro",
    ed25519_pub_b64: HOST_ED25519_PUB_B64,
    x25519_pub_b64: HOST_X25519_PUB_B64,
    created_at: NOW_SEC - 60,
    expires_at: NOW_SEC + 86_400,
    identity_sig_b64: "hostCertIdentitySig==",
    ...overrides,
  };
}

function makeMobileCert(overrides: Partial<DeviceCertificateV2> = {}): DeviceCertificateV2 {
  return {
    version: 2,
    device_id: MOCK_DEVICE_KEYS.device_id,
    kind: "mobile",
    name: "Waylode Mobile",
    ed25519_pub_b64: MOCK_DEVICE_KEYS.ed25519_pub_b64,
    x25519_pub_b64: MOCK_DEVICE_KEYS.x25519_pub_b64,
    approval_pub_p256_b64: MOCK_DEVICE_KEYS.approval_pub_p256_b64,
    created_at: NOW_SEC - 60,
    expires_at: NOW_SEC + 86_400,
    identity_sig_b64: "mobileCertIdentitySig==",
    ...overrides,
  };
}

const MOCK_CRYPTO: PairingClaimCryptoFacade = {
  async signRelayRequest(_method, _uri, timestampMs) {
    return {
      "X-GitPulse-Device": MOCK_DEVICE_KEYS.device_id,
      "X-GitPulse-Timestamp": String(timestampMs),
      "X-GitPulse-Signature": "signedClaimRequest==",
    };
  },
};

describe("Key-derived pairing safety code", () => {
  it("matches Node crypto SHA-256 domain-separated derivation deterministically", () => {
    const rawKey = Buffer.alloc(32, 0x3a);
    const digest = crypto
      .createHash("sha256")
      .update(Buffer.from("gitpulse-pairing-safety-code/v1\0", "utf8"))
      .update(rawKey)
      .digest();
    const expectedNum = digest.readUInt32BE(0) % 1_000_000;
    const digits = String(expectedNum).padStart(6, "0");
    const expected = `${digits.slice(0, 3)}-${digits.slice(3, 6)}`;

    expect(deriveSafetyCodeFromHostKey(rawKey.toString("base64"))).toBe(expected);
  });

  it("changes when host_x25519_pub_b64 changes and rejects mismatched QR payloads", () => {
    const keyA = Buffer.alloc(32, 0x11).toString("base64");
    const keyB = Buffer.alloc(32, 0x22).toString("base64");
    const codeA = deriveSafetyCodeFromHostKey(keyA);
    const codeB = deriveSafetyCodeFromHostKey(keyB);
    expect(codeA).not.toBe(codeB);

    const tamperedQr = JSON.stringify({
      ...makeQr({ host_x25519_pub_b64: keyB, safety_code: codeA }),
    });
    expect(() => parsePairingQrPayload(tamperedQr, NOW_MS)).toThrow(/key-derived safety code/);
  });
});

describe("Single-step pairing claim (POST /v1/enrolments/claim)", () => {
  it("submits one authenticated claim with public keys only and returns PairedRelayHost", async () => {
    const calls: Array<{ url: string; method: string; headers: Record<string, string>; body?: string }> =
      [];
    const hostCert = makeHostCert();
    const mobileCert = makeMobileCert();

    const fetchImpl: RelayFetchImpl = async (url, init) => {
      calls.push({ url, method: init.method, headers: init.headers, body: init.body });
      return {
        ok: true,
        status: 200,
        async json() {
          return {
            host_certificate_b64: utf8ToBase64(JSON.stringify(hostCert)),
            device_certificate_b64: utf8ToBase64(JSON.stringify(mobileCert)),
          };
        },
      };
    };

    const qr = makeQr();
    const paired = await claimDesktopPairing({
      qr,
      deviceKeys: MOCK_DEVICE_KEYS,
      deviceName: "iPhone 16 Pro",
      fetchImpl,
      crypto: MOCK_CRYPTO,
      now: () => NOW_MS,
    });

    // Single-step claim only — no GET /v1/enrolments/self polling
    expect(calls).toHaveLength(1);
    expect(calls[0]!.url).toBe(`https://relay.gitpulse.dev${PAIRING_CLAIM_PATH}`);
    expect(calls[0]!.method).toBe("POST");
    expect(calls[0]!.headers["X-GitPulse-Device"]).toBe(MOCK_DEVICE_KEYS.device_id);
    expect(calls[0]!.headers["X-GitPulse-Signature"]).toBe("signedClaimRequest==");

    const sentBody = JSON.parse(calls[0]!.body!) as Record<string, unknown>;
    expect(sentBody.host_id).toBe("host-macbook-pro");
    expect(sentBody.pairing_token).toBe(qr.pairing_token);
    expect(sentBody.safety_code).toBe(qr.safety_code);
    expect(sentBody.device).toMatchObject({
      device_id: MOCK_DEVICE_KEYS.device_id,
      kind: "mobile",
      ed25519_pub_b64: MOCK_DEVICE_KEYS.ed25519_pub_b64,
      x25519_pub_b64: MOCK_DEVICE_KEYS.x25519_pub_b64,
      approval_pub_p256_b64: MOCK_DEVICE_KEYS.approval_pub_p256_b64,
    });

    expect(paired).toEqual<PairedRelayHost>({
      hostId: "host-macbook-pro",
      hostLabel: "MacBook Pro",
      relayUrl: qr.relay_url,
      remoteCertJson: JSON.stringify(hostCert),
      deviceCertJson: JSON.stringify(mobileCert),
    });
  });

  it("fails closed when the returned host cert X25519 key does not match the QR key", async () => {
    const forgedHostCert = makeHostCert({
      x25519_pub_b64: Buffer.alloc(32, 0x99).toString("base64"),
    });
    const fetchImpl: RelayFetchImpl = async () => ({
      ok: true,
      status: 200,
      async json() {
        return {
          host_certificate: forgedHostCert,
          device_certificate: makeMobileCert(),
        };
      },
    });

    await expect(
      claimDesktopPairing({
        qr: makeQr(),
        deviceKeys: MOCK_DEVICE_KEYS,
        fetchImpl,
        crypto: MOCK_CRYPTO,
        now: () => NOW_MS,
      }),
    ).rejects.toThrow(/x25519_pub_b64 does not match/i);
  });

  it("rejects expired QR payloads or payloads exceeding PAIRING_QR_MAX_TTL_MS before hitting network", async () => {
    let networkCalled = false;
    const fetchImpl: RelayFetchImpl = async () => {
      networkCalled = true;
      throw new Error("should not be called");
    };

    await expect(
      claimDesktopPairing({
        qr: makeQr({ expires_at_ms: NOW_MS - 1 }),
        deviceKeys: MOCK_DEVICE_KEYS,
        fetchImpl,
        crypto: MOCK_CRYPTO,
        now: () => NOW_MS,
      }),
    ).rejects.toThrow(/expired/i);

    await expect(
      claimDesktopPairing({
        qr: makeQr({ expires_at_ms: NOW_MS + PAIRING_QR_MAX_TTL_MS + 1 }),
        deviceKeys: MOCK_DEVICE_KEYS,
        fetchImpl,
        crypto: MOCK_CRYPTO,
        now: () => NOW_MS,
      }),
    ).rejects.toThrow(/10-minute/i);

    expect(networkCalled).toBe(false);
  });
});

describe("PairedRelayHost persistence (Opus M2 public-only)", () => {
  it("saves, loads, and clears PairedRelayHost across restarts", async () => {
    const store = new Map<string, string>();
    const storage = createPairedHostStorage({
      getItem: async (k) => store.get(k) ?? null,
      setItem: async (k, v) => {
        store.set(k, v);
      },
      removeItem: async (k) => {
        store.delete(k);
      },
    });

    expect(await storage.load()).toBeNull();

    const host: PairedRelayHost = {
      hostId: "host-macbook-pro",
      hostLabel: "MacBook Pro",
      relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      remoteCertJson: JSON.stringify(makeHostCert()),
      deviceCertJson: JSON.stringify(makeMobileCert()),
    };
    await storage.save(host);

    const reloaded = await storage.load();
    expect(reloaded).toEqual(host);

    await storage.clear();
    expect(await storage.load()).toBeNull();
  });

  it("rejects private key material or insecure relay URLs in PairedRelayHost", () => {
    expect(() =>
      validatePairedRelayHost({
        hostId: "host-1",
        remoteCertJson: "{}",
        private_key_b64: "LEAKED",
      }),
    ).toThrow(/Opus M2/i);

    expect(() =>
      validatePairedRelayHost({
        hostId: "host-1",
        relayUrl: "ws://attacker.example/v1/tunnel/ws",
        remoteCertJson: "{}",
      }),
    ).toThrow(/SECURITY VIOLATION/i);
  });
});
