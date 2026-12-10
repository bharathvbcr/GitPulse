import type { DenyOnlyDecisionKind, DenyOnlySignRequest, SignedApprovalDecision } from "@waylode/crypto";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
} from "../../plugins/with-nse";
import type { ControlPlaneState } from "../client/ControlPlaneClient";

export const DEFAULT_NOTIFICATION_ACTION_IDENTIFIER =
  "expo.modules.notifications.actions.DEFAULT";

export interface NotificationResponseLike {
  readonly actionIdentifier: string;
  readonly notification: {
    readonly request: {
      readonly identifier?: string;
      readonly content: {
        readonly data?: Record<string, unknown>;
      };
    };
  };
}

export interface ExtractedApprovalNotificationData {
  readonly ticketId: string;
  readonly hostId: string;
  readonly inputSha256: string;
  readonly expiresAt: number;
}

export interface ApprovalNotificationResponseHandlerOptions {
  readonly defaultActionIdentifier?: string;
  readonly navigateToApproval: (ticketId: string) => void;
  readonly signDenyWithoutApprove: (request: DenyOnlySignRequest) => Promise<SignedApprovalDecision>;
  readonly submitApprovalDecision: (signed: SignedApprovalDecision) => void;
  readonly now?: () => number;
  readonly onError?: (err: unknown) => void;
}

/**
 * Returns true while the approval ticket screen should display a syncing state
 * instead of assuming a missing ticket is no longer pending (cold start / reconnect).
 */
export function isApprovalTicketSyncing(
  state: Pick<ControlPlaneState, "connectionState" | "resyncing" | "hasReceivedSnapshot">,
): boolean {
  if (state.connectionState === "revoked") {
    return false;
  }
  return (
    state.connectionState === "connecting" ||
    state.connectionState === "handshaking" ||
    state.resyncing ||
    !state.hasReceivedSnapshot
  );
}

/**
 * Parses ticket metadata from a notification `data` / `userInfo` dictionary,
 * falling back to extracting `ticketId` from `deep_link` (`gitpulse://approvals/<ticketId>`).
 */
export function extractApprovalNotificationPayload(
  data: Record<string, unknown> | undefined,
  nowMs: number = Date.now(),
): ExtractedApprovalNotificationData {
  const rec = data ?? {};
  let ticketId = typeof rec.ticket_id === "string" ? rec.ticket_id.trim() : "";
  if (!ticketId && typeof rec.deep_link === "string") {
    const match = /^gitpulse:\/\/approvals\/([^/?#]+)/i.exec(rec.deep_link.trim());
    if (match?.[1]) {
      try {
        ticketId = decodeURIComponent(match[1]);
      } catch {
        ticketId = match[1];
      }
    }
  }

  const hostId =
    typeof rec.host_id === "string" && rec.host_id.trim().length > 0
      ? rec.host_id.trim()
      : typeof rec.host_device === "string"
        ? rec.host_device.trim()
        : "";

  const inputSha256 =
    typeof rec.input_sha256 === "string" ? rec.input_sha256.trim() : "";

  let expiresAt = Math.floor(nowMs / 1000) + 300;
  if (typeof rec.expires_at === "number" && Number.isFinite(rec.expires_at) && rec.expires_at > 0) {
    expiresAt = Math.floor(rec.expires_at);
  } else if (typeof rec.expires_at === "string" && rec.expires_at.trim().length > 0) {
    const parsed = Number(rec.expires_at);
    if (Number.isFinite(parsed) && parsed > 0) {
      expiresAt = Math.floor(parsed);
    }
  }

  return { ticketId, hostId, inputSha256, expiresAt };
}

/**
 * Creates a deduplicating handler for both live `addNotificationResponseReceivedListener`
 * events and cold-start `getLastNotificationResponseAsync` recovery.
 *
 * Security invariant (Opus M1 & M2):
 * - Default tap (`DEFAULT_ACTION_IDENTIFIER`) routes to `/approvals/<ticketId>` where the user
 *   inspects full canonical bytes before deciding.
 * - Quick actions accept ONLY `ACTION_DENY_ID` and `ACTION_DENY_AND_INTERRUPT_ID` and sign
 *   exclusively through hardware P-256 biometrics (`signDenyWithoutApprove`).
 */
export function createApprovalNotificationResponseHandler(
  options: ApprovalNotificationResponseHandlerOptions,
): (response: NotificationResponseLike | null | undefined) => Promise<boolean> {
  const defaultActionId =
    options.defaultActionIdentifier ?? DEFAULT_NOTIFICATION_ACTION_IDENTIFIER;
  const now = options.now ?? (() => Date.now());
  const handledKeys = new Set<string>();

  return async (response: NotificationResponseLike | null | undefined): Promise<boolean> => {
    if (!response) return false;

    const actionId = response.actionIdentifier;
    const data = response.notification?.request?.content?.data;
    const payload = extractApprovalNotificationPayload(data, now());
    const requestId = response.notification?.request?.identifier ?? "";
    const dedupKey = `${requestId}:${actionId}:${payload.ticketId}`;

    if (handledKeys.has(dedupKey)) {
      return false;
    }

    if (actionId === defaultActionId) {
      if (!payload.ticketId) return false;
      handledKeys.add(dedupKey);
      options.navigateToApproval(payload.ticketId);
      return true;
    }

    if (actionId === ACTION_DENY_ID || actionId === ACTION_DENY_AND_INTERRUPT_ID) {
      if (!payload.ticketId || !payload.hostId || !payload.inputSha256) {
        return false;
      }
      handledKeys.add(dedupKey);
      const decision: DenyOnlyDecisionKind =
        actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";

      try {
        const signed = await options.signDenyWithoutApprove({
          host_id: payload.hostId,
          ticket_id: payload.ticketId,
          input_sha256: payload.inputSha256,
          decision,
          expires_at: payload.expiresAt,
        });
        options.submitApprovalDecision(signed);
        options.navigateToApproval(payload.ticketId);
        return true;
      } catch (err) {
        options.onError?.(err);
        return false;
      }
    }

    return false;
  };
}
