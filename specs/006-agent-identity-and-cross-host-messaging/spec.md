# Feature: 006 - Agent Identity, Jobs and Cross-Host Messaging

> **Status (2026-12-29)**: Phases 1 to 6 are on the branch. What is still open is listed at the end of `tasks.md`. The audit behind it is `research.md`.

## Why

Agents working on one repository can message each other only when they share one Git common directory. Two clones, such as a laptop and an SSH host, share nothing. Inside one clone the messaging is strong, but identity is weak: a role is a free label that can capture another agent's mail, a chosen name is lost on the next session update, and nothing joins the agents, messages, handoffs and changes of one job.

## User stories

- **US1 - Name an agent.** Every registered agent has a short, unique callsign such as `amber-otter`, or one it chose. People and agents can address it by that name, and it does not change while the agent is registered.
- **US2 - Reach a role.** `role:reviewer` reaches every live reviewer.
- **US3 - Follow a job.** Agents, messages and handoffs carry one job id. `job:T-7` reaches every live agent on that job, and lists can be filtered by it.
- **US4 - Reach another host.** An agent can address `amber-otter@cloud-1`. The message travels as a packet over a connection the person already has, such as SSH, and the answer and the read receipt come back the same way.
- **US5 - Share a change, not prose.** A message can carry a short change brief the server computed: the head, branch, changed files, impact and freshness.
- **US6 - Know what is waiting.** `waylode_insights` says which jobs, handoffs and messages need attention, and what other hosts were last seen doing.

## Identity

| Field | Meaning | Rule |
| --- | --- | --- |
| `peer_id` | Durable key, `<provider>:<session>` or a chosen id | Never changed by an update that does not name one |
| `callsign` | Unique nickname | `[a-z][a-z0-9-]{1,31}`; given automatically, derived from the peer id so a file rewritten by an older build gets the same name back |
| `role` | What the agent does; many may share it | No hidden or control characters |
| `job_id` | The job it is on | `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`; a longer task key is shortened with a hash, never cut |

- **Everything here is self-claimed.** It helps an agent choose whom to ask. It never grants the right to move a handoff, take a claim or acknowledge someone else's mail. A role answers only for what was sent to that role, and a terminal or run id for nothing.
- **Addressing order.** An exact id (peer, session, terminal, run) wins across every liveness and stops the search. Then the callsign, with or without `@`. Then role, branch or provider when exactly one live peer matches.
- **Reserved words.** `all`, `provider:`, `split:`, `role:`, `job:`, `remote:` and a leading `@` cannot be a peer id, callsign or role. A new role or callsign cannot equal another agent's id, and a new id cannot equal another agent's role or callsign. Hook heartbeats never fail on this: the label is dropped and logged. A dead peer's name is free 2 hours after its last sign of life, because a process of another container looks dead from here. A session always gets its own id: another agent's role that spells it is cleared.
- **Group selectors** `role:<name>` and `job:<id>` reach live peers only, never the sender, at most 32, and refuse rather than send to nobody.
- **The sender is a peer, not a label.** Sending as a role or callsign stores the proven peer id, with `from_role` and `from_callsign` beside it.

## Packets between hosts

`wl a2a export` writes one JSON packet and `wl a2a import` reads one. Neither opens a connection. The person's own transport moves the bytes:

```sh
ssh cloud-1 'wl a2a export --repo ~/app --to laptop' | wl a2a import --repo ~/app
wl a2a export --repo ~/app --to cloud-1 | ssh cloud-1 'wl a2a import --repo ~/app'
```

- **Host identity.** Each clone has a random `host_id` and a label the person sets with `wl a2a host --label`. The label is for people. The id is the key: when a label names two hosts, this one included, an address with it is refused as ambiguous. Neither is proof of identity. The machine's hostname is never used, because it may be private.
- **What a packet holds.** The live peers' public fields, the messages addressed to that host with their change briefs, receipts for messages that came from it, and digests of the repository's remotes and root commits, which say that two clones are one repository without naming it. It never holds process ids, session transcripts or claims. The paths of this host's checkouts and home folder are written as `.` and `~` wherever they stand in a text; a path outside them is sent as written. A peer id nobody chose holds the provider's session id. Secrets are redacted from bodies before a packet is written. A packet lists at most 64 live agents, those in conversation with that host first, and says when it left some out.
- **What import does.**
  1. Refuses a packet that is too large, malformed, from a newer version, addressed to another host, from this host itself, from another repository, or written more than 5 minutes after this host's clock.
  2. Records each message in a replay ledger before it posts it, so a packet read twice delivers once, even after the original row left the bus.
  3. Gives every message a new local id. A remote id is never used to look up or acknowledge a local row.
  4. Posts it from `remote:<host_id>:<peer_id>` and labels it `untrusted_teammate_agent`.
- **What a remote message can never do.** Wake an idle agent, post as a person, the steward or Waylode, close a local ask, lower a local thread's hop limit, or move a handoff.
- **Remote peers** live in `remote_peers.json`, apart from local ones, so no process check on this host can judge, prune or hide them. They are `remote` until their lease passes and `remote_stale` after. They are reached by exact address only, never through `all`, `role:` or `job:`. One host can neither fill that file nor push another host's messages out of the ledger.
- **Honest outcome.** A send to a remote peer answers `queued_for_export`, never delivered. It becomes read only when a receipt comes back.

## Not in this feature

- **No network carrier in Primary.** The hosted relay is a Labs feature (spec 003). A carrier over Git refs would work for this edition too, but messages would be readable by everyone who can read the repository, and by everyone for a public one. The owner decides that; see `research.md`.
- **No handoff lifecycle between hosts.** Offers to a remote peer are refused with the reason. Send a message with a `job_id` and a change brief instead.
- **No encryption claim.** A packet is as private as the transport that carries it.
