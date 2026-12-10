---
name: wrap-up
description: Wind down a repository cleanly across all hosts. Drains running agents with bounded polling, tears down A2A/lane/inbox state, reviews and verifies candidate branches, merges verified work via LandQueue while preserving locked-in branches, prunes backed-up landed/regressed branches, and updates the task board. Supports lightweight --sessions-only drain mode. Never pushes, never kills sessions, never deletes locked-in branches.
argument-hint: "[--sessions-only | --include-prs]"
license: MIT
compatibility: git 2.43+, waylode-mcp on PATH, a repository trusted in Waylode, the repository's own gate toolchain, and gh for the optional pull request step.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Wrap up

Wrap-up runs the other skills in order. Each step names the skill that owns it; follow that skill and don't restate it here.

| Step | Owner |
|---|---|
| A2A messaging, bounded polling, peer teardown | `waylode:a2a` |
| Locked-in branches, repository settings, commit, verify, land, tidy | `waylode:commit-and-merge` |
| Batch verification | `waylode:merge-train` |
| Pull requests | `waylode:merge-prs` |
| Worktrees, checkpoints, stacks, campaign audit | `waylode:worktrees` |
| Cards | `waylode:tasks` |
| Host load | `waylode:load` |

Pass the absolute `repo_path` on every `waylode_*` and `devmap_*` call.

**Modes:**
- **Full wrap-up (default):** runs Steps 0 through 9 (wind down agents -> inventory/commit -> plan -> fix critical bugs -> review/verify -> merge -> prune -> coordination teardown -> board update -> report).
- **Session-only drain (`--sessions-only`):** when the owner asks to wind down active sessions and clean up coordination state *without* committing, merging, or pruning branches, run **Steps 0, 1, 7b (Coordination Teardown), and 9 (Report)** only. Do not touch branches or cards.

**What wrap-up authorizes,** once the owner has said yes to its plan (step 3):
- merging the verified branches into the **local** default branch;
- deleting local branches that have landed, or that verification confirmed as regressed, each after a backup ref.

**What still needs the owner:**
- any push or remote-branch deletion;
- merging pull requests (`waylode:merge-prs` asks its own yes);
- each item under "Stop and ask" below.

## Roles (cross-host)

| Role | Waylode cross-host (Antigravity, Codex, Cursor, OpenCode, Claude) | Claude Code native alternative |
|---|---|---|
| Fix and commit | `waylode_kickoff_agent` (`isolate_worktree: true`, `permission_mode: "edit"`) or `waylode_terminal_spawn` in an isolated worktree | `Agent` with `model: "sonnet"` and `isolation: "worktree"` |
| Review and verify | Strongest review model / subagent reading diff + `devmap_impact` + `waylode_provenance` | `Agent` with `model: "opus"`, or you if you are Opus |
| Judgment calls | Host's strongest model / advisor | `advisor` tool if present, else the review model |

- Respect `waylode_host_load` (`recommended_max_workers`, capped at 4 concurrent fix workers for wrap-up).
- Reviewers read and decide. They never write code or run git writes.
- Every worker brief names DevMap and Waylode Insights as its first tools, and states:
  - the files in scope;
  - the acceptance criteria;
  - the rule that it commits by path (`waylode_worktree_commit` or `git add -- <paths>`) in its own worktree and never pushes.

## Stop and ask the owner before

- destructive data or schema migrations;
- breaking a public API, CLI or MCP contract;
- major dependency upgrades;
- force-push or history rewrite;
- any push or remote delete;
- deleting a branch that has neither landed nor been confirmed as regressed, or one whose worktree has uncommitted files;
- deleting or merging a card a person wrote;
- anything a card lists under owner decisions.

## 0. Settle one integrator

Take `coordinator.lock` (`<common>/gitpulse/coordinator.lock`) and check for other integrators, exactly as `waylode:commit-and-merge` "Before you start" specifies. Hold `coordinator.lock` for the whole wrap-up and release it on every exit path. The skills wrap-up calls (`commit-and-merge`, `merge-train`, `merge-prs`) see that you hold it and skip acquiring/releasing it.

## 1. Wind down the running agents

