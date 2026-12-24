// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type { UpdateCheck } from "./updateCheck";

export type ReleaseChannel = "oss-stable" | "oss-beta" | "labs-stable" | "labs-beta";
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
}

export interface VerifiedUpdaterTarget {
  version: string;
  channel: ReleaseChannel;
  platform: string;
  url: string;
  signature: string;
  sha256: string;
  file_name: string;
  notes_url: string;
  critical: boolean;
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

export interface BusyWorkloadSnapshot {
  active_build_leases: number;
  active_agent_runs: number;
  active_git_mutations: number;
  ptyd_preserved_terminals: number;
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

/** Windows NSIS / MSI Authenticode and elevation metadata captured during a swap. */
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
}

export interface RollbackOutcome {
  restored: boolean;
  restored_version: string;
  install_target: string;
  backup_path: string;
}

export function getUpdaterChannelStatus(): Promise<UpdaterChannelStatus> {
  return invoke<UpdaterChannelStatus>("cmd_updater_channel_status");
}

export function setUpdaterChannel(channel: ReleaseChannel): Promise<UpdaterChannelStatus> {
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

export function downloadAndStageUpdate(
  target: VerifiedUpdaterTarget,
  isDowngrade = false,
): Promise<StagedUpdate> {
  return invoke<StagedUpdate>("cmd_updater_download_and_stage", {
    target,
    isDowngrade,
  });
}

export function getUpdaterReadiness(
  version: string,
  channel: ReleaseChannel,
  workload?: BusyWorkloadSnapshot,
): Promise<UpdateReadiness> {
  return invoke<UpdateReadiness>("cmd_updater_readiness", {
    version,
    channel,
    workload,
  });
}

export function applyStagedUpdate(options?: {
  installTarget?: string;
  workload?: BusyWorkloadSnapshot;
}): Promise<ApplySwapOutcome> {
  return invoke<ApplySwapOutcome>("cmd_updater_apply", {
    installTarget: options?.installTarget,
    workload: options?.workload,
  });
}

export function rollbackLastUpdateSwap(): Promise<RollbackOutcome> {
  return invoke<RollbackOutcome>("cmd_updater_rollback");
}
