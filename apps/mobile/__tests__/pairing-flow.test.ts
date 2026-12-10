import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  __setWaylodeCryptoBindingForTests,
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeWaylodeCryptoBinding,
} from "../modules/waylode-crypto/src/index";
import { ControlPlaneClient } from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  type PairedRelayHost,
  type RawCarrierSocketLike,
  type RelayFetchImpl,
} from "../src/client/noiseRelayTransport";
import {
  executePairingWithBundle,
  executeUnpairHost,
  PAIRING_REDEEM_PATH,
  redeemPairingBundle,
} from "../src/client/pairingClient";
import {
  derivePairingSafetyCode,
  parsePairingQrPayload,
  type PairingQrPayload,
} from "../src/protocol/types";
import {
  __setSecureStoreAdapterForTests,
  createPairedHostStore,
  PAIRED_HOST_STORAGE_KEY,
  type SecureStoreAdapter,
} from "../src/state/pairedHostStore";

const MOBILE_ROOT = path.resolve(__dirname, "..");
const NOW_MS = 1_800_000_000_000;
const NOW_SEC = Math.floor(NOW_MS / 1000);

const HOST_X25519_PUB = Buffer.alloc(32, 0x11).toString("base64");
const HOST_ED25519_PUB = Buffer.alloc(32, 0x22).toString("base64");
const ACCOUNT_ID_PUB = Buffer.alloc(32, 0x33).toString("base64");
const MOBILE_ED25519_PUB = Buffer.alloc(32, 0x44).toString("base64");
const MOBILE_X25519_PUB = Buffer.alloc(32, 0x55).toString("base64");
const SIG_64 = Buffer.alloc(64, 0x66).toString("base64");

function makeDeviceKeys(overrides: Partial<DevicePublicKeys> = {}): DevicePublicKeys {
  return {
    device_id: "ios-mobile-1",
    ed25519_pub_b64: MOBILE_ED25519_PUB,
    x25519_pub_b64: MOBILE_X25519_PUB,
    approval_pub_p256_b64: Buffer.alloc(65, 0x04).toString("base64"),
    hardware_backed: true,
    key_storage_backend: "ios_secure_enclave",
    ...overrides,
  };
}

function makeHostCertJson(overrides: Record<string, unknown> = {}): string {
  return JSON.stringify({
    version: 2,
    device_id: "host-mac-1",
    kind: "desktop",
    name: "MacBook Pro Studio",
    ed25519_pub_b64: HOST_ED25519_PUB,
    x25519_pub_b64: HOST_X25519_PUB,
    created_at: NOW_SEC - 60,
    expires_at: NOW_SEC + 7 * 24 * 3600,
    identity_sig_b64: SIG_64,
    ...overrides,
  });
}

function makeMobileCertJson(overrides: Record<string, unknown> = {}): string {
  return JSON.stringify({
    version: 2,
    device_id: "ios-mobile-1",
    kind: "mobile",
    name: "Waylode Mobile",
    ed25519_pub_b64: MOBILE_ED25519_PUB,
    x25519_pub_b64: MOBILE_X25519_PUB,
    approval_pub_p256_b64: Buffer.alloc(65, 0x04).toString("base64"),
    created_at: NOW_SEC - 10,
    expires_at: NOW_SEC + 7 * 24 * 3600,
    identity_sig_b64: SIG_64,
    ...overrides,
  });
}

function makeV2Bundle(overrides: Record<string, unknown> = {}): PairingQrPayload {
  const raw = JSON.stringify({
    v: 2,
    host_id: "host-mac-1",
    host_label: "MacBook Pro Studio",
    relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    host_x25519_pub_b64: HOST_X25519_PUB,
    account_identity_pub_ed25519_b64: ACCOUNT_ID_PUB,
    host_cert_json: makeHostCertJson(),
    pairing_token: Buffer.alloc(24, 0x77).toString("base64url"),
    bundle_sig_b64: SIG_64,
    expires_at_ms: NOW_MS + 5 * 60_000,
    ...overrides,
  });
  return parsePairingQrPayload(raw, NOW_MS);
}

