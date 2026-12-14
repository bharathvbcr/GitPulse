/**
 * In-memory pending `waylode://labs-grant` and `waylode://referral` deep-link
 * state for Waylode Primary (100% offline / local-first).
 *
 * Security invariants:
 * - Grant tokens are kept strictly in memory until dismissed or app exit and
 *   are NEVER written to localStorage, sessionStorage, or disk.
 * - No network calls are ever triggered from Primary deep-link handling.
 */

import { writable } from "svelte/store";

export type PendingPrimaryDeepLink =
  | { kind: "labs_grant"; token: string; scheme: string }
  | { kind: "referral"; code: string; scheme: string };

export const pendingPrimaryDeepLink = writable<PendingPrimaryDeepLink | null>(null);
export const localReferralAcknowledgement = writable<string | null>(null);

export function queuePendingPrimaryDeepLink(link: PendingPrimaryDeepLink): void {
  pendingPrimaryDeepLink.set(link);
}

export function clearPendingPrimaryDeepLink(): void {
  pendingPrimaryDeepLink.set(null);
}

export function recordLocalReferralAcknowledgement(code: string): void {
  localReferralAcknowledgement.set(code);
}