1. **Find every live session and peer:**
   - `waylode_sessions` and `waylode_insights` (`agents.live`);
   - `waylode_agent_peers` and `waylode_inbox_read` (surface open asks and lane claims);
   - `waylode_terminal_list` for your own spawned children (and `ListAgents` in Claude Code if present).

   A facet with `ok: false` means sessions you cannot see. Say so.
2. **Unblock `needs_input` and `blocked` workers first:**
   - Check `waylode_sessions` and `waylode_terminal_list` for sessions in `needs_input` or `blocked` state, and read open asks via `waylode_inbox_read`.
   - If an ask is routine and within your authority, answer it with `waylode_inbox_answer` (or `waylode_terminal_send` for your own terminal child) so the worker can finish and commit.
   - If it requires an owner decision, leave that worker's branch locked-in and include the open ask in the report.
3. **Your own spawned children (`waylode_terminal_*`):**
   1. Tell each active child to finish its current task, commit by path, and stop (`waylode_terminal_send`).
   2. Wait using `waylode_terminal_wait` (`wait_for_idle: true` or `exit` / `needs_input` match, bounded per call).
   3. Read its final output with `waylode_terminal_read`, then close cleanly via `waylode_terminal_close` (or batch via `waylode_session_teardown` in step 7b).
4. **Peer sessions you did not start (bounded 45s polling loop):**
   1. Message each peer with `waylode_agent_send` (or `SendMessage` in Claude Code). First line: `"Wrap-up: finish your current task, commit by path, reply with your branch and head sha, and take no new work."`
   2. **Never pass a 30-minute timeout to `waylode_agent_wait`** — its hard cap is **45 seconds** (`45_000` ms). Poll in bounded iterations instead:
      - Call `waylode_agent_wait` with `timeout_ms: 45000` and your latest `since_seq` (at most `MAX_WAIT_CALLS = 4` consecutive wait calls per cycle, ~3 minutes).
      - Between cycles, check `waylode_agent_peek` and `waylode_sessions` to confirm which peers transitioned to `done` or `idle`.
      - Stop polling early once all messaged peers reply or go idle; if any peer is still running after the owner's overall wait budget (or 2–3 bounded cycles when none was given), stop waiting and leave its branch locked-in.
5. **Abandoned dirty sessions:**
   - If a session exited or crashed leaving uncommitted edits in its worktree (no live PID and untouched >15 minutes), inspect `waylode_turn_checkpoints` for its last known safe checkpoint.
   - Never discard its uncommitted work or run `waylode_checkpoint_restore` without the owner's explicit approval. Either preserve the worktree as locked-in and report it, or (only if not locked-in and clean to group) commit by path via `waylode_worktree_commit` in Step 2.
6. **Never kill a session.** No `kill`, no `pkill`, no `force_busy: true` on terminals you do not own.
   - A session that does not answer, cannot be messaged, or is still working when the wait ends keeps its branch locked-in for this run. Name each one in the report.

*(If running in `--sessions-only` mode, jump directly to Step 7b — Coordination teardown — then Step 9.)*

## 2. Inventory and commit

Follow `waylode:commit-and-merge` steps 1 and 2: the inventory (including `waylode_stack_info` and `waylode_land_proposals`), the locked-in list, and path-scoped commits (`waylode_worktree_commit`) in the worktrees whose sessions have finished. Also gather the critical-bug sources for step 4:
- a red gate on the default branch's base run;
- board cards with critical severity (`waylode_list_tasks`);
- `in_progress` cards whose sessions stopped mid-task.

If the owner asked for pull requests too (`--include-prs`), run `waylode:merge-prs` now, before anything lands locally. Then `git fetch origin`.
- **The local default branch has no local-only commits** (`git rev-list --count origin/<default>..<default>` is 0): fast-forward it to `origin/<default>`.
- **It has unpushed commits:** don't move it. Make the train's base a merge of `origin/<default>` into the local default, built in the integration worktree, and put that merge first in the plan. Then everything this run verifies already contains the merged pull requests.

## 3. Plan, then get one yes

