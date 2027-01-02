# Continuous integration

The account has 40 hosted runners at once, and only 5 of them can be macOS. A full
run of `ci.yml` holds about 340 minutes of macOS alone, so running it on
every push to every pull request filled the queue for days: in the 48 hours to
2027-01-02, no pull request run finished with a pass. CI is now split by what each run is for.

## What runs where

| | Pull request | Push to `main` | Nightly or weekly |
| --- | --- | --- | --- |
| Checks, unit tests, clippy (Linux, macOS, Windows) | always | yes | |
| Linux Rust suite, musl build | unless the change is only prose, or only in `apps/`, `go/` or `public/` | yes | |
| Chrome browser sweep | if the change can affect the interface | yes | |
| Windows and macOS Rust suites, WKWebView sweep | only if the change edits how they run | yes | |
| Coverage floors (`coverage.yml`) | no | yes | |
| Desktop end-to-end (`e2e-desktop.yml`) | if it touches the desktop shell | yes | yes |
| 8-thread Rust run (`test-parallel.yml`) | no | no | yes |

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
`release.yml` refuses to ship. So does the nightly build when the red run is `ci.yml`;
it does not look at `coverage.yml`.

A release tag needs finished, green runs on its own commit. If that commit's run was
one of the cancelled ones, tag a commit that has one, or re-run it once no other run of
that workflow is waiting: a re-run takes the one waiting place, and cancels the run
that held it.

## Build caches

Only `main` saves the large build caches, and a pull request saves none; it reads `main`'s. GitHub lets no other branch read a
cache a pull request saved, so each one cost several gigabytes of the repository's
10 GB, helped nobody, and pushed out the copies from `main`.

## Changing this

`scripts/ci-plan.test.ts` holds the rules above. `scripts/check-workflows.mjs` allows a
job in the release gate to carry only the plan's exact `if`, which is always true on a
push. A new required check must be a job without an `if`: a skipped matrix job never
reports the names of its legs, and a required check that is never reported blocks
every merge.
