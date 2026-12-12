import { createHash } from "node:crypto";
import { describe, expect, it } from "vitest";
import type { DevicePublicKeys } from "@waylode/crypto";
import {
  ControlPlaneClient,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  RelayHttpError,
  utf8ToBase64,
  type PairedRelayHost,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import { enrollMobileDevice, type EnrollmentStep } from "../src/client/relayEnrollment";
import {
  derivePairingSafetyCode,
  parsePairingQrPayload,
  type PairingQrPayload,
} from "../src/protocol/types";
import { PAIRING_SAFETY_CODE_DOMAIN } from "../src/protocol/safetyCode";
import {
  createInMemoryPairedHostStorage,
  createSecurePairedHostStorage,
  PAIRED_HOST_STORAGE_KEY,
  validatePairedRelayHost,
} from "../src/state/pairedHostStorage";

const SAMPLE_DEVICE_KEYS: DevicePublicKeys = {
  device_id: "mob-iphone-16",
  ed25519_pub_b64: Buffer.alloc(32, 0x11).toString("base64"),
  x25519_pub_b64: Buffer.alloc(32, 0x22).toString("base64"),
  approval_pub_p256_b64: Buffer.alloc(65, 0x04).toString("base64"),
  hardware_backed: true,
  key_storage_backend: "ios_secure_enclave",
};

const SAMPLE_HOST_CERT_JSON = JSON.stringify({
  v: 2,
  device_id: "host-macbook-pro",
  kind: "desktop",
  name: "MacBook Pro",
  ed25519_pub_b64: Buffer.alloc(32, 0x33).toString("base64"),
  x25519_pub_b64: Buffer.alloc(32, 0x44).toString("base64"),
  issued_at: 1_800_000_000,
  expires_at: 1_800_600_000,
  identity_sig_b64: Buffer.alloc(64, 0x55).toString("base64"),
});

const SAMPLE_MOBILE_CERT_JSON = JSON.stringify({
  v: 2,
  device_id: "mob-iphone-16",
  kind: "mobile",
  name: "iPhone 16",
  ed25519_pub_b64: SAMPLE_DEVICE_KEYS.ed25519_pub_b64,
  x25519_pub_b64: SAMPLE_DEVICE_KEYS.x25519_pub_b64,
  approval_pub_p256_b64: SAMPLE_DEVICE_KEYS.approval_pub_p256_b64,
  issued_at: 1_800_000_000,
  expires_at: 1_800_600_000,
  identity_sig_b64: Buffer.alloc(64, 0x66).toString("base64"),
});

function makeValidQrPayload(nowMs = 1_800_000_000_000): PairingQrPayload {
  const hostPubB64 = Buffer.alloc(32, 0x44).toString("base64");
  const safetyCode = derivePairingSafetyCode("host-macbook-pro", hostPubB64);
  return parsePairingQrPayload(
    JSON.stringify({
      v: 1,
      host_id: "host-macbook-pro",
      host_label: "MacBook Pro",
      relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      host_x25519_pub_b64: hostPubB64,
      pairing_token: Buffer.alloc(24, 0x77).toString("base64url"),
      safety_code: safetyCode,
      expires_at_ms: nowMs + 5 * 60_000,
    }),
    nowMs,
  );
}

describe("Key-derived pairing safety code (cross-platform parity)", () => {
  it("matches Node SHA-256 reference and Rust waylode-protocol formula", () => {
    const hostId = "mac-1";
    const pubBytes = Buffer.alloc(32, 7);
    const pubB64 = pubBytes.toString("base64");

    const digest = createHash("sha256")
      .update(Buffer.from(`${PAIRING_SAFETY_CODE_DOMAIN}${hostId}\n`, "utf8"))
      .update(pubBytes)
      .digest();
    const num = digest.readUInt32BE(0) % 1_000_000;
    const expected = `${String(Math.floor(num / 1000)).padStart(3, "0")}-${String(num % 1000).padStart(3, "0")}`;

    expect(derivePairingSafetyCode(hostId, pubB64)).toBe(expected);
  });

  it("rejects QR payloads with mismatched safety_code", () => {
    const nowMs = 1_800_000_000_000;
    const hostPubB64 = Buffer.alloc(32, 0x44).toString("base64");
    const realCode = derivePairingSafetyCode("host-macbook-pro", hostPubB64);
    const tamperedCode = realCode === "123-456" ? "654-321" : "123-456";

    expect(() =>
      parsePairingQrPayload(
        JSON.stringify({
          v: 1,
          host_id: "host-macbook-pro",
          relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
          host_x25519_pub_b64: hostPubB64,
          pairing_token: Buffer.alloc(24, 0x77).toString("base64url"),
          safety_code: tamperedCode,
          expires_at_ms: nowMs + 60_000,
        }),
        nowMs,
      ),
    ).toThrow(/does not match the key-derived safety code/);
  });
});

describe("Mobile relay enrollment workflow", () => {
  it("executes POST /v1/devices, PUT /v1/devices/me/enc-key, POST /v1/enrolments, and polls GET /v1/enrolments/self until approved", async () => {
    const nowMs = 1_800_000_000_000;
    const payload = makeValidQrPayload(nowMs);
    const calls: Array<{ method: string; path: string; body: unknown }> = [];
    const steps: EnrollmentStep[] = [];
    let pollCount = 0;

    const host = await enrollMobileDevice({
      payload,
      deviceKeys: SAMPLE_DEVICE_KEYS,
      now: () => nowMs,
      sleep: async () => {},
      onStep: (step) => steps.push(step),
      fetchJson: async <T>(method: string, path: string, body?: unknown): Promise<T> => {
        calls.push({ method, path, body });
        if (method === "POST" && path === "/v1/devices") {
          return { device_id: SAMPLE_DEVICE_KEYS.device_id } as T;
        }
        if (method === "PUT" && path === "/v1/devices/me/enc-key") {
          return { ok: true } as T;
        }
        if (method === "POST" && path === "/v1/enrolments") {
          return { status: "pending" } as T;
        }
        if (method === "GET" && path === "/v1/enrolments/self") {
          pollCount += 1;
          if (pollCount < 2) {
            return { status: "pending" } as T;
          }
          return {
            status: "approved",
            certificate: utf8ToBase64(SAMPLE_MOBILE_CERT_JSON),
            payload: utf8ToBase64(SAMPLE_HOST_CERT_JSON),
          } as T;
        }
        throw new Error(`Unexpected call: ${method} ${path}`);
      },
    });

    expect(steps).toEqual(["registering", "awaiting_approval"]);
    expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual([
      "POST /v1/devices",
      "PUT /v1/devices/me/enc-key",
      "POST /v1/enrolments",
      "GET /v1/enrolments/self",
      "GET /v1/enrolments/self",
    ]);
    expect(host).toEqual({
      hostId: "host-macbook-pro",
      hostLabel: "MacBook Pro",
      relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      remoteCertJson: SAMPLE_HOST_CERT_JSON,
      deviceCertJson: SAMPLE_MOBILE_CERT_JSON,
    });
  });

  it("tolerates 409 Conflict on POST /v1/devices and falls back to GET /v1/identity for host cert", async () => {
    const nowMs = 1_800_000_000_000;
    const payload = makeValidQrPayload(nowMs);
    const paths: string[] = [];

    const host = await enrollMobileDevice({
      payload,
      deviceKeys: SAMPLE_DEVICE_KEYS,
      now: () => nowMs,
      sleep: async () => {},
      fetchJson: async <T>(method: string, path: string): Promise<T> => {
        paths.push(`${method} ${path}`);
        if (method === "POST" && path === "/v1/devices") {
          throw new RelayHttpError("device already exists", 409, "conflict");
        }
        if (method === "PUT" && path === "/v1/devices/me/enc-key") {
          return {} as T;
        }
        if (method === "POST" && path === "/v1/enrolments") {
          return {} as T;
        }
        if (method === "GET" && path === "/v1/enrolments/self") {
          return {
            status: "approved",
            certificate: utf8ToBase64(SAMPLE_MOBILE_CERT_JSON),
            payload: utf8ToBase64("opaque-non-json-blob"),
          } as T;
        }
        if (method === "GET" && path === "/v1/identity") {
          return {
            certificate: utf8ToBase64(SAMPLE_HOST_CERT_JSON),
          } as T;
        }
        throw new Error(`Unexpected call: ${method} ${path}`);
      },
    });

    expect(paths).toContain("GET /v1/identity");
    expect(host.remoteCertJson).toBe(SAMPLE_HOST_CERT_JSON);
    expect(host.deviceCertJson).toBe(SAMPLE_MOBILE_CERT_JSON);
  });

  it("aborts cleanly when cancelled while awaiting desktop approval", async () => {
    const nowMs = 1_800_000_000_000;
    const payload = makeValidQrPayload(nowMs);
    const controller = new AbortController();

    await expect(
      enrollMobileDevice({
        payload,
        deviceKeys: SAMPLE_DEVICE_KEYS,
        now: () => nowMs,
        signal: controller.signal,
        sleep: async () => {
          controller.abort();
        },
        fetchJson: async <T>(_method: string, path: string): Promise<T> => {
          if (path === "/v1/enrolments/self") {
            return { status: "pending" } as T;
          }
          return {} as T;
        },
      }),
    ).rejects.toThrow(/Pairing cancelled/);
  });
});

describe("PairedRelayHost secure storage (Opus M2)", () => {
  it("persists and restores public PairedRelayHost via OS-backed secure store", async () => {
    const backing = new Map<string, string>();
    const storage = createSecurePairedHostStorage({
      async getItemAsync(key) {
        return backing.get(key) ?? null;
      },
      async setItemAsync(key, value) {
        backing.set(key, value);
      },
      async deleteItemAsync(key) {
        backing.delete(key);
      },
    });

    const host: PairedRelayHost = {
      hostId: "host-macbook-pro",
      hostLabel: "MacBook Pro",
      relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      remoteCertJson: SAMPLE_HOST_CERT_JSON,
      deviceCertJson: SAMPLE_MOBILE_CERT_JSON,
    };

    expect(await storage.load()).toBeNull();
    await storage.save(host);
    expect(backing.has(PAIRED_HOST_STORAGE_KEY)).toBe(true);
    expect(await storage.load()).toEqual(host);

    await storage.clear();
    expect(await storage.load()).toBeNull();
  });

  it("rejects raw private key material and insecure relay URLs", () => {
    expect(() =>
      validatePairedRelayHost({
        hostId: "host-1",
        relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        remoteCertJson: SAMPLE_HOST_CERT_JSON,
        privateKey: "LEAKED",
      }),
    ).toThrow(/Opus M2/i);

    expect(() =>
      validatePairedRelayHost({
        hostId: "host-1",
        relayUrl: "ws://relay.evil.example/v1/tunnel/ws",
        remoteCertJson: SAMPLE_HOST_CERT_JSON,
      }),
    ).toThrow(/SECURITY VIOLATION/);
  });

  it("supports restoring PairedRelayHost into Noise IK tunnel and stopping on 4003", async () => {
    const host: PairedRelayHost = {
      hostId: "host-macbook-pro",
      hostLabel: "MacBook Pro",
      relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      remoteCertJson: SAMPLE_HOST_CERT_JSON,
      deviceCertJson: SAMPLE_MOBILE_CERT_JSON,
    };
    const storage = createInMemoryPairedHostStorage(host);
    const restored = await storage.load();
    expect(restored).toEqual(host);

    let rawSocket: RawCarrierSocketLike | null = null;
    const sentFrames: string[] = [];
    const scheduledTimers: Array<() => void> = [];
    const liveTimers = new Set<number>();

    const transport = createNoiseRelayTransport({
      relayBaseUrl: restored!.relayUrl!,
      getDeviceId: () => SAMPLE_DEVICE_KEYS.device_id,
      getPairedHost: () => restored,
      getHostEpoch: () => 1,
      createRawSocket: () => {
        rawSocket = {
          send(data) {
            sentFrames.push(data);
          },
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        return rawSocket;
      },
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        async json() {
          return {
            version: 1,
            issued_at: 1_800_000_000,
            expires_at: 1_800_003_600,
            revoked_device_ids: [],
            identity_sig_b64: "sig==",
          };
        },
      }),
      crypto: {
        async signRelayRequest() {
          return {
            "X-GitPulse-Device": SAMPLE_DEVICE_KEYS.device_id,
            "X-GitPulse-Timestamp": "1800000000000",
            "X-GitPulse-Signature": "sig==",
          };
        },
        async tunnelInitiatorNew() {
          return { session_id: "sess-1", handshake_init_b64: "msg1==" };
        },
        async tunnelHandshakeComplete() {
          return { session_id: "sess-1", handshake_hash_b64: "hash==" };
        },
        async tunnelEncrypt(_id, pt) {
          return `enc(${pt})`;
        },
        async tunnelDecrypt(_id, ct) {
          return ct.replace(/^enc\(/, "").replace(/\)$/, "");
        },
        async tunnelClose() {},
      },
    });

    const client = new ControlPlaneClient({
      relayWsBaseUrl: restored!.relayUrl!,
      deviceId: SAMPLE_DEVICE_KEYS.device_id,
      transport,
      // A connected tunnel keeps a heartbeat and a resync deadline armed, so
      // the test tracks which timers are still live rather than every timer
      // ever scheduled: revocation must leave none of them, reconnect included.
      scheduleTimer: (fn) => {
        scheduledTimers.push(fn);
        const id = scheduledTimers.length;
        liveTimers.add(id);
        return id as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: (id) => {
        liveTimers.delete(id as unknown as number);
      },
    });

    client.connect();
    await new Promise((r) => setTimeout(r, 15));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 15));

    const initMsg = JSON.parse(sentFrames[0]!) as Record<string, unknown>;
    expect(initMsg.type).toBe("noise_ik_init");
    expect(initMsg.certificate_b64).toBe(utf8ToBase64(SAMPLE_MOBILE_CERT_JSON));

    rawSocket!.onmessage?.({
      data: JSON.stringify({
        v: 1,
        type: "noise_ik_resp",
        stream_id: "host-macbook-pro:1",
        handshake_resp_b64: "msg2==",
      }),
    });
    await new Promise((r) => setTimeout(r, 15));
    expect(client.getState().connectionState).toBe("connected");

    // Relay close 4003 transitions to revoked and schedules zero reconnects.
    rawSocket!.onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "device_revoked" });
    expect(client.getState().connectionState).toBe("revoked");
    expect(scheduledTimers.length).toBeGreaterThan(0);
    expect([...liveTimers]).toEqual([]);
  });
});
