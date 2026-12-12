//! `wayloded` — Waylode's control plane without a window.
//!
//! # Why this exists
//!
//! Attribution catch-up — reading agent transcripts and the reflog and turning
//! them into durable, attributed ledger rows — only ran when the desktop app
//! opened a repository. An agent working for six hours with Waylode closed
//! produced a transcript nothing ingested, so the ledger's answer to "who
//! changed this, and when" had a six-hour hole in it that nothing on screen
//! said was there. The record is supposed to be the thing that does not depend
//! on someone having the UI open.
//!
//! So this is a small, bounded loop: for each repository named on the command
//! line, run the same `ingest::catch_up` the app runs, on an interval, and say
//! what it did on stdout as NDJSON.
//!
//! # What it deliberately is not
//!
//! It does not serve requests. `waylode-mcp` already does that, over stdio,
//! and a second request surface answering the same questions from the same
//! store would be a second thing to keep in step. This process only *writes*
//! what nothing else was writing.
//!
//! It does not take a lease, check out a task, or write a file. Those belong
//! to DevCouncil and Manvi, and a background process that took a writer lease
//! would contend with the agent actually doing the work.
//!
//! # Interruption is safe for the *ledger*; it was not safe for the children
//!
//! Every append is one SQLite transaction against a WAL database, so a process
//! killed mid-cycle leaves a consistent ledger. Catch-up is idempotent against
//! a watermark read back out of the ledger itself, so the next cycle re-reads
//! whatever the interrupted one did not finish and writes it exactly once. For
//! the record this daemon writes, a signal handler would buy a tidier log line
//! and nothing else.
//!
//! What it does buy is the `git` processes. A cycle walks the reflog of every
//! repository it was given, so at any moment this process is likely to have a
//! `git` child running; SIGTERM's default action ends us without ending them,
//! and an unattended daemon is exactly the process nobody is watching when
//! that happens. `procguard` handles the signal, takes those children's
//! process groups down with us, and only then exits.

use std::time::{Duration, Instant};
use waylode_lib::engine::git_cli::validate_repo;
use waylode_lib::{ingest, ledger};

/// The library's environment-override guard, compiled into this crate too.
///
/// `waylode_lib::test_support` is `#[cfg(test)]` and `pub(crate)`, so it does
/// not exist from here — but this binary overrides `GITPULSE_TRANSCRIPT_ROOT`
/// exactly as `ingest` does and leaked it exactly as `ingest` did. Including
/// the one implementation by path (as `tests/common/process_trust.rs` is
/// already shared between two integration tests) keeps the two from drifting.
#[cfg(test)]
#[path = "../test_support/env.rs"]
mod test_env;

/// Floor on `--interval`.
///
/// Each cycle walks the reflog and the transcript corpus for every repository,
/// which is real IO — the corpus this was measured against is 1.8 GB. A
/// caller asking for a one-second loop gets this instead, and is told, rather
/// than being given a process that pins a core.
const MIN_INTERVAL: Duration = Duration::from_secs(15);

/// Ceiling on `--interval`, so a typo cannot park the daemon for a year.
const MAX_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

const DEFAULT_INTERVAL: Duration = Duration::from_secs(300);

/// Repositories one invocation will watch.
///
/// Each costs a reflog walk and a transcript scan per cycle. The cap is here
/// so the cycle time stays something a caller can reason about; past it the
/// invocation is refused rather than silently watching a prefix.
const MAX_REPOS: usize = 32;

const USAGE: &str = "\
wayloded — Waylode attribution and remote relay daemon

USAGE:
    wayloded [OPTIONS] <REPO>...
    wayloded --relay [--once] [--config-dir <DIR>]
    wayloded github-sync <ACTION> [--profile <SQLITE_PATH>] [--input <JSON> | --input-file <PATH>]
    wayloded outbox <ACTION> [--profile <SQLITE_PATH>] [--input <JSON> | --input-file <PATH>] [--confirm]

Runs transcript and reflog catch-up for each repository on an interval, so the
ledger keeps recording who changed what while the desktop app is closed.
With --relay, runs the outbound-only paid remote-control sidecar using its own
single-owner lock (wayloded-relay.lock), reading workspace_registry and
repository_trust dynamically. On the free tier or when remote_control opt-in is
disabled, --relay refuses and exits with code 4 before opening any socket or
network connection.

With `github-sync` or `outbox`, invokes the opt-in headless GitHub issue sync
and durable outbox coordinator against the workbench profile without launching
the desktop UI. Actions:
    github-sync: link, get, list, poll, accept, dismiss
    outbox:      preview, enqueue, get, list, deliver (requires --confirm), cancel

ARGS:
    <REPO>...   Absolute paths to git repositories (at most 32; catch-up mode)

OPTIONS:
    --interval <SECS>   Seconds between cycles (default 300, min 15, max 86400)
    --once              Run one cycle (or relay preflight check) and exit
    --relay             Run in outbound-only remote control relay mode (paid opt-in)
    --config-dir <DIR>  Absolute config directory override for --relay mode
    --version           Print version and exit
    --help              Print this message

