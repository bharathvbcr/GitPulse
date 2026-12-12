/**
 * Remote Control Desktop Settings types mirroring `src-tauri/src/remote/commands.rs`
 * and `src-tauri/src/remote/config.rs` field-for-field.
 */

import type { DeviceCertificate } from "@waylode/core/protocol";

export type RemoteTier = "free" | "pro" | "team" | "enterprise";

export type KeychainStatus =
  | { state: "unlocked"; access_group: string }
  | { state: "keychain_locked"; reason: string }
  | { state: "unavailable"; reason: string };

export type RemoteApprovalState =
  | { state: "active"; updated_at_ms: number }
  | { state: "released_to_native"; reason: string; updated_at_ms: number };

export interface RemoteControlConfig {
  version: number;
  tier: RemoteTier;
  remote_control_enabled: boolean;
  relay_url: string | null;
  pty_input_entitled: boolean;
  keychain_access_group: string;
  org_policy_bundle: unknown | null;
  workspace_roots: string[];
  allow_insecure_loopback: boolean;
}

export interface PairedDeviceRecord {
  device_id: string;
  name: string;
  kind: string;
  created_at: number;
  expires_at: number;
  revoked: boolean;
}

export interface PtyInputConsentToken {
  token_id: string;
  session_id: string;
  mobile_device_id: string;
  granted_at: number;
  expires_at: number;
}

export interface RemoteSessionOption {
  session_id: string;
  label: string;
}

export interface RemoteControlStatusSnapshot {
  config: RemoteControlConfig;
  keychain_status: KeychainStatus;
  trust_anchors_provisioned: boolean;
  relay_running: boolean;
  relay_pid: number | null;
  approval_state: RemoteApprovalState;
  host_id: string;
  host_x25519_pub_b64: string | null;
  paired_devices: PairedDeviceRecord[];
  revocation_version: number;
  active_consents: PtyInputConsentToken[];
  active_sessions: RemoteSessionOption[];
}

/**
 * Pairing QR payload (v1) matching `apps/mobile/src/protocol/types.ts:parsePairingQrPayload`.
 */
export interface PairingQrPayload {
  v: 1;
  host_id: string;
  relay_url: string;
  host_x25519_pub_b64: string;
  pairing_token: string;
  safety_code: string;
  expires_at_ms: number;
}

export interface PairingQrResult {
  payload: PairingQrPayload;
  payload_json: string;
}

export interface PairMobileDeviceRequest {
  device_id: string;
  name: string;
  ed25519_pub_b64: string;
  x25519_pub_b64: string;
  approval_pub_p256_b64?: string | null;
  ttl_days?: number | null;
}

export interface PairMobileDeviceResult {
  certificate: DeviceCertificate;
  status: RemoteControlStatusSnapshot;
}

export function defaultRemoteControlConfig(): RemoteControlConfig {
  return {
    version: 1,
    tier: "free",
    remote_control_enabled: false,
    relay_url: null,
    pty_input_entitled: false,
    keychain_access_group: "com.gitpulse.desktop.shared",
    org_policy_bundle: null,
    workspace_roots: [],
    allow_insecure_loopback: false,
  };
}
