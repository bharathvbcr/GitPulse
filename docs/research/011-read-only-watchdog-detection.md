# Record 011: Read-Only Watchdog Detection in the Default Build

- **Status:** Record of a decision. No experiment was run for it.
- **Decision:** The read-only part of Study 008's watchdog is compiled into every build for 0.2.0-beta.3. Everything of Study 008 that writes, posts, pauses or pushes stays behind `research-watchdog` and `WAYLODE_RESEARCH_WATCHDOG=1`.
- **Why:** The owner asked for the gaps listed in `specs/007-causal-trace-and-safe-handoffs/spec.md` to be closed in this release. One of them is that a stuck agent is not visible in the default build (US6).

## What has not been done

Study 008 asks for at least 20 live multi-agent soak campaigns, and a false-positive rate of 5.0% or less, before a default-build promotion. **That trial has not been run, and no false-positive rate has been measured**, for the whole of Study 008 or for the part that moved. This record does not claim that its criteria are met. The part that moved answers a question when it is asked; it sends nothing to an agent and changes nothing.

## What moved

- `engine/research_watchdog/`: `watchdog.rs`, `oscillation.rs`, `scope.rs`, and the new `detectors.rs` and `retry_loops.rs`.
- `agent_bus::watchdog::read_status` and the reader of `watchdog.json`.
- The runtime switch is no longer asked by `evaluate_lanes_sweep` and `read_status`.

## What stays gated

- Recorders of telemetry (`record_observation`, `record_heartbeat`, `record_retry`, `record_file_edit`, and those of campaign steps).
- `emit_advisories` and the collision push coordinator.
- `sweep_watchdog` (it posts bulletin entries), and pausing and resuming campaign steps.
- The daemon cycle and the soak trial records.

## What changed in the detection

As it was, the sweep would have raised false alarms in a default build, where nothing records telemetry: it took the time of a file claim for a heartbeat, and called a claim older than a minute stale.

| Detector | Judges | Does not judge |
| --- | --- | --- |
| `stale_heartbeat` | recorded telemetry (60 s, as in Study 008), and a live peer whose hooks and whose host both say that it is working (15 min) | a claim alone; an agent between turns, waiting for a person or over; a peer whose host does not say whether it waits for a person; telemetry older than a day |
| `retry_loop` | the same command of one session, in the same folder, failing 3 times or more in the last day, with no success, edit or new prompt in between | commands whose result was not read; rows with no time of their own; a session whose agent has stopped; a session without a peer record whose last failure is more than 15 minutes old, since its agent may be gone (the reason counts these) |
| `edit_oscillation`, `scope_drift` | telemetry, which only a research build records | everything else |

A detector with nothing to judge says `no_data`, not `ok`.

## Known limits

- 15 minutes is a choice, not a measurement. It is longer than the longest foreground command Claude Code allows by default (10 minutes). One longer command looks like a stall, and the finding says so.
- Only Claude Code's own registry says whether an agent waits for a person, so agents of other hosts get no stall finding from their peer record.
- The ledger knows what transcript ingest has read. A person's edit in an editor is not in it, so a command that failed before and after such an edit counts as repeated.
- A command that is polled until it succeeds counts as a retry loop while it fails.

## What would change this

If the findings turn out to be wrong often, the thresholds or the sources change, in a new record. Nothing here promotes the push, the pause or the recorders: those still need Study 008's trial and the owner's approval.
