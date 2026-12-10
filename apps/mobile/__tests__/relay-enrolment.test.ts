import crypto from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import {
  __setWaylodeCryptoBindingForTests,
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeWaylodeCryptoBinding,
  type PinPairedHostParams,
  type PinnedPairedHostRecord,
} from "../modules/waylode-crypto/src/index";
import {
  ControlPlaneClient,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  base64ToUtf8,
  utf8ToBase64,
  type RelayFetchImpl,
} from "../src/client/noiseRelayTransport";
import {
  EnrolmentCancelledError,
  EnrolmentRejectedError,
  EnrolmentTimeoutError,
  enrolMobileDevice,
  type EnrolmentPhase,
} from "../src/client/relayEnrolment";
import {
  PAIRING_QR_MAX_TTL_MS,
  assertPairingSafetyCodeMatch,
  parsePairingQrPayload,
  type PairingQrPayload,
} from "../src/protocol/types";
import {
  completePairingAndPin,
  deriveRelayHeaderStatus,
  hydratePairedHostFromStorage,
  shouldAutoConnect,
  unpairAndClearHost,
} from "../src/state/ControlPlaneContext";

const NOW = 1_800_000_000_000;
const HOST_X25519_PUB_B64 = Buffer.alloc(32, 0x11).toString("base64");
const MOBILE_X25519_PUB_B64 = Buffer.alloc(32, 0x22).toString("base64");
const ACCOUNT_IDENTITY_PUB_B64 = Buffer.alloc(32, 0x33).toString("base64");
const OTHER_ACCOUNT_IDENTITY_PUB_B64 = Buffer.alloc(32, 0x44).toString("base64");

function deriveExpectedSafetyCode(hostPubB64: string, mobilePubB64: string): string {
  const hash = crypto.createHash("sha256");
  hash.update(Buffer.from("gitpulse-pairing-safety-code/v1\0", "utf8"));
  hash.update(Buffer.from(hostPubB64, "base64"));
  hash.update(Buffer.from(mobilePubB64, "base64"));
  const digest = hash.digest();
  const num = digest.readUInt32BE(0) % 1_000_000;
  return `${String(Math.floor(num / 1_000)).padStart(3, "0")}-${String(num % 1_000).padStart(3, "0")}`;
}

const DERIVED_SAFETY_CODE = deriveExpectedSafetyCode(HOST_X25519_PUB_B64, MOBILE_X25519_PUB_B64);

const DEVICE_KEYS: DevicePublicKeys = {
  device_id: "ios-mobile-1",
  ed25519_pub_b64: Buffer.alloc(32, 0x55).toString("base64"),
  x25519_pub_b64: MOBILE_X25519_PUB_B64,
  approval_pub_p256_b64: Buffer.alloc(65, 0x04).toString("base64"),
  hardware_backed: true,
  key_storage_backend: "ios_secure_enclave",
};

function makeQrPayload(overrides: Partial<PairingQrPayload> = {}): PairingQrPayload {
  return {
    v: 1,
    host_id: "desktop-mac-1",
    relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    host_x25519_pub_b64: HOST_X25519_PUB_B64,
    pairing_token: Buffer.alloc(16, 0x77).toString("base64url"),
    // Intentionally different from DERIVED_SAFETY_CODE to prove untrusted JSON is never trusted.
    safety_code: "000-000",
    expires_at_ms: NOW + 5 * 60_000,
    ...overrides,
  };
}

function makeHostCertJson(overrides: Record<string, unknown> = {}): string {
  return JSON.stringify({
    v: 2,
    device_id: "desktop-mac-1",
    kind: "desktop",
    name: "Bharath MacBook Pro",
    x25519_pub_b64: HOST_X25519_PUB_B64,
    ...overrides,
  });
}

function makeMobileCertJson(): string {
  return JSON.stringify({
    v: 2,
    device_id: DEVICE_KEYS.device_id,
    kind: "mobile",
    name: "iPhone 16 Pro",
    x25519_pub_b64: MOBILE_X25519_PUB_B64,
  });
}

