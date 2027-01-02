# Research: 006 - Agent Identity, Jobs and Cross-Host Messaging

## How this was audited

On 2026-12-28 six reviewers each read one part of the system, and three more tried to refute what they found. DevMap was not installed on that host, so the findings rest on source inspection, not on the graph. This file lists the findings about this repository.

## Findings

"Confirmed" means a second reviewer read the cited code and agreed. "Partly" means part of the claim was wrong or overstated, and the task follows the corrected version.

| Id | Kind | Severity | Verdict | Finding |
| --- | --- | --- | --- | --- |
| BUS-1 | security | high | confirmed | A live peer whose role or branch equals another peer's id receives messages addressed to that exact id |
| BUS-2 | security | high | confirmed | An invisible character in from_peer bypasses the reserved-sender and spoof guards, then is stripped when shown to the recipient |
| BUS-3 | missing-capability | high | confirmed | No representation of a peer on another host: it is judged exited, unaddressable, pruned, or can hide a local session |
| BUS-4 | security | medium | confirmed | A teammate envelope's remote-chosen msg_id is treated as a local bus id: it can mark another message read, or show a different one |
| BUS-5 | honesty | medium | confirmed | The inbox and wait tools drop a teammate message's origin and trust framing, and its expiry and truncation are not reported |
| BUS-6 | bug | medium | confirmed | For a broadcast that expires unread by several peers, only the first expiry notice posts; the rest jam the 64-record notice queue for 24 h |
| BUS-7 | bug | medium | confirmed | The handoff 24 h expiry is stored but never enforced, so 128 abandoned offers block all new handoffs |
| BUS-8 | bug | medium | partly | waylode_inbox_answer and waylode_inbox_post store hop 1, which resets a thread's hop climb and avoids the auto-wake limit |
| BUS-9 | bug | medium | confirmed | A build that does not know a provenance kind deletes the envelope, and one that does not know a bus field strips it on the next write |
| BUS-10 | missing-capability | medium | confirmed | Duplicate detection lasts only while the row is retained, so a message redelivered after eviction is delivered again as new |
| BUS-11 | bug | medium | confirmed | Agents whose session id is not a UUID are registered without a session, so they never receive mailbox deliveries |
| BUS-12 | bug | low | confirmed | Recovering next_seq from a damaged messages.json never works on files this build writes |
| ID-1 | bug | high | confirmed | A kicked-off worker is never bound to the name, role or job it was launched as |
| ID-2 | bug | high | confirmed | Sending as a shared role silently skips the other holders of that role and loses the real sender |
| ID-3 | bug | high | confirmed | Handoff tools accept a role or session name at the door, then refuse it at the record check |
| ID-4 | bug | high | confirmed | A chosen peer_id, the only nickname available, is overwritten by a session-only update, orphaning its mail |
| ID-5 | missing-capability | high | confirmed | Roles cannot be addressed as a group or used to filter peers |
| ID-6 | missing-capability | high | confirmed | No job id joins peers, messages, handoffs, claims and changes |
| ID-7 | bug | medium | confirmed | A peer cannot clear its task, role or availability, so finished work is advertised indefinitely |
| ID-8 | security | medium | confirmed | A peer can register a name that captures another peer's role mail or shadows a selector |
| ID-10 | bug | medium | partly | Kickoff handoff ids are lossy slugs with no handoff record behind them |
| ID-11 | enhancement | medium | confirmed | Recipients and the app never see who a peer is or what it is working on |
| ID-12 | bug | low | confirmed | Peers whose session id is not a UUID lose it and get no mailbox delivery |
| MCP-1 | missing-capability | high | confirmed | The agent bus stops at one git common dir, and its records have no field that could identify another host or clone |
| MCP-2 | missing-capability | high | confirmed | Insights and DevMap results cannot be attached to a message or handoff; only prose or a host-local URI can be sent |
| MCP-3 | missing-capability | high | confirmed | A handoff's work and location are machine-local, but the envelope does not say so |
| MCP-4 | bug | medium | confirmed | waylode_inbox_answer posts the reply as a broadcast, so the asker's default inbox read does not show it unless a mailbox copy was delivered |
| MCP-5 | honesty | medium | confirmed | Inbox, answer and worktree sends return ok: true and discard the delivery result, including an unknown recipient |
| MCP-6 | bug | medium | confirmed | Kickoff jobs have no unique id or record, and distinct task ids can collapse to the same handoff thread |
| MCP-7 | missing-capability | medium | confirmed | waylode_insights says nothing about unread messages, open handoffs or registered peers |
| MCP-8 | honesty | medium | confirmed | waylode://peers drops the flags that say the listing was incomplete |
| MCP-9 | honesty | medium | confirmed | waylode_inbox_read cuts threads without saying so, and hides an unreadable handoffs.json |
| MCP-10 | enhancement | medium | confirmed | waylode_active_changes and its facet carry no head, branch or capture time |
| MCP-11 | enhancement | medium | partly | No nickname or callsign exists, and role is a free label that cannot be relied on for addressing |
| MCP-12 | docs-drift | low | confirmed | Published resource count is stale, and the server's own instruction string is unpinned |
| CLOUD-1 | missing-capability | high | confirmed | No carrier connects two hosts: the A2A bus ends at one git common directory |
| CLOUD-2 | missing-capability | high | partly | A cloud VM gets no Waylode binary, plugin, skill or no-binary fallback for messaging |
| CLOUD-3 | missing-capability | high | partly | A per-host ref alone cannot carry messages out of a VM that may push only its working branch |
| CLOUD-4 | bug | medium | confirmed | Git children can still open a credential dialog: SSH_ASKPASS is not stripped |
| CLOUD-5 | missing-capability | medium | partly | The SSH tunnel to a remote workspace daemon is unused and has no messaging methods |
| CLOUD-6 | bug | medium | confirmed | A shared checkout seen from another PID namespace deletes live lane claims |
| CLOUD-7 | missing-capability | medium | confirmed | A cloud agent's pushed branch is invisible to the conflict tools unless its PR ref was fetched |
| CLOUD-8 | bug | medium | partly | Every default cloud install of devmap is reported to the agent as unstamped and unverified |
| CLOUD-9 | docs-drift | medium | confirmed | CLOUD_SESSIONS.md documents an installer that no longer exists, and its fallback flag blocks the session |
| CLOUD-10 | honesty | medium | confirmed | The a2a skill says messages reach agents across hosts, and tool answers do not state their scope |
| CLOUD-11 | security | medium | partly | Handoff snapshots name a ref the other machine cannot have, and that namespace is unguarded |
| CLOUD-12 | docs-drift | low | partly | 'No Linux build is published' is hard-coded although the release pipeline builds one |

