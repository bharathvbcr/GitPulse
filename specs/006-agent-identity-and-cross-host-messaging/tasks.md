# Tasks: 006 - Agent Identity, Jobs and Cross-Host Messaging

A box is ticked only when the change and its test are on the branch. Finding ids refer to `research.md`.

## Phase 1: Identity in the engine
- [x] [T-01] One identity validator that refuses hidden, control and line-separator characters, used for senders, addressees, kinds, thread keys, peer ids, roles and jobs; reserve the `waylode` names (BUS-2)
- [x] [T-02] An exact id wins across every liveness and stops the search; a known peer that cannot be reached is a typed answer (BUS-1)
- [x] [T-03] One registration guard for reserved words and names that belong to another peer; hook heartbeats drop the label instead of failing (ID-8, BUS-1)
- [x] [T-04] An update without a peer id keeps the chosen one (ID-4)
- [x] [T-05] `callsign` and `job_id` on peers, `job_id`, `from_role` and `from_callsign` on messages, `job_id` on handoffs; empty clears, absent keeps (ID-5, ID-6, ID-7, MCP-11)
- [x] [T-06] `role:` and `job:` group selectors (ID-5, ID-6)
- [x] [T-07] Fields this build does not know survive a rewrite of peers, messages, claims and handoffs; an envelope of an unknown kind stays pending (BUS-9)

## Phase 2: Bus correctness
- [x] [T-10] Expiry notices are per recipient (BUS-6)
- [x] [T-11] Lapsed offers close as cancelled by `ttl` and stop blocking new handoffs (BUS-7)
- [x] [T-12] A flat post no longer resets or lowers a thread's hop limit; answers that wake derive their hop (BUS-8)
- [x] [T-13] Session ids that are not UUIDs get a mailbox (BUS-11, ID-12)
- [x] [T-14] `next_seq` recovery reads files this build writes (BUS-12)
- [x] [T-15] Peers proven dead are pruned before live ones are evicted at the cap (BUS-3)

## Phase 3: MCP surface
- [x] [T-20] Register, peers, send, inbox, peek, wait, handoff and kickoff take and return callsign, role and job
- [x] [T-21] The sender is stored as its proven peer id (ID-2); handoff tools accept the same names at every step (ID-3)
- [x] [T-22] A kicked-off worker is told its name, job, thread and handoff id, and its mail reaches it (ID-1); colliding task keys get distinct threads and branches (ID-10, MCP-6)
- [x] [T-23] Answers are addressed to the asker, and answering or withdrawing an ask that does not exist says so (MCP-4)
- [x] [T-24] Every send says what was delivered, and a broadcast counts only deposited copies (MCP-5)
- [x] [T-25] `waylode_inbox_read` says when it cut the list and when handoffs could not be read (MCP-9)
- [x] [T-26] Messages show who sent them: callsign, role and job, marked as claimed (ID-11)

## Phase 4: Across hosts
- [x] [T-30] `wl a2a host`, `export` and `import`, with a replay ledger (CLOUD-1, MCP-1, BUS-10)
- [x] [T-31] Remote peers in their own file, addressed as `<name>@<host>`; sends answer `queued_for_export` (BUS-3)
- [x] [T-32] Imported messages keep their origin and trust label in every reader, and their ids never touch local rows (BUS-4, BUS-5)
- [x] [T-33] Read receipts travel back
- [x] [T-34] A two-clone end-to-end test through the real binary

## Phase 5: Insights and DevMap for changes
- [x] [T-40] A change brief on messages: head, branch, files, impact, freshness (MCP-2)
- [x] [T-41] `waylode_active_changes` carries head, branch and capture time (MCP-10)
- [x] [T-42] A coordination section in `waylode_insights` (MCP-7)
- [x] [T-43] The peers resource keeps its completeness flags (MCP-8)
- [x] [T-44] Pushed branches of other hosts appear in `waylode_merge_conflicts` as last fetched (CLOUD-7)
- [x] [T-45] A handoff says when its base exists only here, and an unknown commit names the fetch (MCP-3)

## Phase 6: Cloud, guards and documents
- [x] [T-50] Unattended Git calls never open a credential dialog (CLOUD-4)
- [x] [T-51] The session hook names an archive install correctly (CLOUD-8), and `setup.sh` never blocks a session over an unknown flag (CLOUD-9)
- [x] [T-52] Handoff refs are guarded like the other reserved refs (CLOUD-11)
- [x] [T-53] The skill and the documents say what reaches which host (CLOUD-10, MCP-12)
- [x] [T-54] The app shows callsign, role and job

## Phase 7: What a hostile second look found
- [x] [T-70] No name reaches another peer's mail: pane and run ids, roles, derived ids and former ids pass one guard, agents that are listed and not registered included, and a dead peer's name is held for 2 hours
- [x] [T-71] A worker told only a peer id registers the session it runs in under it
- [x] [T-72] An offer the clock closed keeps its work, tells both peers and still takes a result
- [x] [T-73] Packets: home and checkout paths in flags and URLs, a byte limit for each host's agents and a share of the ledger, a sender's clock that is ahead, a message withdrawn while its packet is written, a label two hosts share, receipts for early and interrupted imports, and lists that were cut
- [x] [T-74] Pushed branches: this clone's own after an amend, one time limit, checkouts before branches, and a listing that failed is a failure
- [x] [T-75] The app marks a sender on another host in every place it is named

## Open
- [ ] [T-60] A network carrier for this edition (CLOUD-1, CLOUD-3). Needs the owner's decision: see `research.md`
- [ ] [T-61] Lane claims in a checkout shared across process namespaces, such as a dev container (CLOUD-6)
- [ ] [T-62] Read a runner's peers and insights over the live SSH path (CLOUD-5)
- [ ] [T-63] Publish the Linux suite, so a cloud session can have `waylode-mcp` at all (CLOUD-2, CLOUD-12)
