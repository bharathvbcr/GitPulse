import { describe, expect, it, vi } from "vitest";
import {
  ControlPlaneClient,
  RELAY_CLOSE_CERT_EXPIRED,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createNoiseRelayTransport,
  utf8ToBase64,
  type NoiseRelayCryptoFacade,
  type PairedRelayHost,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import {
  CERT_RENEW_THRESHOLD_SECS,
  renewDeviceCertificateIfExpiring,
  shouldRenewDeviceCert,
} from "../src/state/ControlPlaneContext";
import {
  formatCertExpiryBadge,
  type CertRenewRespEvent,
  type DeviceCertificateV2,
} from "../src/protocol/types";

const NOW_SEC = 1_700_000_000;

function makeDeviceCert(overrides: Partial<DeviceCertificateV2> = {}): DeviceCertificateV2 {
  return {
    version: 2,
    device_id: "ios-device-1",
    kind: "mobile",
    name: "iPhone 16 Pro",
    ed25519_pub_b64: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    x25519_pub_b64: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=",
    created_at: NOW_SEC - 25 * 86_400,
    expires_at: NOW_SEC + 4 * 86_400,
    identity_sig_b64: "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC==",
    ...overrides,
  };
}

function makeMockCrypto(
  overrides: Partial<NoiseRelayCryptoFacade> = {},
): NoiseRelayCryptoFacade {
  return {
    async signRelayRequest() {
      return {
        "X-GitPulse-Device": "ios-device-1",
        "X-GitPulse-Timestamp": String(NOW_SEC * 1000),
        "X-GitPulse-Signature": "sigB64==",
      };
    },
    async tunnelInitiatorNew() {
      return { session_id: "sess-1", handshake_init_b64: "initB64==" };
    },
    async tunnelHandshakeComplete() {
      return { session_id: "sess-1", handshake_hash_b64: "hashB64==" };
    },
    async tunnelEncrypt() {
      return "ctB64==";
    },
    async tunnelDecrypt() {
      return "ptB64==";
    },
    async tunnelClose() {},
    ...overrides,
  };
}

describe("Certificate auto-renewal trigger (< 7 days)", () => {
  it("triggers only when certificate is active and has fewer than 7 days remaining", () => {
    const certExpiringSoon = JSON.stringify(
      makeDeviceCert({ expires_at: NOW_SEC + CERT_RENEW_THRESHOLD_SECS - 60 }),
    );
    const certPlentyLeft = JSON.stringify(
      makeDeviceCert({ expires_at: NOW_SEC + CERT_RENEW_THRESHOLD_SECS + 60 }),
    );
    const certExpired = JSON.stringify(makeDeviceCert({ expires_at: NOW_SEC - 10 }));

    expect(shouldRenewDeviceCert(certExpiringSoon, NOW_SEC)).toBe(true);
    expect(shouldRenewDeviceCert(certPlentyLeft, NOW_SEC)).toBe(false);
    expect(shouldRenewDeviceCert(certExpired, NOW_SEC)).toBe(false);
    expect(shouldRenewDeviceCert(undefined, NOW_SEC)).toBe(false);
    expect(shouldRenewDeviceCert("{bad json", NOW_SEC)).toBe(false);
  });

  it("completes CertRenewReq -> CertRenewResp -> POST /v1/devices/me/cert-renew", async () => {
    const expiringCert = makeDeviceCert({ expires_at: NOW_SEC + 3 * 86_400 });
    const renewedCert = makeDeviceCert({
      created_at: NOW_SEC,
      expires_at: NOW_SEC + 30 * 86_400,
    });
    const renewedB64 = utf8ToBase64(JSON.stringify(renewedCert));

    const pairedHost: PairedRelayHost = {
      hostId: "host-mac-1",
      hostLabel: "MacBook-Pro",
      remoteCertJson: JSON.stringify(makeDeviceCert({ device_id: "host-mac-1", kind: "desktop", expires_at: NOW_SEC + 20 * 86_400 })),
      deviceCertJson: JSON.stringify(expiringCert),
    };

    const requestCertRenew = vi.fn(async (deviceId: string): Promise<CertRenewRespEvent> => ({
      type: "cert_renew_resp",
      request_id: "req-1",
      device_id: deviceId,
      ok: true,
      certificate_b64: renewedB64,
      issued_at: renewedCert.created_at,
      expires_at: renewedCert.expires_at,
      identity_sig_b64: "proofSigB64==",
    }));

    const fetchCalls: Array<{ method: string; path: string; body: unknown }> = [];
    const fetchJson = async <T,>(method: "POST", path: string, body: unknown): Promise<T> => {
      fetchCalls.push({ method, path, body });
      return { renewed: true } as T;
    };

    const onRenewed = vi.fn();

    const updated = await renewDeviceCertificateIfExpiring({
      pairedHost,
      deviceId: "ios-device-1",
      requestCertRenew,
      fetchJson,
      nowSec: NOW_SEC,
      onRenewed,
    });

    expect(requestCertRenew).toHaveBeenCalledWith("ios-device-1");
    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0]).toEqual({
      method: "POST",
      path: "/v1/devices/me/cert-renew",
      body: {
        certificate: renewedB64,
        issued_at: renewedCert.created_at,
        expires_at: renewedCert.expires_at,
        identity_sig_b64: "proofSigB64==",
      },
    });
    expect(updated).not.toBeNull();
    expect(JSON.parse(updated!.deviceCertJson!).expires_at).toBe(renewedCert.expires_at);
    expect(onRenewed).toHaveBeenCalledWith(updated);
  });

  it("throws when desktop refuses renewal with structured error", async () => {
    const pairedHost: PairedRelayHost = {
      hostId: "host-mac-1",
      remoteCertJson: JSON.stringify(makeDeviceCert({ device_id: "host-mac-1", kind: "desktop", expires_at: NOW_SEC + 20 * 86_400 })),
      deviceCertJson: JSON.stringify(makeDeviceCert({ expires_at: NOW_SEC + 2 * 86_400 })),
    };

    await expect(
      renewDeviceCertificateIfExpiring({
        pairedHost,
        deviceId: "ios-device-1",
        requestCertRenew: async () => ({
          type: "cert_renew_resp",
          request_id: "req-2",
          device_id: "ios-device-1",
          ok: false,
          error: "revocation_list_stale",
        }),
        fetchJson: vi.fn(),
        nowSec: NOW_SEC,
      }),
    ).rejects.toThrow("revocation_list_stale");
  });
});

