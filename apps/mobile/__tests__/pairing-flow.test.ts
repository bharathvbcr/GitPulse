import fs from "node:fs";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  __setWaylodeCryptoBindingForTests,
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeWaylodeCryptoBinding,
  type PairedRelayHostRecord,
} from "../modules/waylode-crypto/src/index";
import {
  confirmPairingEnrollment,
  preparePairingFromQr,
} from "../src/client/pairingFlow";
import {
  createNoiseRelayTransport,
  type PairedRelayHost,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";

const MOBILE_ROOT = path.resolve(__dirname, "..");

const VALID_HOST_X25519_B64 = Buffer.alloc(32, 0x22).toString("base64");
const VALID_MOBILE_X25519_B64 = Buffer.alloc(32, 0x33).toString("base64");
const VALID_PAIRING_TOKEN = "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5zA7bC9d";

function makeDeviceKeys(): DevicePublicKeys {
  return {
    device_id: "ios-iphone-16",
    ed25519_pub_b64: Buffer.alloc(32, 0x11).toString("base64"),
    x25519_pub_b64: VALID_MOBILE_X25519_B64,
    approval_pub_p256_b64: Buffer.alloc(33, 0x02).toString("base64"),
    hardware_backed: true,
    key_storage_backend: "ios_secure_enclave",
  };
}

function makeBindingWithStorage() {
  let storedHost: PairedRelayHostRecord | null = null;
  const derivedCalls: Array<{
    hostX25519PubB64: string;
    mobileX25519PubB64: string;
    pairingToken: string;
  }> = [];

  const binding: NativeWaylodeCryptoBinding = {
    async ensureDeviceKeys() {
      return makeDeviceKeys();
    },
    async derivePairingSafetyCode(hostX25519PubB64, mobileX25519PubB64, pairingToken) {
      derivedCalls.push({ hostX25519PubB64, mobileX25519PubB64, pairingToken });
      return "482-910";
    },
    async loadPairedHost() {
      return storedHost;
    },
    async savePairedHost(host) {
      storedHost = host;
    },
    async clearPairedHost() {
      storedHost = null;
    },
    async hashCanonical() {
      return "a".repeat(64);
    },
    async renderCanonicalToolInput(_t, json) {
      return json;
    },
    async signRelayRequest() {
      return {
        "X-GitPulse-Device": "ios-iphone-16",
        "X-GitPulse-Timestamp": "1700000000000",
        "X-GitPulse-Signature": "sigB64==",
      };
    },
    async openPreview() {
      return { ticket_id: "tkt", title: "t", subtitle: "s", body: "b" };
    },
    async tunnelInitiatorNew() {
      return { session_id: "sess-paired-1", handshake_init_b64: "initB64==" };
    },
    async tunnelHandshakeComplete() {
      return { session_id: "sess-paired-1", handshake_hash_b64: "hashB64==" };
    },
    async tunnelEncrypt() {
      return "ctB64==";
    },
    async tunnelDecrypt() {
      return "ptB64==";
    },
    async tunnelClose() {},
    async presentApprovalSheet() {
      return { status: "cancelled" };
    },
    async presentSteeringConfirmSheet() {
      return { status: "cancelled" };
    },
    async signDenyDecision() {
      throw new Error("unused");
    },
    async verifyApprovalDecision() {
      return "allow_once";
    },
    async authenticateBiometricStepUp() {
      return { ok: true, attested_at_ms: Date.now() };
    },
  };

  return {
    binding,
    derivedCalls,
    getStoredHost: () => storedHost,
  };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("Mobile pairing flow, local safety-code derivation, and PairedRelayHost hydration", () => {
  it("derives the safety code locally from host_x25519_pub_b64 (ignoring QR safety_code), persists PairedRelayHost, and transitions transport past unpaired_no_remote_cert", async () => {
    const { binding, derivedCalls, getStoredHost } = makeBindingWithStorage();
    __setWaylodeCryptoBindingForTests(binding);

    const nowMs = 1_700_000_000_000;
    const deviceKeys = await WaylodeCrypto.ensureDeviceKeys();

    // QR carries a spoofed/untrusted safety_code ("999-999") which MUST be ignored.
    const qrJson = JSON.stringify({
      v: 1,
      host_id: "host-mac-1",
      relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      host_x25519_pub_b64: VALID_HOST_X25519_B64,
      pairing_token: VALID_PAIRING_TOKEN,
      safety_code: "999-999",
      expires_at_ms: nowMs + 5 * 60 * 1000,
    });

    const pending = await preparePairingFromQr(qrJson, deviceKeys, nowMs);
    expect(derivedCalls).toEqual([
      {
        hostX25519PubB64: VALID_HOST_X25519_B64,
        mobileX25519PubB64: VALID_MOBILE_X25519_B64,
        pairingToken: VALID_PAIRING_TOKEN,
      },
    ]);
    expect(pending.derivedSafetyCode).toBe("482-910");
    expect(pending.qr.safety_code).toBeUndefined();

    // Before pairing, noiseRelayTransport fails closed with unpaired_no_remote_cert.
    let activePairedHost: PairedRelayHost | null = await WaylodeCrypto.loadPairedHost();
    expect(activePairedHost).toBeNull();

    let rawSocketOpenedCount = 0;
    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      getDeviceId: () => deviceKeys.device_id,
      getPairedHost: () => activePairedHost,
      getHostEpoch: () => 1,
      crypto: WaylodeCrypto,
      createRawSocket: () => {
        rawSocketOpenedCount += 1;
        const sock: RawCarrierSocketLike = {
          send() {},
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        return sock;
      },
    });

    const prePairReasons: string[] = [];
    const prePairSock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    prePairSock.onclose = (ev) => prePairReasons.push(ev.reason ?? "");
    await new Promise((r) => setTimeout(r, 15));
    expect(prePairReasons).toEqual(["unpaired_no_remote_cert"]);
    expect(rawSocketOpenedCount).toBe(0);

    // Confirm pairing with desktop CompletePairingResponse -> persists PairedRelayHost in Keychain/Keystore.
    const desktopEnrollmentJson = JSON.stringify({
      host_id: "host-mac-1",
      relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      host_cert: {
        version: 2,
        device_id: "host-mac-1",
        kind: "desktop",
        name: "Waylode Desktop Host",
        ed25519_pub_b64: Buffer.alloc(32, 0x44).toString("base64"),
        x25519_pub_b64: VALID_HOST_X25519_B64,
        created_at: 1_700_000_000,
        expires_at: 1_702_592_000,
        identity_sig_b64: Buffer.alloc(64, 0x55).toString("base64"),
      },
      device_cert: {
        version: 2,
        device_id: "ios-iphone-16",
        kind: "mobile",
        name: "iPhone 16 Pro",
        ed25519_pub_b64: deviceKeys.ed25519_pub_b64,
        x25519_pub_b64: deviceKeys.x25519_pub_b64,
        approval_pub_p256_b64: deviceKeys.approval_pub_p256_b64,
        created_at: 1_700_000_000,
        expires_at: 1_702_592_000,
        identity_sig_b64: Buffer.alloc(64, 0x66).toString("base64"),
      },
    });

    const saved = await confirmPairingEnrollment(
      pending,
      desktopEnrollmentJson,
      async (host) => {
        await WaylodeCrypto.savePairedHost(host);
        activePairedHost = await WaylodeCrypto.loadPairedHost();
      },
      nowMs,
    );

    expect(saved.hostId).toBe("host-mac-1");
    expect(getStoredHost()?.hostId).toBe("host-mac-1");
    expect(getStoredHost()?.remoteCertJson).toContain('"version":2');
    expect(getStoredHost()?.deviceCertJson).toContain("ios-iphone-16");

    // After pairing + hydration, transport moves past unpaired_no_remote_cert and opens the socket.
    const postPairReasons: string[] = [];
    const postPairSock = transport.connectEncrypted("/v1/tunnel/ws?role=client");
    postPairSock.onclose = (ev) => postPairReasons.push(ev.reason ?? "");
    await new Promise((r) => setTimeout(r, 15));
    expect(postPairReasons).not.toContain("unpaired_no_remote_cert");
    expect(rawSocketOpenedCount).toBe(1);
  });

  it("wires _layout.tsx, ControlPlaneContext.tsx, and pair.tsx to hydrate PairedRelayHost and derive safety codes locally", () => {
    const layoutSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/_layout.tsx"), "utf8");
    expect(layoutSrc).toContain("WaylodeCrypto.loadPairedHost()");
    expect(layoutSrc).toContain("<ControlPlaneProvider pairedHost={pairedHost}>");

    const contextSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/state/ControlPlaneContext.tsx"),
      "utf8",
    );
    expect(contextSrc).toContain("WaylodeCrypto.loadPairedHost()");
    expect(contextSrc).toContain("WaylodeCrypto.savePairedHost(host)");
    expect(contextSrc).toContain("completePairing");

    const pairSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/pair.tsx"), "utf8");
    expect(pairSrc).toContain("preparePairingFromQr");
    expect(pairSrc).toContain("confirmPairingEnrollment");
    expect(pairSrc).toContain("pendingPair.derivedSafetyCode");
    expect(pairSrc).not.toContain("pendingPair.safety_code");
    expect(pairSrc).not.toContain("DeviceCertificate v2 enrollment queued.");
  });
});
