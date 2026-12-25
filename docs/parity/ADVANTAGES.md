# Advantages and what guards them

[About this matrix](README.md) · [Matrix](MATRIX.md) · [Gaps and owners](GAPS.md) · [What changed](CHANGES.md)

The [matrix](MATRIX.md) shows four things Waylode does that few or none of the other products document: agents that coordinate, warnings before edits collide, a check on the machine's load before a launch, and answers from a code map, all without an account or a server. This page records, for each promise behind those, the test that fails if it breaks, and the promises that have no such test or do not hold today.

A test counts as a guard only if it fails when the app stops doing the thing. A test of a helper that still passes when the app no longer calls the helper does not count.

`scripts/parity-advantages.test.ts` fails if a test named here is renamed or removed. It checks that the test exists, not what it proves.

## Guarded

A **+** marks a guard added on 2026-12-25. Each of those was run against a copy of the code with the promise broken, and failed.

### Agent coordination

| Promise | Guard |
| --- | --- |
| A message reaches the other agent once, marked as unverified | `src-tauri/tests/a2a_claude_agy_e2e.rs` `claude_and_antigravity_discover_each_other_and_round_trip_a_thread` |
| + A message wakes a Claude Code session that has finished its turn | `src-tauri/tests/a2a_claude_agy_e2e.rs` `a_message_wakes_a_claude_session_that_has_stopped` |
| + A message that may not wake an idle session does not | `src-tauri/src/hooks/deliver/tests.rs` `the_real_wait_leaves_messages_that_may_not_wake_an_idle_session` |
| + An agent never sees or uses up a message from another repository | `src-tauri/src/mcp/a2a_tests.rs` `an_inbox_never_shows_or_consumes_an_agents_message_from_another_repository` |
| No agent can act in another live agent's name | `src-tauri/src/mcp/a2a.rs` `spoofed_caller_is_refused_by_all_nine_mcp_write_handlers_without_mutating_state` |
| Branches landed together move the target only after the combined result passes | `src-tauri/src/engine/land_queue.rs` `verify_in_scratch_failing_check_blocks_landing_and_green_ref_in_batch` |

### Collision detection

| Promise | Guard |
| --- | --- |
| An agent is asked before it edits a file another worktree holds | `src-tauri/src/hooks/mod.rs` `a_file_another_worktree_holds_dirty_is_asked_about_before_this_one_dirties_it` |
| A file another agent has claimed is named before anyone edits it | `src-tauri/src/hooks/mod.rs` `a_declared_claim_is_named_before_the_file_is_dirty` |
| + The guard on claims in other worktrees, set to "enforce", refuses the edit even in bypass mode | `src-tauri/src/hooks/mod.rs` `a_claim_guard_set_to_enforce_refuses_the_edit_even_in_bypass_mode` |
| + A chat on this machine starts with the guard, or says that it has none | `src-tauri/src/mavi/mod.rs` `starting_a_chat_hands_the_agent_the_collision_guard_or_says_it_has_none` |
| + A chat nobody is watching refuses a held file, even in bypass mode, and says who holds it | `src-tauri/src/hooks/mod.rs` `a_chat_nobody_is_watching_refuses_a_held_file_and_says_who_holds_it` |
| + A Claude agent started by another agent gets the guard without the plugin | `src-tauri/src/terminal/orchestrate.rs` `a_claude_child_is_launched_with_the_collision_guard` |
| A scan that could not finish says so | `src-tauri/src/hooks/tests/adv_w6_tests.rs` `w6_an_unreadable_or_vanished_worktree_is_a_notice_not_silence` |
| + The Work view warns when a complete scan finds an overlap | `harness/overview.html` `a complete scan that found an overlap warns and names the file` |
| + The Work view is told why a scan failed | `src/lib/work/load.test.ts` `passes on why an overlap scan failed even when it carries partial results` |

### Launch gate on machine load

macOS only: Linux advises and Windows has no sensor.

| Promise | Guard |
| --- | --- |
| An agent terminal is refused under severe pressure; the person's shell opens | `src-tauri/src/terminal/mod.rs` `an_agent_pty_is_refused_under_pressure_a_shell_is_not_and_it_resumes` |
| + A shell opened by an agent is refused too | `src-tauri/src/terminal/orchestrate.rs` `a_shell_an_agent_opens_is_refused_under_pressure` |
| A task launch is refused before anything is created | `src-tauri/src/workbench/terminal_launch.rs` `a_launch_is_refused_under_pressure_before_any_probe_or_worktree_and_resumes` |
| + "Admit anyway" does nothing without a person's yes | `src-tauri/src/sysload/governor/tests.rs` `admit_anyway_changes_nothing_without_a_yes` |
| + No code but the native dialog's command can use the override | `src-tauri/tests/governor_sites.rs` `only_the_native_dialog_can_admit_anyway` |
| Stopping and cancelling always work | `src-tauri/src/workbench/terminal_launch.rs` `cancel_release_and_reconcile_are_never_gated_by_pressure` |

### Code intelligence

| Promise | Guard |
| --- | --- |
| "No map" and "not in the map" never read as "nothing calls this" | `src-tauri/src/codeintel/mod.rs` `an_unresolvable_target_and_a_target_with_genuinely_no_edges_do_not_read_alike` |
| + An answer about several symbols says when one was not found | `src-tauri/src/mcp/devmap_parity.rs` `neighbors_says_when_one_of_several_targets_was_not_found` |
| A map that does not match the code never narrows the tests that run | `src-tauri/src/engine/land_queue.rs` `a_map_that_does_not_describe_the_base_selects_nothing` |
| An answer never comes from another worktree's map | `src-tauri/src/codeintel/mod.rs` `a_reader_refuses_a_store_bound_to_another_worktree` |

