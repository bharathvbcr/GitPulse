---
name: merge-train
description: Verify multiple branches together in one full gate run on an isolated integration worktree. Compares per-test failures against the default branch with failset, re-runs suspected regressions to filter load flakes, and bisects culprits. Produces a verified train branch and report; never lands, pushes, or deletes branches.
argument-hint: "[<branch1> <branch2> ...]"
license: MIT
compatibility: git 2.38+ (merge-tree --write-tree), Go 1.27.4+ (or failset/go.mod version) to build the failset tool, and the repository's own gate toolchain.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Merge train

One full gate run per **batch**, not per branch.
- A batch of N branches that verifies clean costs one base run plus one batch run.
- A batch with a culprit adds about log N runs of **only the failing tests**, then one full run of what is left.

Below, **main** means the repository's default branch, worked out as `waylode:commit-and-merge` describes.

**What this skill does not do:**
- It does not land, push, delete branches or remove worktrees. It ends with a `train/<stamp>` branch and a report, and the owner decides what lands. The `waylode:commit-and-merge` and `waylode:wrap-up` skills land a verified train (via `waylode_worktree_merge_batch`).
- It never runs in a repository's main checkout. Other sessions build and edit there, so a gate run there measures their work too.

## Before you start

1. **Orient.** Call `waylode_insights`, `waylode_merge_conflicts`, and `waylode_stack_info` for the repository (passing absolute `repo_path`). Check each facet's `ok`: a facet that could not scan has not come back clean.
   - When the train is verifying open GitHub PRs rather than local-only branches, also use `waylode_merge_queue_plan` (alongside `waylode_pr_list`, `waylode_pr_triage`, `waylode_pr_order`, `waylode_pr_preflight`, and `waylode_pr_checks`) to select and order the candidate batch before checking out the integration worktree.
2. **Choose the batch with the owner.** List candidate branches with their ahead/behind counts against main.
   - Leave out branches whose tip moved in the last hour, or whose worktree has a live agent session. Those are live work, not finished work.
   - A branch 0 ahead / 0 behind with its own fresh worktree is an unstarted lane, not a leftover.
   - Show the list and get a yes before merging anything. When `waylode:commit-and-merge` or `waylode:wrap-up` called this skill, the batch is the plan the owner already approved.
3. **Coordination & locks.**
   - Follow the two-layer lock protocol in `waylode:commit-and-merge` "Before you start":
     - Acquire `<common>/gitpulse/coordinator.lock` unless a calling skill (`waylode:commit-and-merge`, `waylode:merge-prs`, `waylode:wrap-up`) already holds it. Release it on every exit path if you acquired it.
     - Waylode's Rust engine (`waylode_worktree_merge` / `waylode_worktree_merge_batch` / `LandQueue`) handles its own `<common>/gitpulse/mutation.lock` (`flock`) and `<common>/gitpulse/land_tickets.sqlite` automatically during landing and scratch checkout (`verify_in_scratch: true`, which checks the candidate out in a scratch worktree and runs the repository's CI steps there; a failing or step-less check refuses the landing). Use `waylode_land_queue_status` (read-only) to inspect the current or most recent speculative merge-train state, telemetry counters, governor clamp status, and effective post-land restack mode.
     - Prefer Waylode's pooled CoW scratch worktree (`<common>/gitpulse/verify-scratch/`, which preserves `target/` and `node_modules/` via APFS CoW cloning) or `gitpulse.trainWorktree` over the main checkout.
     - If a legacy directory lock `merge-train.lock` exists from an older script and `kill -0 <pid>` fails on its `owner` file, tell the owner it is stale; only they remove it.
4. **Check host load and disk.** Call `waylode_host_load` (see `waylode:load`). `df -h .` must show at least `gitpulse.gateDiskGb` free (30 GB when unset). Below it, stop and report.

## The repository's gate

Read the gate, the integration worktree and the disk floor from the repository settings in `waylode:commit-and-merge`:
- `gitpulse.gate`, else the gate the repository's own instructions or CI scripts name;
- `gitpulse.trainWorktree`, default `<repo>/.worktrees/merge-train`. Ignore that path through the clone's `info/exclude` first, as that skill says.
- `gitpulse.gateDiskGb`.

Before the first train in a repository, read the gate script itself and answer these. Write the answers into the report.

