// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import { clean } from "./sessionActivity";

/** A peer message waiting to wake one hosted `agy` tab (`desktop::peer_wake::PeerWake`). */
export interface PeerWake {
  sessionId: string | null;
  providerSessionId: string | null;
  peerId: string;
  fromPeer: string | null;
  msgId: string;
}

/** What `cmd_peer_inbox_pending` answers: the wakes waiting, and the stored `auto_wake` if a record is bound. */
export interface PeerInboxPending {
  wakes: PeerWake[];
  autoWake: boolean | null;
}

/** The tab a wake is judged against. */
export interface PeerTab {
  sessionId: string | null;
  providerSessionId: string | null;
}

const str = (value: unknown): string | null => (typeof value === "string" && value !== "" ? value : null);

/** Reads one wake from an event or command payload; `null` when it names no message. */
export function parsePeerWake(raw: unknown): PeerWake | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  const msgId = str(r.msg_id);
  const peerId = str(r.peer_id);
  if (!msgId || !peerId) return null;
  return {
    sessionId: str(r.session_id),
    providerSessionId: str(r.provider_session_id),
    peerId,
    fromPeer: str(r.from_peer),
    msgId,
  };
}

/** Whether `wake` is for this tab, by terminal id or by (case-insensitive) conversation id. */
export function peerWakeMatchesTab(wake: PeerWake, tab: PeerTab): boolean {
  if (tab.sessionId && wake.sessionId === tab.sessionId) return true;
  return Boolean(
    tab.providerSessionId &&
      wake.providerSessionId &&
      tab.providerSessionId.toLowerCase() === wake.providerSessionId.toLowerCase(),
  );
}

/** The name the pill shows for a wake's sender. */
export function peerWakeSender(wake: PeerWake): string | null {
  return clean(wake.fromPeer ?? wake.peerId, 64);
}

/** The newest wake in a pull that is for `tab`, or `null`. */
export function newestWakeFor(pending: PeerInboxPending, tab: PeerTab): PeerWake | null {
  const mine = pending.wakes.filter((wake) => peerWakeMatchesTab(wake, tab));
  return mine.length > 0 ? mine[mine.length - 1] : null;
}

export function parsePeerInboxPending(raw: unknown): PeerInboxPending {
  const r = raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const wakes = Array.isArray(r.wakes)
    ? r.wakes.map(parsePeerWake).filter((wake): wake is PeerWake => wake !== null)
    : [];
  return { wakes, autoWake: typeof r.auto_wake === "boolean" ? r.auto_wake : null };
}

/** Pulls the wakes the backend kept for a tab while it was unmounted or the window slept. */
export async function fetchPeerInboxPending(
  sessionId: string,
  providerSessionId: string | null,
  repoPath: string | null,
): Promise<PeerInboxPending> {
  return parsePeerInboxPending(
    await invoke<unknown>("cmd_peer_inbox_pending", { sessionId, providerSessionId, repoPath }),
  );
}

/** Stores the pill's Auto-wake choice on the tab's peer record. Resolves the stored value. */
export async function persistPeerAutoWake(repoPath: string, sessionId: string, enabled: boolean): Promise<boolean> {
  return invoke<boolean>("cmd_peer_set_auto_wake", { repoPath, sessionId, enabled });
}
