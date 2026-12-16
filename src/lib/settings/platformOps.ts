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
  exists: boolean;
}

export interface ImportedMcpEntry {
  name: string;
  command: string;
  args: string[];
  source: string;
}

export interface GitKrakenProfileSummary {
  profile_name: string;
  source: string;
  git_user_name: string | null;
  git_user_email: string | null;
  ssh_key_path: string | null;
  use_local_ssh_agent: boolean | null;
  workspace_names: string[];
}

export interface AppliedMcpServerOutcome {
  original_name: string;
  saved_name: string;
  source: string;
  status: string;
}

export interface ApplyMcpServersResult {
  config_path: string;
  applied_count: number;
  skipped_count: number;
  renamed_count: number;
  outcomes: AppliedMcpServerOutcome[];
}

export interface WorkspaceImportPreview {
  scanned_sources: string[];
  repositories: ImportedRepoEntry[];
  mcp_servers: ImportedMcpEntry[];
  gitkraken_profiles: GitKrakenProfileSummary[];
  warnings: string[];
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

export function applyImportedMcpServers(
  servers: ImportedMcpEntry[],
): Promise<ApplyMcpServersResult> {
  return invoke<ApplyMcpServersResult>("cmd_workspace_import_apply_mcp", {
    servers,
  });
}

export function exportDiagnosticsBundle(
  repoPath?: string | null,
  outputPath?: string | null,
): Promise<DiagnosticsBundleReceipt> {
  return invoke<DiagnosticsBundleReceipt>("cmd_export_diagnostics_bundle", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
    outputPath: outputPath?.trim() ? outputPath.trim() : null,
  });
}