OUTPUT:
    One NDJSON object per repository per cycle on stdout:
      {\"repo\":\"…\",\"cycle\":1,\"recorded\":3,\"transcripts\":2,\"transcripts_listed\":2,\"transcripts_unlisted\":0,
       \"walk_complete\":true,\"skipped_lines\":0,
       \"rehosted_calls\":0,\"departed_overflow\":0,\"family_unresolved\":false,
       \"family_unresolved_cycles\":0,
       \"reflog_entries\":7,\"failed_records\":0,\"reflog_pending\":0,
       \"recording\":true,\"error\":\"\",\"elapsed_ms\":42}

    The reflog of every worktree in the family and of the default branch is
    replayed from where the last cycle stopped. `reflog_pending` counts entries
    known and not yet recorded (more than 200 since the last cycle, or behind a
    failed write); `failed_records` counts writes that failed. Either non-zero
    sets `truncated`, and the next cycle carries on from the same place.

    `transcripts_unlisted` counts transcript files the corpus walk saw and did
    not list (below its depth bound, or past its file cap): they were not read,
    so it sets `truncated`, and `error` says how many and why. `walk_complete`
    is false for such a walk, and null when none ran.

    `rehosted_calls` and `departed_overflow` count transcript calls that needed
    another worktree's transaction (past the per-pass worktree cap, or from
    removed worktrees past the per-pass bound).

    `family_unresolved` is true when the worktree family could not be listed.
    For a git checkout the transcript pass is then SKIPPED for the cycle (no row
    written, no cursor moved; `error` says why) and the next cycle catches up;
    a directory that is not a git checkout still gets its pass.
    `family_unresolved_cycles` counts consecutive skipped cycles in this daemon
    and returns to 0 once the family resolves: a number that only grows is a
    family that never will.

    `reanchored_from` appears only on the one cycle that took over the ledger of
    a repository that was moved or renamed: the earlier locations its rows named.
    The takeover is also a `ledger.reanchor` row in the ledger itself.

    `recording` is the ledger's own status. A cycle that recorded nothing
    because the ledger could not be opened is not the same as one that
    recorded nothing because nothing happened, and both appear here.

EXIT:
    0  every cycle completed (or --once completed)
    1  stdout could not receive a complete report, or the daemon lock could
       not be taken
    2  the arguments could not be understood
    3  another wayloded already runs for this profile
    4  --relay refused: free tier or remote_control opt-in is disabled
";

#[derive(Debug, PartialEq)]
struct Config {
    repos: Vec<String>,
    interval: Duration,
    once: bool,
}

#[derive(Debug, PartialEq)]
struct RelayCliConfig {
    once: bool,
    config_dir: Option<std::path::PathBuf>,
}

#[derive(Debug, PartialEq)]
enum SyncInput {
    Inline(String),
    File(std::path::PathBuf),
}

#[derive(Debug, PartialEq)]
struct SyncCliConfig {
    method: String,
    profile: Option<std::path::PathBuf>,
    input: SyncInput,
}

/// What parsing the command line produced.
#[derive(Debug, PartialEq)]
enum Parsed {
    Run(Config),
    Relay(RelayCliConfig),
    Sync(SyncCliConfig),
    Help,
    Version,
    /// Refused, with the reason. Never a silently-corrected value: an interval
    /// clamped without saying so is a daemon running at a cadence its operator
    /// did not choose and cannot see.
    Error(String),
}

fn parse_sync_subcommand(group: &str, rest: &[String]) -> Parsed {
    if rest.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Parsed::Help;
    }
    let Some(action) = rest.first().map(String::as_str) else {
        return Parsed::Error(format!("{group} requires an action"));
    };
    let (prefix, allowed): (&str, &[&str]) = match group {
        "github-sync" => (
            "github_sync",
            &["link", "get", "list", "poll", "accept", "dismiss"],
        ),
        "outbox" => (
            "outbox",
            &["preview", "enqueue", "get", "list", "deliver", "cancel"],
        ),
        _ => return Parsed::Error(format!("unknown subcommand {group:?}")),
    };
    if !allowed.contains(&action) {
        return Parsed::Error(format!(
            "unknown {group} action {action:?}; expected one of: {}",
            allowed.join(", ")
        ));
    }

    let mut profile: Option<std::path::PathBuf> = None;
    let mut input_inline: Option<String> = None;
    let mut input_file: Option<std::path::PathBuf> = None;
    let mut confirm = false;
    let mut i = 1;
    while i < rest.len() {
        match rest[i].as_str() {
            "--profile" => {
                let Some(raw) = rest.get(i + 1) else {
                    return Parsed::Error("--profile needs an absolute SQLite file path".into());
                };
                let path = std::path::PathBuf::from(raw);
                if !path.is_absolute() {
                    return Parsed::Error(format!("--profile {raw:?} must be an absolute path"));
                }
                profile = Some(path);
                i += 1;
            }
            "--input" => {
                let Some(raw) = rest.get(i + 1) else {
                    return Parsed::Error("--input needs a JSON object string".into());
                };
                input_inline = Some(raw.clone());
                i += 1;
            }
            "--input-file" => {
                let Some(raw) = rest.get(i + 1) else {
                    return Parsed::Error("--input-file needs a file path".into());
                };
                input_file = Some(std::path::PathBuf::from(raw));
                i += 1;
            }
            "--confirm" => {
                confirm = true;
            }
            other => {
                return Parsed::Error(format!("unknown option {other:?} for {group} {action}"));
            }
        }
        i += 1;
    }

    if input_inline.is_some() && input_file.is_some() {
        return Parsed::Error("pass either --input or --input-file, not both".into());
    }
    if group == "outbox" && action == "deliver" && !confirm {
        return Parsed::Error(
            "outbox deliver requires explicit --confirm before any outbound GitHub write".into(),
        );
    }

    let input = match (input_inline, input_file) {
        (Some(raw), None) => SyncInput::Inline(raw),
        (None, Some(path)) => SyncInput::File(path),
        (None, None) => SyncInput::Inline("{}".to_string()),
        (Some(_), Some(_)) => unreachable!(),
    };

    Parsed::Sync(SyncCliConfig {
        method: format!("{prefix}.{action}"),
        profile,
        input,
    })
}