- **Does it stop at its first failing step?** If it has a continue-past-failure flag (`--continue`, `--no-fail-fast`, `-k`), use it on both the base and the batch run.
  - Without one, every step after the first red step runs on neither tree. `compare` reports that as `partial`; see step 5.
- **Does it need sibling checkouts?** For example, a `go.mod` `replace` or a script that reads `../<other repo>`.
  - If so, the integration worktree must sit beside them: set `gitpulse.trainWorktree` to a sibling path.
  - Pin each sibling at the commit the gate expects, usually the one its CI setup step names.
- **Does it write outside its own tree?** For example, it builds a binary into a sibling checkout.
  - If so, base and batch runs must run one after the other, never at the same time.
- **What does it need on PATH or prebuilt?** For example, a helper binary its tests call, or a tool a step skips without.
  - Prebuild or install those before the base run, so a fresh worktree does not time out building them inside a test.
- **How big is its build output?** Coverage and release targets can reach tens of GB. Delete them between runs when disk is short, and say so.

**Logs** go to `"$(git rev-parse --path-format=absolute --git-common-dir)/gitpulse/merge-train/"`. That path is inside git's own directory, so it is never tracked in any repository. Never write logs into the main checkout.

**Run every gate in the background.** A full gate can take most of an hour, so wait for its completion notice rather than polling it.

## Procedure

### 1. The integration worktree (once per repository, then reused)

- From the repository root, run `git worktree add --detach <path> main`. If it already exists, keep it: its warm build output saves a cold build every train.
- Do the rest of the train **from inside that worktree**: enter it by path, or run a worker whose working directory is that worktree.
  - Command gates can refuse `git -C <other worktree>` and `cd` into one.
  - Never move another checkout's refs with plumbing (`update-ref`, `commit-tree`).

### 2. Build the comparison tool

```bash
LOGS="$(git rev-parse --path-format=absolute --git-common-dir)/gitpulse/merge-train"
mkdir -p "$LOGS"
go -C <this skill's directory>/failset build -o "$LOGS/failset" .
```

`failset compare [--json] [--quarantine <file>] <base-log> <batch-log>` exits:
- **0** clean;
- **1** new failures;
- **2** cannot compare: a log has no verdict, because it was killed, ran out of disk, or is still running;
- **3** partial: no new failures where it could compare, but something could not be compared;
- **4** a quarantine entry has expired (and there is no new failure): renew it with a new expiry and a reason, or remove it;
- **5** the quarantine file is missing, unreadable or malformed. It fails closed: nothing was compared.

**Supported gate output.** `failset` recognises:
- **Wrapper summaries:** a `ci-local.mjs`-style summary block (`--continue`, `--only`, or default), a `verify.sh` printing `==> step` lines, and a `local-ci.js` step table.
- **Generic standalone runners (`generic-runner` fallback):** direct `cargo nextest`, `cargo test` (libtest), `vitest`, `go test`, or `pytest` logs that reach a complete runner summary line (truncated runs without a summary still fail closed with exit 2).
- **Runners inside any wrapper:** nextest, libtest, vitest, `go test`, pytest, Playwright, and the Waylode browser harness.
- Where a gate prints a summary block, its rows are the verdict for every step, including a nested block such as a `verify.sh` that the outer runner calls last.
- A step is one of: `passed`, `failed`, `skipped` (could not run), or `not-applicable` (nothing to do here).
- A gate whose output matches none of these is `cannot compare` (exit 2). Compare its failing test names by hand, and say so in the report.

### 3. Base run: main as it is now

1. `git switch --detach main`.
2. Write a versions header into the log:
   - `git rev-parse HEAD`;
   - the version of every toolchain the gate uses (`bun --version`, `cargo --version`, `go version`, and the helper binaries it calls);
   - the commit of every sibling checkout it reads.
3. Append the gate's output to the same log: `$LOGS/base-<main-sha12>.log`.

**Reusing a base log:** an existing base log can stand in only when:
- its sha **and** versions header match;
- `failset extract` exits 0, meaning it is complete;
- no gate in it is listed as `incomplete`.

Otherwise run it again. A base log from a different main, from different tools or from different siblings is not this base.

### 4. Batch run

