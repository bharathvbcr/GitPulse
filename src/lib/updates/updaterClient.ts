// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { UpdateCheck } from "./updateCheck";

export type OssReleaseChannel = "oss-stable" | "oss-beta";
export const OSS_RELEASE_CHANNELS: readonly OssReleaseChannel[] = [
  "oss-stable",
  "oss-beta",
] as const;

export type ReleaseChannel = OssReleaseChannel | "labs-stable" | "labs-beta";
export type ReleaseTrack = "oss" | "labs";
export type InstallKind =
  | "mac_os_app_bundle"
  | "windows_nsis"
  | "windows_msi"
  | "linux_app_image"
  | "linux_headless_suite"
  | "package_managed_deb"
  | "package_managed_rpm"
  | "mac_os_translocated"
  | "unknown";

export const UPDATER_STATUS_EVENT = "updater-status-changed";

export type UpdaterSessionPhase =
  | "idle"
  | "checking"
  | "update_available"
  | "up_to_date"
  | "staging"
  | "staged"
  | "applying"
  | "applied"
  | "rolling_back"
  | "rolled_back"
  | "error";

export interface UpdaterStatusEvent {
  phase: UpdaterSessionPhase;
  channel: ReleaseChannel;
  latestVersion: string | null;
  stagedVersion: string | null;
  readyToRestart: boolean | null;
  deferReasons: string[];
  message: string | null;
  isDowngrade: boolean;
}

export interface UpdaterChannelStatus {
  current_version: string;
  channel: ReleaseChannel;
  track: ReleaseTrack;
  config_path: string;
  ptyd_preserves_terminals: boolean;
  install_kind: InstallKind;
  self_swap_supported: boolean;
  /** Absent, never null, when nothing is staged (`skip_serializing_if`). */
  staged_version?: string;
  /** True when `swap-state.json` records a verified swap with an existing backup. */
  rollback_available: boolean;
  /** Absent, never null, when no rollback backup is available (`skip_serializing_if`). */
  rollback_version?: string;
}

export interface StagedUpdate {
  version: string;
  channel: ReleaseChannel;
  platform: string;
  file_name: string;
  sha256: string;
  signature: string;
  staged_path: string;
  size_bytes: number;
  staged_at_unix: number;
  is_downgrade: boolean;
}

export interface UpdateReadiness {
  version: string;
  channel: ReleaseChannel;
  ready_to_restart: boolean;
  status: string;
  defer_reasons: string[];
  terminals_preserved_by_ptyd: boolean;
  ptyd_note: string;
}

/** Mirrors `WindowsInstallerMetadata` in src-tauri/src/desktop/updater.rs. */
export interface WindowsInstallerMetadata {
  installer_type: string;
  elevation_required: boolean;
  authenticode_expected_subject: string;
  silent_args: string[];
}

export interface ApplySwapOutcome {
  applied: boolean;
  rolled_back: boolean;
  version: string;
  previous_version: string;
  channel: ReleaseChannel;
  install_kind: InstallKind;
  install_target: string;
  backup_path: string;
  gatekeeper_preserved: boolean;
  /** Present only for a Windows installer swap. */
  windows_metadata?: WindowsInstallerMetadata;
  ptyd_preserves_terminals: boolean;
  /** Present when a credential broker started with the pin manifest needs a restart. */
  broker_pins_updated?: boolean;
}

export interface RollbackOutcome {
  restored: boolean;
  restored_version: string;
  install_target: string;
  backup_path: string;
}

export interface UpdaterRolloutCapabilities {
  signedChannelChecks: boolean;
}

const DEFAULT_UPDATER_CAPABILITIES: UpdaterRolloutCapabilities = {
  signedChannelChecks: true,
};

export const updaterCapabilities = writable<UpdaterRolloutCapabilities>({
  ...DEFAULT_UPDATER_CAPABILITIES,
});

/** Most recent status event emitted by the Rust updater state machine. */
export const updaterStatusEvent = writable<UpdaterStatusEvent | null>(null);

export function getUpdaterCapabilities(): UpdaterRolloutCapabilities {
  return get(updaterCapabilities);
}

