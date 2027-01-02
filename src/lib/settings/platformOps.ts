// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";

export type CustomLauncherMode = "terminal" | "acp";

export interface CustomLauncherProfile {
  id: string;
  label: string;
  binary: string;
  args: string[];
  env: Record<string, string>;
  mode: CustomLauncherMode;
  ready_pattern: string | null;
}

export interface ImportedRepoEntry {
  path: string;
  name: string;
  source: string;
  group: string | null;
  /** The file that defines the group. Two files can use one name. */
  group_id: string | null;
  exists: boolean;
}

export interface ImportedMcpEntry {
  name: string;
  command: string;
  args: string[];
  source: string;
  redacted?: boolean;
}

export interface ImportedSettingEntry {
  source: string;
  source_key: string;
  target_key: string;
  label: string;
  value: unknown;
  source_file?: string;
}

export interface ImportedSessionEntry {
  id: string;
  source: string;
  title: string;
  repo_path: string | null;
  updated_at_ms: number;
  turn_count: number;
  preview_excerpt: string;
  transcript_body: string;
  redacted?: boolean;
}

export interface DetectedClientSummary {
  id: string;
  label: string;
  detected: boolean;
  repositories: number;
  mcp_servers: number;
  settings?: number;
  sessions?: number;
  warnings: number;
}

export interface WorkspaceImportPreview {
  scanned_sources: string[];
  repositories: ImportedRepoEntry[];
  mcp_servers: ImportedMcpEntry[];
  settings?: ImportedSettingEntry[];
  sessions?: ImportedSessionEntry[];
  warnings: string[];
  detected_clients?: DetectedClientSummary[];
  existing_mcp_names?: string[];
}

export type McpConflictPolicy = "skip" | "rename";

export interface BatchRepoImportItem {
  path: string;
  name?: string | null;
  group?: string | null;
  group_id?: string | null;
}

export interface McpImportItem {
  name: string;
  target_name?: string | null;
  command: string;
  args: string[];
  source: string;
  on_conflict: McpConflictPolicy;
  enabled?: boolean;
}

export interface SettingImportItem {
  source: string;
  source_key: string;
  target_key: string;
  value: unknown;
}

export interface SessionImportItem {
  id: string;
  source: string;
  title: string;
  repo_path: string | null;
  updated_at_ms: number;
  turn_count: number;
  preview_excerpt: string;
  transcript_body: string;
}

export interface WorkspaceImportApplyRequest {
  repositories: BatchRepoImportItem[];
  mcp_servers: McpImportItem[];
  settings?: SettingImportItem[];
  sessions?: SessionImportItem[];
}

export interface SavedMcpServerEntry {
  name: string;
  command: string;
  args: string[];
  source: string;
  enabled?: boolean;
}

export interface SavedSettingImport {
  target_key: string;
  source: string;
  value: unknown;
}

export interface SkippedSettingImport {
  target_key: string;
  source: string;
  reason: string;
}

export interface FailedSettingImport {
  target_key: string;
  source: string;
  error: string;
}

export interface SavedSessionImport {
  id: string;
  source: string;
  title: string;
  archive_path: string;
  redacted: boolean;
}

export interface SkippedSessionImport {
  id: string;
  source: string;
  reason: string;
}

export interface FailedSessionImport {
  id: string;
  source: string;
  error: string;
}

export interface ValidatedRepoImport {
  path: string;
  name: string;
  group: string | null;
  group_id: string | null;
}

export interface SkippedRepoImport {
  path: string;
  reason: string;
}

export interface SkippedMcpImport {
  name: string;
  source: string;
  reason: string;
}

export interface FailedMcpImport {
  name: string;
  source: string;
  error: string;
}

export interface WorkspaceImportApplyReceipt {
  validated_repositories: ValidatedRepoImport[];
  missing_repositories: SkippedRepoImport[];
  imported_mcp_servers: SavedMcpServerEntry[];
  skipped_mcp_servers: SkippedMcpImport[];
  failed_mcp_servers: FailedMcpImport[];
  imported_settings?: SavedSettingImport[];
  skipped_settings?: SkippedSettingImport[];
  failed_settings?: FailedSettingImport[];
  imported_sessions?: SavedSessionImport[];
  skipped_sessions?: SkippedSessionImport[];
  failed_sessions?: FailedSessionImport[];
}

export interface DiagnosticsBundleReceipt {
  generated_at: string;
  output_path: string | null;
  redacted_count: number;
  size_bytes: number;
  bundle_json: string;
}

const SLUG_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const UNSAFE_BINARY_RE = /[;&|\x60$><\n\r\0]/;

export function validateCustomLauncherProfile(profile: CustomLauncherProfile): string | null {
  if (!SLUG_RE.test(profile.id.trim())) {
    return "Launcher ID must be 1–64 lowercase letters, digits, '-' or '_' starting with a letter/digit.";
  }
  if (!profile.label.trim()) {
    return "Launcher label is required.";
  }
  const binary = profile.binary.trim();
  if (!binary || UNSAFE_BINARY_RE.test(binary)) {
    return "Binary path is required and cannot contain shell metacharacters.";
  }
  if (profile.mode !== "terminal" && profile.mode !== "acp") {
    return "Launcher mode must be 'terminal' or 'acp'.";
  }
  return null;
}

export function listCustomLaunchers(): Promise<CustomLauncherProfile[]> {
  return invoke<CustomLauncherProfile[]>("cmd_custom_launchers_list");
}

export function saveCustomLaunchers(
  profiles: CustomLauncherProfile[],
): Promise<CustomLauncherProfile[]> {
  return invoke<CustomLauncherProfile[]>("cmd_custom_launchers_save", { profiles });
}

export function previewWorkspaceImport(
  sourceKind?: string | null,
  customPath?: string | null,
): Promise<WorkspaceImportPreview> {
  return invoke<WorkspaceImportPreview>("cmd_workspace_import_preview", {
    sourceKind: sourceKind?.trim() ? sourceKind.trim() : null,
    customPath: customPath?.trim() ? customPath.trim() : null,
  });
}

export function applyWorkspaceImport(
  request: WorkspaceImportApplyRequest,
): Promise<WorkspaceImportApplyReceipt> {
  return invoke<WorkspaceImportApplyReceipt>("cmd_workspace_import_apply", {
    request,
  });
}

export function exportDiagnosticsBundle(
  repoPath?: string | null,
): Promise<DiagnosticsBundleReceipt> {
  return invoke<DiagnosticsBundleReceipt>("cmd_export_diagnostics_bundle", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
  });
}
