//! The program a heavy build goes through: it acquires a build slot over
//! local IPC (`sysload::lease_broker`), keeps the connection open while the
//! child build runs (forwarding termination signals and exit codes faithfully),
//! and releases the slot immediately when the child exits or crashes.
//!
//! It runs as `waylode-hook lease -- <program> <args>`, or via the symlinks
//! (Unix) / `.cmd` shims (Windows) in `<config>/lease-bin` on PATH.
//! `waylode-hook`'s `main` hands control here before starting the hook
//! deadline or installing hook signal handlers.
//!
//! # What it never does
//!
//! * It never hangs when Waylode is closed. If the local IPC broker is
//!   unreachable or times out during handshake (<200 ms), it logs a clear
//!   stderr notice, records a miss marker for Health, and executes the real
//!   build tool immediately.
//! * It never leases a nested call (`WAYLODE_LEASE_HELD`, `GITPULSE_LEASE_HELD`,
//!   or the slot-gate shim's `CARGO_SLOT_HELD`), a build the heavy-lane holder
//!   already booked (`MAC_HEAVY_LABEL`), or a verb that builds nothing or never
//!   exits (`cargo run`, `cargo clean`, `go env`, `npm run dev`, etc.).
//! * It never waits forever. After `wait_max_s` a build takes the single
//!   overflow slot (capped to one job), unless the governor or Manvi steward
//!   refuses new work; then it keeps waiting and gives up (exit 75, nothing
//!   built) at `wait_hard_s`.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::advisory_once::{marker_dir, private_dir, prune};
use super::heavy_commands::leased;
use crate::procguard::LockedSpawn;
use crate::sysload::lease::{self, session_of, LeaseCapacity, LeaseRecord};
use crate::sysload::lease_broker::{
    self, AcquirePolicy, BrokerAcquireOutcome, BrokerGrant, DEFAULT_HANDSHAKE_TIMEOUT,
};
use crate::sysload::Clock;
use crate::tool_config::LeaseMode;

/// The subcommand: `waylode-hook lease -- cargo build`.
pub const SUBCOMMAND: &str = "lease";

pub use super::lease_env::{BIN_ENV, HELD_ENV, LEGACY_BIN_ENV, LEGACY_HELD_ENV, SHIM_HELD_ENV};

/// Test seams: the polling and announcing intervals, in milliseconds (clamped
/// to a sane range). Real runs set neither. The directory and the program are
/// found from `HOME` and `PATH`, which a test controls too, so they have no
/// seam of their own.
pub const POLL_ENV: &str = "WAYLODE_LEASE_POLL_MS";
pub const LEGACY_POLL_ENV: &str = "GITPULSE_LEASE_POLL_MS";
pub const ANNOUNCE_ENV: &str = "WAYLODE_LEASE_ANNOUNCE_MS";
pub const LEGACY_ANNOUNCE_ENV: &str = "GITPULSE_LEASE_ANNOUNCE_MS";

/// Programs the wrapper is installed in front of.
pub const PROGRAMS: [&str; 10] = [
    "cargo",
    "go",
    "bun",
    "npm",
    "pnpm",
    "vitest",
    "tsc",
    "pytest",
    "cmake",
    "xcodebuild",
];

fn first_subcommand<'a>(words: &'a [String], value_flags: &[&str]) -> Option<&'a str> {
    let mut skip_next = false;
    for w in words {
        if skip_next {
            skip_next = false;
            continue;
        }
        if value_flags.iter().any(|f| w == f) {
            skip_next = true;
            continue;
        }
        if w.starts_with('-') || w.starts_with('+') {
            continue;
        }
        return Some(w.as_str());
    }
    None
}

fn has_any_flag(words: &[String], flags: &[&str]) -> bool {
    words.iter().any(|w| flags.iter().any(|f| w == f))
}

fn is_dev_or_watch_script(script: Option<&str>) -> bool {
    matches!(
        script,
        Some("dev" | "start" | "serve" | "watch" | "preview" | "storybook")
    )
}

/// Normalizes an executable path or filename (e.g. `/usr/local/bin/pytest` or
/// `C:\...\cmake.exe`) to its lowercase base tool name (`pytest`, `cmake`).
fn normalize_program_name(program: &str) -> String {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let lower = base.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    lower
}