Show the plan as `waylode:commit-and-merge` step 3 does: every candidate with its pinned sha and order, with the locked-in candidates in their own group. Add two more groups:
- **Prune:** the landed branches that will be removed, each after a backup ref.
- **The rule for regressed branches:** a branch that verification confirms as regressed is left out of the merge and deleted after a backup ref. The exceptions are a locked-in branch, a dirty worktree, and a branch whose card is `in_progress`; those are only reported.

Wait for the owner's yes, and take the plan as they edit it. Everything below follows the approved plan. A branch that changes after this point gets re-pinned and shown again.

## 4. Fix critical bugs

**Critical** means data loss, a security hole, a crash or hang on a normal path, a broken build or gate on the default branch, or a regression one of the branches introduced. Everything else becomes a card in step 8.

For each critical bug:
1. **Brief it** (review model): the root cause with `file:line` evidence, the files in scope, and a test that fails before the fix.
2. **Fix it** (worker via `waylode_kickoff_agent` with `isolate_worktree: true` or Claude `Agent` with `isolation: "worktree"`) on a new branch, test first.
   - When the bug lives on a candidate branch, start the new branch from that candidate's pinned sha (`fix/<candidate>-<slug>`). An isolated worker cannot check out a branch that is checked out elsewhere, and the candidate's own worktree belongs to its session.
   - Then add the new branch to the plan, right after the branch it fixes.
3. **Review the fix** (review model). Approve it, or send it back with reasons.

Show the owner the plan again with the fix branches added.

## 5. Review and verify every branch

**Review.** For every candidate branch, the review model reads the diff (`<merge-base>..<pinned sha>`) against the branch's card and brief, with `waylode_provenance` and `devmap_impact` on the changed symbols. It also calls `waylode_coverage_report` and `waylode_coverage_file` for touched source files (see `waylode:coverage`). Ask it for:
- correctness bugs;
- regressions;
- tests that would not fail without the change;
- stale coverage artifacts (`stale_files > 0`), truncated coverage scans (`truncated: true` / `limit_notices`), or uncovered changed files and uncovered line ranges;
- edits to files another lane holds.

Each finding is critical (step 4, then re-review) or not (a card in step 8).

**Verify** the approved batch with `waylode:commit-and-merge` step 4. That is `waylode:merge-train` for two or more branches, and you already hold `coordinator.lock`. It finds the branch behind each new failure and confirms it on a re-run. During verification, read `waylode://coverage{+repo_path}` (or call `waylode_insights` with `include_coverage: true`) to check overall coverage totals, artifact staleness, toolchain plans, and top uncovered files; check `coverage.ok` so an untrusted or unscanned repository is reported rather than treated as covered.

**Regressed** means one of two things:
- merge-train confirmed the branch introduced a failure: it fails on the batch, passes on the default branch, and does so twice;
- the branch carries a critical finding that could not be fixed in this run.

A load flake is not a regression.

## 6. Merge

1. Land the verified train as `waylode:commit-and-merge` step 5 says (`waylode_worktree_merge_batch` for multi-branch batches, `waylode_worktree_merge` with `remove_worktree: false` for a single branch).
2. Afterwards, run the full gate once on the new default tip, unless its tree equals the verified tree (`git rev-parse HEAD^{tree}`).

## 7. Prune and coordination teardown

### 7a. Prune merged and regressed branches

Recompute the locked-in list right before this step. A locked-in branch is never pruned, whether it is stale, landed or regressed. Unstarted and integration branches are never pruned either.

**For each other branch in the approved Prune group, and each confirmed regressed branch:**
1. **Back it up** with a create-only ref: `git update-ref refs/backup/<yyyymmdd-hhmm>/<branch> <sha> ""`.
2. **Remove it:**
   - **Landed:** use `waylode:commit-and-merge` step 6.
   - **Regressed:**
     1. First file or fold the card from step 8, naming the failing tests and the backup ref.
     2. If its worktree has uncommitted files, or its card is `in_progress`, stop here and only report it.
     3. Otherwise remove its worktree with `git worktree remove <path>`, without `--force`. It refuses a dirty or locked worktree.
     4. Then delete the branch with `git update-ref -d refs/heads/<branch> <backed-up sha>`, after checking that `git worktree list --porcelain` no longer names it.
     5. Never call `waylode_worktree_prune` with `force`: it discards uncommitted files.

