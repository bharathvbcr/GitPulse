// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { ApprovalTicket, SignedApprovalDecision } from "../protocol/types";

export type DenyKind = "deny" | "deny_and_interrupt";

export interface PendingDenial {
  readonly ticket_id: string;
  readonly decision: DenyKind;
}

/** What draining needs to know about the link. `ControlPlaneState` satisfies it. */
export interface DenialLinkState {
  readonly connectionState: string;
  readonly resyncing: boolean;
  readonly openTickets: readonly ApprovalTicket[];
}

export interface DenialActions {
  sign(request: {
    host_id: string;
    ticket_id: string;
    input_sha256: string;
    decision: DenyKind;
    expires_at: number;
  }): Promise<SignedApprovalDecision>;
  submit(signed: SignedApprovalDecision): void;
  report(ticketId: string, error: unknown): void;
  /** Removes the native copy, once this denial needs no more work here. */
  forget?(ticketId: string): void;
}

/**
 * Denials tapped on a notification, waiting to be signed.
 *
 * A push names a ticket but carries neither its host nor its input hash, and it
 * is not where a signature should take them from. So a denial waits for the
 * host's own snapshot and signs what the open ticket says.
 */
export class PendingDenials {
  private readonly waiting = new Map<string, DenyKind>();
  private draining = false;

  add(denial: PendingDenial): void {
    if (!denial.ticket_id) return;
    // "Deny & Stop" asks for more, so a plain deny never replaces it.
    if (this.waiting.get(denial.ticket_id) === "deny_and_interrupt") return;
    this.waiting.set(denial.ticket_id, denial.decision);
  }

  get size(): number {
    return this.waiting.size;
  }

  /** Signs what the current snapshot lets it sign, one prompt at a time. */
  async drain(getState: () => DenialLinkState, actions: DenialActions): Promise<void> {
    if (this.draining) return;
    this.draining = true;
    try {
      for (;;) {
        const state = getState();
        // Without a fresh snapshot, "not listed" would not mean "closed".
        if (state.connectionState !== "connected" || state.resyncing) return;
        const next = this.waiting.entries().next();
        if (next.done) return;
        const [ticketId, decision] = next.value;
        const ticket = state.openTickets.find((t) => t.ticket_id === ticketId);
        try {
          if (!ticket) {
            throw new Error("The request closed before your denial could be sent.");
          }
          const signed = await actions.sign({
            host_id: ticket.host_id,
            ticket_id: ticketId,
            input_sha256: ticket.input_sha256,
            decision,
            expires_at: ticket.expires_at,
          });
          actions.submit(signed);
        } catch (error) {
          actions.report(ticketId, error);
        }
        this.waiting.delete(ticketId);
        actions.forget?.(ticketId);
      }
    } finally {
      this.draining = false;
    }
  }
}