fn parse(argv: &[String]) -> Parsed {
    if let Some(first) = argv.first().map(String::as_str) {
        if matches!(first, "github-sync" | "outbox") {
            return parse_sync_subcommand(first, &argv[1..]);
        }
    }
    let mut repos = Vec::new();
    let mut interval = DEFAULT_INTERVAL;
    let mut interval_set = false;
    let mut once = false;
    let mut relay = false;
    let mut config_dir: Option<std::path::PathBuf> = None;
    let mut i = 0;

    while i < argv.len() {
        match argv[i].as_str() {
            "--help" | "-h" => return Parsed::Help,
            "--version" | "-V" => return Parsed::Version,
            "--once" => once = true,
            "--relay" => relay = true,
            "--config-dir" => {
                let Some(raw) = argv.get(i + 1) else {
                    return Parsed::Error("--config-dir needs an absolute directory path".into());
                };
                let path = std::path::PathBuf::from(raw);
                if !path.is_absolute() {
                    return Parsed::Error(format!("--config-dir {raw:?} must be an absolute path"));
                }
                config_dir = Some(path);
                i += 1;
            }
            "--interval" => {
                let Some(raw) = argv.get(i + 1) else {
                    return Parsed::Error("--interval needs a number of seconds".into());
                };
                let Ok(secs) = raw.parse::<u64>() else {
                    return Parsed::Error(format!(
                        "--interval: {raw:?} is not a number of seconds"
                    ));
                };
                let requested = Duration::from_secs(secs);
                if requested < MIN_INTERVAL {
                    return Parsed::Error(format!(
                        "--interval {secs}s is below the {}s floor; each cycle walks every \
                         repository's reflog and transcript corpus",
                        MIN_INTERVAL.as_secs()
                    ));
                }
                if requested > MAX_INTERVAL {
                    return Parsed::Error(format!(
                        "--interval {secs}s is above the {}s ceiling",
                        MAX_INTERVAL.as_secs()
                    ));
                }
                interval = requested;
                interval_set = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Parsed::Error(format!("unknown option {other:?}"));
            }
            path => repos.push(path.to_string()),
        }
        i += 1;
    }

    if relay {
        if !repos.is_empty() {
            return Parsed::Error(
                "--relay reads workspace_registry and repository_trust dynamically; do not pass <REPO> arguments"
                    .into(),
            );
        }
        if interval_set {
            return Parsed::Error("--interval cannot be combined with --relay".into());
        }
        return Parsed::Relay(RelayCliConfig { once, config_dir });
    }

    if config_dir.is_some() {
        return Parsed::Error("--config-dir is only valid with --relay".into());
    }

    if repos.is_empty() {
        // Never a default set. Guessing which repositories to watch — from a
        // recent-repos file, say — would have this process quietly reading
        // transcripts for repositories its operator did not name.
        return Parsed::Error("name at least one repository to watch".into());
    }
    if repos.len() > MAX_REPOS {
        return Parsed::Error(format!(
            "{} repositories given; the limit is {MAX_REPOS}",
            repos.len()
        ));
    }
    if let Some(relative) = repos
        .iter()
        .find(|p| !std::path::Path::new(p).is_absolute())
    {
        return Parsed::Error(format!(
            "{relative:?} is not an absolute path; a daemon has no useful working directory"
        ));
    }

    Parsed::Run(Config {
        repos,
        interval,
        once,
    })
}

/// One repository's result for one cycle.
#[derive(Debug, serde::Serialize)]
struct CycleReport {
    repo: String,
    cycle: u64,
    recorded: i64,
    transcripts: i64,
    /// Transcript files the corpus walk listed, and the ones it saw and left
    /// unlisted (depth bound or file cap; unread, so `truncated` is set). A cycle
    /// that read fewer than it saw says so here.
    transcripts_listed: i64,
    transcripts_unlisted: i64,
    /// Whether the walk listed the whole corpus; null when none ran.
    walk_complete: Option<bool>,
    skipped_lines: i64,
    /// Calls hosted past the participant cap, calls from removed worktrees past
    /// the per-pass bound, and whether the worktree family could not be
    /// resolved: each says a row may sit differently than a clean pass would
    /// have put it, so none reads as a clean cycle.
    rehosted_calls: i64,
    departed_overflow: i64,
    family_unresolved: bool,
    family_unresolved_cycles: i64,
    /// Earlier locations of this repository a moved or renamed checkout's ledger
    /// named, taken over by this cycle. Present only on the one cycle that did it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reanchored_from: Vec<String>,
    reflog_entries: i64,
    /// Reflog entries whose ledger write failed, and reflog entries known but
    /// not yet recorded (a window overrun or a stop at a failed write). Either
    /// non-zero means `truncated`: the next cycle carries on from there.
    failed_records: i64,
    reflog_pending: i64,
    /// True when the catch-up deadline stopped the pass early: the counts are
    /// a floor, and what was not reached is the next cycle's. Carried as its
    /// own field so a partial pass is not only a substring of `error`.
    truncated: bool,
    /// Ledger events the retention policy deleted at the end of this cycle.
    pruned: i64,
    /// The ledger's own status. A cycle that recorded nothing because the
    /// ledger could not be opened must never read like one that recorded
    /// nothing because nothing happened.
    recording: bool,
    /// Empty when the cycle completed; otherwise what stopped it. Carries the
    /// ledger's error when the ledger is the thing that failed.
    error: String,
    elapsed_ms: u64,
}