Two pairs describe the same defect: BUS-11 with ID-12, and MCP-1 with CLOUD-1.

## Decisions

1. **Packets, not a network carrier.** A free carrier would do what spec 003 assigns to the hosted Labs relay, and a plaintext one would publish messages to everyone who can read the repository. Export and import publish nothing, work over SSH today, and give any later carrier one tested format.
2. **A callsign beside the peer id, not instead of it.** The peer id is what the mailbox, claims and handoffs are keyed on. A nickname that replaced it would orphan all three when it changed.
3. **Callsigns are derived.** An older build that rewrites `peers.json` drops fields it does not know. A name derived from the peer id comes back at the next registration.
4. **`remote:<host_id>:<peer_id>` in the id itself.** An older build that drops the origin fields still shows that the sender is remote.
5. **The existing `TeammatePeerAgent` envelope for imported mail.** A new envelope kind would be deleted by hooks that do not know it (BUS-9).
6. **Remote peers in a separate file.** Every liveness, prune and process check assumes a local process.

## A carrier over Git refs, if the owner wants one

Each host would push one ref that only it writes, holding a parentless commit with its current packet. Readers fetch the others.

- **Works:** no account, no server, no merge conflicts between writers.
- **Against it:** anyone who can push can forge or delete another host's ref. Messages are readable by everyone who can read the repository. A cloud session may be allowed to push only its own branch; that has not been tested.
- **Needed first:** a person's consent for each repository, a refusal for public repositories or ones whose visibility is unknown, and a push test when it is switched on.