1. `git switch -C train/<yyyymmdd-hhmm> main`.
2. For each branch in the agreed order:
   - Check it first against what the train branch holds **now**: `git merge-tree --write-tree --name-only --messages HEAD <branch>` (supplemented by `waylode_merge_conflicts`).
   - Never pre-check two branches against each other with `--merge-base=main`. A branch that is behind main then appears to revert main's newer commits, which shows a conflict that a real sequential merge does not have.
   - On a conflict, **leave that branch out** and record why; don't resolve conflicts on a branch you don't own.
   - Otherwise `git merge --no-ff --no-edit <branch>`. When the batch was pinned to commits, merge the pinned sha, not the moving branch name.
3. A clean merge can still hide a semantic conflict. Run the cheapest compile or type check the repository has first (`cargo check --all-targets`, `go build ./...`, `tsc --noEmit` or its wrapper), and stop there if it fails.
4. Run the full gate into `$LOGS/batch-<stamp>.log`.

### 5. Compare

**Judge the batch against the base with the repository's quarantine applied.** A quarantine is the repository's committed list of failures main is known to carry, each with an owner (a branch or a card), a reason, the date it was added and an expiry date. Waylode keeps its list at `.gitpulse/quarantine.json`; another repository names its own in its instructions.

- **Read the quarantine from main, never from the batch.** A batch that edits the list could quarantine its own failures. Write main's copy beside the logs and pass that:
  `git show main:.gitpulse/quarantine.json > "$LOGS/quarantine-<main-sha12>.json"`. When the batch changes the file, say so in the report: its entries only take effect once it lands.
- When the repository has no quarantine file, leave the flag off. Never pass an empty or made-up file to get a clean verdict.
- **Quarantine only a failure main shows in the logs failset reads.** failset reads ci-local and standalone-runner logs, not GitHub Actions logs, and an entry covers its test in every log it reads, on every machine. A failure only some environments have (CI that cannot build a tool, one platform) needs no entry: where it fails, the base log fails it too, so it is not new. An entry for it hides a real regression wherever the test passes on main, and while the base passes it the entry is reported as not checked, never as stale, so nothing asks for its removal.

Run `"$LOGS/failset" compare --quarantine "$LOGS/quarantine-<main-sha12>.json" <base-log> <batch-log>`, and read every section, not just the verdict:

- **NEW FAILURES:** failures the batch has and main does not.
- **QUARANTINED:** batch failures a quarantine entry covers, with the entry's owner, expiry and reason. They do not fail the verdict by themselves. List them in the report.
  - A quarantined gate with no per-test detail (`<gate> :: *`) stays under MASKED as well: a new failure inside it cannot be seen.
- **EXPIRED QUARANTINE:** an entry past its expiry covers nothing, and the compare fails (exit 4, or 1 when its failure is now new). Tell the owner; renewing it is their call, with a new reason.
- **STALE QUARANTINE:** the entry's test did not fail on the batch, in the gate that runs it (the one the entry names, or the one that carried the failure in the base log), and that gate ran to the end. Report it so the entry is removed.
- **QUARANTINE NOT CHECKED:** the logs cannot show either way: that gate is absent, skipped or stopped part way on the batch, or the base log does not carry the failure. This is not stale.
- **MASKED:** the gate already failed on main with no per-test detail (fmt, clippy, lint, a coverage floor). A new failure inside it cannot be told apart. Compare that gate's own error lines by hand and report what you found.
- **NOT COMPARED:** a gate that ran in only one log, one that was skipped in both, or one whose test runner stopped part way. This is not a pass. Name each one in the report.
  - A gate skipped on this platform in both logs keeps the verdict at `partial`: the batch's effect on it is unknown.
  - An item marked "failed on the batch; the base never ran it" is a batch failure with nothing to compare it to, because the base stopped first. Treat it like a new failure: confirm it on main (step 6) before landing anything.
- **FIXED:** failures main has and the batch does not.

**When main stops a stop-at-first-failure gate early.** If that first red step is red on main, everything after it runs on neither tree, and `compare` says so (`partial`, "every step after the first failure"). The steps after it may be exactly what the batch changed. In that case:
1. Run the steps after the red one yourself, on the batch tree, past failures.
   - Read the step list from the gate script itself, with the environment it sets.
   - Give each test runner its own keep-going flag: cargo `--no-fail-fast`, `go test` across all packages, vitest without `--bail`. Without it, cargo stops at the first failing test binary, and the crates after it never run.
   - Check which crates, packages and steps actually ran, from the runner's own lines, before calling anything covered.