/// Whether `program` invoked with `words` is a heavy build/test/check command
/// that should take a build lease.
pub fn is_leased_command(program: &str, words: &[String]) -> bool {
    let norm = normalize_program_name(program);
    let program = norm.as_str();
    if matches!(program, "cargo" | "go") {
        return leased(program, words);
    }
    if has_any_flag(words, &["--help", "-h"]) {
        return false;
    }
    match program {
        "bun" => {
            if has_any_flag(words, &["--version", "-v", "--watch", "-w"]) {
                return false;
            }
            let sub = first_subcommand(words, &["--cwd", "-c", "--config", "--env-file"]);
            match sub {
                Some("test" | "build") => true,
                Some("run") => {
                    let after_run: Vec<String> = words
                        .iter()
                        .skip_while(|w| w.as_str() != "run")
                        .skip(1)
                        .cloned()
                        .collect();
                    let script = first_subcommand(&after_run, &[]);
                    script.is_some() && !is_dev_or_watch_script(script)
                }
                _ => false,
            }
        }
        "npm" | "pnpm" => {
            if has_any_flag(words, &["--version", "-v", "--watch", "-w"]) {
                return false;
            }
            let sub = first_subcommand(
                words,
                &[
                    "--prefix",
                    "-C",
                    "--dir",
                    "--filter",
                    "-F",
                    "--workspace",
                    "-w",
                ],
            );
            match sub {
                Some("test" | "t" | "tst" | "exec" | "build" | "typecheck" | "check" | "lint") => {
                    true
                }
                Some("run" | "run-script") => {
                    let after_run: Vec<String> = words
                        .iter()
                        .skip_while(|w| !matches!(w.as_str(), "run" | "run-script"))
                        .skip(1)
                        .cloned()
                        .collect();
                    let script = first_subcommand(&after_run, &["--workspace", "-w"]);
                    script.is_some() && !is_dev_or_watch_script(script)
                }
                _ => false,
            }
        }
        "vitest" => {
            if has_any_flag(words, &["--version", "-v", "--watch", "-w", "--ui"]) {
                return false;
            }
            first_subcommand(words, &["--config", "-c", "--root", "-r", "--dir"]) != Some("watch")
        }
        "tsc" => !has_any_flag(
            words,
            &[
                "--version",
                "-v",
                "--watch",
                "-w",
                "--init",
                "--showConfig",
                "--listFilesOnly",
            ],
        ),
        "pytest" => !has_any_flag(
            words,
            &[
                "--version",
                "-V",
                "--collect-only",
                "--co",
                "--fixtures",
                "--markers",
            ],
        ),
        "cmake" => {
            if words.is_empty()
                || has_any_flag(
                    words,
                    &["--version", "-E", "--find-package", "--system-information"],
                )
            {
                return false;
            }
            has_any_flag(words, &["--build", "--workflow", "--preset", "-B", "-S"])
        }
        "xcodebuild" => {
            !(words.is_empty()
                || has_any_flag(
                    words,
                    &[
                        "-help",
                        "-usage",
                        "-version",
                        "-showsdks",
                        "-showdestinations",
                        "-list",
                        "-checkFirstLaunchStatus",
                        "-license",
                    ],
                ))
        }
        _ => false,
    }
}

/// The exit status of a build that waited the whole of `wait_hard_s`.
pub const EXIT_GAVE_UP: i32 = 75;

pub(crate) fn steward_refusal_note(
    record: &crate::harness::steward::ActiveThrottleRecord,
) -> String {
    format!(
        "Manvi system steward critical slowdown is active ({} load: {})",
        record.tier, record.reason
    )
}

/// Whether an agent session launched by Waylode should have `lease-bin`
/// prepended to its `PATH`. True when build leases are `On`, and also when
/// `LeaseMode::Off` while Manvi steward critical slowdown is enabled so
/// non-hook agents (such as Codex) pass straight through while calm (`0` slots
/// overhead) and still obey `steward/active.json` if critical pressure hits.
#[must_use]
pub fn should_inject_lease_bin(mode: LeaseMode, steward_any_slow: bool) -> bool {
    mode == LeaseMode::On || steward_any_slow
}

/// Decides whether `run` enters the build-lease queue rather than passing
/// straight through. Even when `LeaseMode::Off`, an active Manvi steward
/// critical slowdown lease gates heavy builds for non-hook agents (such as
/// Codex or direct CLI subshells).
#[must_use]
pub fn should_enter_wrapper(
    nested: bool,
    booked: bool,
    is_leased_cmd: bool,
    mode: LeaseMode,
    steward_active: bool,
) -> bool {
    !nested && !booked && is_leased_cmd && (mode == LeaseMode::On || steward_active)
}

