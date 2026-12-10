/**
 * Derives a safe, time-boxed scoped capability grant from a Mavi tool approval
 * request so users can allow repeated safe commands or file edits inline
 * without escalating the whole thread or opening the Policy Activity modal.
 */
import { isEditTool, relativeTo, toolPath } from "./rows";
import type { ToolItem } from "./types";

export interface InlineGrantDuration {
  readonly label: string;
  readonly ttlSecs: number;
}

export const INLINE_GRANT_DURATIONS: readonly InlineGrantDuration[] = [
  { label: "15 min", ttlSecs: 900 },
  { label: "1 hour", ttlSecs: 3600 },
] as const;

export interface DerivedGrantScope {
  readonly kind: "command" | "path";
  readonly argvPrefixes: readonly string[];
  readonly pathGlobs: readonly string[];
  /** Human-readable scope value (command prefix or repository-relative path). */
  readonly value: string;
  /** Short category label shown in the preview ("Command prefix" or "Path"). */
  readonly kindLabel: string;
  /** Default audit reason stored with the capability grant. */
  readonly reason: string;
}

/**
 * Shell operators and characters rejected by `tokenize_simple_command` in
 * `src-tauri/src/grants/capability.rs`.
 */
const SHELL_META_RE = /[;&|><`$()\\\n\r"'*?!]/;
const ENV_ASSIGN_RE = /^[A-Za-z_][A-Za-z0-9_]*=/;

/**
 * Extracts a clean 1-to-2 token command prefix from a Bash command string,
 * stopping before flags, shell operators, or quoted/compound syntax.
 */
export function deriveBashArgvPrefix(command: string): string | null {
  const trimmed = command.trim();
  if (!trimmed) return null;

  // Inspect only the first line/segment before any compound operator.
  const firstLine = trimmed.split(/\r?\n/, 1)[0]?.trim() ?? "";
  if (!firstLine) return null;

  const rawTokens = firstLine.split(/\s+/).filter(Boolean);
  const tokens: string[] = [];

  for (const token of rawTokens) {
    if (tokens.length === 0 && ENV_ASSIGN_RE.test(token)) {
      // Skip leading VAR=value assignments only if safe; bail if it contains shell syntax.
      if (SHELL_META_RE.test(token)) return null;
      continue;
    }
    if (SHELL_META_RE.test(token)) break;
    if (tokens.length > 0 && token.startsWith("-")) break;
    tokens.push(token);
    if (tokens.length >= 2) break;
  }

  if (tokens.length === 0) return null;
  return tokens.join(" ");
}

/**
 * Derives a repository-relative path glob for an edit tool, rejecting paths
 * outside `root` or containing parent-directory traversals.
 */
export function deriveEditPathGlob(tool: ToolItem, root: string): string | null {
  const rawPath = toolPath(tool);
  if (!rawPath) return null;

  const rel = relativeTo(rawPath, root);
  if (rel) {
    if (rel.split("/").includes("..")) return null;
    return rel;
  }

  // Handle already-relative paths without leading slash or drive letter.
  const normalized = rawPath.replace(/\\/g, "/").replace(/^\.\//, "");
  if (
    !normalized ||
    normalized.startsWith("/") ||
    /^[A-Za-z]:\//.test(normalized) ||
    normalized.split("/").includes("..")
  ) {
    return null;
  }
  return normalized;
}

/**
 * Derives an inline scoped capability grant from a Mavi `ToolItem` when a
 * local repository `root` is available. Returns `null` when no safe scope can
 * be derived.
 */
export function deriveMaviGrantScope(tool: ToolItem, root: string | null): DerivedGrantScope | null {
  if (!root || !root.trim()) return null;

  if (tool.name === "Bash") {
    const command = typeof tool.input.command === "string" ? tool.input.command : null;
    if (!command) return null;
    const prefix = deriveBashArgvPrefix(command);
    if (!prefix) return null;
    return {
      kind: "command",
      argvPrefixes: [prefix],
      pathGlobs: [],
      value: prefix,
      kindLabel: "Command prefix",
      reason: `Inline grant from Mavi for "${prefix}"`,
    };
  }

  if (isEditTool(tool.name)) {
    const pathGlob = deriveEditPathGlob(tool, root);
    if (!pathGlob) return null;
    return {
      kind: "path",
      argvPrefixes: [],
      pathGlobs: [pathGlob],
      value: pathGlob,
      kindLabel: "Path",
      reason: `Inline grant from Mavi for ${tool.name} on "${pathGlob}"`,
    };
  }

  return null;
}
