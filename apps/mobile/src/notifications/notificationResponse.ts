import {
  WaylodeCrypto,
  type PendingDenialEntry,
  type SignedApprovalDecision,
} from "@waylode/crypto";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
} from "../../plugins/with-nse";
import type { ApprovalTicket } from "../protocol/types";

/** Matches `Notifications.DEFAULT_ACTION_IDENTIFIER` in `expo-notifications`. */
export const DEFAULT_NOTIFICATION_ACTION_ID = "expo.modules.notifications.actions.DEFAULT";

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

export interface ApprovalRouterLike {
  push: (target: { pathname: "/approvals/[ticketId]"; params: { ticketId: string } }) => void;
}

export interface ApprovalResponseClientLike {
  getState: () => {
    readonly openTickets: readonly ApprovalTicket[];
    readonly connectionState?: string;
  };
  requestInboxSnapshot: () => void;
  submitApprovalDecision: (signed: SignedApprovalDecision) => void;
}

export interface NotificationCryptoLike {
  signDenyWithoutApprove: typeof WaylodeCrypto.signDenyWithoutApprove;
  getPendingDenials: typeof WaylodeCrypto.getPendingDenials;
  clearPendingDenial: typeof WaylodeCrypto.clearPendingDenial;
}

/**
 * Extracts `ticket_id` from notification `data`, falling back to `deep_link`
 * (`gitpulse://approvals/<ticketId>`).
 */