/// The nth, spelled as a person says it.
fn ordinal(n: usize) -> String {
    let suffix = match (n % 100, n % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn age(ns: u64) -> String {
    let s = ns / 1_000_000_000;
    match s {
        0..=89 => format!("{s}s"),
        90..=5_399 => format!("{}m", s / 60),
        _ => format!("{}h", s / 3_600),
    }
}

/// The line said while a build waits: where it is in the queue, who holds the
/// slots, and why the count is what it is.
pub fn waiting_line(
    rank: usize,
    queued: usize,
    holders: &[lease::LeaseHolder],
    overflow: Option<&lease::LeaseHolder>,
    capacity: &LeaseCapacity,
    now_ns: u64,
) -> String {
    let who = holders
        .iter()
        .take(4)
        .map(|h| match &h.record {
            Some(r) => format!(
                "{} in {} (pid {}, {})",
                r.label,
                r.cwd.rsplit('/').next().unwrap_or(&r.cwd),
                h.pid,
                age(now_ns.saturating_sub(r.granted_mono_ns.unwrap_or(r.enqueued_mono_ns)))
            ),
            None => format!("pid {}, unknown", h.pid),
        })
        .collect::<Vec<_>>()
        .join("; ");
    let beyond = if holders.len() > capacity.slots as usize {
        let overflow = holders
            .iter()
            .any(|h| h.record.as_ref().is_some_and(|r| r.overflow));
        let mut why = vec![format!(
            "capacity is {} now; builds granted before it was lowered keep running",
            capacity.slots
        )];
        if overflow {
            why.push("an overflow build is running without a slot".to_string());
        }
        format!(" [more held than the capacity: {}]", why.join("; "))
    } else {
        String::new()
    };
    let beyond = match overflow {
        Some(running) => format!(
            "{beyond} [an overflow build (pid {}) is running beyond the capacity on the single overflow slot]",
            running.pid
        ),
        None => beyond,
    };
    let held = format!(
        "{} of {} slots held{beyond}{}",
        holders.len(),
        capacity.slots,
        if who.is_empty() {
            String::new()
        } else {
            format!(": {who}")
        }
    );
    let note = capacity
        .note
        .as_deref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    format!(
        "gitpulse: waiting for a build slot, {} of {queued} in line; {held}{note}.",
        ordinal(rank + 1)
    )
}

/// `CARGO_BUILD_JOBS`: the CPUs divided by the slots, at least 2,
/// so N leased builds do not each assume the whole machine.
pub fn jobs_for(cpus: usize, slots: u32) -> usize {
    (cpus / slots.max(1) as usize).max(2)
}

/// The slot count the jobs are divided by: the capacity in force when the
/// build was granted (an overflow start included), not the configured count,
/// which a load verdict may have halved. `configured` stands only when no
/// capacity was read.
pub fn slots_in_force(capacity: Option<&LeaseCapacity>, configured: u32) -> u32 {
    match capacity {
        Some(cap) => cap.slots.max(1),
        None => configured,
    }
}

/// What an overflow build runs with: one job for every build tool the shim
/// caps (cargo, go and cmake), `set` over whatever the caller exported (a
/// preset value is overridden, not respected), and a sentence naming each
/// preset value that was overridden, for stderr.
pub fn overflow_env(
    base: &[(OsString, OsString)],
) -> (Vec<(&'static str, String)>, Option<String>) {
    let names = [
        "CARGO_BUILD_JOBS",
        "GOMAXPROCS",
        "CMAKE_BUILD_PARALLEL_LEVEL",
    ];
    let overridden: Vec<String> = names
        .iter()
        .filter_map(|name| {
            let (_, value) = base.iter().find(|(k, _)| k == OsStr::new(name))?;
            (value != OsStr::new("1")).then(|| format!("{name}={}", value.to_string_lossy()))
        })
        .collect();
    let note = (!overridden.is_empty()).then(|| {
        format!(
            "overriding {} because an overflow build runs with one job",
            overridden.join(" and ")
        )
    });
    (names.iter().map(|n| (*n, "1".to_string())).collect(), note)
}

/// `args` without a `-j N`, `-jN`, `--jobs N` or `--jobs=N` of cargo's own (an
/// explicit job count beats `CARGO_BUILD_JOBS`), and each one dropped, as it was
/// spelled. Words after `--` belong to the program cargo runs and are kept.
pub fn strip_jobs_flags(args: &[OsString]) -> (Vec<OsString>, Vec<String>) {
    let mut kept = Vec::with_capacity(args.len());
    let mut dropped = Vec::new();
    let mut at = 0;
    let mut past_separator = false;
    while at < args.len() {
        let word = args[at].to_string_lossy().into_owned();
        if past_separator || word == "--" {
            past_separator = true;
            kept.push(args[at].clone());
            at += 1;
        } else if word == "-j" || word == "--jobs" {
            // The value is the next word, unless that is another flag.
            match args.get(at + 1).map(|v| v.to_string_lossy().into_owned()) {
                Some(value) if !value.starts_with('-') => {
                    dropped.push(format!("{word} {value}"));
                    at += 2;
                }
                _ => {
                    dropped.push(word);
                    at += 1;
                }
            }
        } else if word.starts_with("--jobs=")
            || (word.len() > 2
                && word.starts_with("-j")
                && word[2..].bytes().all(|b| b.is_ascii_digit()))
        {
            dropped.push(word);
            at += 1;
        } else {
            kept.push(args[at].clone());
            at += 1;
        }
    }
    (kept, dropped)
}

/// `CARGO_TARGET_DIR` when it is an absolute path inside a repository's
/// `.gitpulse/scratch/` (at least one component below it, no `..`): the
/// directories whose owner the build records.
pub fn scratch_target(value: &OsStr) -> Option<PathBuf> {
    use std::path::Component;
    let path = Path::new(value);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let names: Vec<&OsStr> = path.components().map(Component::as_os_str).collect();
    names
        .windows(3)
        .any(|w| w[0] == OsStr::new(".gitpulse") && w[1] == OsStr::new("scratch"))
        .then(|| path.to_path_buf())
}

/// Records who is building in `target` (see
/// [`crate::storage::hygiene::agent::OwnerMarker`]): written when there is no
/// marker or it names another worktree.
/// Best effort: a failure is said and the build goes on. It changes nothing
/// the storage cleaner removes.
fn record_scratch_owner(target: &Path, cwd: &str, session_id: &str) {
    use crate::storage::hygiene::agent::{read_owner_marker, write_owner_marker, OwnerMarker};
    // Cheap path: the marker names exactly the directory this build runs in. A
    // prefix would not do: linked worktrees live inside the main checkout.
    if read_owner_marker(target).is_some_and(|held| Path::new(cwd) == Path::new(&held.worktree)) {
        return;
    }
    // Through the gated git seam (descriptor gate, timeout, output cap). A
    // failed or empty answer is "unknown", never an error: the marker is advice.
    let git = |args: &[&str]| -> Option<String> {
        let text = crate::engine::git_cli::git_text(Path::new(cwd), args).ok()?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let marker = OwnerMarker {
        worktree: git(&["rev-parse", "--show-toplevel"]).unwrap_or_else(|| cwd.to_string()),
        branch: git(&["branch", "--show-current"]),
        session_id: (!session_id.is_empty()).then(|| session_id.to_string()),
        pid: std::process::id(),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    if let Err(e) = write_owner_marker(target, &marker) {
        say_stderr(&format!(
            "gitpulse: could not record who owns the scratch build directory {} ({e}); the build goes on",
            target.display()
        ));
    }
}

/// The environment the build starts with: `base` with `set` overriding and
/// `defaults` filling what is absent.
pub fn exec_env(
    base: Vec<(OsString, OsString)>,
    set: &[(&str, String)],
    defaults: &[(&str, String)],
) -> Vec<(OsString, OsString)> {
    let mut env = base;
    for (name, value) in set {
        env.retain(|(k, _)| k != OsStr::new(name));
        env.push((OsString::from(name), OsString::from(value)));
    }
    for (name, value) in defaults {
        if !env.iter().any(|(k, _)| k == OsStr::new(name)) {
            env.push((OsString::from(name), OsString::from(value)));
        }
    }
    env
}

/// The first executable called `name` on `path`, skipping `skip` (the
/// wrapper's own folders) and anything that is this wrapper: a program found
/// there would run the wrapper again, forever.
pub fn resolve_program(
    name: &str,
    path: &OsStr,
    skip: &[PathBuf],
    own_exe: &Path,
) -> Option<PathBuf> {
    let own = std::fs::canonicalize(own_exe).ok();
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() || skip.iter().any(|s| s == &dir) {
            continue;
        }
        #[cfg(unix)]
        let candidates = [dir.join(name)];
        #[cfg(windows)]
        let candidates = [
            dir.join(format!("{name}.exe")),
            dir.join(format!("{name}.cmd")),
            dir.join(format!("{name}.bat")),
            dir.join(format!("{name}.com")),
            dir.join(name),
        ];
        #[cfg(not(any(unix, windows)))]
        let candidates = [dir.join(name)];

        for candidate in candidates {
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            let canonical = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
            let is_wrapper = Some(&canonical) == own.as_ref()
                || canonical.file_name().is_some_and(|f| {
                    let s = f.to_string_lossy().to_ascii_lowercase();
                    s.starts_with("waylode-hook") || s.starts_with("gitpulse-hook")
                });
            if is_wrapper {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
static RECEIVED_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn record_received_signal(sig: libc::c_int) {
    RECEIVED_SIGNAL.store(sig, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(unix)]
fn install_child_signal_forwarding() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: zeroed `sigaction` with an async-signal-safe atomic store handler.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = record_received_signal as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

/// Spawns `program` as a child, keeps `grant` (if any) open until it exits,
/// forwards termination signals on Unix via `procguard::signal`, and returns
/// the child's exit code.
fn run_child(
    program: &Path,
    argv0: &str,
    args: &[OsString],
    env: Vec<(OsString, OsString)>,
    grant: Option<BrokerGrant>,
) -> i32 {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.arg0(argv0);
        // Restore default SIGPIPE in the child: Rust's runtime ignores SIGPIPE
        // at startup, and an ignored signal survives exec.
        // SAFETY: `libc::signal(SIGPIPE, SIG_DFL)` is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = argv0;

    #[cfg(unix)]
    install_child_signal_forwarding();

    let mut child = match cmd.spawn_locked() {
        Ok(child) => child,
        Err(error) => {
            drop(grant);
            return finish(error, program);
        }
    };

    #[cfg(unix)]
    let (child_pid, child_started_us) = (
        i32::try_from(child.id()).unwrap_or(0),
        crate::sysload::process_start_us(child.id()).unwrap_or(0),
    );

    let status = loop {
        #[cfg(unix)]
        {
            let sig = RECEIVED_SIGNAL.swap(0, std::sync::atomic::Ordering::Relaxed);
            if sig > 0 && child_pid > 1 {
                let _ = crate::procguard::signal::signal_process(
                    child_pid,
                    child_started_us,
                    &|p| {
                        u32::try_from(p)
                            .ok()
                            .and_then(crate::sysload::process_start_us)
                    },
                    sig,
                    "waylode-hook lease wrapper signal forward",
                );
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => break Err(error),
        }
    };

    // Explicitly drop the IPC grant right after the child exits so the
    // coordinator frees the slot immediately before this process tears down.
    drop(grant);

    match status {
        Ok(status) => {
            if let Some(code) = status.code() {
                code
            } else {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    status.signal().map_or(1, |sig| 128 + sig)
                }
                #[cfg(not(unix))]
                {
                    1
                }
            }
        }
        Err(error) => finish(error, program),
    }
}

/// Replaces this process with `program` on Unix (used only on passthrough /
/// fail-open paths where no IPC slot is held). On non-Unix, spawns and waits.
fn exec_passthrough(
    program: &Path,
    argv0: &str,
    args: &[OsString],
    env: Vec<(OsString, OsString)>,
) -> i32 {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let cstr = |bytes: &[u8]| CString::new(bytes.to_vec());
        let Ok(path) = cstr(program.as_os_str().as_bytes()) else {
            return finish(
                std::io::Error::from(std::io::ErrorKind::InvalidInput),
                program,
            );
        };
        let mut argv: Vec<CString> = Vec::with_capacity(args.len() + 1);
        for word in std::iter::once(OsStr::new(argv0)).chain(args.iter().map(OsString::as_os_str)) {
            match cstr(word.as_bytes()) {
                Ok(word) => argv.push(word),
                Err(_) => {
                    return finish(
                        std::io::Error::from(std::io::ErrorKind::InvalidInput),
                        program,
                    )
                }
            }
        }
        let mut envp: Vec<CString> = Vec::with_capacity(env.len());
        for (name, value) in env {
            let mut pair = name.into_vec();
            pair.push(b'=');
            pair.extend(value.into_vec());
            if let Ok(pair) = CString::new(pair) {
                envp.push(pair);
            }
        }
        let argv_ptrs: Vec<*const libc::c_char> = argv
            .iter()
            .map(|c| c.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        let env_ptrs: Vec<*const libc::c_char> = envp
            .iter()
            .map(|c| c.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        // SAFETY: `path`, `argv`, and `envp` are NUL-terminated and outlive
        // `execve`. Restore default SIGPIPE before exec.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::execve(path.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
        }
        finish(std::io::Error::last_os_error(), program)
    }
    #[cfg(not(unix))]
    {
        run_child(program, argv0, args, env, None)
    }
}

/// `(program, args)` when this process was started as a lease wrapper:
/// as `<tool>` (a symlink/shim in `lease-bin`), or as
/// `waylode-hook lease [--] <program> <args>`.
pub fn invocation(argv: &[OsString]) -> Option<(String, Vec<OsString>)> {
    let raw_name = Path::new(argv.first()?)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    let name = normalize_program_name(&raw_name);
    if PROGRAMS.contains(&name.as_str()) {
        return Some((name, argv[1..].to_vec()));
    }
    if argv.get(1).map(OsString::as_os_str) != Some(OsStr::new(SUBCOMMAND)) {
        return None;
    }
    let rest = &argv[2..];
    let rest = match rest.first() {
        Some(first) if first == "--" => &rest[1..],
        _ => rest,
    };
    let raw_program = rest.first()?.to_string_lossy().into_owned();
    let program = normalize_program_name(&raw_program);
    if program.is_empty() {
        return None;
    }
    Some((program, rest[1..].to_vec()))
}

fn say_stderr(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn env_ms(primary: &str, legacy: &str, default: Duration, min: u64, max: u64) -> Duration {
    crate::env_compat::var_compat(primary, legacy)
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(default, |ms| Duration::from_millis(ms.clamp(min, max)))
}

/// The record a waiter and its slot carry, from this process and its
/// environment.
fn template(label: String) -> LeaseRecord {
    let me = i32::try_from(std::process::id()).unwrap_or(0);
    #[cfg(unix)]
    let (start_us, parent) = {
        let facts = crate::sysload::procscan::probe_one(me);
        let start_us = facts.as_ref().map_or(0, |f| f.start_us);
        let parent = facts
            .as_ref()
            .map(|f| f.ppid)
            .and_then(|ppid| crate::sysload::procscan::probe_one(ppid).map(|p| (p.pid, p.start_us)))
            .unwrap_or((0, 0));
        (start_us, parent)
    };
    #[cfg(not(unix))]
    let (start_us, parent) = (0u64, (0i32, 0u64));
    let terminal = crate::env_compat::var_compat(
        crate::terminal::TERMINAL_SESSION_ENV,
        crate::terminal::LEGACY_TERMINAL_SESSION_ENV,
    );
    let run = crate::env_compat::var_compat(
        crate::sysload::RUN_ID_ENV,
        crate::sysload::LEGACY_RUN_ID_ENV,
    );
    #[cfg(unix)]
    let ancestor = (terminal.is_none() && run.is_none())
        .then(|| agent_ancestor(me))
        .flatten();
    #[cfg(not(unix))]
    let ancestor = None;
    let (session_key, priority) = session_of(terminal.as_deref(), run.as_deref(), ancestor, parent);
    LeaseRecord {
        pid: me,
        start_us,
        session_key,
        priority,
        terminal_session: terminal,
        run_id: run,
        cwd: std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        label,
        enqueued_mono_ns: Clock::now().mono_ns,
        granted_mono_ns: None,
        tier_at_grant: None,
        verdict_unavailable_reason: None,
        overflow: false,
    }
    .bounded()
}

/// The nearest agent session above `pid`, looked up among the sessions the scan sees.
#[cfg(unix)]
fn agent_ancestor(pid: i32) -> Option<(i32, u64)> {
    let sessions: Vec<(i32, u64)> = crate::sysload::observe_sessions()
        .ok()?
        .iter()
        .map(|s| (s.pid, s.start_us))
        .collect();
    let me = crate::sysload::procscan::probe_one(pid)?;
    agent_ancestor_among(
        pid,
        (me.ppid, me.start_us),
        &|at| crate::sysload::procscan::probe_one(at).map(|f| (f.ppid, f.start_us)),
        &sessions,
    )
}

/// [`agent_ancestor`] over injected process links and sessions: the one ancestor walk
/// ([`crate::sysload::procscan::agent_ancestor_of`]), so a recycled pid or a cycle ends it here as
/// it does for every other caller.
#[cfg(any(unix, test))]
#[allow(dead_code)]
fn agent_ancestor_among(
    pid: i32,
    (ppid, start_us): (i32, u64),
    parent_of: &dyn Fn(i32) -> Option<(i32, u64)>,
    sessions: &[(i32, u64)],
) -> Option<(i32, u64)> {
    let found =
        crate::sysload::procscan::agent_ancestor_of(pid, ppid, start_us, parent_of, &|at| {
            sessions.iter().any(|(session, _)| *session == at)
        })?;
    sessions
        .iter()
        .copied()
        .find(|(session, _)| *session == found)
}

/// What a person reads as the label of a build: the program and its verb.
fn label_of(program: &str, args: &[OsString]) -> String {
    let verb = args
        .iter()
        .map(|a| a.to_string_lossy())
        .find(|a| !a.starts_with('-') && !a.starts_with('+'));
    let label = match verb {
        Some(verb) => format!("{program} {verb}"),
        None => program.to_string(),
    };
    label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " -_.:/+".contains(c) {
                c
            } else {
                '?'
            }
        })
        .take(48)
        .collect()
}

/// Runs the wrapper if this process is one. `None` when it is not (the hook
/// binary goes on to be a hook). `Some(code)` is an exit status: the build
/// itself never comes back here, it replaces this process.
pub fn maybe_run() -> Option<i32> {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let (program, args) = invocation(&argv)?;
    Some(run(&program, &args))
}

fn run(program: &str, args: &[OsString]) -> i32 {
    let config = crate::tool_config::default_config_dir();
    let own_exe = std::env::current_exe().unwrap_or_default();
    let mut skip: Vec<PathBuf> = Vec::new();
    if let Some(config) = &config {
        skip.push(lease::bin_dir(config));
    }
    if let Some(bin) = crate::env_compat::var_os_compat(BIN_ENV, LEGACY_BIN_ENV) {
        skip.push(PathBuf::from(bin));
    }
    let real =
        std::env::var_os("PATH").and_then(|path| resolve_program(program, &path, &skip, &own_exe));
    let Some(real) = real else {
        say_stderr(&format!(
            "waylode-hook lease: no {program} found on PATH (past Waylode's own link); nothing was run"
        ));
        return 127;
    };
    let base_env = || std::env::vars_os().collect::<Vec<_>>();
    let words: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let nested = crate::env_compat::var_os_compat(HELD_ENV, LEGACY_HELD_ENV).is_some()
        || std::env::var_os(SHIM_HELD_ENV).is_some();
    let booked = std::env::var_os("MAC_HEAVY_LABEL").is_some_and(|v| !v.is_empty());
    let settings = crate::tool_config::host_load_leases();
    let is_leased = is_leased_command(program, &words);
    let steward_active = is_leased
        && !nested
        && !booked
        && crate::harness::steward::active_throttle_for_cwd(&cwd).is_some();
    if !should_enter_wrapper(nested, booked, is_leased, settings.mode, steward_active) {
        return exec_passthrough(&real, program, args, base_env());
    }

    let label = label_of(program, args);
    let tpl = template(label);
    let Some(config_dir) = config.as_deref() else {
        return unleased(
            &real,
            program,
            args,
            "there is no per-user config directory (HOME unset)",
        );
    };
    let announce = env_ms(
        ANNOUNCE_ENV,
        LEGACY_ANNOUNCE_ENV,
        Duration::from_secs(30),
        5,
        3_600_000,
    );
    let policy = AcquirePolicy {
        slots: settings.slots,
        wait_max_ms: settings.wait_max_s.saturating_mul(1_000),
        wait_hard_ms: settings.wait_hard_s.saturating_mul(1_000),
        announce_ms: u64::try_from(announce.as_millis()).unwrap_or(30_000),
    };
    let outcome = match lease_broker::acquire_via_ipc(
        config_dir,
        &tpl,
        &policy,
        DEFAULT_HANDSHAKE_TIMEOUT,
        say_stderr,
    ) {
        Ok(outcome) => outcome,
        Err(why) => return unleased(&real, program, args, &why),
    };
    let grant = match outcome {
        BrokerAcquireOutcome::Granted(grant) => grant,
        BrokerAcquireOutcome::GaveUp { waited } => {
            say_stderr(&format!(
                "gitpulse: gave up after {}s: no build slot or overflow slot came free, or the host load stayed too high to start a build, and nothing was built. Try again when the load clears, or change Settings > Agents > Host load.",
                waited.as_secs()
            ));
            return EXIT_GAVE_UP;
        }
    };
    let cpus = std::thread::available_parallelism().map_or(2, usize::from);
    let in_force = slots_in_force(Some(&grant.capacity), settings.slots);
    let mut set: Vec<(&str, String)> = vec![(SHIM_HELD_ENV, "gitpulse-lease".into())];
    // What the build is run with. Only an overflow build's is ever changed.
    let mut forwarded: Vec<OsString> = args.to_vec();
    let mut defaults: Vec<(&str, String)> = Vec::new();
    if program == "cargo" {
        if let Some(target) = std::env::var_os("CARGO_TARGET_DIR")
            .as_deref()
            .and_then(scratch_target)
        {
            record_scratch_owner(&target, &tpl.cwd, &tpl.session_key);
        }
        defaults.push(("CARGO_BUILD_JOBS", jobs_for(cpus, in_force).to_string()));
        if settings.incremental_off {
            set.push(("CARGO_INCREMENTAL", "0".into()));
        }
    } else if program == "go" && steward_active {
        defaults.push(("GOMAXPROCS", jobs_for(cpus, in_force).to_string()));
    } else if program == "cmake" {
        defaults.push((
            "CMAKE_BUILD_PARALLEL_LEVEL",
            jobs_for(cpus, in_force).to_string(),
        ));
    }
    if grant.overflow {
        let (jobs, preset) = overflow_env(&base_env());
        set.extend(jobs);
        let mut overridden: Vec<String> = preset.into_iter().collect();
        if program == "cargo" {
            let (kept, dropped) = strip_jobs_flags(args);
            if !dropped.is_empty() {
                overridden.push(format!(
                    "dropping {} from the command line",
                    dropped.join(" and ")
                ));
            }
            forwarded = kept;
        }
        say_stderr(&format!(
            "gitpulse: WARNING: no build slot freed in {}s, so this build is taking the single OVERFLOW slot (recorded as an overflow) and runs with CARGO_BUILD_JOBS=1, GOMAXPROCS=1 and CMAKE_BUILD_PARALLEL_LEVEL=1{}.",
            grant.waited.as_secs(),
            overridden
                .into_iter()
                .map(|note| format!("; {note}"))
                .collect::<String>()
        ));
    } else if grant.waited >= Duration::from_secs(1) {
        say_stderr(&format!(
            "gitpulse: build slot {} granted after {}s{}.",
            grant.slot,
            grant.waited.as_secs(),
            grant
                .capacity
                .note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default()
        ));
    }
    let slot = if grant.overflow {
        "overflow".to_string()
    } else {
        grant.slot.to_string()
    };
    set.push((HELD_ENV, slot.clone()));
    set.push((LEGACY_HELD_ENV, slot));
    let env = exec_env(base_env(), &set, &defaults);
    run_child(&real, program, &forwarded, env, Some(grant))
}

fn finish(error: std::io::Error, real: &Path) -> i32 {
    say_stderr(&format!(
        "waylode-hook lease: could not run {}: {error}",
        real.display()
    ));
    if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

/// The build runs, unleased, and the person and Health are told.
fn unleased(real: &Path, program: &str, args: &[OsString], why: &str) -> i32 {
    say_stderr(&format!("gitpulse: did NOT lease this build: {why}"));
    if let Err(error) = record_miss(why) {
        say_stderr(&format!(
            "gitpulse: and this unleased build could NOT be counted for Health ({error}), so Health will not show it."
        ));
    }
    exec_passthrough(real, program, args, std::env::vars_os().collect())
}

const MISS_PREFIX: &str = "leasemiss-";

/// One marker per distinct reason a build ran without a lease, in the same
/// private directory as the hook's other markers (15 minute prune). Health
/// counts them: a lease that quietly never happens is the failure this exists
/// to make visible. `Err` when the marker could not be made, which the caller
/// says: a miss Health cannot count must not look like no miss at all.
fn record_miss(why: &str) -> Result<(), String> {
    let dir = marker_dir();
    private_dir(&dir).map_err(|e| format!("cannot use {}: {e}", dir.display()))?;
    let name = format!(
        "{MISS_PREFIX}{:016x}-{}",
        super::fnv1a(why),
        std::process::id()
    );
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(&name))
        .map(drop)
        .map_err(|e| format!("cannot create {}: {e}", dir.join(&name).display()));
    prune(&dir, std::time::SystemTime::now());
    made
}

/// How many builds ran unleased in the last 15 minutes, counted from the
/// markers, and whether the directory held more entries than one read looks at
/// (then the count is a floor). `Err` when they cannot be read, never
/// `Ok((0, false))` for that.
pub fn misses() -> Result<(usize, bool), String> {
    misses_in(&marker_dir(), super::advisory_once::PRUNE_SCAN)
}

/// [`misses`] over `dir`, reading at most `cap` entries.
pub fn misses_in(dir: &Path, cap: usize) -> Result<(usize, bool), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, false)),
        Err(error) => return Err(format!("could not read {}: {error}", dir.display())),
    };
    let now = std::time::SystemTime::now();
    let read: Vec<_> = entries.take(cap.saturating_add(1)).collect();
    let truncated = read.len() > cap;
    let count = read
        .into_iter()
        .take(cap)
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(MISS_PREFIX))
        .filter(|e| {
            e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age <= super::advisory_once::MARKER_TTL)
        })
        .count();
    Ok((count, truncated))
}

/* ── How a session that GitPulse did not launch gets the wrapper ─────────── */

/// How long a session's "its PATH is led by the lease folder" record is kept.
const PATH_RECORD_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

fn path_record_dir(config: &Path) -> PathBuf {
    lease::lease_dir(config).join("paths")
}

fn plain_session(session: &str) -> bool {
    !session.is_empty()
        && session.len() <= 128
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Whether `session` was recorded as having the lease folder on its PATH.
pub fn session_has_path(config: &Path, session: &str) -> bool {
    plain_session(session)
        && std::fs::metadata(path_record_dir(config).join(format!("leasepath-{session}")))
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| std::time::SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age <= PATH_RECORD_TTL)
}

fn record_session_path(config: &Path, session: &str) -> Result<(), String> {
    let dir = path_record_dir(config);
    if let Some(parent) = dir.parent() {
        private_dir(parent)?;
    }
    private_dir(&dir)?;
    std::fs::write(dir.join(format!("leasepath-{session}")), b"")
        .map_err(|e| format!("could not record the session's PATH: {e}"))?;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let now = std::time::SystemTime::now();
        for entry in entries.take(super::advisory_once::PRUNE_SCAN).flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > PATH_RECORD_TTL);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// What the session-start hook did about the wrapper for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// GitPulse launched the session with the folder on its PATH, and the line
    /// that keeps it first was also written to `CLAUDE_ENV_FILE`.
    Launched,
    /// The folder was added through `CLAUDE_ENV_FILE`.
    EnvFile,
    /// Neither, and why.
    Skipped(String),
}

impl Route {
    /// The clause the session brief carries.
    pub fn describe(&self) -> String {
        match self {
            Self::Launched => {
                "build leases: on (GitPulse launched this session with its lease folder on PATH, and the lease folder is put first again before each Bash command)"
                    .into()
            }
            Self::EnvFile => {
                "build leases: on (the lease folder is put first on PATH before each Bash command)"
                    .into()
            }
            Self::Skipped(why) => {
                format!("build leases: NOT gating this session's builds: {why}")
            }
        }
    }
}

/// Puts the lease folder first on this session's PATH, through the file Claude
/// Code runs as shell code before each Bash command (`CLAUDE_ENV_FILE`, which
/// a `SessionStart` hook may write: https://code.claude.com/docs/en/hooks,
/// fetched 2026-11-15). The file is appended to, never replaced, as the docs
/// ask, and written once per session. `launched` is whether this process
/// already has `GITPULSE_LEASE_BIN` (a session GitPulse started).
pub fn route_session(
    session: &str,
    env_file: Option<&OsStr>,
    config: Option<&Path>,
    launched: bool,
) -> Route {
    let enabled = crate::tool_config::host_load_leases().mode == LeaseMode::On;
    if !enabled {
        return Route::Skipped("build leases are switched off in Settings".into());
    }
    let Some(config) = config else {
        return Route::Skipped("there is no per-user config directory (HOME unset)".into());
    };
    let bin = lease::bin_dir(config);
    if let Some(problem) = lease::links_problem(&bin, None) {
        return Route::Skipped(format!(
            "the cargo and go links in {} do not work ({problem}): Waylode has not made them, or they are stale (is the app running, and is waylode-hook beside it?)",
            bin.display()
        ));
    }
    let Some(env_file) = env_file else {
        return Route::Skipped(if launched {
            "GitPulse started this session with its lease folder first on PATH, but this host gave the hook no CLAUDE_ENV_FILE to keep it there, and a shell startup file (such as ~/.zshenv) can put another cargo ahead of it, so the gate cannot be verified".into()
        } else {
            "this host gave the hook no CLAUDE_ENV_FILE, and the session was not launched from GitPulse"
                .into()
        });
    };
    // Validated before anything is written or recorded.
    if !plain_session(session) {
        return Route::Skipped("the session has no usable id to record".into());
    }
    let bin_text = bin.to_string_lossy();
    if bin_text.contains(['"', '$', '`', '\\', '\n']) {
        return Route::Skipped(format!(
            "{} contains a character that cannot be quoted safely for a shell",
            bin.display()
        ));
    }
    let line = format!("export PATH=\"{bin_text}:$PATH\"");
    if let Err(error) = append_line_once(env_file, &line) {
        return Route::Skipped(format!("could not write CLAUDE_ENV_FILE: {error}"));
    }
    match record_session_path(config, session) {
        Ok(()) if launched => Route::Launched,
        Ok(()) => Route::EnvFile,
        Err(why) => Route::Skipped(why),
    }
}

/// Appends `line` to `path` unless a line equal to it is already there, so a
/// session-start hook that runs more than once does not stack copies. The file
/// is appended to, never replaced. `Ok(true)` when it wrote.
fn append_line_once(path: &OsStr, line: &str) -> std::io::Result<bool> {
    use std::io::{Read as _, Write as _};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)?;
    let mut text = Vec::new();
    (&file).take(1 << 20).read_to_end(&mut text)?;
    if text.split(|b| *b == b'\n').any(|l| l == line.as_bytes()) {
        return Ok(false);
    }
    // A file that does not end in a newline must not have this glued to its
    // last line.
    let mut out = Vec::with_capacity(line.len() + 2);
    if text.last().is_some_and(|b| *b != b'\n') {
        out.push(b'\n');
    }
    out.extend_from_slice(line.as_bytes());
    out.push(b'\n');
    file.write_all(&out)?;
    Ok(true)
}

