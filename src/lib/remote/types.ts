/**
 * Wire types for the Desktop Settings -> Agents remote-control status card.
 *
 * Mirrors `KeychainStatus` in `src-tauri/src/remote/config.rs` and
 * `RemoteStatusDto` in `src-tauri/src/remote/commands.rs`. Checked against
 * Rust by `scripts/check-coverage-types.mjs` (`remote-control` contract) and
 * `scripts/enum-variant-contract.test.ts`.
 */
export type KeychainStatus =
  | { state: "unlocked"; access_group: string }
  | { state: "keychain_locked"; reason: string }
  | { state: "unavailable"; reason: string };

export interface RemoteStatusDto {
  tier: string;
  remote_control_enabled: boolean;
  relay_url: string;
  host_device_id: string | null;
  daemon_running: boolean;
  daemon_pid: number | null;
  tunnel_connected: boolean;
  active_mobile_sessions: number;
  paired_devices_count: number;
  revocation_version: number;
  revocation_stale: boolean;
  active_pty_leases: number;
  pty_input_entitled: boolean;
  keychain_status: KeychainStatus;
  last_error: string | null;
  can_toggle: boolean;
}