export function extractTicketIdFromNotificationData(
  data: Record<string, unknown> | undefined,
): string {
  if (!data) return "";
  if (typeof data.ticket_id === "string" && data.ticket_id.trim().length > 0) {
    return data.ticket_id.trim();
  }
  if (typeof data.deep_link === "string") {
    const match = /^gitpulse:\/\/approvals\/([^/?#]+)/i.exec(data.deep_link.trim());
    if (match?.[1]) {
      try {
        return decodeURIComponent(match[1]);
      } catch {
        return match[1];
      }
    }
  }
  return "";
}

/**
 * Handles both default tap actions (warm and cold launch) and lock-screen Deny / Deny & Stop
 * actions from `expo-notifications`.
 *
 * Security invariant (Opus M1): NEVER signs `allow_once` from a notification response.
 * Default taps open `/approvals/[ticketId]` (and request a snapshot if not yet loaded)
 * where the user reviews the full canonical bytes in the native confirmation sheet.
 */
export async function handleApprovalNotificationResponse(params: {
  readonly response: NotificationResponseLike;
  readonly client: ApprovalResponseClientLike;
  readonly router?: ApprovalRouterLike | null;
  readonly crypto?: Pick<NotificationCryptoLike, "signDenyWithoutApprove">;
  readonly defaultActionIdentifier?: string;
}): Promise<"navigated" | "denied" | "ignored"> {
  const { response, client, router } = params;
  const actionId = response.actionIdentifier;
  const defaultId = params.defaultActionIdentifier ?? DEFAULT_NOTIFICATION_ACTION_ID;
  const data = response.notification.request.content.data ?? {};

  if (actionId === defaultId) {
    const ticketId = extractTicketIdFromNotificationData(data);
    if (!ticketId) return "ignored";

    const loaded = client.getState().openTickets.some((t) => t.ticket_id === ticketId);
    if (!loaded) {
      client.requestInboxSnapshot();
    }
    router?.push({
      pathname: "/approvals/[ticketId]",
      params: { ticketId },
    });
    return "navigated";
  }

  if (actionId !== ACTION_DENY_ID && actionId !== ACTION_DENY_AND_INTERRUPT_ID) {
    return "ignored";
  }

  const ticketId = extractTicketIdFromNotificationData(data);
  if (!ticketId) {
    return "ignored";
  }

  // Only allow Deny signing if the ticket matches trusted openTickets state or was
  // explicitly authenticated by the native NSE after Ed25519 + X25519 preview decryption.
  const trustedTicket = client.getState().openTickets.find((t) => t.ticket_id === ticketId);
  const previewAuthenticated = data.preview_authenticated === true;
  if (!trustedTicket && !previewAuthenticated) {
    return "ignored";
  }

  const rawHostId =
    typeof data.host_id === "string" && data.host_id.trim().length > 0
      ? data.host_id.trim()
      : typeof data.host_device === "string"
        ? data.host_device.trim()
        : "";
  const rawInputSha256 = typeof data.input_sha256 === "string" ? data.input_sha256.trim() : "";

  if (trustedTicket) {
    if (rawHostId && rawHostId !== trustedTicket.host_id) {
      return "ignored";
    }
    if (rawInputSha256 && rawInputSha256 !== trustedTicket.input_sha256) {
      return "ignored";
    }
  }

  const hostId = trustedTicket ? trustedTicket.host_id : rawHostId;
  const inputSha256 = trustedTicket ? trustedTicket.input_sha256 : rawInputSha256;
  const expiresAt = trustedTicket
    ? trustedTicket.expires_at
    : typeof data.expires_at === "number" && Number.isFinite(data.expires_at)
      ? data.expires_at
      : Math.floor(Date.now() / 1000) + 300;
  if (!hostId || !inputSha256) {
    return "ignored";
  }

  const decision = actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";
  const crypto = params.crypto ?? WaylodeCrypto;
  const signed = await crypto.signDenyWithoutApprove({
    host_id: hostId,
    ticket_id: ticketId,
    input_sha256: inputSha256,
    decision,
    expires_at: expiresAt,
  });
  client.submitApprovalDecision(signed);
  return "denied";
}

/**
 * Drains queued Android lock-screen Deny actions persisted by
 * `WaylodeNotificationActionReceiver` in `gitpulse_pending_denials`, signs each
 * with hardware P-256 (`signDenyWithoutApprove`), transmits `approval_decide`
 * over the encrypted tunnel, and clears the persisted entry.
 */
export async function drainPendingDenials(params: {
  readonly client: Pick<ApprovalResponseClientLike, "submitApprovalDecision"> &
    Partial<Pick<ApprovalResponseClientLike, "getState">>;
  readonly crypto?: NotificationCryptoLike;
  readonly inFlightTicketIds?: Set<string>;
  readonly nowSec?: () => number;
}): Promise<PendingDenialEntry[]> {
  const crypto = params.crypto ?? WaylodeCrypto;
  const inFlight = params.inFlightTicketIds ?? new Set<string>();
  const nowSec = params.nowSec ?? (() => Math.floor(Date.now() / 1000));
  const entries = await crypto.getPendingDenials();
  const processed: PendingDenialEntry[] = [];

  for (const entry of entries) {
    if (entry.decision !== "deny" && entry.decision !== "deny_and_interrupt") {
      continue;
    }
    if (!entry.ticket_id || !entry.host_id || !entry.input_sha256) {
      await crypto.clearPendingDenial(entry.ticket_id);
      continue;
    }
    // Discard expired pending denials without signing or submitting stale decisions.
    if (entry.expires_at > 0 && entry.expires_at <= nowSec()) {
      await crypto.clearPendingDenial(entry.ticket_id);
      continue;
    }
    // Keep pending denials persisted while the encrypted control-plane tunnel is disconnected.
    const connectionState = params.client.getState?.().connectionState;
    if (connectionState && connectionState !== "connected") {
      continue;
    }
    if (inFlight.has(entry.ticket_id)) {
      continue;
    }
    inFlight.add(entry.ticket_id);
    try {
      const signed = await crypto.signDenyWithoutApprove({
        host_id: entry.host_id,
        ticket_id: entry.ticket_id,
        input_sha256: entry.input_sha256,
        decision: entry.decision,
        expires_at: entry.expires_at,
      });
      params.client.submitApprovalDecision(signed);
      await crypto.clearPendingDenial(entry.ticket_id);
      processed.push(entry);
    } finally {
      inFlight.delete(entry.ticket_id);
    }
  }

  return processed;
}