#[cfg(test)]
#[path = "lease_wrapper_tests.rs"]
mod tests;

#[cfg(test)]
mod universal_lease_tests {
    use super::*;

    fn words(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn programs_list_covers_universal_build_tools() {
        for prog in [
            "cargo",
            "go",
            "bun",
            "npm",
            "pnpm",
            "vitest",
            "tsc",
            "pytest",
            "cmake",
            "xcodebuild",
        ] {
            assert!(PROGRAMS.contains(&prog), "missing {prog} from PROGRAMS");
            let argv = vec![OsString::from(prog), OsString::from("--version")];
            let (parsed, _) = invocation(&argv).expect("invocation should match symlink");
            assert_eq!(parsed, prog);
        }
    }

    #[test]
    fn universal_tools_classify_heavy_builds_and_exempt_queries_or_watches() {
        for (prog, args) in [
            ("cargo", &["build", "--release"][..]),
            ("go", &["test", "./..."][..]),
            ("bun", &["test"][..]),
            ("bun", &["run", "build"][..]),
            ("npm", &["test"][..]),
            ("npm", &["run", "build"][..]),
            ("pnpm", &["--filter", "web", "test"][..]),
            ("pnpm", &["run", "check"][..]),
            ("vitest", &["run"][..]),
            ("tsc", &["--noEmit"][..]),
            ("pytest", &["tests/unit"][..]),
            ("cmake", &["--build", "build"][..]),
            ("xcodebuild", &["-scheme", "App", "test"][..]),
        ] {
            assert!(
                is_leased_command(prog, &words(args)),
                "{prog} {args:?} should be leased"
            );
        }

        for (prog, args) in [
            ("bun", &["install"][..]),
            ("bun", &["run", "dev"][..]),
            ("bun", &["--version"][..]),
            ("npm", &["install"][..]),
            ("npm", &["run", "dev"][..]),
            ("pnpm", &["add", "lodash"][..]),
            ("pnpm", &["--help"][..]),
            ("vitest", &["--watch"][..]),
            ("tsc", &["--watch"][..]),
            ("tsc", &["--version"][..]),
            ("pytest", &["--collect-only"][..]),
            ("cmake", &["--version"][..]),
            ("cmake", &[][..]),
            ("xcodebuild", &["-showsdks"][..]),
            ("xcodebuild", &[][..]),
        ] {
            assert!(
                !is_leased_command(prog, &words(args)),
                "{prog} {args:?} should NOT be leased"
            );
        }
    }
}
