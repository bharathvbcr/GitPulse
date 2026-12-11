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

export interface WorkspaceImportPreview {
  scanned_sources: string[];
  repositories: ImportedRepoEntry[];
  mcp_servers: ImportedMcpEntry[];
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
const RESERVED_LAUNCHER_IDS = new Set(["claude", "manvi", "codex", "grok", "agy", "shell"]);
const UNSAFE_BINARY_RE = /[\s;&|\x60$\x3e\x3c()\x27\x22*?{}[\]!#~=\n\r\t\0]/;
const ENV_KEY_RE = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
const FORBIDDEN_LAUNCHER_ENV_PREFIXES = ["LD_", "DYLD_", "GIT_"] as const;
const FORBIDDEN_LAUNCHER_ENV_EXACT = new Set(["BASH_ENV", "ENV", "IFS", "CDPATH", "SHELLOPTS"]);
const MAX_CUSTOM_LAUNCHER_ARGS = 32;
const MAX_CUSTOM_LAUNCHER_ENV = 32;

export const CUSTOM_LAUNCHERS_UPDATED_EVENT = "gitpulse:custom-launchers-updated";

export function notifyCustomLaunchersUpdated(profiles?: CustomLauncherProfile[]): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(
    new CustomEvent(CUSTOM_LAUNCHERS_UPDATED_EVENT, {
      detail: profiles ? { profiles } : undefined,
    }),
  );
}

export function onCustomLaunchersUpdated(handler: () => void): () => void {
  if (typeof window === "undefined") return () => {};
  const listener = () => handler();
  window.addEventListener(CUSTOM_LAUNCHERS_UPDATED_EVENT, listener);
  return () => window.removeEventListener(CUSTOM_LAUNCHERS_UPDATED_EVENT, listener);
}

export function validateCustomLauncherEnvKey(rawKey: string): string | null {
  const key = rawKey.trim();
  if (!ENV_KEY_RE.test(key)) {
    return `Invalid environment variable name "${key || "(empty)"}". Use letters, digits, and '_' (not starting with a digit).`;
  }
  const upper = key.toUpperCase();
  if (
    FORBIDDEN_LAUNCHER_ENV_EXACT.has(upper) ||
    FORBIDDEN_LAUNCHER_ENV_PREFIXES.some((prefix) => upper.startsWith(prefix))
  ) {
    return `Cannot override protected environment variable "${key}".`;
  }
  return null;
}

export function validateCustomLauncherProfile(profile: CustomLauncherProfile): string | null {
  const id = profile.id.trim();
  if (!SLUG_RE.test(id)) {
    return "Launcher ID must be 1–64 lowercase letters, digits, '-' or '_' starting with a letter/digit.";
  }
  if (RESERVED_LAUNCHER_IDS.has(id)) {
    return `Launcher ID "${id}" conflicts with a built-in launcher.`;
  }
  const label = profile.label.trim();
  if (!label || label.length > 80) {
    return "Launcher label is required (1–80 characters).";
  }
  if (/[\x00-\x1f\x7f\u202A-\u202E\u2066-\u2069]/.test(label)) {
    return "Launcher label cannot contain control or bidi characters.";
  }
  const binary = profile.binary.trim();
  if (!binary || binary.length > 512) {
    return "Binary path is required (1–512 characters).";
  }
  if (binary.startsWith("-")) {
    return "Binary path cannot begin with '-'.";
  }
  if (UNSAFE_BINARY_RE.test(binary) || /[\x00-\x1f\x7f]/.test(binary)) {
    return "Binary path cannot contain whitespace, control characters, or shell metacharacters.";
  }
  if (binary.split(/[\\/]/).includes("..")) {
    return "Binary path cannot contain '..' path traversal components.";
  }
  if (profile.mode !== "terminal" && profile.mode !== "acp") {
    return "Launcher mode must be 'terminal' or 'acp'.";
  }
  if (profile.args.length > MAX_CUSTOM_LAUNCHER_ARGS) {
    return `At most ${MAX_CUSTOM_LAUNCHER_ARGS} arguments are allowed.`;
  }
  for (const arg of profile.args) {
    if (/[\0\r\n]/.test(arg)) {
      return "Arguments cannot contain NUL or newline characters.";
    }
  }
  const envEntries = Object.entries(profile.env ?? {});
  if (envEntries.length > MAX_CUSTOM_LAUNCHER_ENV) {
    return `At most ${MAX_CUSTOM_LAUNCHER_ENV} environment variables are allowed.`;
  }
  for (const [rawKey, value] of envEntries) {
    const keyErr = validateCustomLauncherEnvKey(rawKey);
    if (keyErr) return keyErr;
    if (typeof value !== "string" || value.includes("\0")) {
      return `Environment value for "${rawKey.trim()}" cannot contain NUL bytes.`;
    }
  }
  if (profile.ready_pattern !== null && profile.ready_pattern !== undefined) {
    const pat = profile.ready_pattern.trim();
    if (pat.length > 256 || /[\x00-\x1f\x7f]/.test(pat)) {
      return "Ready regex must be at most 256 characters and contain no control characters.";
    }
    if (pat) {
      try {
        new RegExp(pat);
      } catch {
        return "Ready regex is not a valid regular expression.";
      }
    }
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

export function exportDiagnosticsBundle(
  repoPath?: string | null,
  outputPath?: string | null,
): Promise<DiagnosticsBundleReceipt> {
  return invoke<DiagnosticsBundleReceipt>("cmd_export_diagnostics_bundle", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
    outputPath: outputPath?.trim() ? outputPath.trim() : null,
  });
}
