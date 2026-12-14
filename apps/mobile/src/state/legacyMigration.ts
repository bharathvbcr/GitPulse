import type { DevicePublicKeys } from "@waylode/crypto";
import type { PairedRelayHost } from "../client/noiseRelayTransport";

export const DEFAULT_WAYLODE_RELAY_WS_URL = "wss://relay.waylode.dev/v1/tunnel/ws";
export const LEGACY_IOS_APP_GROUP = "group.com.gitpulse.mobile";
export const WAYLODE_IOS_APP_GROUP_ID = "group.dev.vbcr.waylode.mobile";
export const LEGACY_RELAY_HOST = "relay.gitpulse.dev";

export interface LegacyKeyMigrationState {
  readonly required: boolean;
  readonly reason:
    | "legacy_app_group_inaccessible"
    | "paired_host_keys_regenerated"
    | "legacy_relay_url"
    | "key_init_failed"
    | null;
  readonly title: string | null;
  readonly message: string | null;
}

/**
 * Detects when an upgraded mobile installation cannot read legacy hardware keys
 * from `group.com.gitpulse.mobile` (or still references a legacy `relay.gitpulse.dev`
 * pairing) and must guide the user through QR re-pairing to `wss://relay.waylode.dev/v1/tunnel/ws`.
 */
export function evaluateLegacyKeyMigration(params: {
  readonly deviceKeys: DevicePublicKeys | null;
  readonly pairedHost: PairedRelayHost | null;
  readonly keyInitError: string | null;
}): LegacyKeyMigrationState {
  const { deviceKeys, pairedHost, keyInitError } = params;

  if (deviceKeys?.legacy_migration_required) {
    return {
      required: true,
      reason: "legacy_app_group_inaccessible",
      title: "Re-pair required after Waylode upgrade",
      message: `Waylode migrated to ${WAYLODE_IOS_APP_GROUP_ID} and cannot read legacy hardware keys from ${LEGACY_IOS_APP_GROUP}. Scan your desktop QR code to re-pair on wss://relay.waylode.dev/v1/tunnel/ws.`,
    };
  }

  if (pairedHost && deviceKeys?.keys_regenerated) {
    return {
      required: true,
      reason: "paired_host_keys_regenerated",
      title: "Re-pair this device to restore approvals",
      message: `Your previous pairing for "${pairedHost.hostLabel ?? pairedHost.hostId}" used legacy hardware keys from ${LEGACY_IOS_APP_GROUP}. Scan your desktop QR code to enroll your new hardware P-256 key.`,
    };
  }

  if (pairedHost?.relayUrl && isLegacyRelayUrl(pairedHost.relayUrl)) {
    return {
      required: true,
      reason: "legacy_relay_url",
      title: "Update pairing to relay.waylode.dev",
      message: `Your saved host "${pairedHost.hostLabel ?? pairedHost.hostId}" still points to ${LEGACY_RELAY_HOST}. Scan your desktop QR code to re-pair on wss://relay.waylode.dev/v1/tunnel/ws.`,
    };
  }

  if (pairedHost && keyInitError) {
    return {
      required: true,
      reason: "key_init_failed",
      title: "Hardware keys unavailable — re-pair required",
      message: `Waylode could not read your paired hardware keys (${keyInitError}). Scan your desktop QR code to re-pair cleanly.`,
    };
  }

  return {
    required: false,
    reason: null,
    title: null,
    message: null,
  };
}

function isLegacyRelayUrl(rawUrl: string): boolean {
  try {
    const parsed = new URL(rawUrl);
    return parsed.hostname.toLowerCase() === LEGACY_RELAY_HOST;
  } catch {
    return rawUrl.toLowerCase().includes(LEGACY_RELAY_HOST);
  }
}