function createInMemorySecureStore(): {
  adapter: SecureStoreAdapter;
  backing: Map<string, string>;
} {
  const backing = new Map<string, string>();
  return {
    backing,
    adapter: {
      async getItemAsync(key) {
        return backing.get(key) ?? null;
      },
      async setItemAsync(key, value) {
        backing.set(key, value);
      },
      async deleteItemAsync(key) {
        backing.delete(key);
      },
    },
  };
}

function createPinnedKeyNativeBinding(): {
  binding: NativeWaylodeCryptoBinding;
  getPinnedKey: () => string | null;
} {
  let pinnedKey: string | null = null;
  const binding: NativeWaylodeCryptoBinding = {
    async ensureDeviceKeys() {
      return makeDeviceKeys();
    },
    async setPinnedAccountIdentityPub(identityPubB64: string) {
      if (pinnedKey !== null) {
        throw new Error(
          "Account identity key is already pinned; call clearPinnedAccountIdentityPub first.",
        );
      }
      pinnedKey = identityPubB64;
    },
    async clearPinnedAccountIdentityPub() {
      pinnedKey = null;
    },
    async hashCanonical() {
      return "a".repeat(64);
    },
    async renderCanonicalToolInput(_t, json) {
      return json;
    },
    async signRelayRequest(method, uri, ts) {
      return {
        "X-GitPulse-Device": "ios-mobile-1",
        "X-GitPulse-Timestamp": String(ts),
        "X-GitPulse-Signature": `sig-${method}-${uri}`,
      };
    },
    async openPreview() {
      return { ticket_id: "t-1", title: "T", subtitle: "S", body: "B" };
    },
    async tunnelInitiatorNew() {
      if (!pinnedKey) {
        throw new Error("Pinned account IdentityKey pubkey missing");
      }
      return { session_id: "sess-1", handshake_init_b64: "initB64==" };
    },
    async tunnelHandshakeComplete(sessionId) {
      return { session_id: sessionId, handshake_hash_b64: "hashB64==" };
    },
    async tunnelEncrypt(_sessionId, pt) {
      return pt;
    },
    async tunnelDecrypt(_sessionId, ct) {
      return ct;
    },
    async tunnelClose() {},
    async presentApprovalSheet() {
      return { status: "cancelled" };
    },
    async presentSteeringConfirmSheet() {
      return { status: "cancelled" };
    },
    async signDenyDecision(req) {
      return {
        host_id: req.host_id,
        ticket_id: req.ticket_id,
        input_sha256: req.input_sha256,
        decision: req.decision,
        nonce: "n-1",
        issued_at: NOW_SEC,
        expires_at: req.expires_at,
        device_id: "ios-mobile-1",
        sig_p256_der_b64: "sig==",
      };
    },
    async verifyApprovalDecision() {
      if (!pinnedKey) {
        throw new Error("Pinned account IdentityKey pubkey missing");
      }
      return "allow_once";
    },
    async authenticateBiometricStepUp() {
      return { ok: true, attested_at_ms: NOW_MS };
    },
  };
  return {
    binding,
    getPinnedKey: () => pinnedKey,
  };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
  __setSecureStoreAdapterForTests(null);
});

