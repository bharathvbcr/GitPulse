// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { AgentBusMessage, AgentInboxThread, AgentWorkHandoff, ReconciledPeer } from "./inboxTypes";
import { agentIdentity, jobsInView, messageIdentity, peerIdentity, threadHasJob, threadIdentity, threadJobs } from "./identity";

const peer = (peer_id: string, extra: Partial<ReconciledPeer> = {}): ReconciledPeer => ({
  peer_id,
  provider: "claude",
  surface: "cli",
  worktree_path: "/repo",
  turn_state: "idle",
  auto_wake: false,
  updated_at_ms: 1,
  liveness: "live",
  ...extra,
});

const message = (seq: number, from_agent: string, extra: Partial<AgentBusMessage> = {}): AgentBusMessage => ({
  seq,
  from_agent,
  to_agent: null,
  kind: "note",
  body: "b",
  branch: null,
  created_at_ms: seq,
  ...extra,
});

const thread = (messages: AgentBusMessage[], from_agent = messages[0].from_agent): AgentInboxThread => ({
  thread_key: "t",
  title: "T",
  status: "open",
  ask_type: null,
  latest_msg: messages[messages.length - 1],
  messages,
  from_agent,
  to_agent: null,
  updated_at_ms: 1,
});

describe("agent identity", () => {
  it("names a peer by its callsign and keeps the id beside it", () => {
    expect(peerIdentity(peer("claude:1", { callsign: "amber-otter", role: "reviewer", job_id: "T-7" }))).toEqual({
      id: "claude:1",
      name: "amber-otter",
      named: true,
      role: "reviewer",
      jobId: "T-7",
    });
  });

  it("falls back to the id when there is no callsign, so a record from an older build still has a name", () => {
    for (const callsign of [undefined, "", "   "]) {
      expect(peerIdentity(peer("claude:1", { callsign }))).toMatchObject({ name: "claude:1", named: false, role: "", jobId: "" });
    }
    // A callsign equal to the id names nothing new, so the id is not printed twice.
    expect(peerIdentity(peer("amber-otter", { callsign: "amber-otter" })).named).toBe(false);
  });

  it("reads what the sender claimed from the message, not from the live peer", () => {
    expect(messageIdentity(message(1, "claude:1", { from_callsign: "amber-otter", from_role: "reviewer", job_id: "T-7" }))).toEqual({
      id: "claude:1",
      name: "amber-otter",
      named: true,
      role: "reviewer",
      jobId: "T-7",
    });
  });

  it("names a thread's asker from its own newest labelled message, never from another sender's", () => {
    const asked = thread([
      message(1, "claude:1", { from_callsign: "amber-otter", from_role: "reviewer" }),
      message(2, "codex:2", { from_callsign: "brisk-heron", from_role: "implementer" }),
      message(3, "claude:1"),
    ]);
    expect(threadIdentity(asked, [])).toMatchObject({ id: "claude:1", name: "amber-otter", role: "reviewer" });
    // Nothing on the messages: the registry's name for that id is the next best.
    const bare = thread([message(1, "claude:1")]);
    expect(threadIdentity(bare, [peer("claude:1", { callsign: "amber-otter" })]).name).toBe("amber-otter");
    expect(threadIdentity(bare, []).name).toBe("claude:1");
  });

  it("resolves an addressee by exact id only, and leaves a selector as it was written", () => {
    const peers = [peer("claude:1", { callsign: "amber-otter", role: "reviewer" })];
    expect(agentIdentity("claude:1", peers).name).toBe("amber-otter");
    for (const id of ["job:T-7", "role:reviewer", "reviewer", "amber-otter"]) {
      expect(agentIdentity(id, peers)).toEqual({ id, name: id, named: false, role: "", jobId: "" });
    }
  });

  it("still names a renamed peer by an id it used to have, but a current holder of that id wins", () => {
    const renamed = peer("codex-lead", { callsign: "amber-otter", former_ids: ["codex:1"] });
    expect(agentIdentity("codex:1", [renamed])).toMatchObject({ id: "codex:1", name: "amber-otter", named: true });
    expect(agentIdentity("codex:1", [renamed, peer("codex:1", { callsign: "calm-lynx" })]).name).toBe("calm-lynx");
  });

  it("never names an agent of another host by its bare callsign", () => {
    const id = "remote:2f4c1d0e9a8b7c6d:claude:1";
    const remote = {
      host_id: "2f4c1d0e9a8b7c6d",
      host_label: "laptop",
      peer_id: "claude:1",
      msg_id: "m1",
      kind: "note",
      sent_at_ms: 1,
    };
    const sent = message(1, id, { from_callsign: "amber-otter", remote });
    const here = peer("claude:1", { callsign: "amber-otter" });
    expect(messageIdentity(sent)).toMatchObject({ id, name: "amber-otter@laptop", named: true, host: "laptop" });
    expect(threadIdentity(thread([sent]), [here])).toMatchObject({ name: "amber-otter@laptop", host: "laptop" });
    // Without a label, and without a callsign or role, it is still another host's.
    const bare = message(1, id, { remote: { ...remote, host_label: undefined } });
    expect(threadIdentity(thread([bare]), [here])).toMatchObject({ name: "claude:1@2f4c1d0e9a8b7c6d", host: remote.host_id });
    expect(messageIdentity(message(1, id))).toMatchObject({ name: "claude:1@2f4c1d0e9a8b7c6d", host: remote.host_id });
    expect(agentIdentity(id, [here])).toMatchObject({ id, host: remote.host_id });
    expect(messageIdentity(message(1, "claude:1", { from_callsign: "amber-otter" })).host).toBeUndefined();
  });

  it("lists a thread's jobs newest first, once each, and matches a job exactly", () => {
    const t = thread([
      message(1, "claude:1", { job_id: "T-7" }),
      message(2, "claude:1", { job_id: "T-70" }),
      message(3, "codex:2", { job_id: "T-7" }),
      message(4, "codex:2"),
    ]);
    expect(threadJobs(t)).toEqual(["T-7", "T-70"]);
    expect(threadHasJob(t, "T-70")).toBe(true);
    expect(threadHasJob(t, "T-")).toBe(false);
    // latest_msg can be all a capped thread carries.
    expect(threadJobs({ ...t, messages: [], latest_msg: message(5, "codex:2", { job_id: "T-9" }) })).toEqual(["T-9"]);
  });

  it("offers every job on screen in natural order, and keeps the chosen one after its last row is gone", () => {
    const view = {
      threads: [thread([message(1, "a", { job_id: "T-10" })])],
      peers: [peer("a", { job_id: "T-2" }), peer("b", { job_id: "T-10" }), peer("c")],
      handoffs: [{ job_id: "T-3" } as AgentWorkHandoff, {} as AgentWorkHandoff],
    };
    expect(jobsInView(view, "")).toEqual(["T-2", "T-3", "T-10"]);
    expect(jobsInView({ threads: [], peers: [], handoffs: [] }, "T-7")).toEqual(["T-7"]);
    expect(jobsInView({ threads: [], peers: [], handoffs: [] }, "")).toEqual([]);
  });
});
