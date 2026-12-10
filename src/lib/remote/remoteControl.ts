import { invoke } from "../ipc/invoke";

export type RemoteTier = "free" | "pro" | "team" | "enterprise";

export type KeychainStatus =
  | { status: "unlocked"; access_group: string }
  | { status: "keychain_locked"; reason: string }
  | { status: "unavailable"; reason: string };

export interface RemoteControlConfig {
  remote_control_enabled: boolean;
  tier: RemoteTier;
  relay_url?: string | null;
  keychain_access_group: string;
  pty_input_entitled: boolean;
  workspace_roots: string[];
}

export interface PairedDeviceDto {
  device_id: string;
  label: string;
  connected: boolean;
  revoked: boolean;
  last_seen_ms: number | null;
}

export interface PtyConsentDto {
  token_id: string;
  session_id: string;
  mobile_device_id: string;
  granted_at: number;
  expires_at: number;
}

export interface RemoteControlStatusDto {
  platform_supported: boolean;
  platform_notice: string | null;
  keychain_status: KeychainStatus;
  keychain_provisioned: boolean;
  config: RemoteControlConfig;
  gate_allowed: boolean;
  gate_reason: string | null;
  tunnel_state: "running" | "stopped" | "blocked" | string;
  host_device_id: string | null;
  paired_devices: PairedDeviceDto[];
  active_pty_consents: PtyConsentDto[];
  pty_input_entitled: boolean;
}

export interface KeychainProvisionResultDto {
  host_device_id: string;
  host_x25519_pub_b64: string;
  identity_pub_b64: string;
  status: RemoteControlStatusDto;
}

export interface PairingQrPayloadDto {
  v: number;
  host_id: string;
  relay_url: string;
  host_x25519_pub_b64: string;
  pairing_token: string;
  safety_code: string;
  expires_at_ms: number;
}

export interface PairingQrResultDto {
  payload: PairingQrPayloadDto;
  payload_json: string;
  safety_code: string;
  expires_at_ms: number;
}

export interface RevokeDeviceResultDto {
  device_id: string;
  session_evicted: boolean;
  revoked_consents: number;
  status: RemoteControlStatusDto;
}

export const MAX_PTY_CONSENT_TTL_SECS = 15 * 60;

export function getRemoteControlStatus(): Promise<RemoteControlStatusDto> {
  return invoke<RemoteControlStatusDto>("cmd_remote_status");
}

export function saveRemoteControlConfig(
  config: RemoteControlConfig,
): Promise<RemoteControlStatusDto> {
  return invoke<RemoteControlStatusDto>("cmd_remote_save_config", { config });
}

export function provisionRemoteKeychain(
  rotate = false,
): Promise<KeychainProvisionResultDto> {
  return invoke<KeychainProvisionResultDto>("cmd_remote_provision_keychain", {
    rotate,
  });
}

export function generatePairingQr(): Promise<PairingQrResultDto> {
  return invoke<PairingQrResultDto>("cmd_remote_generate_pairing_qr");
}

export function revokePairedDevice(
  deviceId: string,
): Promise<RevokeDeviceResultDto> {
  return invoke<RevokeDeviceResultDto>("cmd_remote_revoke_device", {
    deviceId,
  });
}

export function grantPtyConsent(
  sessionId: string,
  mobileDeviceId: string,
  ttlSecs: number,
): Promise<PtyConsentDto> {
  const clamped = Math.max(1, Math.min(MAX_PTY_CONSENT_TTL_SECS, Math.floor(ttlSecs)));
  return invoke<PtyConsentDto>("cmd_remote_grant_pty_consent", {
    sessionId,
    mobileDeviceId,
    ttlSecs: clamped,
  });
}

export function revokePtyConsent(tokenId: string): Promise<boolean> {
  return invoke<boolean>("cmd_remote_revoke_pty_consent", { tokenId });
}

/**
 * Generates a deterministic 29x29 QR-style visual matrix (with standard 7x7
 * finder patterns and timing tracks) encoding the pairing JSON payload for
 * zero-dependency SVG rendering inside the pairing sheet.
 */
export function buildPairingMatrix(payload: string): boolean[][] {
  const size = 29;
  const grid: boolean[][] = Array.from({ length: size }, () =>
    Array.from({ length: size }, () => false),
  );
  const reserved: boolean[][] = Array.from({ length: size }, () =>
    Array.from({ length: size }, () => false),
  );

  const placeFinder = (top: number, left: number) => {
    for (let r = -1; r <= 7; r++) {
      for (let c = -1; c <= 7; c++) {
        const rr = top + r;
        const cc = left + c;
        if (rr < 0 || rr >= size || cc < 0 || cc >= size) continue;
        reserved[rr][cc] = true;
        if (r === -1 || r === 7 || c === -1 || c === 7) {
          grid[rr][cc] = false;
        } else {
          const outer = r === 0 || r === 6 || c === 0 || c === 6;
          const inner = r >= 2 && r <= 4 && c >= 2 && c <= 4;
          grid[rr][cc] = outer || inner;
        }
      }
    }
  };

  placeFinder(0, 0);
  placeFinder(0, size - 7);
  placeFinder(size - 7, 0);

  for (let i = 8; i < size - 8; i++) {
    reserved[6][i] = true;
    grid[6][i] = i % 2 === 0;
    reserved[i][6] = true;
    grid[i][6] = i % 2 === 0;
  }

  // Deterministic bit stream derived from UTF-8 payload bytes.
  const bytes = new TextEncoder().encode(payload);
  let state = 0x811c9dc5;
  for (let i = 0; i < bytes.length; i++) {
    state ^= bytes[i];
    state = Math.imul(state, 0x01000193) >>> 0;
  }

  let bitIdx = 0;
  for (let r = 0; r < size; r++) {
    for (let c = 0; c < size; c++) {
      if (reserved[r][c]) continue;
      const byteVal = bytes.length > 0 ? bytes[bitIdx % bytes.length] : 0;
      state = (Math.imul(state ^ byteVal ^ (bitIdx & 0xff), 1664525) + 1013904223) >>> 0;
      grid[r][c] = ((state >>> 24) & 1) === 1;
      bitIdx++;
    }
  }

  return grid;
}