describe("v2 signed QR pairing bundle & local safety-code derivation", () => {
  it("matches Node FIPS SHA-256 reference for derivePairingSafetyCode", () => {
    const derived = derivePairingSafetyCode(HOST_X25519_PUB, ACCOUNT_ID_PUB);
    const hash = crypto
      .createHash("sha256")
      .update(Buffer.from("gitpulse-pairing-safety-code/v2\0", "utf8"))
      .update(Buffer.from(HOST_X25519_PUB, "base64"))
      .update(Buffer.from(ACCOUNT_ID_PUB, "base64"))
      .digest();
    const expectedDigits = String(hash.readUInt32BE(0) % 1_000_000).padStart(6, "0");
    const expected = `${expectedDigits.slice(0, 3)}-${expectedDigits.slice(3, 6)}`;
    expect(derived).toBe(expected);
  });

  it("rejects v1 payloads and tampered host_cert_json bindings", () => {
    expect(() =>
      parsePairingQrPayload(
        JSON.stringify({
          v: 1,
          host_id: "host-mac-1",
          relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
          host_x25519_pub_b64: HOST_X25519_PUB,
          pairing_token: Buffer.alloc(16, 1).toString("base64url"),
          safety_code: "123-456",
          expires_at_ms: NOW_MS + 60_000,
        }),
        NOW_MS,
      ),
    ).toThrow(/v1 lacks cryptographic safety-code verification/i);

    expect(() =>
      makeV2Bundle({
        host_cert_json: makeHostCertJson({ device_id: "wrong-host" }),
      }),
    ).toThrow(/device_id does not match host_id/i);

    expect(() =>
      makeV2Bundle({
        host_cert_json: makeHostCertJson({
          x25519_pub_b64: Buffer.alloc(32, 0x99).toString("base64"),
        }),
      }),
    ).toThrow(/x25519_pub_b64 does not match/i);

    expect(() =>
      makeV2Bundle({
        host_cert_json: makeHostCertJson({ expires_at: NOW_SEC - 1 }),
      }),
    ).toThrow(/DeviceCertificate has expired/i);

    expect(() =>
      makeV2Bundle({
        private_key: "NEVER_ALLOWED",
      }),
    ).toThrow(/Opus M2/i);
  });
});

describe("Native pinned account identity key guards (iOS & Android)", () => {
  it("validates 32-byte key length and rejects overwrites until cleared", async () => {
    const { binding, getPinnedKey } = createPinnedKeyNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    await expect(
      WaylodeCrypto.setPinnedAccountIdentityPub(Buffer.alloc(16, 1).toString("base64")),
    ).rejects.toThrow(/32 bytes/i);

    await WaylodeCrypto.setPinnedAccountIdentityPub(ACCOUNT_ID_PUB);
    expect(getPinnedKey()).toBe(ACCOUNT_ID_PUB);

    await expect(
      WaylodeCrypto.setPinnedAccountIdentityPub(Buffer.alloc(32, 0xaa).toString("base64")),
    ).rejects.toThrow(/already pinned/i);

    await WaylodeCrypto.clearPinnedAccountIdentityPub();
    expect(getPinnedKey()).toBeNull();

    const nextKey = Buffer.alloc(32, 0xaa).toString("base64");
    await WaylodeCrypto.setPinnedAccountIdentityPub(nextKey);
    expect(getPinnedKey()).toBe(nextKey);
  });

  it("exposes setPinnedAccountIdentityPub and clearPinnedAccountIdentityPub in iOS Swift and Android Kotlin sources", () => {
    const swiftSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "modules/waylode-crypto/ios/WaylodeCryptoModule.swift"),
      "utf8",
    );
    expect(swiftSrc).toContain('AsyncFunction("setPinnedAccountIdentityPub")');
    expect(swiftSrc).toContain('AsyncFunction("clearPinnedAccountIdentityPub")');
    expect(swiftSrc).toContain("errSecDuplicateItem");
    expect(swiftSrc).toContain("keyData.count == 32");

    const ktModuleSrc = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeCryptoModule.kt",
      ),
      "utf8",
    );
    expect(ktModuleSrc).toContain('AsyncFunction("setPinnedAccountIdentityPub")');
    expect(ktModuleSrc).toContain('AsyncFunction("clearPinnedAccountIdentityPub")');
    expect(ktModuleSrc).toContain("keyBytes.size == 32");

    const ktBridgeSrc = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeRustBridge.kt",
      ),
      "utf8",
    );
    expect(ktBridgeSrc).toContain("fun setPinnedAccountIdentityPub");
    expect(ktBridgeSrc).toContain("fun clearPinnedAccountIdentityPub");
    expect(ktBridgeSrc).toContain("account_identity_pub_ed25519_v1");
    expect(ktBridgeSrc).toContain("prefs.contains(ACCOUNT_IDENTITY_PUB_KEY)");
  });
});

