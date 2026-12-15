//! The one harness every bench in this directory shares.
//!
//! Declared with `mod common;` by each bench, which is also what makes the
//! bench hermetic: the module below includes `src/test_support/env.rs`, whose
//! pre-`main` constructor points `HOME`, the XDG roots, the git config and the
//! trust store at a per-process temp directory. A bench that read the
//! developer's `~/.gitconfig`, `~/.claude` sessions or real trust store would
//! produce numbers nobody else can reproduce, and its read paths that write
//! (the ledger, the board) would touch the real store hundreds of times.
//!
//! The core harness (`Opts`, `Sample`, `Case`, `Row`, `Report`, `interleave`,
//! `measure`, `percentile`, host-load snapshots, and schema-1 JSON output) lives
//! in [`waylode_lib::bench_harness`] so both the `[[bench]]` targets and the
//! unified `waylode-bench` orchestrator share a single implementation.

#![allow(dead_code, unused_imports)]

/// The hermetic home, git config and trust store (pre-`main` constructor).
#[path = "../../src/test_support/env.rs"]
pub mod env;

pub mod fixture;

pub use waylode_lib::bench_harness::*;

/// A session registry for benchmarks. On Unix every bench gets its own
/// short-path host directory so `sun_path` stays under the OS limit and the
/// binary is resolved via `GITPULSE_PTYD` / `bundled_binary`.
pub fn terminals() -> waylode_lib::terminal::TerminalSessions {
    #[cfg(unix)]
    {
        use std::time::Duration;
        static HOST_ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        static NEXT_HOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = HOST_ROOT.get_or_init(|| {
            let base = std::env::temp_dir().canonicalize().expect("temp dir");
            tempfile::Builder::new()
                .prefix("bh")
                .tempdir_in(base)
                .expect("bench host root")
        });
        let id = NEXT_HOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = root.path().join(format!("h{id}"));
        std::fs::create_dir_all(&dir).expect("bench host dir");
        waylode_lib::terminal::TerminalSessions::with_host(
            waylode_lib::terminal::host::client::HostConfig {
                binary: None,
                idle_exit: Some(Duration::from_secs(3)),
                log_dir: Some(dir.join("logs")),
                dir,
            },
        )
    }
    #[cfg(not(unix))]
    {
        waylode_lib::terminal::TerminalSessions::default()
    }
}
