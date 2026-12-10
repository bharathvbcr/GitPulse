import type { NativeApprovalSheetOutcome } from "@waylode/crypto";
import type { ApprovalTicket, SessionSnapshot } from "../protocol/types";

/**
 * Resolves the active session matching an approval ticket so native sheets and
 * approval detail screens can display worktree context and session diffs.
 */
export function resolveTicketSession(
  sessions: readonly SessionSnapshot[],
  ticket: Pick<ApprovalTicket, "session_id" | "ticket_id">,
): SessionSnapshot | undefined {
  return sessions.find(
    (s) =>
      s.session_key === ticket.session_id ||
      s.provider_session_id === ticket.session_id ||
      s.pending_approval_ids.includes(ticket.ticket_id),
  );
}

/**
 * Derives a concise worktree label (branch name preferred, falling back to worktree path).
 */
export function deriveWorktreeLabel(
  session: Pick<SessionSnapshot, "branch" | "worktree_path"> | undefined,
): string | undefined {
  if (!session) return undefined;
  const branch = session.branch?.trim();
  if (branch) return branch;
  const worktreePath = session.worktree_path?.trim();
  return worktreePath || undefined;
}

/**
 * Invokes `launchNativeApprovalSheet` and converts rejected promises into a safe
 * `NativeApprovalSheetOutcome` so UI callers never leak unhandled rejections.
 */
export async function executeNativeApprovalSheet(
  launchFn: (ticket: ApprovalTicket) => Promise<NativeApprovalSheetOutcome>,
  ticket: ApprovalTicket,
): Promise<NativeApprovalSheetOutcome> {
  try {
    return await launchFn(ticket);
  } catch (err) {
    return {
      status: "biometric_failed",
      error_message:
        err instanceof Error
          ? err.message
          : "Failed to open native approval sheet.",
    };
  }
}
