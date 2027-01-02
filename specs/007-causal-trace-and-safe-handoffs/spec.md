# Feature: 007 - Causal Trace and Safe Handoffs

> **Target**: 0.2.0-beta.3. Open work is listed in `tasks.md`.

## Why

Ten agents share a repository and one fails on its fiftieth step. Waylode records what was done and by whom, but not what each step ran on, what caused it, or which earlier step is the likely reason. It also has no check for agents that wait on each other, a handoff passes work but not a bounded right to do it, and a wrong statement in a handoff reaches every agent downstream without a trace.

## User stories

- **US1 - Ask why.** A person or an agent names a failed step and gets the earliest suspects, ranked, with the evidence for each and a list of what could not be seen.
- **US2 - Confirm it.** The answer says which single input to change in a replay. Recording how the replays went supports or refutes the suspect.
- **US3 - No silent deadlock.** Agents that wait on each other are told so, with the cycle, instead of timing out one after another.
- **US4 - Hand over a bounded right.** A handoff can carry limits (paths, read-only, an end time). They hold while the work is open, end when it closes or the time passes, and can only get narrower when the work is handed on.
- **US5 - Stop a wrong statement.** Statements made in a handoff or a result are marked unverified until somebody else checks them. Refuting one flags everything that was built on it.
- **US6 - See a stuck agent.** Stalls and retry loops are visible in the default build, read-only.

## Rules

1. **An input that was not seen is named as missing.** It is never read as unchanged.
2. **No text of a prompt, memory file, system prompt or tool schema is stored for tracing.** The ledger gets keyed digests (`trace/digest.rs`). The one exception is a campaign's own record, which keeps the bounded, redacted prompt Waylode itself wrote.
3. **A link is provenance, not authority.** Server code builds links; an agent can't supply one as a finished object.
4. **A trace narrows, it does not prove.** A suspect found by reading is `suspected` at most. Only replays that change one input make it `supported` or `refuted`.
5. **Older builds keep working.** No schema version is raised. New fields are optional, and an absent limit means no limit.
6. **Every list is bounded, and says when it was cut.**

## Inputs of a step

`prompt`, `tool_schema`, `memory`, `system_prompt`, `model`, `permission_mode`, `code_state` (`trace/inputs.rs`). Model, permission mode and commit are recorded as they are; the rest as digests.

Transcript ingest writes three new ledger actions. Each row is a function of one transcript line, so nothing is held between lines and a re-read never makes a second copy.

| Action | One row per | `object` | `detail_json` |
| --- | --- | --- | --- |
| `session.context` | line that shows an input: a human prompt, an instructions, memory, tool-record or system-prompt attachment | the line's `uuid` | `inputs` (`InputSet::to_json`), `shown_by`, `prompt_id`, `subagent_id`, and `unread`: the inputs the line showed that could not be digested, so an earlier digest of them no longer holds |
| `session.tool_error` | tool result flagged as an error, of any tool | the `tool_use_id` | `tool` when known, `error_class`, `prompt_id`, `subagent_id` |
| `session.turn_error` | assistant line that the host marks as an API error, which ends a turn | the line's `uuid` | `error_class`, `subagent_id` |

`error_class` is one of `schema_validation`, `unknown_tool`, `permission_denied`, `timeout`, `not_found`, `rate_limited`, `context_limit`, `command_failed`, `other`. The error's text is read to choose it and is not kept.

Prompt, tool schema, memory, system prompt and permission mode, and the kind of error of a failed call, are read from Claude Code transcripts. A Codex transcript gives the model and whether a command failed. Other hosts' sessions have no transcript Waylode reads, so their inputs are listed as not observed. A campaign step's own evidence is separate.

`shown_by` names the kind of line that showed the input. Digests are compared only between rows with the same `shown_by`: two kinds of line show different parts of the same input. The record of deferred tools grows as tools are loaded, so a difference there may only mean that other tools were loaded. A campaign's digests are made another way and are never compared with a transcript's.

