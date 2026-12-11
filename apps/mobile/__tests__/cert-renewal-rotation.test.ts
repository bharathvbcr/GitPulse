import { afterEach, describe, expect, it } from "vitest";
import {
  __setWaylodeCryptoBindingForTests,
  DEFAULT_X25519_GRACE_WINDOW_SECS,
  MAX_X25519_GRACE_WINDOW_SECS,
  WaylodeCrypto,
  type NativeWaylodeCryptoBinding,
} from "@waylode/crypto";
import {
  CERT_RENEW_WINDOW_SECS,
  daysUntilCertExpiry,
  isDeviceCertExpired,
  parseDeviceCertExpiry,
  rotateKeyAndRenewDeviceCertificate,
  shouldRenewDeviceCert,
  type CertRenewalProgress,
} from "../src/client/certRenewal";
import {
  ControlPlaneClient,
  RELAY_CLOSE_CERT_EXPIRED,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  utf8ToBase64,
  WS_CLOSE_CERT_EXPIRED,
  type PairedRelayHost,
} from "../src/client/noiseRelayTransport";
import type { CertRenewReqEvent, DeviceCertificateV2 } from "../src/protocol/types";

function makeDeviceCert(overrides: Partial<DeviceCertificateV2> = {}): DeviceCertificateV2 {
  return {
    version: 2,
    device_id: "ios-dev-1",
    kind: "mobile",
    name: "iPhone",
    ed25519_pub_b64: "ed25519Pub==",
    x25519_pub_b64: "oldX25519Pub==",
    approval_pub_p256_b64: "p256Pub==",
    created_at: 1_700_000_000,
    expires_at: 1_702_592_000, // +30d
    identity_sig_b64: "sigOld==",
    ...overrides,
  };
}