export function setUpdaterCapabilities(
  partial: Partial<UpdaterRolloutCapabilities>,
): UpdaterRolloutCapabilities {
  let updated: UpdaterRolloutCapabilities = { ...DEFAULT_UPDATER_CAPABILITIES };
  updaterCapabilities.update((current) => {
    updated = { ...current, ...partial };
    return updated;
  });
  return updated;
}

export function resetUpdaterStateForTests(): void {
  updaterCapabilities.set({ ...DEFAULT_UPDATER_CAPABILITIES });
  updaterStatusEvent.set(null);
  updaterChannelStatus.set(null);
}

/** The last channel status read from Rust; null until one was. */
export const updaterChannelStatus = writable<UpdaterChannelStatus | null>(null);

/**
 * Resolves the active release channel in `"beta" | "stable"` form, preferring
 * the canonical Rust `updaterChannelStatus` snapshot when hydrated and falling
 * back cleanly to `fallbackIncludeBetas` (defaulting to `"stable"`) before
 * hydration or in non-Tauri environments.
 */
export function resolveActiveUpdateChannel(
  status: UpdaterChannelStatus | null | undefined,
  fallbackIncludeBetas = false,
): "beta" | "stable" {
  if (status?.channel) {
    return status.channel.endsWith("beta") ? "beta" : "stable";
  }
  return fallbackIncludeBetas ? "beta" : "stable";
}

/**
 * Whether this install may be updated in place. Only the headless Linux suite
 * may; every other one, and one not read yet, gets its release page. Rust
 * refuses the rest as well.
 */
export function canUpdateInPlace(status: UpdaterChannelStatus | null | undefined): boolean {
  return status?.self_swap_supported === true && status.install_kind === "linux_headless_suite";
}

export function getUpdaterChannelStatus(): Promise<UpdaterChannelStatus> {
  return invoke<UpdaterChannelStatus>("cmd_updater_channel_status");
}

export function setUpdaterChannel(channel: OssReleaseChannel): Promise<UpdaterChannelStatus> {
  return invoke<UpdaterChannelStatus>("cmd_updater_set_channel", { channel });
}

export function checkUpdaterChannel(options?: {
  channel?: ReleaseChannel;
  manual?: boolean;
  confirmLabsToOssDowngrade?: boolean;
}): Promise<UpdateCheck> {
  return invoke<UpdateCheck>("cmd_updater_check", {
    channel: options?.channel,
    manual: options?.manual,
    confirmLabsToOssDowngrade: options?.confirmLabsToOssDowngrade,
  });
}

/**
 * Downloads, cryptographically verifies, and privately stages the last
 * Rust-verified update target cached by `cmd_updater_check`.
 * Passes zero target URLs, SHA-256 digests, or Ed25519 signatures from JS.
 */
export function stageVerifiedUpdate(): Promise<StagedUpdate> {
  return invoke<StagedUpdate>("cmd_updater_download_and_stage");
}

/**
 * Evaluates restart readiness using live backend workload state computed inside
 * Rust (build leases, agent runs, Git mutation guards, and `waylode-ptyd`).
 */
export function getUpdaterReadiness(): Promise<UpdateReadiness> {
  return invoke<UpdateReadiness>("cmd_updater_readiness");
}

/**
 * Applies the privately staged update to the headless Linux suite, using
 * Rust-computed workload gating. Takes no target path or workload override, and
 * Rust refuses every other install.
 */
export function applyStagedUpdate(): Promise<ApplySwapOutcome> {
  return invoke<ApplySwapOutcome>("cmd_updater_apply");
}

export function rollbackLastUpdateSwap(): Promise<RollbackOutcome> {
  return invoke<RollbackOutcome>("cmd_updater_rollback");
}

/**
 * Subscribes to Rust updater state machine phase transitions emitted on
 * `updater-status-changed`. Safely no-ops in non-Tauri environments.
 */
export async function onUpdaterStatusChanged(
  handler?: (event: UpdaterStatusEvent) => void,
): Promise<UnlistenFn> {
  try {
    return await listen<UpdaterStatusEvent>(UPDATER_STATUS_EVENT, (ev) => {
      updaterStatusEvent.set(ev.payload);
      handler?.(ev.payload);
    });
  } catch {
    return () => {};
  }
}
