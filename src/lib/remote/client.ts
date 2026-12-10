import { invoke } from "@tauri-apps/api/core";
import type {
  PairMobileDeviceRequest,
  PairMobileDeviceResult,
  PairingQrResult,
  PtyInputConsentToken,
  RemoteControlConfig,
  RemoteControlStatusSnapshot,
} from "./types";

export async function remoteStatus(): Promise<RemoteControlStatusSnapshot> {
  return invoke<RemoteControlStatusSnapshot>("cmd_remote_status");
}

export async function remoteConfigSave(
  config: RemoteControlConfig,
): Promise<RemoteControlStatusSnapshot> {
  return invoke<RemoteControlStatusSnapshot>("cmd_remote_config_save", { config });
}

export async function remoteProvisionTrustAnchors(): Promise<RemoteControlStatusSnapshot> {
  return invoke<RemoteControlStatusSnapshot>("cmd_remote_provision_trust_anchors");
}

export async function remoteRelayStart(): Promise<RemoteControlStatusSnapshot> {
  return invoke<RemoteControlStatusSnapshot>("cmd_remote_relay_start");
}

export async function remoteRelayStop(): Promise<RemoteControlStatusSnapshot> {
  return invoke<RemoteControlStatusSnapshot>("cmd_remote_relay_stop");
}

export async function remotePairingQrGenerate(): Promise<PairingQrResult> {
  return invoke<PairingQrResult>("cmd_remote_pairing_qr_generate");
}

export async function remotePairDevice(
  request: PairMobileDeviceRequest,
): Promise<PairMobileDeviceResult> {
  return invoke<PairMobileDeviceResult>("cmd_remote_pair_device", { request });
}

export async function remoteRevokeDevice(
  deviceId: string,
): Promise<RemoteControlStatusSnapshot> {
  return invoke<RemoteControlStatusSnapshot>("cmd_remote_revoke_device", { deviceId });
}

export async function remotePtyConsentGrant(
  sessionId: string,
  mobileDeviceId: string,
  ttlSecs: number,
): Promise<PtyInputConsentToken> {
  return invoke<PtyInputConsentToken>("cmd_remote_pty_consent_grant", {
    sessionId,
    mobileDeviceId,
    ttlSecs,
  });
}

export async function remotePtyConsentRevoke(tokenId: string): Promise<boolean> {
  return invoke<boolean>("cmd_remote_pty_consent_revoke", { tokenId });
}

export function formatTtlCountdown(expiresAtSecs: number, nowSecs: number): string {
  const remaining = Math.max(0, Math.floor(expiresAtSecs - nowSecs));
  if (remaining <= 0) return "Expired";
  const mins = Math.floor(remaining / 60);
  const secs = remaining % 60;
  return `${mins}m ${secs.toString().padStart(2, "0")}s`;
}
