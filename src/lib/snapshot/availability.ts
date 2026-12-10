import { ipcErrorKind } from "../ipc/invoke";
import type { SnapshotClient } from "./client";

/** The text of a rejection: an `Error`, an IPC `{ message }` object, or a string. */
export function refusalMessage(cause: unknown): string {
  if (cause instanceof Error) return cause.message;
  if (typeof cause === "object" && cause !== null && "message" in cause && typeof cause.message === "string") {
    return cause.message;
  }
  return String(cause);
}

/** True when the backend rejected a command because sign-in is required. */
export function isSignInRequired(cause: unknown): boolean {
  if ((ipcErrorKind(cause) as string) === "sign_in_required") return true;
  return (
    typeof cause === "object" &&
    cause !== null &&
    "kind" in cause &&
    (cause as { kind: unknown }).kind === "sign_in_required"
  );
}

/**
 * Asks the backend whether snapshot import is available for a repository, by
 * making the cheapest gated read (`list`). `null` means it answered; a string is
 * the backend's own reason for refusing (signed out, disabled in Settings, an
 * untrusted repository), unchanged: the page does not decide this and never
 * says "on" on the backend's behalf.
 */
export async function snapshotRefusal(client: SnapshotClient, repoPath: string): Promise<string | null> {
  try {
    await client.list(repoPath);
    return null;
  } catch (cause) {
    return refusalMessage(cause);
  }
}