describe("Certificate expiry classification & reconnect loop termination", () => {
  it("closes with dedicated non-retryable code 4004 when device certificate is expired", async () => {
    let rawSocket: RawCarrierSocketLike | null = null;
    const closedEvents: Array<{ code: number; reason?: string }> = [];

    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => "ios-device-1",
      getHostEpoch: () => 1,
      now: () => NOW_SEC * 1000,
      getPairedHost: () => ({
        hostId: "host-mac-1",
        remoteCertJson: JSON.stringify(
          makeDeviceCert({ device_id: "host-mac-1", kind: "desktop", expires_at: NOW_SEC + 10 * 86_400 }),
        ),
        deviceCertJson: JSON.stringify(
          makeDeviceCert({ expires_at: NOW_SEC - 3600 }),
        ),
      }),
      crypto: makeMockCrypto(),
      createRawSocket: () => {
        rawSocket = {
          send() {},
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        return rawSocket;
      },
      fetchImpl: vi.fn(),
    });

    const tunnel = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    tunnel.onclose = (ev) => closedEvents.push(ev);

    // Wait for signRelayRequest microtask so rawSocket is attached, then fire onopen.
    await new Promise((r) => setTimeout(r, 10));
    rawSocket!.onopen?.();
    await new Promise((r) => setTimeout(r, 10));

    expect(closedEvents).toHaveLength(1);
    expect(closedEvents[0]).toEqual({
      code: RELAY_CLOSE_CERT_EXPIRED,
      reason: "device_cert_expired",
    });
  });

  it("transitions ControlPlaneClient to cert_expired, halts scheduleReconnect, and emits expiry banner", () => {
    let activeSocket: EncryptedTunnelSocket | null = null;
    const scheduledTimers: Array<{ fn: () => void; ms: number }> = [];

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      now: () => NOW_SEC * 1000,
      scheduleTimer: (fn, ms) => {
        scheduledTimers.push({ fn, ms });
        return scheduledTimers.length as unknown as ReturnType<typeof setTimeout>;
      },
      clearTimer: () => {},
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          activeSocket = {
            sendEncryptedEvent() {},
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          return activeSocket;
        },
      },
    });

    client.connect();
    activeSocket!.onclose?.({ code: RELAY_CLOSE_CERT_EXPIRED, reason: "device_cert_expired" });

    const state = client.getState();
    expect(state.connectionState).toBe("cert_expired");
    expect(scheduledTimers).toHaveLength(0);
    expect(state.banners).toHaveLength(1);
    expect(state.banners[0]?.kind).toBe("cert_expired");
    expect(state.banners[0]?.severity).toBe("error");
  });

  it("correlates requestCertRenew with incoming cert_renew_resp over the tunnel", async () => {
    let activeSocket: EncryptedTunnelSocket | null = null;
    const sent: Array<Record<string, unknown>> = [];

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-device-1",
      now: () => NOW_SEC * 1000,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          activeSocket = {
            sendEncryptedEvent(payload) {
              sent.push(payload);
            },
            close() {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          return activeSocket;
        },
      },
    });

    client.connect();
    activeSocket!.onopen?.();
    sent.length = 0;

    const promise = client.requestCertRenew("ios-device-1");
    expect(sent).toHaveLength(1);
    expect(sent[0]?.type).toBe("cert_renew_req");
    const reqId = sent[0]?.request_id as string;

    client.applyEvent({
      type: "cert_renew_resp",
      request_id: reqId,
      device_id: "ios-device-1",
      ok: true,
      certificate_b64: "e30=",
      issued_at: NOW_SEC,
      expires_at: NOW_SEC + 30 * 86_400,
      identity_sig_b64: "sig==",
    });

    const resp = await promise;
    expect(resp.ok).toBe(true);
    expect(resp.request_id).toBe(reqId);
  });
});

describe("formatCertExpiryBadge", () => {
  it("formats revoked, expired, warning (<7d), and healthy badges", () => {
    expect(formatCertExpiryBadge(NOW_SEC + 20 * 86_400, true, NOW_SEC)).toEqual({
      label: "Revoked",
      tone: "revoked",
    });
    expect(formatCertExpiryBadge(NOW_SEC - 1, false, NOW_SEC)).toEqual({
      label: "Expired",
      tone: "expired",
    });
    expect(formatCertExpiryBadge(NOW_SEC + 4 * 86_400, false, NOW_SEC)).toEqual({
      label: "Expires in 4d",
      tone: "warning",
    });
    expect(formatCertExpiryBadge(NOW_SEC + 20 * 86_400, false, NOW_SEC)).toEqual({
      label: "Valid · 20d left",
      tone: "ok",
    });
  });
});