function makePairedHost(cert: DeviceCertificateV2): PairedRelayHost {
  return {
    hostId: "mac-studio-1",
    remoteCertJson: JSON.stringify(
      makeDeviceCert({
        device_id: "mac-studio-1",
        expires_at: cert.expires_at + 86_400,
      }),
    ),
    deviceCertJson: JSON.stringify(cert),
  };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("DeviceCertificate expiry & <7d renewal window helpers", () => {
  it("detects <7d renewal window, >=7d healthy cert, and expired cert", () => {
    const now = 1_700_000_000;
    const healthy = JSON.stringify(makeDeviceCert({ expires_at: now + CERT_RENEW_WINDOW_SECS + 60 }));
    const expiringSoon = JSON.stringify(
      makeDeviceCert({ expires_at: now + 3 * 86_400 }),
    );
    const expired = JSON.stringify(makeDeviceCert({ expires_at: now - 10 }));

    expect(parseDeviceCertExpiry(healthy)).toBe(now + CERT_RENEW_WINDOW_SECS + 60);
    expect(shouldRenewDeviceCert(healthy, now)).toBe(false);
    expect(isDeviceCertExpired(healthy, now)).toBe(false);

    expect(shouldRenewDeviceCert(expiringSoon, now)).toBe(true);
    expect(isDeviceCertExpired(expiringSoon, now)).toBe(false);
    expect(daysUntilCertExpiry(expiringSoon, now)).toBe(3);

    expect(shouldRenewDeviceCert(expired, now)).toBe(false);
    expect(isDeviceCertExpired(expired, now)).toBe(true);
    expect(daysUntilCertExpiry(expired, now)).toBe(0);
  });
});

describe("X25519 key rotation & in-tunnel certificate renewal orchestration", () => {
  it("rotates X25519 key, obtains CertRenewResp, confirms with relay, atomically commits with 15m grace window, and triggers reconnect", async () => {
    const now = 1_700_000_000;
    const expiringCert = makeDeviceCert({ expires_at: now + 2 * 86_400 });
    const host = makePairedHost(expiringCert);
    const newX25519Pub = "newX25519PubRotated==";
    const renewedCert = makeDeviceCert({
      x25519_pub_b64: newX25519Pub,
      created_at: now,
      expires_at: now + 30 * 86_400,
      identity_sig_b64: "sigRenewed==",
    });

    const events: string[] = [];
    const progressLog: CertRenewalProgress["status"][] = [];
    let updatedHost: PairedRelayHost | undefined;
    let commitArgs: { pub: string; grace?: number } | null = null;
    let discardCalled = false;
    let sentReq: Omit<CertRenewReqEvent, "type"> | null = null;
    let relayPostBody: Record<string, unknown> | null = null;

    const result = await rotateKeyAndRenewDeviceCertificate({
      pairedHost: host,
      deviceId: "ios-dev-1",
      nowSec: now,
      requestId: "req-rotate-1",
      crypto: {
        async stageX25519KeyRotation(requestId) {
          events.push(`stage:${requestId}`);
          return {
            request_id: requestId,
            device_id: "ios-dev-1",
            new_x25519_pub_b64: newX25519Pub,
            proof_kind: "p256",
            key_rotation_proof_b64: "p256DerProof==",
          };
        },
        async commitStagedX25519KeyRotation(expectedNewX25519PubB64, gracePeriodSecs) {
          events.push("commit");
          commitArgs = { pub: expectedNewX25519PubB64, grace: gracePeriodSecs };
          return {
            device_id: "ios-dev-1",
            active_x25519_pub_b64: expectedNewX25519PubB64,
            previous_x25519_pub_b64: "oldX25519Pub==",
            previous_key_expires_at: now + (gracePeriodSecs ?? DEFAULT_X25519_GRACE_WINDOW_SECS),
          };
        },
        async discardStagedX25519KeyRotation() {
          discardCalled = true;
          events.push("discard");
        },
      },
      async requestCertRenew(req) {
        events.push("cert_renew_req");
        sentReq = req;
        return {
          type: "cert_renew_resp",
          request_id: req.request_id,
          device_id: req.device_id,
          ok: true,
          certificate_b64: utf8ToBase64(JSON.stringify(renewedCert)),
          issued_at: renewedCert.created_at,
          expires_at: renewedCert.expires_at,
          identity_sig_b64: renewedCert.identity_sig_b64,
        };
      },
      async fetchJson<T>(method: "POST", path: string, body: unknown): Promise<T> {
        events.push(`relay:${method}:${path}`);
        relayPostBody = body as Record<string, unknown>;
        return { renewed: true } as T;
      },
      async onUpdateHost(next) {
        events.push("update_host");
        updatedHost = next;
      },
      reconnectTunnel() {
        events.push("reconnect");
      },
      onProgress(p) {
        progressLog.push(p.status);
      },
    });

    expect(result).not.toBeNull();
    expect(discardCalled).toBe(false);
    expect(sentReq).toEqual({
      request_id: "req-rotate-1",
      device_id: "ios-dev-1",
      new_x25519_pub_b64: newX25519Pub,
      proof_kind: "p256",
      key_rotation_proof_b64: "p256DerProof==",
    });
    expect(relayPostBody).toEqual({
      certificate: utf8ToBase64(JSON.stringify(renewedCert)),
      issued_at: renewedCert.created_at,
      expires_at: renewedCert.expires_at,
      identity_sig_b64: renewedCert.identity_sig_b64,
    });
    expect(commitArgs).toEqual({
      pub: newX25519Pub,
      grace: DEFAULT_X25519_GRACE_WINDOW_SECS,
    });
    expect(updatedHost?.deviceCertJson).toBe(JSON.stringify(renewedCert));
    // Strict ordering: stage -> cert_renew_req -> relay POST -> atomic commit -> update_host -> reconnect
    expect(events).toEqual([
      "stage:req-rotate-1",
      "cert_renew_req",
      "relay:POST:/v1/devices/me/cert-renew",
      "commit",
      "update_host",
      "reconnect",
    ]);
    expect(progressLog).toEqual([
      "staging_key",
      "cosigning_host",
      "registering_relay",
      "reconnecting",
      "completed",
    ]);
  });

  it("rolls back staged key and preserves active keypair on mid-flight network drop before relay confirmation", async () => {
    const now = 1_700_000_000;
    const expiringCert = makeDeviceCert({ expires_at: now + 2 * 86_400 });
    const host = makePairedHost(expiringCert);
    const newX25519Pub = "stagedNeverCommitted==";
    const renewedCert = makeDeviceCert({
      x25519_pub_b64: newX25519Pub,
      created_at: now,
      expires_at: now + 30 * 86_400,
    });

    let committed = false;
    let discarded = false;
    let hostUpdated = false;
    let reconnected = false;

    await expect(
      rotateKeyAndRenewDeviceCertificate({
        pairedHost: host,
        deviceId: "ios-dev-1",
        nowSec: now,
        requestId: "req-drop-1",
        crypto: {
          async stageX25519KeyRotation(requestId) {
            return {
              request_id: requestId,
              device_id: "ios-dev-1",
              new_x25519_pub_b64: newX25519Pub,
              proof_kind: "ed25519",
              key_rotation_proof_b64: "ed25519Proof==",
            };
          },
          async commitStagedX25519KeyRotation() {
            committed = true;
            throw new Error("must never commit before relay confirmation");
          },
          async discardStagedX25519KeyRotation() {
            discarded = true;
          },
        },
        async requestCertRenew(req) {
          return {
            type: "cert_renew_resp",
            request_id: req.request_id,
            device_id: req.device_id,
            ok: true,
            certificate_b64: utf8ToBase64(JSON.stringify(renewedCert)),
            issued_at: renewedCert.created_at,
            expires_at: renewedCert.expires_at,
            identity_sig_b64: renewedCert.identity_sig_b64,
          };
        },
        async fetchJson() {
          throw new Error("Simulated network drop before relay ack");
        },
        onUpdateHost() {
          hostUpdated = true;
        },
        reconnectTunnel() {
          reconnected = true;
        },
      }),
    ).rejects.toThrow(/Simulated network drop/);

    expect(committed).toBe(false);
    expect(discarded).toBe(true);
    expect(hostUpdated).toBe(false);
    expect(reconnected).toBe(false);
  });

  it("discards staged key when desktop refuses renewal or returns mismatched X25519 pubkey", async () => {
    const now = 1_700_000_000;
    const expiringCert = makeDeviceCert({ expires_at: now + 86_400 });
    const host = makePairedHost(expiringCert);
    let discardCount = 0;
    let commitCount = 0;

    // Case 1: Desktop refuses
    await expect(
      rotateKeyAndRenewDeviceCertificate({
        pairedHost: host,
        deviceId: "ios-dev-1",
        nowSec: now,
        crypto: {
          async stageX25519KeyRotation(requestId) {
            return {
              request_id: requestId,
              device_id: "ios-dev-1",
              new_x25519_pub_b64: "stagedPub==",
              proof_kind: "p256",
              key_rotation_proof_b64: "proof==",
            };
          },
          async commitStagedX25519KeyRotation() {
            commitCount += 1;
            throw new Error("should not commit");
          },
          async discardStagedX25519KeyRotation() {
            discardCount += 1;
          },
        },
        async requestCertRenew(req) {
          return {
            type: "cert_renew_resp",
            request_id: req.request_id,
            device_id: req.device_id,
            ok: false,
            error: "device_revoked",
          };
        },
        async fetchJson() {
          throw new Error("should not call relay");
        },
      }),
    ).rejects.toThrow(/device_revoked/);

    // Case 2: Desktop returns wrong x25519_pub_b64
    const mismatchedCert = makeDeviceCert({
      x25519_pub_b64: "wrongPubKey==",
      created_at: now,
      expires_at: now + 30 * 86_400,
    });
    await expect(
      rotateKeyAndRenewDeviceCertificate({
        pairedHost: host,
        deviceId: "ios-dev-1",
        nowSec: now,
        crypto: {
          async stageX25519KeyRotation(requestId) {
            return {
              request_id: requestId,
              device_id: "ios-dev-1",
              new_x25519_pub_b64: "stagedPub==",
              proof_kind: "p256",
              key_rotation_proof_b64: "proof==",
            };
          },
          async commitStagedX25519KeyRotation() {
            commitCount += 1;
            throw new Error("should not commit");
          },
          async discardStagedX25519KeyRotation() {
            discardCount += 1;
          },
        },
        async requestCertRenew(req) {
          return {
            type: "cert_renew_resp",
            request_id: req.request_id,
            device_id: req.device_id,
            ok: true,
            certificate_b64: utf8ToBase64(JSON.stringify(mismatchedCert)),
            issued_at: mismatchedCert.created_at,
            expires_at: mismatchedCert.expires_at,
            identity_sig_b64: mismatchedCert.identity_sig_b64,
          };
        },
        async fetchJson() {
          throw new Error("should not call relay");
        },
      }),
    ).rejects.toThrow(/x25519_pub_b64 does not match/);

    expect(commitCount).toBe(0);
    expect(discardCount).toBe(2);
  });
});

describe("ControlPlaneClient & NoiseRelayTransport cert_expired handling", () => {
  it("halts reconnect loop on 4004 / cert_expired and surfaces cert_expired banner", () => {
    const timers: Array<{ fn: () => void; ms: number }> = [];
    let socket: EncryptedTunnelSocket | null = null;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      scheduleTimer: (fn, ms) => {
        timers.push({ fn, ms });
        return timers.length as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: () => {
        timers.length = 0;
      },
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
    socket!.onopen?.();
    expect(client.getState().connectionState).toBe("connected");

    // Relay or Noise transport closes with 4004 / cert_expired
    socket!.onclose?.({ code: RELAY_CLOSE_CERT_EXPIRED, reason: "cert_expired" });

    expect(client.getState().connectionState).toBe("cert_expired");
    expect(timers).toHaveLength(0);
    expect(client.getState().banners[0]?.kind).toBe("cert_expired");
    expect(client.getState().banners[0]?.message).toMatch(/expired/i);

    // Subsequent connect() must be a no-op until re-paired
    const prevSocket = socket;
    client.connect();
    expect(socket).toBe(prevSocket);
    expect(client.getState().connectionState).toBe("cert_expired");
  });

  it("correlates cert_renew_req and cert_renew_resp over the encrypted tunnel", async () => {
    const sent: Array<Record<string, unknown>> = [];
    let socket: EncryptedTunnelSocket | null = null;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          socket = {
            sendEncryptedEvent(payload) {
              sent.push(payload);
            },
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
    socket!.onopen?.();
    sent.length = 0;

    const promise = client.requestCertRenew({
      request_id: "req-42",
      device_id: "ios-dev-1",
      new_x25519_pub_b64: "newPub==",
      proof_kind: "p256",
      key_rotation_proof_b64: "proof==",
    });

    expect(sent).toContainEqual({
      type: "cert_renew_req",
      request_id: "req-42",
      device_id: "ios-dev-1",
      new_x25519_pub_b64: "newPub==",
      proof_kind: "p256",
      key_rotation_proof_b64: "proof==",
    });

    client.applyEvent({
      type: "cert_renew_resp",
      request_id: "req-42",
      device_id: "ios-dev-1",
      ok: true,
      certificate_b64: "e30=",
      issued_at: 100,
      expires_at: 200,
      identity_sig_b64: "sig==",
    });

    const resp = await promise;
    expect(resp.ok).toBe(true);
    expect(resp.certificate_b64).toBe("e30=");
  });

  it("noiseRelayTransport fails closed with 4004 / cert_expired when local DeviceCertificate is expired", async () => {
    const expiredCert = makeDeviceCert({ expires_at: 1_000_000_000 });
    let rawSocketOpened = false;

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-dev-1",
      getHostEpoch: () => 1,
      getPairedHost: () => makePairedHost(expiredCert),
      createRawSocket: () => {
        rawSocketOpened = true;
        throw new Error("must not open raw socket for expired device cert");
      },
    });

    const closed: Array<{ code?: number; reason?: string }> = [];
    const sock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    sock.onclose = (ev) => closed.push(ev);

    await new Promise((r) => setTimeout(r, 20));
    expect(rawSocketOpened).toBe(false);
    expect(closed).toEqual([{ code: WS_CLOSE_CERT_EXPIRED, reason: "cert_expired" }]);
  });
});

describe("WaylodeCrypto X25519 rotation bridge invariants", () => {
  it("clamps gracePeriodSecs to MAX_X25519_GRACE_WINDOW_SECS (900s) and blocks raw private keys", async () => {
    let observedGrace = 0;

    const mockBinding = {
      async stageX25519KeyRotation() {
        return {
          device_id: "ios-dev-1",
          new_x25519_pub_b64: "pub==",
          proof_kind: "p256",
          key_rotation_proof_b64: "proof==",
        };
      },
      async commitStagedX25519KeyRotation(pub: string, grace?: number) {
        observedGrace = grace ?? 0;
        return {
          device_id: "ios-dev-1",
          active_x25519_pub_b64: pub,
          previous_x25519_pub_b64: "oldPub==",
          previous_key_expires_at: 1_700_000_900,
        };
      },
      async discardStagedX25519KeyRotation() {},
      async purgeExpiredPreviousX25519Key() {
        return true;
      },
    } as unknown as NativeWaylodeCryptoBinding;

    __setWaylodeCryptoBindingForTests(mockBinding);

    const staged = await WaylodeCrypto.stageX25519KeyRotation("req-1");
    expect(staged.new_x25519_pub_b64).toBe("pub==");

    await WaylodeCrypto.commitStagedX25519KeyRotation("pub==", 99_999);
    expect(observedGrace).toBe(MAX_X25519_GRACE_WINDOW_SECS);
    expect(await WaylodeCrypto.purgeExpiredPreviousX25519Key()).toBe(true);

    // If native bridge ever leaks raw private key material, TS facade MUST throw
    __setWaylodeCryptoBindingForTests({
      ...mockBinding,
      async stageX25519KeyRotation() {
        return {
          request_id: "req-leak",
          device_id: "ios-dev-1",
          new_x25519_pub_b64: "pub==",
          proof_kind: "ed25519",
          key_rotation_proof_b64: "proof==",
          x25519_private_key: "LEAKED",
        } as unknown as ReturnType<NonNullable<NativeWaylodeCryptoBinding["stageX25519KeyRotation"]>>;
      },
    } as unknown as NativeWaylodeCryptoBinding);

    await expect(WaylodeCrypto.stageX25519KeyRotation("req-leak")).rejects.toThrow(
      /SECURITY VIOLATION/i,
    );
  });
});
