# Continuous integration

The account has 40 hosted runners at once, and only 5 of them can be macOS. A full
run of `ci.yml` holds about 340 minutes of macOS alone, so running it on
every push to every pull request filled the queue for days: in the 48 hours to
2027-01-02, no pull request run finished with a pass. CI is now split by what each run is for.

## What runs where

| | Pull request | Push to `main` | On a schedule |
| --- | --- | --- | --- |
| Checks, unit tests, clippy (Linux, macOS, Windows) | always | yes | |
| Linux Rust suite, musl build | unless the change is only prose, or only in `apps/`, `go/` or `public/` | yes | |
| Chrome browser sweep | if the change can affect the interface | yes | |
| WKWebView browser sweep | only if the change edits the programs that run it | yes | |
| Windows and macOS Rust suites | only if the change edits how they run | yes | |
| Coverage floors (`coverage.yml`) | no | yes | |
| Desktop end-to-end (`e2e-desktop.yml`) | if it touches the desktop shell | yes | weekly |
| 8-thread Rust run (`test-parallel.yml`) | no | no | nightly |

A **draft** gets only the first row. Marking it ready starts the rest.

`scripts/ci-plan.mjs` makes the choice in the `Plan` job and writes it to the run's
summary. It can only leave jobs out of a pull request. If it cannot read the change, or
does not recognise a path, the jobs run. Every check the ruleset on `main` requires is in the
first row, so the plan can never leave a required check unreported.

To run everything on a branch before merging, which is worth doing for changes to
process handling, paths, file locks or anything behind `#[cfg(windows)]` or
`#[cfg(target_os = "macos")]`:

```sh
gh workflow run ci.yml --ref <branch>
```

Starting it again on the same branch replaces the first run. The plan points out a
change that touches code for Windows or macOS alone, as a notice on the run. It is a
hint: a change in the middle of a long `cfg` block is not noticed. `-f arm_bundle=true`
adds the two ARM release bundles.

A pull request into a branch other than `main` starts no run of `ci.yml`, and neither
does pointing it at `main` later. Push a commit, or close and reopen it, to start one.

## The merge gate

The ruleset on `main` requires six checks by name. None of them is the Linux Rust
suite or the Chrome sweep, so a pull request can be merged while those are red or
still running. `Merge gate` closes that: it waits for every job the plan chose and is
red if one of them is. It blocks a merge only once the repository owner adds
`Merge gate` to the ruleset, after this workflow is on `main` and the open pull
requests have been updated. On a draft it is called `Merge gate (draft)`, which does
not satisfy the rule. When a newer push cancels a run, its gate is cancelled too: it
neither counts as a pass nor holds the new run back.

## Build once, test many

The macOS and Windows suites are compiled by one job, packed with
`cargo nextest archive`, and only run in the shards. The Linux shards still compile
their own: they are part of the wait on a pull request, and one build in front of them
would make it longer.

## `main` is tested in batches

A run on `main` is never cancelled by a newer push. Pushes that arrive while one is
going share a single waiting run on the newest commit, so ten merges in an hour cost
two runs, not ten. The runs in between show as cancelled.

## When `main` is red

The fault is in one of the merges since the last green run:

```sh
git log --first-parent --oneline <last green commit>..<red commit>
```

Usually the failing test names the culprit. If it does not, push a branch at a merge
halfway along and run `ci.yml` on it, as above. Revert the culprit first and fix it on
a pull request after. Until `main` is green, later breakages hide behind the first, and
`release.yml` refuses to ship. The nightly build takes the newest commit whose `ci.yml`
run is green, so it goes on from the last good one. It does not look at `coverage.yml`.
It also never goes back past a change to the build workflows themselves.

A release tag needs finished, green runs on its own commit. If that commit's run was
one of the cancelled ones, tag a commit that has one, or re-run it once no other run of
that workflow is waiting: a re-run takes the one waiting place, and cancels the run
that held it.

## Build caches

The repository has 10 GB for caches, and GitHub drops the least recently used ones
beyond that. Two rules keep the useful ones in it:

- **A pull request saves none.** No other branch can read what it saves. It reads `main`'s.
- **A workflow that no pull request waits for saves no Rust cache**: `coverage.yml`,
  `benches.yml`, `test-parallel.yml`, `deep-checks.yml` and `manvi-compat.yml`. Together with the rest they came to about
  14 GB, so each push dropped something the next one needed.

## Changing this

`scripts/ci-plan.test.ts` holds the rules above. `scripts/check-workflows.mjs` allows a
job in the release gate to carry only the plan's exact `if`, which is always true on a
push. A new required check must be a job without an `if`: a skipped matrix job never
reports the names of its legs, and a required check that is never reported blocks
every merge.
