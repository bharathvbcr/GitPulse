// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * How the app names an agent: its callsign, with the role and job beside it.
 *
 * All three are what the agent said about itself. They help a person see who is
 * who and are never a key: every reply, handoff and claim transfer goes to the
 * id, which stays on screen next to the name so that a callsign cannot stand in
 * for another agent.
 */
import type { AgentBusMessage, AgentInboxThread, AgentWorkHandoff, ReconciledPeer, RemoteOrigin } from "./inboxTypes";

export interface AgentIdentity {
  /** The peer id: what the bus addresses. */
  id: string;
  /** What to call it: the callsign, else the id. */
  name: string;
  /** Whether `name` says something the id does not, so the id is worth printing too. */
  named: boolean;
  /** Empty when the agent claimed none. */
  role: string;
  /** Empty when the agent claimed none. */
  jobId: string;
  /**
   * The host it wrote from, as that host's person labels it, else the host's id. Set only for
   * an agent of another host: nothing here vouches for who it is.
   */
  host?: string;
}

/** What the id of every sender on another host starts with: `remote:<host id>:<peer id>`. */
const REMOTE_PREFIX = "remote:";

function remoteIdentity(id: string, origin?: RemoteOrigin, callsign?: string, role?: string, jobId?: string): AgentIdentity {
  const [hostId, ...peer] = id.startsWith(REMOTE_PREFIX) ? id.slice(REMOTE_PREFIX.length).split(":") : [""];
  const host = origin?.host_label?.trim() || origin?.host_id || hostId || "another host";
  const own = callsign?.trim() || origin?.peer_id || peer.join(":") || id;
  // Never the bare callsign: an agent here may go by the same one.
  return { ...identity(id, `${own}@${host}`, role, jobId), host };
}

function identity(id: string, callsign?: string, role?: string, jobId?: string): AgentIdentity {
  const name = callsign?.trim() || id;
  return { id, name, named: name !== id, role: role?.trim() ?? "", jobId: jobId?.trim() ?? "" };
}

export function peerIdentity(peer: ReconciledPeer): AgentIdentity {
  return identity(peer.peer_id, peer.callsign, peer.role, peer.job_id);
}

/** The sender as it named itself when it sent this, which the registry may no longer say. */
export function messageIdentity(message: AgentBusMessage): AgentIdentity {
  if (message.remote || message.from_agent.startsWith(REMOTE_PREFIX)) {
    return remoteIdentity(message.from_agent, message.remote, message.from_callsign, message.from_role, message.job_id);
  }
  return identity(message.from_agent, message.from_callsign, message.from_role, message.job_id);
}

/**
 * An id as the registry names it. Matched by exact id only, current ids before the
 * ones a renamed peer used to have: `role:reviewer` or a
 * bare label is an address somebody wrote, not one peer, and stays as written.
 */
export function agentIdentity(id: string, peers: readonly ReconciledPeer[]): AgentIdentity {
  if (id.startsWith(REMOTE_PREFIX)) return remoteIdentity(id);
  const peer = peers.find((p) => p.peer_id === id) ?? peers.find((p) => p.former_ids?.includes(id));
  return peer ? identity(id, peer.callsign, peer.role, peer.job_id) : identity(id);
}

/**
 * Who opened a thread: its newest message that carries a label, so a rename shows,
 * and never another sender's label. Falls back to the registry, then to the id.
 */
export function threadIdentity(thread: AgentInboxThread, peers: readonly ReconciledPeer[]): AgentIdentity {
  for (let i = thread.messages.length - 1; i >= 0; i -= 1) {
    const message = thread.messages[i];
    if (message.from_agent !== thread.from_agent) continue;
    const from = messageIdentity(message);
    if (from.named || from.role) return from;
  }
  return agentIdentity(thread.from_agent, peers);
}

/** The jobs a thread's messages carry, newest first. */
export function threadJobs(thread: AgentInboxThread): string[] {
  const jobs = new Set<string>();
  // A capped thread can arrive with its latest message outside `messages`.
  for (const message of [thread.latest_msg, ...[...thread.messages].reverse()]) {
    const job = message?.job_id?.trim();
    if (job) jobs.add(job);
  }
  return [...jobs];
}

export function threadHasJob(thread: AgentInboxThread, jobId: string): boolean {
  return threadJobs(thread).includes(jobId);
}

/**
 * Every job on screen, in natural order (`T-2` before `T-10`), for the job filter.
 * The chosen job stays in the list when a refresh drops its last row: a filter that
 * vanished from its own control would hide everything and say nothing.
 */
export function jobsInView(
  view: { threads: readonly AgentInboxThread[]; peers: readonly ReconciledPeer[]; handoffs: readonly AgentWorkHandoff[] },
  chosen: string,
): string[] {
  const jobs = new Set<string>(view.threads.flatMap(threadJobs));
  for (const row of [...view.peers, ...view.handoffs]) {
    const job = row.job_id?.trim();
    if (job) jobs.add(job);
  }
  if (chosen) jobs.add(chosen);
  return [...jobs].sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
}