### Local-first

| Promise | Guard |
| --- | --- |
| + No new network connection in our Rust without a reviewed reason | `scripts/egress-contract.test.ts` `opens a connection only where this list says, for the reason it gives` |
| + The app's page can connect only to the app | `scripts/dev-port.test.ts` `lets the shipped page connect only to itself and the app` |
| + No update check unless the person turned it on | `src/lib/boot/postMountBoot.github.test.ts` `contacts the release server only with the preference on` |
| + A missing or damaged setting does not turn it on | `src/lib/stores/__tests__/interfaceStore.test.ts` `refuses to opt a user in to %s from a missing or corrupt stored value` |
| + Another account cannot open the daemon's socket | `src-tauri/tests/best_of_n_daemon_and_snapshots.rs` `daemon_unix_socket_lists_races_and_reports_clear_error_when_unavailable` |
| A staged diff goes to a cloud model only if the person chose one | `src-tauri/src/commands/assist.rs` `an_unchosen_manvi_default_never_routes_a_diff_to_the_cloud` |
| The account token goes only to a configured Labs broker | `scripts/update-privacy-contract.test.ts` `sends the account session token only on the documented Labs path` |

## Does not hold today

Found on 2026-12-25 by reading the code; none was reproduced in the running app. In order of priority. "Owner" is the work loop for the area.

### V1. Agents in a race or a campaign have no collision guard

- **Owner:** agent sessions, with parallel agents. Not handed over: no loop for either was found.
- **Evidence:** chat threads got the guard on 2026-12-25. `with_collision_guard` in `src-tauri/src/mavi/mod.rs` leaves out best-of-N candidates and campaign steps, which start the same way. A race's candidates change the same files on purpose, so the guard as it is would refuse all but the first. Related to A1 in [Gaps and owners](GAPS.md), where the same threads skip the memory check.
- **Spec:** tell the guard which worktrees belong to the same race or campaign, and have it look past those only.
- **Done when:** two candidates of one race can edit the same file, and either is refused a file that a worktree outside the race holds.

### V2. A call path filtered by confidence can stop short of its target

- **Owner:** parity loop, until code intelligence has one.
- **Evidence:** `trace_between_at_rung` in `src-tauri/src/codeintel/mod.rs` finds a path over all edges, then removes the weak ones. `devmap_trace` with `min_rung` can so return part of a path as available, with the old totals. The app does not send `min_rung` here; agents can.
- **Spec:** apply the level before the search, as impact and dependencies do.
- **Done when:** on a path with one weak edge, `min_rung: "high"` gives another complete path or "no such path", and the counts match the items.

### V3. The pull request preflight hides that its counts are a lower bound

- **Owner:** pull requests, with V2's owner for the code map side. Not handed over.
- **Evidence:** `inspect_devmap_blast` in `src-tauri/src/github/pr_preflight.rs` drops the reason the code map gives when a changed file is not in it or the walk stopped early. Agents get this report from `waylode_pr_preflight`.
- **Spec:** carry the reason through.
- **Done when:** a preflight with a changed file the map does not know names that in its reason.

### V4. The terminal dock shows a capped overlap scan as clear

- **Owner:** parallel agents. Not handed over.
- **Evidence:** `dockStatus` in `src/lib/terminal/dockSections.ts` looks only at `ok`, which stays true when worktrees were left unscanned (over 128 worktrees, or 2,048 changed paths in one). The Work view handles the same result correctly.
- **Spec:** no overlaps with anything unscanned or cut is "unverified".
- **Done when:** a test covers both, and a known overlap still shows in both.

### V5. The privacy notice leaves out author pictures

- **Owner:** parity loop.
- **Evidence:** pictures are on by default (`showGithubAvatars`). Opening the graph of a GitHub repository asks GitHub about its commits' authors and loads pictures from `avatars.githubusercontent.com`. `docs/SECURITY.md` says so; `PRIVACY.md` and `TELEMETRY.md` do not.
- **Spec:** add it to both, with how to turn it off.
- **Done when:** a test ties every preference that is on by default and uses the network to a line in `PRIVACY.md`.

### V6. An edit the hook cannot read passes without a word

- **Owner:** parallel agents. Not handed over.
- **Evidence:** when the hook's input is over 4 MiB, is not JSON or never ends, `src-tauri/src/bin/waylode-hook.rs` logs it and prints nothing, so the person is not told that no check ran. Two tests pin the silence, to stop the hook guessing a decision; a notice is not a decision.
- **Done when:** such an edit still goes through, with a notice that the check did not run.

### V7. The land queue reads a stale map as "no impact"

- **Owner:** parallel agents. Not handed over.
- **Evidence:** `query_branch_impact_devmap` in `src-tauri/src/engine/land_queue.rs` checks that there is an answer, not that the map was fresh. The harm is small: it can only reorder branches that share a changed file.
- **Done when:** a stale map gives no impact answer and the queue keeps its order.

## Holds today, but nothing would catch losing it

- The app's gate is connected to its sensor and to the stored setting (`src-tauri/src/sysload/sampler.rs`, `src-tauri/src/lib.rs`).
- The cap on live agent sessions is applied by the real launch check. In test builds the session count is always zero.
- The guard reaches Claude when a person opens a terminal or launches a task. Only a launch by another agent is tested.
- The guard for two agents in one checkout reads its "enforce" setting. The guard for claims in other worktrees is tested.
- The daemon's check of who is connecting. Its socket's permissions are tested.
- Status checks of helper tools stay off the network.
- Code map questions answer quickly on a large repository. The one benchmark row runs on a repository with no map.