function createStatefulNativeBinding() {
  let pinnedRecord: PinnedPairedHostRecord | null = null;
  let pinnedIdentityPub: string | null = null;
  const signedRequests: Array<{ method: string; uri: string; ts: number; bodyB64: string }> = [];

  const binding: NativeWaylodeCryptoBinding = {
    async ensureDeviceKeys() {
      return DEVICE_KEYS;
    },
    async derivePairingSafetyCode(hostPubB64, mobilePubB64) {
      return deriveExpectedSafetyCode(hostPubB64, mobilePubB64);
    },
    async pinPairedHost(params: PinPairedHostParams) {
      if (pinnedIdentityPub !== null) {
        throw new Error(
          "Account IdentityKey is already pinned. Unpair the existing host via clearPairedHost before pinning a new host.",
        );
      }
      pinnedIdentityPub = params.account_identity_pub_ed25519_b64;
      pinnedRecord = {
        ...params,
        paired_at_ms: params.paired_at_ms ?? NOW,
      };
      return pinnedRecord;
    },
    async loadPairedHost() {
      if (!pinnedIdentityPub || !pinnedRecord) return null;
      return pinnedRecord;
    },
    async clearPairedHost() {
      pinnedIdentityPub = null;
      pinnedRecord = null;
    },
    async hashCanonical() {
      return "a".repeat(64);
    },
    async renderCanonicalToolInput(_tool, input) {
      return input;
    },
    async signRelayRequest(method, uri, ts, bodyB64) {
      signedRequests.push({ method, uri, ts, bodyB64 });
      return {
        "X-GitPulse-Device": DEVICE_KEYS.device_id,
        "X-GitPulse-Timestamp": String(ts),
        "X-GitPulse-Signature": "signed-ed25519-sig==",
      };
    },
    async openPreview() {
      return { ticket_id: "t1", title: "T", subtitle: "S", body: "B" };
    },
    async tunnelInitiatorNew() {
      return { session_id: "sess-1", handshake_init_b64: "init==" };
    },
    async tunnelHandshakeComplete() {
      return { session_id: "sess-1", handshake_hash_b64: "hash==" };
    },
    async tunnelEncrypt() {
      return "ct==";
    },
    async tunnelDecrypt() {
      return "pt==";
    },
    async tunnelClose() {},
    async presentApprovalSheet() {
      return { status: "cancelled" };
    },
    async presentSteeringConfirmSheet() {
      return { status: "cancelled" };
    },
    async signDenyDecision() {
      throw new Error("not used");
    },
    async verifyApprovalDecision() {
      return "allow_once";
    },
    async authenticateBiometricStepUp() {
      return { ok: true, attested_at_ms: NOW };
    },
  };

  return {
    binding,
    signedRequests,
    getPinnedIdentityPub: () => pinnedIdentityPub,
  };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("Pairing safety-code derivation & QR verification", () => {
  it("derives safety code locally via WaylodeCrypto and overrides untrusted QR safety_code", async () => {
    const { binding } = createStatefulNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    const qr = makeQrPayload({ safety_code: "999-999" });
    const derived = await WaylodeCrypto.derivePairingSafetyCode(
      qr.host_x25519_pub_b64,
      DEVICE_KEYS.x25519_pub_b64,
    );
    expect(derived).toBe(DERIVED_SAFETY_CODE);
    expect(derived).not.toBe("999-999");

    const verified = parsePairingQrPayload(JSON.stringify(qr), NOW, {
      derivedSafetyCode: derived,
      confirmedSafetyCode: derived,
    });
    expect(verified.safety_code).toBe(DERIVED_SAFETY_CODE);
  });

  it("fails closed on mismatched or missing derived safety code", () => {
    const qr = makeQrPayload();
    expect(() =>
      parsePairingQrPayload(JSON.stringify(qr), NOW, {
        derivedSafetyCode: DERIVED_SAFETY_CODE,
        confirmedSafetyCode: "111-222",
      }),
    ).toThrow(/does not match locally derived code/i);

    expect(() =>
      parsePairingQrPayload(JSON.stringify(qr), NOW, {
        confirmedSafetyCode: DERIVED_SAFETY_CODE,
      }),
    ).toThrow(/without a locally derived safety code/i);

    expect(() => assertPairingSafetyCodeMatch("bad", "123-456")).toThrow(/123-456/);
  });
});

describe("End-to-end relay enrolment flow & fail-closed guards", () => {
  it("completes PUT enc-key, POST enrolments, polls GET enrolments/self, falls back to GET /v1/identity, and pins host", async () => {
    const { binding, signedRequests, getPinnedIdentityPub } = createStatefulNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    const hostCertJson = makeHostCertJson();
    const mobileCertJson = makeMobileCertJson();
    const calls: Array<{ method: string; url: string; body?: string; headers: Record<string, string> }> = [];
    let pollCount = 0;

    const fetchImpl: RelayFetchImpl = async (url, init) => {
      calls.push({ method: init.method, url, body: init.body, headers: init.headers });
      if (init.method === "PUT" && url.endsWith("/v1/devices/me/enc-key")) {
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      }
      if (init.method === "POST" && url.endsWith("/v1/enrolments")) {
        return { ok: true, status: 201, json: async () => ({ status: "pending" }) };
      }
      if (init.method === "GET" && url.endsWith("/v1/enrolments/self")) {
        pollCount += 1;
        if (pollCount < 2) {
          return { ok: true, status: 200, json: async () => ({ status: "pending" }) };
        }
        return {
          ok: true,
          status: 200,
          json: async () => ({
            status: "approved",
            certificate: utf8ToBase64(mobileCertJson),
            payload: utf8ToBase64("opaque-sealed-pairing-blob"),
          }),
        };
      }
      if (init.method === "GET" && url.endsWith("/v1/identity")) {
        return {
          ok: true,
          status: 200,
          json: async () => ({
            identity_public_key: ACCOUNT_IDENTITY_PUB_B64,
            certificate: utf8ToBase64(hostCertJson),
          }),
        };
      }
      throw new Error(`Unexpected relay call: ${init.method} ${url}`);
    };

    const phases: EnrolmentPhase[] = [];
    const paired = await completePairingAndPin({
      qr: makeQrPayload(),
      deviceKeys: DEVICE_KEYS,
      confirmedSafetyCode: DERIVED_SAFETY_CODE,
      onPhase: (p) => phases.push(p),
      fetchImpl,
      now: () => NOW,
      sleep: async () => {},
    });

    expect(phases).toEqual([
      "publishing_key",
      "submitting_enrolment",
      "awaiting_approval",
      "pinning_keys",
      "connecting",
    ]);
    expect(calls.map((c) => `${c.method} ${new URL(c.url).pathname}`)).toEqual([
      "PUT /v1/devices/me/enc-key",
      "POST /v1/enrolments",
      "GET /v1/enrolments/self",
      "GET /v1/enrolments/self",
      "GET /v1/identity",
    ]);
    // Every request carried Ed25519 signature headers
    for (const c of calls) {
      expect(c.headers["X-GitPulse-Device"]).toBe(DEVICE_KEYS.device_id);
      expect(c.headers["X-GitPulse-Signature"]).toBe("signed-ed25519-sig==");
    }
    expect(signedRequests).toHaveLength(5);

    // Pinned in native storage and returned cleanly
    expect(getPinnedIdentityPub()).toBe(ACCOUNT_IDENTITY_PUB_B64);
    expect(paired.hostId).toBe("desktop-mac-1");
    expect(paired.hostLabel).toBe("Bharath MacBook Pro");
    expect(paired.remoteCertJson).toBe(hostCertJson);
    expect(paired.deviceCertJson).toBe(mobileCertJson);

    // Silent overwrite of an already-pinned Account IdentityKey is rejected
    await expect(
      WaylodeCrypto.pinPairedHost({
        host_id: "attacker-host",
        relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        remote_cert_json: hostCertJson,
        account_identity_pub_ed25519_b64: OTHER_ACCOUNT_IDENTITY_PUB_B64,
      }),
    ).rejects.toThrow(/already pinned/i);
  });

  it("rejects expired QR payloads and mismatched safety codes before any network call", async () => {
    const { binding } = createStatefulNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    let fetchCalled = false;
    const fetchImpl: RelayFetchImpl = async () => {
      fetchCalled = true;
      return { ok: true, status: 200, json: async () => ({}) };
    };

    await expect(
      enrolMobileDevice({
        qr: makeQrPayload({ expires_at_ms: NOW - 1 }),
        deviceKeys: DEVICE_KEYS,
        confirmedSafetyCode: DERIVED_SAFETY_CODE,
        fetchImpl,
        now: () => NOW,
      }),
    ).rejects.toThrow(/expired/i);

    await expect(
      enrolMobileDevice({
        qr: makeQrPayload(),
        deviceKeys: DEVICE_KEYS,
        confirmedSafetyCode: "000-000",
        fetchImpl,
        now: () => NOW,
      }),
    ).rejects.toThrow(/does not match locally derived code/i);

    expect(fetchCalled).toBe(false);
  });

  it("enforces bounded polling timeout capped at PAIRING_QR_MAX_TTL_MS and supports AbortSignal cancellation", async () => {
    const { binding } = createStatefulNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    let currentMs = NOW;
    const fetchImpl: RelayFetchImpl = async (url, init) => {
      if (init.method === "PUT" && url.endsWith("/v1/devices/me/enc-key")) {
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      }
      if (init.method === "POST" && url.endsWith("/v1/enrolments")) {
        return { ok: true, status: 201, json: async () => ({ status: "pending" }) };
      }
      return { ok: true, status: 200, json: async () => ({ status: "pending" }) };
    };

    await expect(
      enrolMobileDevice({
        qr: makeQrPayload({ expires_at_ms: NOW + PAIRING_QR_MAX_TTL_MS * 2 }),
        deviceKeys: DEVICE_KEYS,
        confirmedSafetyCode: DERIVED_SAFETY_CODE,
        fetchImpl,
        now: () => currentMs,
        sleep: async (ms) => {
          currentMs += ms;
        },
        pollIntervalMs: 60_000,
      }),
    ).rejects.toBeInstanceOf(EnrolmentTimeoutError);
    expect(currentMs - NOW).toBeLessThanOrEqual(PAIRING_QR_MAX_TTL_MS);

    // Cancellation stops cleanly
    const controller = new AbortController();
    await expect(
      enrolMobileDevice({
        qr: makeQrPayload(),
        deviceKeys: DEVICE_KEYS,
        confirmedSafetyCode: DERIVED_SAFETY_CODE,
        signal: controller.signal,
        fetchImpl,
        now: () => NOW,
        sleep: async (_ms, sig) => {
          controller.abort();
          if (sig?.aborted) throw new EnrolmentCancelledError();
        },
      }),
    ).rejects.toBeInstanceOf(EnrolmentCancelledError);
  });

  it("fails closed when desktop rejects enrolment or returns mismatched host certificate", async () => {
    const { binding } = createStatefulNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    const rejectFetch: RelayFetchImpl = async (_url, init) => {
      if (init.method === "GET") {
        return { ok: true, status: 200, json: async () => ({ status: "rejected", reason: "User denied" }) };
      }
      return { ok: true, status: 200, json: async () => ({ ok: true }) };
    };

    await expect(
      enrolMobileDevice({
        qr: makeQrPayload(),
        deviceKeys: DEVICE_KEYS,
        confirmedSafetyCode: DERIVED_SAFETY_CODE,
        fetchImpl: rejectFetch,
        now: () => NOW,
      }),
    ).rejects.toBeInstanceOf(EnrolmentRejectedError);

    // Host cert with tampered x25519 key must fail closed
    const tamperedHostCert = makeHostCertJson({
      x25519_pub_b64: Buffer.alloc(32, 0x99).toString("base64"),
    });
    const tamperedFetch: RelayFetchImpl = async (_url, init) => {
      if (init.method === "GET") {
        return {
          ok: true,
          status: 200,
          json: async () => ({
            status: "approved",
            certificate: utf8ToBase64(makeMobileCertJson()),
            payload: utf8ToBase64(
              JSON.stringify({
                identity_public_key: ACCOUNT_IDENTITY_PUB_B64,
                host_certificate: utf8ToBase64(tamperedHostCert),
              }),
            ),
          }),
        };
      }
      return { ok: true, status: 200, json: async () => ({ ok: true }) };
    };

    await expect(
      enrolMobileDevice({
        qr: makeQrPayload(),
        deviceKeys: DEVICE_KEYS,
        confirmedSafetyCode: DERIVED_SAFETY_CODE,
        fetchImpl: tamperedFetch,
        now: () => NOW,
      }),
    ).rejects.toThrow(/host_x25519_pub_b64/i);
  });
});

describe("Hydration, auto-connect, unpair, revocation (4003), and header status", () => {
  it("hydrates pinned host from native storage, auto-connects, and clears on unpair or 4003", async () => {
    const { binding, getPinnedIdentityPub } = createStatefulNativeBinding();
    __setWaylodeCryptoBindingForTests(binding);

    // Unpaired initially
    expect(await hydratePairedHostFromStorage()).toBeNull();
    expect(
      shouldAutoConnect({
        deviceKeys: DEVICE_KEYS,
        pairedHost: null,
        connectionState: "disconnected",
      }),
    ).toBe(false);
    expect(deriveRelayHeaderStatus(null, "disconnected")).toBe("UNPAIRED");

    // Pin host
    await WaylodeCrypto.pinPairedHost({
      host_id: "desktop-mac-1",
      host_label: "Work Mac",
      relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      remote_cert_json: makeHostCertJson(),
      device_cert_json: makeMobileCertJson(),
      account_identity_pub_ed25519_b64: ACCOUNT_IDENTITY_PUB_B64,
      paired_at_ms: NOW,
    });

    // Simulate app relaunch hydration
    const hydrated = await hydratePairedHostFromStorage();
    expect(hydrated).not.toBeNull();
    expect(hydrated?.hostId).toBe("desktop-mac-1");
    expect(
      shouldAutoConnect({
        deviceKeys: DEVICE_KEYS,
        pairedHost: hydrated,
        connectionState: "disconnected",
      }),
    ).toBe(true);
    expect(deriveRelayHeaderStatus(hydrated, "connecting")).toBe("CONNECTING");
    expect(deriveRelayHeaderStatus(hydrated, "connected")).toBe("CONNECTED");
    expect(deriveRelayHeaderStatus(hydrated, "disconnected")).toBe("DISCONNECTED");

    // Verify ControlPlaneClient connects and handles 4003 revocation
    let socket: EncryptedTunnelSocket | null = null;
    const client = new ControlPlaneClient({
      relayWsBaseUrl: hydrated!.relayUrl!,
      deviceId: DEVICE_KEYS.device_id,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          socket = {
            sendEncryptedEvent() {},
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          return socket;
        },
      },
    });

    client.connect();
    expect(client.getState().connectionState).toBe("connecting");
    socket!.onopen?.();
    expect(client.getState().connectionState).toBe("connected");

    // Simulate relay close 4003 (revoked)
    socket!.onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "device_revoked" });
    expect(client.getState().connectionState).toBe("revoked");
    expect(
      shouldAutoConnect({
        deviceKeys: DEVICE_KEYS,
        pairedHost: hydrated,
        connectionState: client.getState().connectionState,
      }),
    ).toBe(false);
    expect(deriveRelayHeaderStatus(hydrated, "revoked")).toBe("REVOKED");

    // Unpair / revocation cleanup clears native Keychain/Keystore
    await unpairAndClearHost(client);
    expect(getPinnedIdentityPub()).toBeNull();
    expect(await hydratePairedHostFromStorage()).toBeNull();
    expect(deriveRelayHeaderStatus(null, "disconnected")).toBe("UNPAIRED");
  });

  it("round-trips UTF-8 JSON through base64 helpers used by enrolment", () => {
    const sample = JSON.stringify({ host: "mac-1", label: "M4 Max" });
    expect(base64ToUtf8(utf8ToBase64(sample))).toBe(sample);
  });
});