describe("expo-secure-store PairedRelayHost persistence", () => {
  it("persists, hydrates, and clears PairedRelayHost while rejecting raw key material", async () => {
    const { adapter, backing } = createInMemorySecureStore();
    const store = createPairedHostStore(adapter);

    expect(await store.loadPairedHost()).toBeNull();

    const host: PairedRelayHost = {
      hostId: "host-mac-1",
      hostLabel: "MacBook Pro Studio",
      relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      remoteCertJson: makeHostCertJson(),
      deviceCertJson: makeMobileCertJson(),
    };
    await store.savePairedHost(host);
    expect(backing.has(PAIRED_HOST_STORAGE_KEY)).toBe(true);

    // Simulates app restart hydrating from expo-secure-store
    const reloaded = await store.loadPairedHost();
    expect(reloaded).toEqual(host);

    // Rejects private key fields before entering secure storage
    await expect(
      store.savePairedHost({
        ...host,
        ed25519_seed: "LEAKED",
      } as unknown as PairedRelayHost),
    ).rejects.toThrow(/Opus M2/i);

    // Corrupt storage fails closed to null
    backing.set(PAIRED_HOST_STORAGE_KEY, "{not-valid-json");
    expect(await store.loadPairedHost()).toBeNull();

    await store.clearPairedHost();
    expect(backing.has(PAIRED_HOST_STORAGE_KEY)).toBe(false);
  });
});

