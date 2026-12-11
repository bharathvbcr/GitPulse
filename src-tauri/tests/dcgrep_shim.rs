//! Vendored `dcgrep` CLI shim for Waylode's File Explorer search tests.
//!
//! When invoked as a test by `cargo test` or `cargo nextest`, answers nextest
//! listing requests and verifies that the vendored `dc_grep::cli::health_response`
//! serializes cleanly. When invoked with a `dcgrep` subcommand (`health`,
//! `search`, `files`, `index`, `rank`, `--version`), executes the exact vendored
//! `dc_grep::cli::main()` implementation so live and parity tests run
//! unconditionally without requiring an externally installed `dcgrep` binary.

use std::process::ExitCode;

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

#[path = "common/nextest_list.rs"]
mod nextest_list;

fn main() -> ExitCode {
    let first = std::env::args().nth(1);
    if matches!(
        first.as_deref(),
        Some(
            "health"
                | "search"
                | "files"
                | "index"
                | "rank"
                | "--version"
                | "-V"
                | "-v"
                | "version"
        )
    ) {
        return dc_grep::cli::main();
    }

    if nextest_list::answer_list("dcgrep_shim", true) {
        return ExitCode::SUCCESS;
    }

    let health = dc_grep::cli::health_response();
    assert!(health.ok);
    assert_eq!(health.searcher, dc_grep::IDENTITY);
    assert_eq!(health.schema_version, dc_grep::SCHEMA_VERSION);
    ExitCode::SUCCESS
}
