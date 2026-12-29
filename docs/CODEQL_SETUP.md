# CodeQL code scanning

CodeQL runs from GitHub's **default setup** (Settings → Advanced Security → the
"CodeQL analysis" row). It scans GitHub Actions, Go, JavaScript/TypeScript and
Rust on pushes and pull requests to `main`, and once a week. No file in this
repository configures it.

## Test code is scanned too

Default setup has no way to pass an option to the Rust extractor, which turns
`cfg(test)` on by itself, so test code is reported as if it shipped. Of the 244
Rust results on `main` at `0430734bd4` (2026-12-27), 224 were in test code. A
common one is "Cleartext logging of sensitive information" on the failure message
of an `assert!`.

Before dismissing an alert, check that its line really is test code: a
`#[cfg(test)]` item, a file declared by `#[cfg(test)] mod name;`, or a Cargo
integration test. An alert on a pull request can also open a review thread, and
`main` takes no merge while a thread is open.

## The workflow that left test code out

From 2026-12-27 a committed workflow, `.github/workflows/codeql.yml`, was meant to
replace default setup and scan Rust without its test code. GitHub rejects results
from such a workflow while default setup is on ("CodeQL analyses from advanced
configurations cannot be processed when the default setup is enabled"). Default
setup stayed on, so its four `Analyze` jobs failed at their last step on every run,
and the workflow was removed.

To have it after all, turn default setup off first, then restore
`.github/workflows/codeql.yml`, `.github/codeql/codeql-config.yml` and
`scripts/codeql-workflow-contract.test.ts` from the history. The version of this
page from before the removal has the steps and what to check afterwards.
