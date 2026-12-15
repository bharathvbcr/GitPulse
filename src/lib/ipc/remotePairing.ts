import { invoke } from "@tauri-apps/api/core";

export interface StartPairingResponse {
  readonly v: number;
  readonly host_id: string;
  readonly relay_url: string;
  readonly host_x25519_pub_b64: string;
  readonly pairing_token: string;
  readonly expires_at_ms: number;
}

export interface CompletePairingRequest {
  readonly pairing_token: string;
  readonly mobile_device_id: string;
  readonly mobile_device_name: string;
  readonly mobile_ed25519_pub_b64: string;
  readonly mobile_x25519_pub_b64: string;
  readonly mobile_approval_pub_p256_b64: string;
  readonly confirmed_safety_code: string;
  readonly ttl_secs?: number;
}

export interface PairedDeviceRecord {
  readonly device_id: string;
  readonly name: string;
  readonly kind: "desktop" | "mobile";
  readonly created_at: number;
  readonly expires_at: number;
  readonly revoked: boolean;
  readonly hardware_backed: boolean;
}

export interface DeviceCertificate {
  readonly version: number;
  readonly device_id: string;
  readonly kind: "desktop" | "mobile";
  readonly name: string;
  readonly ed25519_pub_b64: string;
  readonly x25519_pub_b64: string;
  readonly approval_pub_p256_b64?: string;
  readonly created_at: number;
  readonly expires_at: number;
  readonly identity_sig_b64: string;
}

export interface SignedRevocationList {
  readonly version: number;
  readonly issued_at: number;
  readonly expires_at: number;
  readonly revoked_device_ids: readonly string[];
  readonly identity_sig_b64: string;
}

export interface CompletePairingResponse {
  readonly host_id: string;
  readonly relay_url: string;
  readonly device_cert: DeviceCertificate;
  readonly host_cert: DeviceCertificate;
  readonly paired_device: PairedDeviceRecord;
}

export interface RevokeDeviceResponse {
  readonly device_id: string;
  readonly revocation_list: SignedRevocationList;
}

/** Starts a short-lived desktop mobile pairing session (fails closed on Free tier / locked Keychain). */
export function startRemotePairing(): Promise<StartPairingResponse> {
  return invoke<StartPairingResponse>("cmd_remote_start_pairing");
}

/** Completes pairing after verifying the single-use token and locally-derived 6-digit safety code. */
export function completeRemotePairing(
  request: CompletePairingRequest,
): Promise<CompletePairingResponse> {
  return invoke<CompletePairingResponse>("cmd_remote_complete_pairing", { request });
}

/** Lists paired mobile devices enrolled on this desktop host. */
export function listRemotePairedDevices(): Promise<PairedDeviceRecord[]> {
  return invoke<PairedDeviceRecord[]>("cmd_remote_list_paired_devices");
}

/** Revokes a paired mobile device and issues an updated monotonic SignedRevocationList. */
export function revokeRemoteDevice(deviceId: string): Promise<RevokeDeviceResponse> {
  return invoke<RevokeDeviceResponse>("cmd_remote_revoke_device", { deviceId });
}