/// Runs one repository's cycle so that a panic in it costs that repository's
/// cycle, not the daemon. Without this a fault in one of up to 32 repositories
/// exited the process with 101 and stopped catch-up for all of them, and a
/// restarted daemon met the same unmoved watermark and the same panic.
fn guarded_cycle(
    repo: &str,
    cycle: u64,
    run: impl FnOnce(&str, u64) -> CycleReport,
) -> CycleReport {
    let started = Instant::now();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(repo, cycle))) {
        Ok(report) => report,
        Err(payload) => {
            let what = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a non-text panic".to_string());
            log::error!(target: "wayloded", "catch-up for {repo} panicked: {what}");
            CycleReport {
                repo: repo.to_string(),
                cycle,
                recorded: 0,
                transcripts: 0,
                skipped_lines: 0,
                transcripts_listed: 0,
                transcripts_unlisted: 0,
                walk_complete: None,
                rehosted_calls: 0,
                departed_overflow: 0,
                family_unresolved: false,
                family_unresolved_cycles: 0,
                reanchored_from: Vec::new(),
                reflog_entries: 0,
                failed_records: 0,
                reflog_pending: 0,
                truncated: false,
                pruned: 0,
                // Unknown, so not claimed: the panic may have hit the ledger.
                recording: false,
                error: format!("catch-up panicked: {what}"),
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            }
        }
    }
}

