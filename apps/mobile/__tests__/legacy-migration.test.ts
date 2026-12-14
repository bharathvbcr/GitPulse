import { describe, expect, it } from "vitest";
import { normalizeDualRelayAuthHeaders, type DevicePublicKeys } from "../modules/waylode-crypto/src/index";
import {
  DEFAULT_WAYLODE_RELAY_WS_URL,
  evaluateLegacyKeyMigration,
  LEGACY_IOS_APP_GROUP,
  WAYLODE_IOS_APP_GROUP_ID,
} from "../src/state/legacyMigration";

const BASE_KEYS: DevicePublicKeys = {
  device_id: "ios-dev-new-1",
  ed25519_pub_b64: "edPubB64==",
  x25519_pub_b64: "xPubB64==",
  approval_pub_p256_b64: "BAp256Sec1PubB64==",
  hardware_backed: true,
  key_storage_backend: "ios_secure_enclave",
};

describe("Mobile identity migration & guided re-pairing", () => {
  it("defaults mobile relay endpoint to wss://relay.waylode.dev/v1/tunnel/ws", () => {
    expect(DEFAULT_WAYLODE_RELAY_WS_URL).toBe("wss://relay.waylode.dev/v1/tunnel/ws");
  });

  it("prompts re-pairing when native Keychain reports inaccessible legacy group.com.gitpulse.mobile keys", () => {
    const result = evaluateLegacyKeyMigration({
      deviceKeys: { ...BASE_KEYS, keys_regenerated: true, legacy_migration_required: true },
      pairedHost: null,
      keyInitError: null,
    });
    expect(result.required).toBe(true);
    expect(result.reason).toBe("legacy_app_group_inaccessible");
    expect(result.message).toContain(LEGACY_IOS_APP_GROUP);
    expect(result.message).toContain(WAYLODE_IOS_APP_GROUP_ID);
    expect(result.message).toContain("wss://relay.waylode.dev/v1/tunnel/ws");
  });

  it("prompts re-pairing when an already-paired device regenerates keys after upgrade", () => {
    const result = evaluateLegacyKeyMigration({
      deviceKeys: { ...BASE_KEYS, keys_regenerated: true, legacy_migration_required: false },
      pairedHost: {
        hostId: "mac-1",
        hostLabel: "MacBook Pro",
        relayUrl: "wss://relay.waylode.dev",
        remoteCertJson: "{}",
      },
      keyInitError: null,
    });
    expect(result.required).toBe(true);
    expect(result.reason).toBe("paired_host_keys_regenerated");
    expect(result.message).toContain("MacBook Pro");
  });

  it("prompts re-pairing when a saved pairing still points to relay.gitpulse.dev", () => {
    const result = evaluateLegacyKeyMigration({
      deviceKeys: { ...BASE_KEYS, keys_regenerated: false, legacy_migration_required: false },
      pairedHost: {
        hostId: "mac-1",
        hostLabel: "Studio",
        relayUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        remoteCertJson: "{}",
      },
      keyInitError: null,
    });
    expect(result.required).toBe(true);
    expect(result.reason).toBe("legacy_relay_url");
    expect(result.message).toContain("relay.gitpulse.dev");
    expect(result.message).toContain("wss://relay.waylode.dev/v1/tunnel/ws");
  });

  it("does not prompt re-pairing for a clean Waylode install or already-migrated pairing", () => {
    expect(
      evaluateLegacyKeyMigration({
        deviceKeys: { ...BASE_KEYS, keys_regenerated: true, legacy_migration_required: false },
        pairedHost: null,
        keyInitError: null,
      }).required,
    ).toBe(false);

    expect(
      evaluateLegacyKeyMigration({
        deviceKeys: { ...BASE_KEYS, keys_regenerated: false, legacy_migration_required: false },
        pairedHost: {
          hostId: "mac-1",
          relayUrl: "wss://relay.waylode.dev/v1/tunnel/ws",
          remoteCertJson: "{}",
        },
        keyInitError: null,
      }).required,
    ).toBe(false);
  });

  it("normalizes single-family headers into dual X-Waylode-* and X-GitPulse-* headers", () => {
    const fromWaylode = normalizeDualRelayAuthHeaders({
      "X-Waylode-Device": "ios-1",
      "X-Waylode-Timestamp": "1700000000000",
      "X-Waylode-Signature": "sig==",
    });
    expect(fromWaylode).toEqual({
      "X-Waylode-Device": "ios-1",
      "X-Waylode-Timestamp": "1700000000000",
      "X-Waylode-Signature": "sig==",
      "X-GitPulse-Device": "ios-1",
      "X-GitPulse-Timestamp": "1700000000000",
      "X-GitPulse-Signature": "sig==",
    });

    const fromLegacy = normalizeDualRelayAuthHeaders({
      "X-GitPulse-Device": "ios-2",
      "X-GitPulse-Timestamp": "1700000000001",
      "X-GitPulse-Signature": "sig2==",
    });
    expect(fromLegacy["X-Waylode-Device"]).toBe("ios-2");
    expect(fromLegacy["X-Waylode-Signature"]).toBe("sig2==");
  });
});
