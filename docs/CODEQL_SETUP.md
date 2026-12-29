# CodeQL code scanning

CodeQL runs from [`.github/workflows/codeql.yml`](../.github/workflows/codeql.yml)
("advanced setup") on pushes and pull requests to `main`, once a week, and by
hand. It scans GitHub Actions, Go, JavaScript/TypeScript and Rust.

GitHub's default setup did this before. It has no way to pass an option to the
Rust extractor, which turns `cfg(test)` on by itself, so test code was reported
as if it shipped. Of the 244 Rust results on `main` at `0430734bd4`
(2026-12-27), 224 were in test code.

## Switching from default setup

Only the repository owner can do this. While default setup is on, GitHub
rejects uploads from this workflow, so every job fails at its last step with
"CodeQL analyses from advanced configurations cannot be processed when the
default setup is enabled".

1. **Open the pull request that adds the workflow, and leave it open.** Its four
   `Analyze` jobs fail as described above. That is expected, and the Rust log
   is already useful: look for `cargo_cfg_overrides` and check that it lists
   `"-test"`. The Rust job takes about 75 to 125 minutes.
2. **Turn default setup off.** Settings → Advanced Security → the "CodeQL
   analysis" row → **⋯** → **Disable CodeQL**. (**Switch to advanced** does the
   same and then opens a template editor; close it without committing.) From
   here until step 4, other pull requests get no CodeQL scan.
3. **Re-run the failed jobs on that pull request** and wait for all four to pass.
4. **Merge it.** The push starts the first scan of `main`. If none starts, check
   in the Actions tab that "CodeQL scan" is not disabled, and use **Run workflow**.
5. **Wait for all four jobs on `main` to finish**, then do the checks below.
   Other open pull requests are scanned again once they include the new `main`.

To go back, turn default setup on again. GitHub then disables this workflow.

### What to check afterwards

**The new scans replaced the old ones.** This should include four rows whose key is
`.github/workflows/codeql.yml:analyze`, one for each category:

```bash
gh api 'repos/bharathvbcr/GitPulse/code-scanning/analyses?ref=refs/heads/main&tool_name=CodeQL&per_page=8' --jq '.[]|[.created_at,.analysis_key,.category,.results_count,.rules_count]|@tsv'
```

| Category | Results before (2026-12-27) | Expected after |
| --- | --- | --- |
| `/language:actions` | 8 | the same, unless the findings were fixed |
| `/language:go` | 0 | 0 |
| `/language:javascript-typescript` | 6 | the same, unless the findings were fixed |
| `/language:rust` | 244 | about 20, plus anything found in newly scanned code |

`rules_count` should stay at 17, 34, 87 and 27 while the CodeQL version is
2.27.7. A Rust count near 244 means the option did not arrive. A count of 0
means too much was left out.

**Old alerts closed.** The categories are the same as before, but the analysis
key is not, and GitHub does not document whether it treats that as the same
configuration. If it does not, an old alert stays open on the strength of a scan
that will never run again. Pick an alert in a test file and look:

```bash
gh api 'repos/bharathvbcr/GitPulse/code-scanning/alerts/ALERT_NUMBER/instances?ref=refs/heads/main' --jq '.[]|[.analysis_key,.category,.state]|@tsv'
```

If a `dynamic/github-code-scanning/codeql:analyze` row is still `open`, delete
that configuration: open the alert, click `main` under "Affected branches", click
the bin next to the old configuration, and save. Do this only after the new
scans of `main` have passed. GitHub warns that deleting the last analysis of a
set can lose alert history.

**Dismissed alerts stayed dismissed.** About 20 Rust results are in shipped or
fuzz code, and all but one had been dismissed by hand. GitHub does not say
whether a dismissal survives the switch. If they come back, they need
dismissing again, not fixing in a hurry.

## What the Rust scan covers

Two settings keep test code out, because neither is enough alone:

- `CODEQL_EXTRACTOR_RUST_OPTION_CARGO_CFG_OVERRIDES: "-test"` drops
  `#[cfg(test)]` items inside a file.
- [`.github/codeql/codeql-config.yml`](../.github/codeql/codeql-config.yml)
  leaves out whole test files: Cargo integration tests, which have no
  `cfg(test)`, and files declared by `#[cfg(test)] mod name;`, which the
  extractor still reads, only without expanding their macros. It applies to Rust
  only.

`scripts/codeql-workflow-contract.test.ts` reads the module declarations and
fails if an ignored file is one that a build without `cfg(test)` compiles.

**Newly scanned:** code under `#[cfg(not(test))]`, which the old scan never saw.
That is about 87 places and 340 lines in 47 files. Most replace a test hook with
the real clock, path or limit. The larger ones are the terminal's headless event
sinks (`terminal/orchestrate.rs`), the pipe reads and writes in
`engine/process/thread_io.rs`, the MCP server's Unix branch in `mcp/mod.rs`, the
crash log folder and early arming (`logging/crash.rs`), and the checkpoint index
folder (`engine/turn_checkpoint.rs`).

**No longer scanned:** test code only. 600 of the 2,205 Rust files are ignored.

**Unchanged:**

- `src-tauri/framework` stays in the scan, because it ships.
- The scan runs on Linux, so code for macOS or Windows only is still read
  without its macros expanded.
- Benchmarks, examples and the fuzz crate are still scanned.
- 17 test files with other names (for example `watcher/storm.rs`) are still read
  without their macros. None has ever raised an alert.

The option's behaviour was read from the CodeQL 2.27.7 source and its own tests.
It had not been run on this repository when this page was written.