2. A pass on the batch cannot be a new failure, so a run of only the batch is enough when everything passes. A batch failure there still needs the same steps run on main.
3. Say in the report that these steps were run by hand, not by the gate.

The lasting fix is a continue-past-failure mode in the gate itself. Name its absence in the report.

### 6. Confirm before blaming

Machines running several agents are often loaded, and load-sensitive tests fail on their own. Re-run each new failure **alone**, on the batch tree and on a detached main checkout of the same worktree:

| Runner | Re-run one test |
|---|---|
| nextest | `cargo nextest run [--manifest-path <crate>/Cargo.toml] -E 'binary_id(<binary>) & test(=<name>)'` (the binary is the id's first word) |
| cargo test | `cargo test [-p <crate>] <name> -- --exact` |
| vitest | the repository's test script with `-- <file> -t '<name>'`. Check that the `RUN` line names the integration worktree, not another checkout. |
| go | `go test -run '^<Name>$' <package>` |
| pytest | `pytest '<file>::<name>'` |
| a gate step | the gate's own single-step mode, if it has one (`--only <step>`, `--leg <name>`) |

- **Fails on the batch and passes on main, twice:** the batch introduced it.
- **Fails on both:** it belongs to main, and the base run missed it as a flake. It is not the batch's.
- **Passes on both:** a load flake. Report it and don't blame a branch for it.
  - Then run the failing test's whole binary or package a few times on both trees. A test can pass alone and fail only beside the others in its process.

**Scripting these re-runs:** read the runner's own result lines (`test result: ok. 1 passed`, `--- PASS`), never a pipeline's exit status. `(cargo test … | grep …)` returns grep's status, so a script built that way reports "pass" whatever the test did.

### 7. Bisect with only the confirmed failures

1. Split the batch in half, merge the first half onto main in the same worktree, and re-run **only** the confirmed failing tests. Do not re-run the full gate.
2. Recurse into the half that fails. With one branch left, that branch is the culprit. Pull `waylode_provenance` on the culprit's touched files for the report.
3. If both halves pass and the whole batch fails, the failure needs branches from both halves together. Report the pair; don't name either alone.
4. Leave the culprits out, rebuild `train/<stamp>` from the rest, and run the **full** gate once more.
   - The reduced batch is a different tree, so the earlier batch run does not vouch for it.
   - Compare against the same base log.

### 8. Report and stop

Write `$LOGS/report-<stamp>.md` with:
- the batch as agreed, the branches left out for conflicts, and the culprits with their failing tests and provenance;
- the final verdict and every MASKED and NOT COMPARED item;
- the gate facts from "The repository's gate";
- the wall time of each run.

Then tell the owner:
- the train branch, and that nothing landed;
- what verified clean (ready for `waylode_worktree_merge_batch` via `waylode:commit-and-merge`);
- what could not be compared, and why.

Release `coordinator.lock`, unless a calling skill holds it. Leave the integration worktree for the next train, apart from build output you deleted for disk.

## What is built in the Rust engine vs external gates

- **Landing & verification pointers (`LandQueue` + `refs/gitpulse/green/`):** Waylode's Rust `LandQueue` (`waylode_worktree_merge_batch`, with optional `verify_in_scratch: true`, which runs the repository's CI steps on the candidate in a scratch checkout and refuses the landing unless they pass) performs single-quarantine batched landing, cross-process `mutation.lock` serialization, disjoint-dirty target advancement (`read-tree -m -u` with 5 safety guards), `land_identities` idempotency (`revertOf`), tree-OID equivalence checks (`^{tree}`), and monotonic CAS updates to `refs/gitpulse/green/<branch>` only when a real verifier ran against the candidate. Without `verify_in_scratch`, `waylode_worktree_merge_batch` runs none and does not advance the green ref; its `green_ref_note` says so. Run the gate yourself before landing.
- **Skipping gates a diff cannot affect.** That belongs inside each repository's own gate, not in a second gate list here.
- **Telling lanes to stop running the full suite.** Until a train has actually run in a repository, every lane still runs its full suite.