Messages, handoffs and statements get ledger rows of their own, because the bus keeps 256 messages: `agent.message`, `agent.handoff`, `agent.statement`. They hold ids, kinds and states, never a body.

## Failure analysis

`waylode_failure_analysis` takes a ledger event, session (or one subagent of it, or a registered peer's id, callsign or role), handoff or kickoff, or campaign step, also in the form the tool returns it (or finds the newest failure, leaving out cancelled campaign steps), collects the steps behind it along `caused_by` links, session order, handoffs and campaign dependencies, and returns:

- `failure`: the step that was examined, `passed_since` (how many later commands and edits of the same agent passed: above 0 it went on, so this may not be why it stopped), and `never_ran` when another step stopped it. Of such a step there is nothing to replay: the answer names the step to ask about, and a replay of it is refused;
- `suspects`: `{category, step, confidence, status, evidence[], swap}`, best first. Of equal confidence, one that no step passed on since comes first. Category is one of `prompt`, `tool_schema`, `tool_call`, `memory`, `model`, `permission`, `handoff`, `statement`, `code`, `environment`. Status is `suspected`, `supported` or `refuted`;
- `first_divergence`: the earliest step where a tracked input changed or an error began before the failure. A new prompt or commit counts only after the last step that passed, since both change in ordinary work; an error counts when it is the same failure or is named as a cause; a refuted statement counts where it was made;
- `gaps`: inputs not observed, links that no longer resolve, reads that were cut;
- `ledger`: how current the record is. The tool reads no transcripts itself: the app or `wayloded` does. When the last finished read is more than 10 minutes old, or none is recorded, `stale` is true and `gaps` says so, except about a campaign, whose record is written directly. New rows of the agent bus do not count as a read.

A session the ledger has no row of is said to be unknown, not free of failures.

Ranking is deterministic and uses fixed rules, never a model. Replays are recorded with `waylode_replay_outcome` (one changed input, passed or failed, which run). Model output varies, so a single replay settles nothing:

- `supported` needs at least 3 replays with the change and 3 without, more passes with it, and a one-sided Fisher exact test with p at most 0.05. 3 of 3 against 0 of 3 is exactly 0.05 and counts.
- `refuted` needs at least 5 of each, and no higher pass rate with the change.
- Anything else stays `suspected`, and the answer says how many more replays are needed.

A replay without a change is a control for every suspect of its failure. Each run is recorded once, and who recorded it is kept as a claim. When a category has more than one suspect, the replay has to name the suspect's step, or it is refused; a baseline need not.

## Waiting

`waits/waits.json` beside the lanes folder holds who is waiting now. `waylode_wait_graph` joins it with open asks and handoffs. A cycle is a `deadlock` only when every agent on it is waiting right now and could not be released by anyone outside it; otherwise it is `potential`. `waylode_agent_wait` returns early with the cycle to one agent of it, the one that began to wait last, so the others keep waiting for its answer. Only a caller whose identity is proven can add itself.

- A wait on a thread where the reader wrote to everyone names nobody, and is no part of a deadlock.
- A wait for a reply to one message also names whoever that message went to.
- The advice that comes with a deadlock holds no text that another agent chose, apart from its peer id.
- A `waits.json` that is not JSON is replaced by the next wait, since nobody can read a row in it. One of a newer build is left alone.
- A wait that the host cancels ends, takes its row with it and acknowledges nothing. A subagent shares its parent's process, so its wait counts as the parent's.

## Authority

A handoff may carry `authority`: `paths` (globs the receiver may edit), `read_only`, and `expires_at_ms` (24 hours after the offer unless a time is named, 7 days at most; then nothing limits the receiver, also when the work is still open). It is a limit, not a grant: it never lets an agent do what its own host refuses.

- **Narrowing.** Somebody who works under a limited handoff can only hand on a narrower one: paths inside its own, an end no later.
- **Validity is derived, never stored**: the record exists, is accepted or in progress, the time has not passed, and the actor is the session that accepted. A Claude Code session that goes on in the same process after `/clear` or `/resume` counts as that session. After `/clear` it still does in a later process; a conversation opened with `/resume` existed before, so it counts only in that process. An agent that takes over the name in another process does not.
- **Enforced** on file edits through the edit guard of Claude Code, Codex and Cursor sessions, where that hook runs, and by `waylode_checkpoint_restore` and `waylode_resolve_conflicts`. **Not enforced** on shell commands, on commits, merges and landings through Waylode, on Cursor's Delete tool, in Antigravity, or by an older Waylode build; the offer's answer says so.
- **Claims are returned.** Claims that really moved with a handoff with authority go back to the offerer, if it is still there, when the handoff closes or, once its time has passed, at the next handoff write. If the offerer has ended they are released, or go back to the agent that had handed them to it; if it can't take them just then, they stay with the receiver and the next handoff write tries again. A claim that another open handoff to the same receiver covers stays for that one, and work that was handed on comes back one receiver at a time, the last one first.
- **Results are bound.** A result is authorized against the handoff record and the session that accepted it, under the bus lock. When a handoff carries authority, a closer that can't be proven is refused. Without authority the handoff is still bound to an accepter that identified itself; one that accepted under a bare role name binds nobody, and once the accepting session has ended, another session of the addressee can finish it.
- **A read-only handoff ends without a commit.** `done` at the base, or at the handoff's own snapshot, needs evidence, and `reasons` says that no commit was made. For any other handoff, `reasons` says when the head is only the snapshot.
- **Cancelling and people.** The offerer needs proof to cancel a limited handoff. A person can end one but not accept it, since limits hold for a session.
- **Not narrowed**: work that a limited agent starts some other way, such as a kickoff, an ask or a terminal. The answer to a kickoff by a limited agent warns of it and names the handoff.

## Statements

A handoff or a result may carry up to 16 `statements`: text, evidence, and the ids of statements it was derived from. They are stored apart from the bus. Each starts `unverified`, whoever wrote it. `waylode_statement_review` lets a different, proven session, in a process of its own, mark one `verified` or `refuted` with evidence. Only the session that refuted a statement can set it back to `unverified`; another can verify it with evidence, but not the author of something built on it, and the agents that were told of the refutation are told of the change. Everything derived from a refuted statement, through any number of steps, reads as `tainted`; the agents that received it are told. An accept names the statements of its offer that were refuted or are tainted, and a result does so for its own, by id and without their text. `waylode_statements` lists them.

## Stuck agents

`waylode_watchdog_status` is part of the default build and reads only. It reports stalls only for agents with a recorded heartbeat, or whose host says that they work and wait for nobody, which only Claude Code does; `reason` counts the agents it could not judge. Retry loops come from the ledger's own command rows; one of a session without a peer record is reported only while its last failure is at most 15 minutes old. Detectors that have no data say `no_data`. Advisories pushed to agents, pausing and the soak writers stay behind the research feature and its environment switch: study 008's 20-campaign trial has not been run.

## Replay bundle

A campaign step records the prompt it was sent, the reply, its tool calls with measured times, its inputs, and the stage it failed at. The bundle (`waylode-replay-bundle/v2`) holds those, and names what it does not have. The export notice says what is in it, since redaction removes known shapes of secrets and not private text. It no longer presents a title as the prompt or campaign log lines as tool calls.

## Not in this feature

- **Statements and waits in the app.** The Agent Inbox shows a handoff's limits; the rest is listed by the agent tools only.
- **Running replays automatically.** They cost money and change files, so a person or agent starts them.
- **Limits on shell commands.** What a command will write can't be known from its text.
- **Statements and authority between hosts.** Packets carry neither.
- **Judging whether a statement is true.** Waylode tracks who checked what; it does not check facts.