**Stale branches** (unmerged, no recent commit, no card, no session) and **regressed branches you only reported** are listed for the owner with their ahead count and last commit. They are not deleted.

**Worktree admin entries:**
1. Read `git worktree list --porcelain` for entries marked `prunable`, whose directories are gone.
2. For each one on a detached HEAD whose commit is on no branch (`git branch --contains <sha>` is empty), take a backup ref first, or the commit becomes unreachable.
3. Then run `git worktree prune --dry-run`, and then `git worktree prune`. It never touches locked entries.

**Remote branches** are only listed, never deleted.

**Your own leftovers.** Remove only the scratch worktrees, logs and build output this run created. Keep the integration worktree for the next train.

### 7b. Coordination teardown (runs in both full wrap-up and `--sessions-only`)

Clean up Waylode's coordination state so no stale claims, asks, or ghost peers linger into the next session:
1. **Release completed lanes:** call `waylode_worktree_release` for each lane owned by this run whose work is finished. Never release another live agent's lane.
2. **Clear open inbox asks:** call `waylode_inbox_read`. Withdraw your own obsolete asks with `waylode_inbox_withdraw` and answer any resolvable open asks with `waylode_inbox_answer`; list unresolved asks for the owner.
3. **Drain peer mailbox:** inspect with `waylode_agent_peek`, then acknowledge any remaining messages addressed to you with `waylode_agent_inbox` so nothing stays unread.
4. **Deregister finished peer:** call `waylode_agent_deregister` (`peer_id`, `release_lane: true`) for your own peer registration (and any completed helper peer you registered).
5. **Tear down idle repo sessions:** run `waylode_session_teardown` with `mode: "idle_repo_sessions"` and `dry_run: true` first to preview idle terminals/runs you own, then re-run with `dry_run: false` (never pass `force_busy: true` for sessions with active work).
6. **Audit campaign state:** call `waylode_campaign_audit` to surface any remaining orphaned lanes, uncommitted worktrees, unclosed tasks, or unresolved checkpoints for the report.

## 8. Update the board

Follow `waylode:tasks` for every write: list first, fold into an existing card before filing a new one, and group related findings.

**Finished cards.** For each card whose branch merged:
1. Check the integration on the default branch:
   - `waylode_landed` for its commits, against `origin/<default>` for pull request merges;
   - each acceptance criterion re-read in the source on the default branch, not on the branch;
   - its tests run there.
2. If all of that holds, call `waylode_complete_task` with a summary of what landed and how it was verified. Done is evidence-gated, so the card may land in review. Say which.
3. If a criterion is not met on the default branch, the card stays open with a note saying which one.

**Other cards:**
- **Regressed branches:** fold into the branch's card, or file one, with the failing tests, the backup ref, and the reviewer's findings.
- **Non-critical gaps and bugs** from review, verification and the fixes: one card per root cause, with `file:line` evidence, a failure scenario, severity and priority, and testable acceptance criteria.
- **Integration gaps:** a merged card whose feature is not reachable (no caller, not wired into the registry, a missing permission grant) gets a card of its own.

## 9. Report

Write `wrap-up-<stamp>.md` to `"$(git rev-parse --path-format=absolute --git-common-dir)/gitpulse/reports/"`. Never write it into a tracked path. It holds:
- **Mode:** full wrap-up or `--sessions-only` drain.
- **Sessions:** the ones wound down, any `needs_input`/`blocked`/abandoned sessions, and the ones that could not be messaged, with why.
- **Coordination teardown:** lanes released, asks withdrawn/remaining, peers deregistered, idle sessions torn down, and `waylode_campaign_audit` findings.
- **Fixes:** the critical fixes, with their commits and tests.
- **Reviews:** each branch's review verdict and findings.
- **Merges:** what merged, and the default branch's old and new tips.
- **Kept:** the locked-in branches and their reasons; what was deferred or left out, and why.
- **Deleted:** each deleted branch with its backup ref.
- **Listed for the owner:** the stale branches, and the regressed branches that were only reported.
- **Cards:** the ones moved, with their status, and the ones filed or folded, with ids.
- **Not run:** each check that was not run, with why.

Release `coordinator.lock`. Then tell the owner the same in a few lines, and say plainly that nothing was pushed.