fn run_cycle(repo: &str, cycle: u64) -> CycleReport {
    let started = Instant::now();

    // Validated before anything is opened. `ledger::status` *creates*
    // `.devcouncil/ledger.sqlite` as a side effect of answering, so calling it
    // on a path that is not a repository leaves a ledger in a directory that
    // will never have anything to record — and then reports `recording: true`
    // for it. The daemon takes paths straight from an operator's command line,
    // so unlike the app it cannot assume they were already checked.
    let address = validate_repo(repo).and_then(|canonical| {
        waylode_lib::ledger::bindings::repository_address(&canonical.to_string_lossy())
            .map_err(|error| error.to_string().into())
    });
    let address = match address {
        Ok(address) => address,
        Err(reason) => {
            return CycleReport {
                repo: repo.to_string(),
                cycle,
                recorded: 0,
                transcripts: 0,
                skipped_lines: 0,
                transcripts_listed: 0,
                transcripts_unlisted: 0,
                walk_complete: None,
                rehosted_calls: 0,
                departed_overflow: 0,
                family_unresolved: false,
                family_unresolved_cycles: 0,
                reanchored_from: Vec::new(),
                reflog_entries: 0,
                failed_records: 0,
                reflog_pending: 0,
                truncated: false,
                pruned: 0,
                recording: false,
                error: reason.into_message(),
                elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            };
        }
    };

    // After the catch-up, not before: catching up is what opens (and so can
    // create or fail to open) the ledger, so a status read first described the
    // state the cycle was about to change.
    let caught = ingest::catch_up_into(&address.anchor, &address.worktree);
    let status = ledger::status(&address.anchor);
    CycleReport {
        repo: repo.to_string(),
        cycle,
        recorded: caught.recorded,
        transcripts: caught.transcripts,
        transcripts_listed: caught.transcripts_listed,
        transcripts_unlisted: caught.transcripts_unlisted,
        walk_complete: caught.walk_complete,
        skipped_lines: caught.skipped_lines,
        rehosted_calls: caught.rehosted_calls,
        departed_overflow: caught.departed_overflow,
        family_unresolved: caught.family_unresolved,
        family_unresolved_cycles: caught.family_unresolved_cycles,
        reanchored_from: caught.reanchored_from,
        reflog_entries: caught.reflog_entries,
        failed_records: caught.failed_records,
        reflog_pending: caught.reflog_pending,
        truncated: caught.truncated,
        pruned: caught.pruned,
        recording: status.recording,
        error: if caught.error.is_empty() {
            status.error
        } else {
            caught.error
        },
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

fn main() {
    // Agent and scheduled work: shed before the app the user is looking at is
    // deferred, on every thread this process starts. First, so no thread has
    // already been given the app's default.
    waylode_lib::engine::process::run_process_as_background();
    // And from the per-user spawn budget every Waylode process shares, before
    // any spawn builds the gate.
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    // The daemon runs unattended for hours, which is precisely when nobody is
    // watching stderr. Without this it had no durable record and no panic
    // hook at all: a crash mid-catch-up left the ledger hole it exists to
    // fill, and nothing anywhere that said why.
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    // The daemon is the other process that prunes the log directory.
    waylode_lib::logging::start_log_pruner();
    // Unattended catch-up walks every repository it was given, so it is the
    // binary most likely to run out of descriptors and the least likely to
    // have anyone watching when it does.
    log::info!(target: "setup", "{}", waylode_lib::limits::raise_open_file_limit().describe());
    let signals = waylode_lib::procguard::install_signal_handlers();
    signals.log_setup();
    waylode_lib::procguard::containment().log_setup();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match parse(&argv) {
        Parsed::Help => {
            write_output(USAGE.as_bytes());
        }
        Parsed::Version => {
            write_output(format!("wayloded {}\n", env!("CARGO_PKG_VERSION")).as_bytes());
        }
        Parsed::Error(reason) => {
            log::error!(target: "wayloded", "{reason}; run wayloded --help for usage");
            waylode_lib::procguard::exit(2);
        }
        Parsed::Relay(relay_cfg) => {
            let config_dir = match relay_cfg
                .config_dir
                .or_else(waylode_lib::tool_config::default_config_dir)
            {
                Some(dir) => dir,
                None => {
                    log::error!(
                        target: "wayloded",
                        "application config directory unavailable; cannot start --relay"
                    );
                    waylode_lib::procguard::exit(1);
                }
            };
            let code = waylode_lib::remote::run_relay_mode(&config_dir, relay_cfg.once, None);
            waylode_lib::procguard::exit(code);
        }
        Parsed::Sync(sync_cfg) => {
            let input_json = match sync_cfg.input {
                SyncInput::Inline(raw) => raw,
                SyncInput::File(path) => match std::fs::read_to_string(&path) {
                    Ok(contents) => contents,
                    Err(err) => {
                        let line = serde_json::json!({
                            "ok": false,
                            "code": "invalid_input",
                            "message": format!("could not read {}: {err}", path.display()),
                        });
                        write_output(format!("{line}\n").as_bytes());
                        waylode_lib::procguard::exit(1);
                    }
                },
            };
            let state = waylode_lib::workbench::WorkbenchState::for_profile(sync_cfg.profile);
            match state.request_sync(&sync_cfg.method, &input_json) {
                Ok(value) => match serde_json::to_string(&value) {
                    Ok(line) => write_output(format!("{line}\n").as_bytes()),
                    Err(err) => {
                        log::error!(target: "wayloded", "could not serialize sync result: {err}");
                        waylode_lib::procguard::exit(1);
                    }
                },
                Err(err) => {
                    let line = serde_json::json!({
                        "ok": false,
                        "code": err.code,
                        "message": err.message,
                    });
                    write_output(format!("{line}\n").as_bytes());
                    waylode_lib::procguard::exit(1);
                }
            }
        }
        Parsed::Run(config) => {
            // One daemon per profile. Held for the process's life; the kernel
            // drops it when we end, however we end. Refused loudly: two
            // writers on one ledger duplicate transcript rows, and an old
            // daemon left over from before an upgrade writes with the old
            // build's cursors.
            let _daemon = match waylode_lib::daemon_lock::default_dir() {
                None => {
                    log::error!(target: "wayloded", "application config directory unavailable; cannot take the daemon lock");
                    waylode_lib::procguard::exit(1);
                }
                Some(dir) => {
                    match waylode_lib::daemon_lock::acquire(&dir, env!("CARGO_PKG_VERSION")) {
                        waylode_lib::daemon_lock::Acquire::Held(lock) => lock,
                        waylode_lib::daemon_lock::Acquire::Occupied(owner) => {
                            log::error!(
                                target: "wayloded",
                                "another wayloded already runs for this profile (pid {}, version {}); not starting a second",
                                owner.pid.map_or("unknown".into(), |pid| pid.to_string()),
                                owner.version.as_deref().unwrap_or("unknown"),
                            );
                            waylode_lib::procguard::exit(3);
                        }
                        waylode_lib::daemon_lock::Acquire::Unavailable(reason) => {
                            log::error!(target: "wayloded", "the daemon lock could not be taken, so nothing runs: {reason}");
                            waylode_lib::procguard::exit(1);
                        }
                    }
                }
            };
            let mut cycle = 0u64;
            loop {
                cycle += 1;
                for repo in &config.repos {
                    let report = guarded_cycle(repo, cycle, run_cycle);
                    match serde_json::to_string(&report) {
                        Ok(line) => write_output(format!("{line}\n").as_bytes()),
                        // Serialising our own struct cannot fail, but a panic
                        // here would take down a daemon over a log line.
                        Err(e) => {
                            log::error!(target: "wayloded", "could not report cycle: {e}");
                            waylode_lib::procguard::exit(1);
                        }
                    }
                }
                if config.once {
                    break;
                }
                std::thread::sleep(config.interval);
            }
        }
    }
    // Not a bare `return`: a cycle that finished while a caught signal was
    // still being swept would otherwise exit 0 out from under the sweep, and
    // tell the supervisor a terminated run was clean.
    waylode_lib::procguard::exit(0);
}

fn write_output(bytes: &[u8]) {
    static OUTPUT: std::sync::OnceLock<Result<waylode_lib::output::BoundedOutput, std::io::Error>> =
        std::sync::OnceLock::new();
    let result = OUTPUT.get_or_init(|| {
        waylode_lib::output::BoundedOutput::new(
            std::io::stdout(),
            "wayloded-stdout",
            4 * 1024 * 1024,
            Duration::from_secs(1),
        )
    });
    let error = match result {
        Ok(output) => output.write(bytes).err().map(|e| e.to_string()),
        Err(error) => Some(error.to_string()),
    };
    if let Some(error) = error {
        log::error!(target: "wayloded", "stdout failed: {error}; stopping without retry");
        waylode_lib::procguard::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_lib::procguard::LockedSpawn;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn a_panicking_repository_fails_its_own_cycle_and_the_rest_still_run() {
        let repos = ["/r/first", "/r/broken", "/r/last"];
        let reports: Vec<CycleReport> = repos
            .iter()
            .map(|repo| {
                guarded_cycle(repo, 3, |repo, cycle| {
                    if repo.ends_with("broken") {
                        panic!("index out of bounds in {repo}");
                    }
                    CycleReport {
                        repo: repo.to_string(),
                        cycle,
                        recorded: 1,
                        transcripts: 0,
                        skipped_lines: 0,
                        transcripts_listed: 0,
                        transcripts_unlisted: 0,
                        walk_complete: None,
                        rehosted_calls: 0,
                        departed_overflow: 0,
                        family_unresolved: false,
                        family_unresolved_cycles: 0,
                        reanchored_from: Vec::new(),
                        reflog_entries: 0,
                        failed_records: 0,
                        reflog_pending: 0,
                        truncated: false,
                        pruned: 0,
                        recording: true,
                        error: String::new(),
                        elapsed_ms: 0,
                    }
                })
            })
            .collect();
        assert_eq!(reports.len(), 3, "every repository is reported");
        assert!(reports[0].error.is_empty() && reports[2].error.is_empty());
        let broken = &reports[1];
        assert_eq!((broken.repo.as_str(), broken.cycle), ("/r/broken", 3));
        assert!(
            broken.error.contains("panicked") && broken.error.contains("index out of bounds"),
            "{}",
            broken.error
        );
        assert!(
            !broken.recording,
            "a panicked cycle claims nothing about the ledger"
        );
        assert_eq!(broken.recorded, 0);
    }

    /// An absolute repository path for the host platform.
    ///
    /// `/a` is absolute on Unix but merely *drive-relative* on Windows, where
    /// it resolves against whichever drive the process happens to be on --
    /// exactly the working-directory dependence `parse` exists to refuse. A
    /// fixture that needs a path `parse` will accept therefore has to name one
    /// per platform instead of sharing a Unix literal.
    #[cfg(windows)]
    fn abs(tail: &str) -> String {
        format!("C:\\{}", tail.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    fn abs(tail: &str) -> String {
        format!("/{tail}")
    }

    /// Restores the root even when `f` panics — see `test_env` for the class.
    fn with_transcript_root<T>(root: &std::path::Path, f: impl FnOnce() -> T) -> T {
        let serial = crate::test_env::env_serial();
        let _env = crate::test_env::bind_env(&serial).set("GITPULSE_TRANSCRIPT_ROOT", root);
        f()
    }

    #[test]
    fn parses_repositories_and_defaults() {
        let (a, b) = (abs("a"), abs("b"));
        let Parsed::Run(c) = parse(&args(&[&a, &b])) else {
            panic!("expected a run");
        };
        assert_eq!(c.repos, vec![a, b]);
        assert_eq!(c.interval, DEFAULT_INTERVAL);
        assert!(!c.once);
    }

    #[test]
    fn accepts_once_and_an_interval_in_any_order() {
        let a = abs("a");
        let Parsed::Run(c) = parse(&args(&["--once", &a, "--interval", "60"])) else {
            panic!("expected a run");
        };
        assert!(c.once);
        assert_eq!(c.interval, Duration::from_secs(60));
        assert_eq!(c.repos, vec![a]);
    }

    /// An interval quietly clamped is a daemon running at a cadence its
    /// operator did not choose and cannot see. Refusing is the honest answer.
    #[test]
    fn an_out_of_range_interval_is_refused_not_clamped() {
        let a = abs("a");
        let Parsed::Error(low) = parse(&args(&[&a, "--interval", "1"])) else {
            panic!("expected a refusal");
        };
        assert!(low.contains("floor"), "{low}");
        assert!(low.contains("15"), "{low}");

        let Parsed::Error(high) = parse(&args(&[&a, "--interval", "999999999"])) else {
            panic!("expected a refusal");
        };
        assert!(high.contains("ceiling"), "{high}");

        // And the floor itself is accepted, so the boundary is usable.
        assert!(matches!(
            parse(&args(&[&a, "--interval", "15"])),
            Parsed::Run(_)
        ));
    }

    #[test]
    fn a_missing_or_unparseable_interval_is_named() {
        assert!(matches!(
            parse(&args(&[&abs("a"), "--interval"])),
            Parsed::Error(_)
        ));
        let Parsed::Error(e) = parse(&args(&[&abs("a"), "--interval", "soon"])) else {
            panic!("expected a refusal");
        };
        assert!(e.contains("soon"), "{e}");
    }

    /// Guessing a repository set — from a recent-repos file, say — would have
    /// this process reading transcripts for repositories nobody named.
    #[test]
    fn no_repository_means_refusal_never_a_default_set() {
        let Parsed::Error(e) = parse(&args(&["--once"])) else {
            panic!("expected a refusal");
        };
        assert!(e.contains("at least one repository"), "{e}");
    }

    /// The fixtures above only mean what they say if `abs` really yields an
    /// absolute path on the host running them. A Unix literal silently stops
    /// being one on Windows, which is how four of these tests failed there
    /// while reading as ordinary parse bugs.
    #[test]
    fn the_absolute_fixture_is_absolute_on_this_host() {
        for tail in ["a", "b", "repo/0"] {
            let path = abs(tail);
            assert!(
                std::path::Path::new(&path).is_absolute(),
                "abs({tail:?}) produced {path:?}, which this platform does not \
                 consider absolute"
            );
        }
        assert_eq!(
            std::path::Path::new("/a").is_absolute(),
            cfg!(not(windows)),
            "a Unix path literal is absolute only off Windows; fixtures that \
             need `parse` to accept a path must go through abs()"
        );
    }

    #[test]
    fn a_relative_path_is_refused_because_a_daemon_has_no_cwd_worth_using() {
        let Parsed::Error(e) = parse(&args(&["./repo"])) else {
            panic!("expected a refusal");
        };
        assert!(e.contains("absolute"), "{e}");
    }

    #[test]
    fn too_many_repositories_is_refused_rather_than_truncated() {
        // Watching a silent prefix of what was asked for is the shape of every
        // bug this codebase keeps finding: a capped sample presented as
        // complete coverage.
        let many: Vec<String> = (0..MAX_REPOS + 1)
            .map(|i| abs(&format!("repo/{i}")))
            .collect();
        let Parsed::Error(e) = parse(&many) else {
            panic!("expected a refusal");
        };
        assert!(e.contains(&format!("{MAX_REPOS}")), "{e}");

        let at_limit: Vec<String> = (0..MAX_REPOS).map(|i| abs(&format!("repo/{i}"))).collect();
        assert!(matches!(parse(&at_limit), Parsed::Run(_)));
    }

    #[test]
    fn unknown_options_are_refused_rather_than_treated_as_paths() {
        // Without this, `wayloded --interva1 60 /repo` would watch a
        // repository called "--interva1" and one called "60".
        let Parsed::Error(e) = parse(&args(&["--interva1", "60", "/repo"])) else {
            panic!("expected a refusal");
        };
        assert!(e.contains("--interva1"), "{e}");
    }

    #[test]
    fn help_is_a_first_class_answer_and_documents_every_option() {
        assert_eq!(parse(&args(&["--help"])), Parsed::Help);
        assert_eq!(parse(&args(&[&abs("a"), "-h"])), Parsed::Help);
        for flag in ["--interval", "--once", "--help"] {
            assert!(USAGE.contains(flag), "usage does not document {flag}");
        }
        assert!(USAGE.contains(&format!("{}", MIN_INTERVAL.as_secs())));
        assert!(USAGE.contains(&format!("{MAX_REPOS}")));
    }

    /// A cycle over a directory that is not a repository must report why,
    /// never a clean zero — and must not leave a ledger behind in it.
    ///
    /// This failed when first written: `run_cycle` called `ledger::status`
    /// first, which creates `.devcouncil/ledger.sqlite` as a side effect of
    /// answering and then reported `recording: true` for a directory with no
    /// git in it at all.
    #[test]
    fn a_cycle_on_a_non_repository_reports_rather_than_reading_as_quiet() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = run_cycle(dir.path().to_str().expect("utf8"), 1);
        assert_eq!(report.recorded, 0);
        assert!(!report.recording, "there is no ledger here");
        assert!(
            report.error.contains("Not a Git repository"),
            "a cycle that could not run must say so, not report a quiet zero: {:?}",
            report.error
        );
        assert!(
            !dir.path().join(".devcouncil").exists(),
            "a rejected path must not be left with a ledger in it"
        );
    }

    /// A real repository, so the happy path is exercised rather than assumed.
    ///
    /// The transcript root is pointed at an empty directory: without that,
    /// catch-up walks the developer's real `~/.claude/projects`, which is a
    /// 1.8 GB scan and makes the result depend on what is on the machine.
    #[test]
    fn a_cycle_on_a_real_repository_records_and_reports_recording() {
        let corpus = tempfile::tempdir().expect("tempdir");
        let repo = tempfile::tempdir().expect("tempdir");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-b", "main"]);
        let view = waylode_lib::repository_trust::inspect(repo.path().to_str().unwrap()).unwrap();
        waylode_lib::repository_trust::grant(repo.path().to_str().unwrap(), &view.identity, false)
            .unwrap();
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["commit", "--allow-empty", "-m", "c0"]);

        let report = with_transcript_root(corpus.path(), || {
            run_cycle(repo.path().to_str().expect("utf8"), 1)
        });
        assert_eq!(report.error, "", "a clean repository has nothing to report");
        assert!(report.recording, "the ledger opened");
        assert!(
            report.reflog_entries >= 1,
            "the initial commit is in the reflog, got {}",
            report.reflog_entries
        );
        assert!(report.recorded >= 1, "and it reached the ledger");

        // Idempotent: the watermark is read back out of the ledger, so a second
        // cycle re-reads the same reflog and writes nothing.
        let again = with_transcript_root(corpus.path(), || {
            run_cycle(repo.path().to_str().expect("utf8"), 2)
        });
        assert_eq!(again.recorded, 0, "a second cycle must not duplicate rows");
        assert!(again.recording);
    }

    #[test]
    fn a_daemon_cycle_consolidates_pre_family_sibling_history_once() {
        let corpus = tempfile::tempdir().expect("transcript corpus");
        let repo = tempfile::tempdir().expect("repository");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=GitPulse",
                    "-c",
                    "user.email=gitpulse@test.local",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(repo.path())
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-b", "main"]);
        let view = waylode_lib::repository_trust::inspect(repo.path().to_str().unwrap()).unwrap();
        waylode_lib::repository_trust::grant(repo.path().to_str().unwrap(), &view.identity, false)
            .unwrap();
        git(&["commit", "--allow-empty", "-m", "seed"]);
        let parent = tempfile::tempdir().expect("worktree parent");
        let linked = parent.path().join("linked");
        git(&[
            "worktree",
            "add",
            "--detach",
            linked.to_str().expect("utf8 linked path"),
        ]);
        let linked = linked.canonicalize().expect("canonical linked worktree");
        let view = waylode_lib::repository_trust::inspect(linked.to_str().unwrap()).unwrap();
        waylode_lib::repository_trust::grant(linked.to_str().unwrap(), &view.identity, false)
            .unwrap();
        waylode_lib::ledger::append(waylode_lib::ledger::Draft {
            repo_path: linked.to_string_lossy().into_owned(),
            worktree_path: Some(linked.to_string_lossy().into_owned()),
            action: "git.commit".to_string(),
            actor_kind: Some(waylode_lib::ledger::ActorKind::Human),
            outcome: Some(waylode_lib::ledger::Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy sibling row");
        let legacy_ulid = waylode_lib::ledger::tail(&linked.to_string_lossy(), 0, 10)
            .expect("legacy ledger")
            .remove(0)
            .ulid;

        let main = repo.path().canonicalize().expect("canonical repository");
        let first = with_transcript_root(corpus.path(), || {
            run_cycle(main.to_str().expect("utf8 repository"), 1)
        });
        assert!(first.recording, "{first:?}");
        let second = with_transcript_root(corpus.path(), || {
            run_cycle(main.to_str().expect("utf8 repository"), 2)
        });
        assert!(second.recording, "{second:?}");
        let rows =
            waylode_lib::ledger::tail(&main.to_string_lossy(), 0, 1000).expect("family ledger");
        let imported: Vec<_> = rows
            .iter()
            .filter(|event| event.ulid == legacy_ulid)
            .collect();
        assert_eq!(
            imported.len(),
            1,
            "daemon retries must not duplicate import"
        );
        assert_eq!(
            imported[0].worktree_path.as_deref(),
            Some(waylode_lib::ledger::redact::text(&linked.to_string_lossy()).as_str())
        );
    }

    #[test]
    fn a_cycle_report_serialises_every_field_the_usage_promises() {
        let dir = tempfile::tempdir().expect("tempdir");
        let json =
            serde_json::to_string(&run_cycle(dir.path().to_str().unwrap(), 7)).expect("serialise");
        for field in [
            "repo",
            "cycle",
            "recorded",
            "transcripts",
            "transcripts_listed",
            "transcripts_unlisted",
            "walk_complete",
            "skipped_lines",
            "rehosted_calls",
            "departed_overflow",
            "family_unresolved",
            "family_unresolved_cycles",
            "reflog_entries",
            "failed_records",
            "reflog_pending",
            "recording",
            "error",
            "elapsed_ms",
        ] {
            assert!(json.contains(&format!("\"{field}\"")), "missing {field}");
            assert!(
                USAGE.contains(field),
                "the usage text does not document {field}"
            );
        }
    }

    #[test]
    fn parses_relay_mode_and_refuses_mixed_repo_or_interval_args() {
        let dir = abs("tmp/gp-cfg");
        let Parsed::Relay(cfg) = parse(&args(&["--relay", "--once", "--config-dir", &dir])) else {
            panic!("expected relay config");
        };
        assert!(cfg.once);
        assert_eq!(cfg.config_dir, Some(std::path::PathBuf::from(&dir)));

        assert!(matches!(
            parse(&args(&["--relay", &abs("repo")])),
            Parsed::Error(_)
        ));
        assert!(matches!(
            parse(&args(&["--relay", "--interval", "60"])),
            Parsed::Error(_)
        ));
        assert!(matches!(
            parse(&args(&["--relay", "--config-dir", "./relative"])),
            Parsed::Error(_)
        ));
        assert!(USAGE.contains("--relay"));
        assert!(USAGE.contains("4  --relay refused"));
    }

    #[test]
    fn relay_mode_refuses_free_tier_and_opt_out_with_exit_4_before_any_socket() {
        let free_dir = tempfile::tempdir().expect("free config dir");
        assert_eq!(
            waylode_lib::remote::run_relay_mode(free_dir.path(), true, None),
            4,
            "default free config must exit 4"
        );
        assert!(
            !free_dir
                .path()
                .join("wayloded/wayloded-relay.lock")
                .exists(),
            "exit 4 refusal must happen before acquiring lock or opening any socket"
        );

        let opt_out_dir = tempfile::tempdir().expect("opt-out config dir");
        let opt_out = waylode_lib::remote::config::RemoteControlConfig {
            tier: waylode_lib::remote::config::Tier::Pro,
            remote_control_enabled: false,
            ..Default::default()
        };
        std::fs::write(
            opt_out_dir
                .path()
                .join(waylode_lib::remote::config::REMOTE_CONFIG_FILE),
            serde_json::to_vec(&opt_out).unwrap(),
        )
        .unwrap();
        assert_eq!(
            waylode_lib::remote::run_relay_mode(opt_out_dir.path(), true, None),
            4,
            "pro tier with remote_control_enabled=false must exit 4"
        );
        assert!(
            !opt_out_dir
                .path()
                .join("wayloded/wayloded-relay.lock")
                .exists(),
            "opt-out refusal must happen before acquiring lock or opening any socket"
        );

        let pro_dir = tempfile::tempdir().expect("pro config dir");
        let pro = waylode_lib::remote::config::RemoteControlConfig {
            tier: waylode_lib::remote::config::Tier::Pro,
            remote_control_enabled: true,
            keychain_access_group: "com.gitpulse.test.unprovisioned-group".into(),
            ..Default::default()
        };
        std::fs::write(
            pro_dir
                .path()
                .join(waylode_lib::remote::config::REMOTE_CONFIG_FILE),
            serde_json::to_vec(&pro).unwrap(),
        )
        .unwrap();
        assert_eq!(
            waylode_lib::remote::run_relay_mode(pro_dir.path(), true, None),
            4,
            "pro tier without provisioned OS Keychain trust anchor must fail closed with exit 4 (never in-memory fallback)"
        );
        let state = waylode_lib::remote::tunnel::read_remote_approval_state(pro_dir.path())
            .expect("state written");
        assert!(state.is_released(), "expected released state: {state:?}");
        let state_json = serde_json::to_string(&state).unwrap();
        assert!(
            state_json.contains("trust_anchor_unavailable")
                || state_json.contains("keychain_locked"),
            "expected trust_anchor_unavailable or keychain_locked, got {state_json}"
        );
    }

    #[test]
    fn parses_github_sync_and_outbox_subcommands_with_confirm_guard() {
        let profile = abs("tmp/profile.sqlite");
        let Parsed::Sync(link) = parse(&args(&[
            "github-sync",
            "link",
            "--profile",
            &profile,
            "--input",
            "{\"id\":\"s1\"}",
        ])) else {
            panic!("expected github-sync link");
        };
        assert_eq!(link.method, "github_sync.link");
        assert_eq!(link.profile, Some(std::path::PathBuf::from(&profile)));
        assert_eq!(link.input, SyncInput::Inline("{\"id\":\"s1\"}".into()));

        // Host-only internal actions are refused at CLI parse time.
        assert!(matches!(
            parse(&args(&["github-sync", "observe"])),
            Parsed::Error(_)
        ));
        assert!(matches!(
            parse(&args(&["outbox", "claim"])),
            Parsed::Error(_)
        ));

        // outbox deliver requires explicit --confirm.
        let Parsed::Error(unconfirmed) = parse(&args(&[
            "outbox",
            "deliver",
            "--input",
            "{\"id\":\"ob-1\"}",
        ])) else {
            panic!("expected refusal without --confirm");
        };
        assert!(unconfirmed.contains("--confirm"), "{unconfirmed}");

        let Parsed::Sync(deliver) = parse(&args(&[
            "outbox",
            "deliver",
            "--confirm",
            "--profile",
            &profile,
            "--input",
            "{\"id\":\"ob-1\"}",
        ])) else {
            panic!("expected outbox deliver with --confirm");
        };
        assert_eq!(deliver.method, "outbox.deliver");
        assert!(USAGE.contains("github-sync"));
        assert!(USAGE.contains("outbox"));
    }
}
