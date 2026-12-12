/**
 * Classifies Mavi thread launch rejections so the composer can offer inline
 * recovery (repository trust approval or switching agents on a missing CLI)
 * without probing `PATH` ahead of submission.
 */
import { readIpcError } from "../ipc/invoke";

export type MaviLaunchError =
  | { readonly kind: "repository_trust_required"; readonly path: string | null; readonly message: string }
  | { readonly kind: "missing_cli"; readonly message: string }
  | { readonly kind: "plain"; readonly message: string };

const MISSING_CLI_PATTERN =
  /not installed|not on the path|not found|no such file or directory|cannot find|enoent|unknown custom launcher|select an acp custom launcher/i;

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "string") return error;
  if (error && typeof error === "object" && typeof (error as { message?: unknown }).message === "string") {
    return (error as { message: string }).message;
  }
  return String(error);
}

/**
 * Inspects a `cmd_mavi_start` failure using `readIpcError` first, falling back
 * to missing-CLI detection for plain launch rejections from `resolve()` / ACP
 * spawn.
 */
export function classifyMaviLaunchError(
  error: unknown,
  fallbackRepoPath: string | null = null,
): MaviLaunchError {
  const ipc = readIpcError(error);
  if (ipc?.kind === "repository_trust_required") {
    const detail = ipc.detail;
    const named =
      detail && typeof detail === "object" ? (detail as { path?: unknown }).path : undefined;
    const path = typeof named === "string" && named.trim() ? named : fallbackRepoPath;
    return {
      kind: "repository_trust_required",
      path: path || null,
      message: ipc.message,
    };
  }

  const message = ipc?.message ?? errorText(error);
  if (MISSING_CLI_PATTERN.test(message)) {
    return { kind: "missing_cli", message };
  }
  return { kind: "plain", message };
}