describe("Single-shot pairing redemption, Noise IK connect, and unpair cleanup", () => {
  it("redeems pairing_token in one signed HTTP call, pins native key, persists host, and opens Noise IK tunnel", async () => {
    const { binding, getPinnedKey } = createPinnedKeyNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    const { adapter, backing } = createInMemorySecureStore();
    const store = createPairedHostStore(adapter);
    const bundle = makeV2Bundle();
    const deviceKeys = makeDeviceKeys();

    const fetchCalls: Array<{ url: string; method: string; headers: Record<string, string>; body?: string }> = [];
    const fetchImpl: RelayFetchImpl = async (url, init) => {
      fetchCalls.push({ url, method: init.method, headers: init.headers, body: init.body });
      if (url.endsWith(PAIRING_REDEEM_PATH)) {
        return {
          ok: true,
          status: 200,
          async json() {
            return {
              device_cert_json: makeMobileCertJson(),
              host_label: "MacBook Pro Studio",
            };
          },
        };
      }
      if (url.endsWith("/v1/identity/revocations")) {
        return {
          ok: true,
          status: 200,
          async json() {
            return {
              version: 1,
              issued_at: NOW_SEC - 10,
              expires_at: NOW_SEC + 3600,
              revoked_device_ids: [],
              identity_sig_b64: SIG_64,
            };
          },
        };
      }
      return { ok: false, status: 404, async json() { return { error: "not_found" }; } };
    };

    const pairedHost = await executePairingWithBundle({
      bundle,
      confirmedSafetyCode: bundle.safety_code,
      deviceKeys,
      store,
      fetchImpl,
      now: () => NOW_MS,
    });

    // Single HTTP round-trip to /v1/pairing/redeem with Ed25519 relay signature headers
    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0]!.url).toBe("https://relay.gitpulse.dev/v1/pairing/redeem");
    expect(fetchCalls[0]!.method).toBe("POST");
    expect(fetchCalls[0]!.headers["X-GitPulse-Device"]).toBe("ios-mobile-1");
    expect(fetchCalls[0]!.headers["X-GitPulse-Signature"]).toContain("POST-/v1/pairing/redeem");

    // Native key pinned and host persisted
    expect(getPinnedKey()).toBe(ACCOUNT_ID_PUB);
    expect(await store.loadPairedHost()).toEqual(pairedHost);

    // Open Noise IK tunnel via ControlPlaneClient.connect() using hydrated host + pinned key
    let rawWs: RawCarrierSocketLike | null = null;
    const sentFrames: string[] = [];
    const hydratedHost = await store.loadPairedHost();
    const transport = createNoiseRelayTransport({
      relayBaseUrl: hydratedHost!.relayUrl!,
      getDeviceId: () => deviceKeys.device_id,
      getPairedHost: () => hydratedHost,
      getHostEpoch: () => 0,
      fetchImpl,
      now: () => NOW_MS,
      createRawSocket: () => {
        rawWs = {
          send(data) {
            sentFrames.push(data);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        return rawWs;
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: hydratedHost!.relayUrl!,
      deviceId: deviceKeys.device_id,
      transport,
    });

    client.connect();
    await vi.waitFor(() => expect(rawWs).not.toBeNull());
    rawWs!.onopen?.();
    await vi.waitFor(() =>
      expect(sentFrames.some((f) => JSON.parse(f).type === "noise_ik_init")).toBe(true),
    );
    rawWs!.onmessage?.({
      data: JSON.stringify({
        type: "noise_ik_resp",
        stream_id: "host-mac-1:0",
        handshake_resp_b64: "respB64==",
      }),
    });
    await vi.waitFor(() => expect(client.getState().connectionState).toBe("connected"));

    // Unpair disconnects client, deletes secure-store entry, and clears native pinned key
    await executeUnpairHost({
      disconnect: () => client.disconnect(),
      store,
    });
    expect(client.getState().connectionState).toBe("disconnected");
    expect(backing.has(PAIRED_HOST_STORAGE_KEY)).toBe(false);
    expect(getPinnedKey()).toBeNull();
  });

  it("rolls back native pinned key if expo-secure-store save fails", async () => {
    const { binding, getPinnedKey } = createPinnedKeyNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    const failingStore = createPairedHostStore({
      async getItemAsync() {
        return null;
      },
      async setItemAsync() {
        throw new Error("Keychain write failure");
      },
      async deleteItemAsync() {},
    });

    const bundle = makeV2Bundle();
    const fetchImpl: RelayFetchImpl = async () => ({
      ok: true,
      status: 200,
      async json() {
        return { device_cert_json: makeMobileCertJson() };
      },
    });

    await expect(
      executePairingWithBundle({
        bundle,
        confirmedSafetyCode: bundle.safety_code,
        deviceKeys: makeDeviceKeys(),
        store: failingStore,
        fetchImpl,
        now: () => NOW_MS,
      }),
    ).rejects.toThrow(/Keychain write failure/);

    expect(getPinnedKey()).toBeNull();
  });

  it("fails closed when safety code mismatches or bundle expires before redemption", async () => {
    const { binding } = createPinnedKeyNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);
    const bundle = makeV2Bundle();
    const fetchSpy = vi.fn<RelayFetchImpl>();

    await expect(
      redeemPairingBundle({
        bundle,
        confirmedSafetyCode: "999-999",
        deviceKeys: makeDeviceKeys(),
        fetchImpl: fetchSpy,
        now: () => NOW_MS,
      }),
    ).rejects.toThrow(/Safety code mismatch/i);

    await expect(
      redeemPairingBundle({
        bundle,
        confirmedSafetyCode: bundle.safety_code,
        deviceKeys: makeDeviceKeys(),
        fetchImpl: fetchSpy,
        now: () => bundle.expires_at_ms + 1,
      }),
    ).rejects.toThrow(/expired/i);

    expect(fetchSpy).not.toHaveBeenCalled();
  });
});
