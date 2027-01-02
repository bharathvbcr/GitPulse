// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every production subprocess must go through the gated seam in
//! `engine::process` (and git commands through `engine::git_cli`).
//!
//! The descriptor budget is only a budget for what passes through the gate.
//! A `Command::new` written anywhere else spawns outside it, and a workspace
//! with several repositories open walks back into the "Failed to spawn git
//! ...: Too many open files (os error 24)" storm that `limits::raise_open_
//! file_limit` and the gate exist between them to prevent — on a process whose
//! limit was raised, which is the version of the failure that looks impossible
//! from the log. It also loses the command timeout, the stdout/stderr caps,
//! the scrubbed `GIT_*` environment and the GUI-launch program lookup.
//!
//! So the absence is asserted rather than intended. This walks `src/`, strips
//! test-only items and the files of test-only modules, and fails on any
//! `Command::new` outside the allowlist below — naming the file and line, and
//! reporting how much it actually read.

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

#[path = "common/slice_guard.rs"]
mod slice_guard;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Files permitted to construct a `Command` directly, and why.
const ALLOWED: &[(&str, &str)] = &[
    (
        "src/desktop/awake/sleep_guard.rs",
        "Keep Awake's privileged `sudo -n pmset` write (`run_command`): the child must \
         inherit the recovery flock across exec (a `pre_exec` clears FD_CLOEXEC on that one \
         descriptor) and must never be SIGKILLed mid-write (timeout -> SIGTERM + grace, then \
         report the pid). `engine::process` offers neither. It is spawned under the \
         inheritance lock, bounded by `wait_privileged_child`'s timeout and 64 KiB pipe caps, \
         and signalled only through `procguard::signal`. The read-only pmset probes use \
         `capture_command`",
    ),
    (
        "src/engine/process/env.rs",
        "the process seam's command builder (`build_capture_command_in`): pins git environment for tools that shell out to git",
    ),
    (
        "src/engine/git_cli.rs",
        "the git seam (`git_command_with_env`): delegates execution through `engine::process`",
    ),
    (
        "src/terminal/host/bridge.rs",
        "waylode-ptyd on a remote runner (`spawn_detached_daemon`): meant to keep its terminals \
         when the SSH connection that started it drops (owner, 2026-12-22). A timeout would end \
         them, and its output is discarded. It runs this same binary, not git",
    ),
    (
        "src/harness/sidecar.rs",
        "one long-lived sidecar per session; holding a gate permit for its \
         whole life would starve every git call behind it",
    ),
    (
        "src/remote/codex_app_server.rs",
        "`codex app-server`: one long-lived JSON-RPC child per hosted thread that \
         reads requests on stdin and answers on stdout until `shutdown`. A gate \
         permit held for its life would starve every git call behind it, and a \
         timeout or output cap would end the session it exists to serve (per-call \
         deadlines come from `rpc_timeout`). The file only builds the `Command`; `procguard::spawn` starts it \
         (trust admission, its own process group, the quit sweep) and \
         `Registration::stop_and_reap` stops it. Not git",
    ),
    (
        "src/mavi/mod.rs",
        "Mavi's agent (`claude`, or `ssh` running it on a host): one long-lived \
         child per thread that reads a conversation from stdin and streams it \
         on stdout until the person ends it. A timeout or an output cap would \
         end the conversation, and a gate permit held for its life would starve \
         every git call behind it. `command_for` only builds the `Command`; it \
         is started by `procguard::spawn` (trust admission, its own process \
         group, the quit sweep) and stopped through its `Registration`. Mavi's \
         bounded reads (git status, diffs, the ssh probe) go through \
         `process::run_bounded_capped`",
    ),
    (
        "src/terminal/host/client.rs",
        "the terminal host, gitpulse-ptyd: started once, detached in a session \
         of its own, and meant to outlive this process. A gate permit, a \
         timeout or an output cap would end the very terminals it exists to \
         keep; it is spawned under the inheritance lock (`spawn_locked`) and \
         deliberately not registered with procguard's quit sweep",
    ),
    (
        "src/isolation/egress_bridge.rs",
        "`waylode-ptyd egress-bridge`: runs inside Linux `bwrap --unshare-net \
         --unshare-pid --die-with-parent` as the direct passthrough wrapper for \
         the sandboxed interactive terminal command. It inherits the PTY stdio, \
         exports sandbox-local loopback `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`, \
         waits for the child, and returns its exit code; `--die-with-parent` \
         tears down the entire sandbox PID namespace if the host exits",
    ),
    (
        "src/hooks/git_wrapper.rs",
        "`waylode-hook` PATH `git` wrapper: passthrough wrapper for plain \
         `git commit` in managed terminals that inherits PTY stdio/TTY, waits \
         for the real `git` binary, preserves its exact exit code, and writes \
         a deterministic session note under `repo_mutation_lock` if `HEAD` \
         advanced; all non-commit calls `execve` directly",
    ),
    (
        "src/procguard/mod.rs",
        "the Windows arm of the tree kill (`taskkill /T /F`), which moved here \
         from `git_cli::kill_process_tree` when process-group teardown became \
         one owner. It kills children rather than doing work: a gate permit, a \
         timeout and an output cap are exactly what a shutdown must not wait \
         on. `procguard::spawn` itself never constructs a `Command` — it is \
         handed one the caller built inside the seam, so the rule this test \
         exists for is untouched",
    ),
    (
        "src/tool_install/mod.rs",
        "optional-tools install ladder (cargo/go/curl and binary probes). These \
         are not git; every `Command` is handed to `process::run_bounded_capped` \
         so the timeout and stdout/stderr caps still apply. Holding a gate \
         permit for a multi-minute `cargo install` would starve every git call",
    ),
    (
        "src/tool_install/runtime_catalog.rs",
        "package-manager installs and version probes for the setup wizard. Not \
         git: every `Command` goes to `process::run_observed` or \
         `process::run_bounded_capped` with a deadline and an output cap, and \
         runs in `std::env::temp_dir()`",
    ),
    (
        "src/tool_install/release.rs",
        "release-asset discovery for the same ladder; `Command`s are probes \
         handed to `run_bounded_capped`, not ungated spawns",
    ),
    (
        "src/devmap/cli.rs",
        "devmap binary invocation for map builds/queries; builds a `Command` \
         then hands it to `process::run_bounded_capped`",
    ),
    (
        "src/agent_connect.rs",
        "Connect your agent: the agents' own `claude`/`codex mcp get|add`. Its \
         single `Command` is handed to `process::run_bounded_capped` with a 30s \
         timeout and a 64 KiB cap, and runs in `std::env::temp_dir()` so a \
         project `.mcp.json` cannot answer for the user scope. Not git, and \
         app-level: no repository is involved, so the descriptor gate has \
         nothing to scope",
    ),
    (
        "src/tool_install/components.rs",
        "DevCouncil component discovery, the same probe ladder as \
         `tool_install/mod.rs`: its single `Command` is handed to \
         `process::run_bounded_capped` with a 5s timeout and a 64 KiB cap, and \
         it runs in `std::env::temp_dir()` so a version probe can never read a \
         repository. Not git, and a gate permit held across a probe of every \
         optional component would starve the git calls behind it",
    ),
    (
        "src/harness/claude_key.rs",
        "the Keychain, through `/usr/bin/security`: its single `Command` is \
         handed to `process::run_bounded_capped` with a 60s timeout and a 16 KiB \
         cap. Built here rather than through `capture_command` because the key \
         must travel on stdin (`security -i`), never in argv where the process \
         table shows it, and `capture_command` has no stdin. Not git",
    ),
    (
        "src/harness/anthropic_account.rs",
        "Manvi's `anthropic-account which --json`, which names the registry \
         account and workspace without touching the Keychain: its single \
         `Command` runs with `env_clear()` and HOME pinned, and is handed to \
         `git_cli::run_bounded_capped` with a 10s timeout and a 16 KiB cap. \
         `exec_prefix` only adds arguments to the sidecar's own `Command`, \
         which `procguard::spawn` starts. Not git",
    ),
    (
        "src/engine/worktree_hooks.rs",
        "repository hook commands (`sh -c` / `cmd /C`) with the repository's \
         own env, run only after `repository_trust::require`. Each `Command` is \
         handed to `process::run_bounded_capped` with a 15-minute deadline and a \
         1 MiB cap; it was `child.output()`, unbounded",
    ),
    (
        "src/build_cache.rs",
        "`waylode-rustc` `RUSTC_WRAPPER`: invokes the underlying `rustc` binary \
         directly on compiler probes (`-vV`), passthroughs, and cache misses via \
         `procguard::LockedSpawn`. Holding a git descriptor-gate permit or \
         imposing a short command timeout/output cap would break long Cargo \
         compilations",
    ),
    (
        "src/secrets/run.rs",
        "the kingfisher secret scanner: `scrubbed_command` builds a `Command` \
         with `env_clear()` and a scrubbed environment, which the git seam's \
         helpers cannot express, then hands it to `process::run_bounded_capped` \
         with the scan and version deadlines and a stdout cap",
    ),
    (
        "src/runner/ssh.rs",
        "the canonical SSH seam: scrubs GITPULSE_* env vars and hands every \
         Command to process::run_bounded_capped with strict timeouts and output \
         caps, except the two long-lived streams (`spawn_stream`, \
         `spawn_transport_stream`), which `procguard::spawn` starts and the \
         connection they carry stops through their `Registration`",
    ),
    (
        "src/tool_install/compat.rs",
        "the DevCouncil component verifier, the same probe ladder as \
         `tool_install/components.rs`: each of its three `Command`s (`dc-compat \
         --version`, `dc-compat check`, a component's JSON probe) runs in a \
         neutral directory and is handed to `process::run_bounded_capped` with \
         its own timeout and output cap. Not git",
    ),
    (
        "src/devmap/serve.rs",
        "`devmap mcp`: one long-lived child per repository in the client pool, \
         which reads requests on stdin until the pool drops it. A gate permit \
         held for its life would starve every git call behind it, and an output \
         cap would end it; each answer has its own deadline and size cap. \
         `procguard::spawn` starts it and `Registration::stop_and_reap` stops \
         it. The one-shot form goes through `process::run_bounded_capped`",
    ),
    (
        "src/mavi/session.rs",
        "Mavi's agent inside the OS sandbox: `apply_command_isolation` rebuilds \
         the `Command` that `mavi/mod.rs`'s `command_for` made around the sandbox \
         program and hands it back. It starts nothing: the caller starts it as \
         before, by `procguard::spawn`, for the same long-lived conversation",
    ),
    (
        "src/isolation/os_sandbox.rs",
        "Linux `slirp4netns`, the network of one sandboxed terminal: it runs as \
         long as that terminal, so a timeout would cut the sandbox off and a gate \
         permit held for its life would starve every git call. `attach_slirp4netns` \
         bounds its start, `procguard::spawn` starts it, and `Slirp4netnsGuard` \
         stops it through its `Registration`",
    ),
    (
        "src/bin/wayloded.rs",
        "in-place self-restart after `updater.apply_staged`: calls Unix \
         `CommandExt::exec` to replace the current `wayloded` process image with \
         the newly verified swapped binary (never spawns a child process, so \
         `engine::process` / `procguard::spawn` cannot apply)",
    ),
    (
        "src/cli/daemon.rs",
        "in-place self-restart of `wl daemon --listen` after `updater.apply_staged`: \
         calls Unix `CommandExt::exec` to replace the current daemon process image \
         with the newly verified swapped binary (never spawns a child process, so \
         `engine::process` / `procguard::spawn` cannot apply)",
    ),
];

#[test]
fn no_production_code_spawns_outside_the_gated_seam() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&root, &mut files);
    assert!(
        files.len() > 50,
        "expected to walk the whole crate, only found {} files — a scan that \
         did not run must not read as a scan that passed",
        files.len()
    );
    let test_only = test_only_files(&root, &files);
    assert!(
        !test_only.is_empty(),
        "found no test-only module files, though `src/` declares several — a \
         resolver that matches nothing would scan them all as production"
    );

    let mut offenders: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut scanned_lines = 0usize;
    for file in &files {
        if test_only.contains(file) {
            continue;
        }
        let rel = file
            .trim_prefix(env!("CARGO_MANIFEST_DIR"))
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).expect("read source");
        let production = strip_test_items(&text);
        scanned_lines += production.len();
        if ALLOWED.iter().any(|(allowed, _)| *allowed == rel) {
            continue;
        }
        for (line_no, line) in &production {
            if line.contains("Command::new") && !line.trim_start().starts_with("//") {
                offenders.entry(rel.clone()).or_default().push(*line_no);
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "these spawn outside `engine::process` / `engine::git_cli`, so they are not covered by \
         the descriptor gate, the timeout or the output caps: {offenders:?}\n\
         Route them through `engine::git_cli` (`git`, `git_text`, `git_captured`) or \
         `engine::process` (`capture_command`, `run_bounded_capped`), or add the file to ALLOWED with the reason.",
    );

    // A pass has to be able to say what it looked at: an allowlist that has
    // rotted into naming files that no longer exist would otherwise read the
    // same as a clean scan.
    for (allowed, _) in ALLOWED {
        assert!(
            root.parent().expect("manifest dir").join(allowed).is_file(),
            "ALLOWED names {allowed}, which is not a file any more"
        );
    }
    eprintln!(
        "scanned {} files, {scanned_lines} production lines, {} allowlisted, \
         {} skipped as test-only modules",
        files.len() - test_only.len(),
        ALLOWED.len(),
        test_only.len()
    );
}

/// A git child's environment is decided in one place. Production code builds
/// a pinned `Command` in exactly two spots — `git_command_with_env` in
/// `engine::git_cli` for git itself and `build_capture_command_in` in
/// `engine::process::env` for tools that shell out to git — and both call
/// `pin_git_environment`. A third `Command::new` there would be a spawn that
/// skips the pinned config, the stripped redirects and the locale, so each
/// count is asserted, and each builder is asserted to call the owner.
#[test]
fn every_git_child_is_built_by_the_two_pinned_builders() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let specs = [
        ("src/engine/git_cli.rs", 1000usize, "git_command_with_env"),
        (
            "src/engine/process/env.rs",
            500usize,
            "build_capture_command_in",
        ),
    ];
    let mut total_constructions = 0usize;
    let mut total_calls = 0usize;
    for (rel, min_lines, builder) in specs {
        let file = manifest.join(rel);
        let text = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        let production = strip_test_items(&text);
        assert!(
            production.len() > min_lines,
            "read only {} production lines of {rel}",
            production.len()
        );
        let constructions: Vec<usize> = production
            .iter()
            .filter(|(_, line)| {
                line.contains("Command::new") && !line.trim_start().starts_with("//")
            })
            .map(|(n, _)| *n)
            .collect();
        assert_eq!(
            constructions.len(),
            1,
            "{rel} builds a Command at lines {constructions:?}; expected only {builder}"
        );
        let calls = production
            .iter()
            .filter(|(_, line)| line.contains("pin_git_environment(&mut cmd)"))
            .count();
        assert_eq!(
            calls, 1,
            "{rel}: {builder} must call pin_git_environment once"
        );
        total_constructions += constructions.len();
        total_calls += calls;
    }
    assert_eq!(total_constructions, 2);
    assert_eq!(total_calls, 2);
}

/// Creating a process, or a descriptor that is about to be made `FD_CLOEXEC`,
/// must happen under `procguard::with_inheritance_lock`.
///
/// `std` has no `pipe2` on macOS or the BSDs, so its pipes are `pipe()`
/// followed by two `fcntl(F_SETFD, FD_CLOEXEC)` calls. A process created on
/// another thread in between inherits the pipe for life, and a stolen *write*
/// end means the owner's pipe never reaches EOF — the "could not be read to
/// the end" loss the app's own diagnostics reported against `git diff`,
/// `show`, `rev-list` and `for-each-ref`.
///
/// `Command::new` is covered by the seam above, which funnels every one of
/// those into `procguard::spawn`. The PTY is the other creator, and it is
/// invisible to that check: it builds a `CommandBuilder`, not a `Command`.
/// It is also the one whose children live for hours, so a theft there is not
/// repaid in the next millisecond. A raw `libc::pipe` is the third: it is not
/// close-on-exec at all until its own `fcntl` calls run. Asserted by shape
/// rather than trusted: each must name the lock on its own line.
/// Every child created from a `Command` — tests, benches and tools included —
/// takes the inheritance lock, because `clippy.toml` bans the three `std`
/// methods that create one and the only sanctioned ways round the ban are
/// `procguard::spawn` and `procguard::LockedSpawn`. This keeps the ban from
/// being deleted, and keeps the exemptions to the sites that were reviewed:
/// one test that forked without the lock kept another test's pipe open.
#[test]
fn every_command_spawn_is_banned_outside_the_locked_seams() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = std::fs::read_to_string(root.join("clippy.toml")).expect("clippy.toml");
    for method in ["spawn", "output", "status"] {
        let path = format!("\"std::process::Command::{method}\"");
        assert!(config.contains(&path), "clippy.toml no longer bans {path}");
    }

    let mut files = vec![root.join("build.rs")];
    for dir in ["src", "tests", "benches"] {
        collect_rs(&root.join(dir), &mut files);
    }
    // Split so this file does not match itself.
    const EXEMPTION: &str = concat!("#[allow(clippy::", "disallowed_methods)]");
    let mut exemptions: BTreeMap<String, usize> = BTreeMap::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("read source");
        let count = text
            .lines()
            .filter(|line| line.trim_start().starts_with(EXEMPTION))
            .count();
        if count > 0 {
            let rel = file.trim_prefix(&root).to_string_lossy().replace('\\', "/");
            exemptions.insert(rel, count);
        }
    }
    let expected: BTreeMap<String, usize> = [
        // A build script is its own single-threaded process.
        ("build.rs", 2),
        // Not a spawn: the two redactors `tests/redaction_seam.rs` keeps in one
        // place, and their reference copy in the tests.
        ("src/ledger/redact.rs", 3),
        // `procguard::spawn` and `LockedSpawn::spawn_locked`, both under the lock.
        ("src/procguard/mod.rs", 2),
    ]
    .into_iter()
    .map(|(file, count)| (file.to_string(), count))
    .collect();
    assert_eq!(
        exemptions, expected,
        "a new exemption from the spawn ban: route the child through \
         procguard::spawn or procguard::LockedSpawn instead"
    );
}

#[test]
fn pty_creation_runs_under_the_inheritance_lock() {
    const CREATORS: &[&str] = &[".openpty(", ".spawn_command(", "libc::pipe("];
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&root, &mut files);
    let test_only = test_only_files(&root, &files);

    let mut unguarded: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut guarded = 0usize;
    for file in &files {
        if test_only.contains(file) {
            continue;
        }
        let rel = file
            .trim_prefix(env!("CARGO_MANIFEST_DIR"))
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).expect("read source");
        for (line_no, line) in strip_test_items(&text) {
            if line.trim_start().starts_with("//") || !CREATORS.iter().any(|c| line.contains(c)) {
                continue;
            }
            if line.contains("with_inheritance_lock") {
                guarded += 1;
            } else {
                unguarded.entry(rel.clone()).or_default().push(line_no);
            }
        }
    }

    assert!(
        unguarded.is_empty(),
        "these create a process, a PTY or a pipe descriptor outside \
         `procguard::with_inheritance_lock`, so they can be handed — or hand \
         away — a descriptor that is not yet `FD_CLOEXEC`: {unguarded:?}",
    );
    // A scan that found nothing to check must not read like a scan that found
    // everything guarded.
    assert_eq!(
        guarded, 3,
        "expected the PTY's `openpty` and `spawn_command` and procguard's wake \
         pipe, and nothing else; found {guarded} guarded creation sites"
    );
}

/// A signal reaches a process only through `procguard::signal`.
///
/// One over-broad `kill` — a pattern, `-1`, group 0, a pid that was recycled —
/// can end processes the app never started. `procguard::signal` refuses those
/// ids and logs every delivery, so the absence of any other sender is asserted:
/// no production line calls `libc::kill` or `libc::killpg` with a real signal
/// (signal 0, an existence probe, delivers nothing), and none names a
/// pattern-based killer. The Windows tree kill is the one other sender and
/// lives in `procguard/mod.rs`, behind its own pid check.
#[test]
fn no_production_code_signals_a_process_outside_the_guarded_primitive() {
    const SENDERS: &[&str] = &[
        "libc::kill(",
        "libc::killpg(",
        "pkill",
        "killall",
        "taskkill",
        "TerminateProcess",
    ];
    const ALLOWED: &[(&str, &str)] = &[
        (
            "src/procguard/signal.rs",
            "the primitive: every id is vetted before the one `kill` and `killpg`",
        ),
        (
            "src/procguard/mod.rs",
            "the Windows tree kill, which refuses pid <= 4 and this process first",
        ),
    ];
    // Files that must name the pattern killers to judge them, and run none.
    // Only the tool names are excused there: a `libc::kill` or `killpg` in
    // one is still an offender.
    const NAMES_THE_KILLERS: &[(&str, &str)] = &[(
        "src/hooks/signal_guard.rs",
        "parses agents' pkill/killall/kill command lines to refuse them; spawns nothing",
    )];
    const TOOL_NAMES: &[&str] = &["pkill", "killall", "taskkill"];
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&root, &mut files);
    assert!(files.len() > 50, "only found {} files", files.len());
    let test_only = test_only_files(&root, &files);
    assert!(!test_only.is_empty(), "no test-only module files resolved");

    let mut offenders: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut scanned = 0usize;
    for file in &files {
        if test_only.contains(file) {
            continue;
        }
        let rel = file
            .trim_prefix(env!("CARGO_MANIFEST_DIR"))
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).expect("read source");
        let production = strip_test_items(&text);
        scanned += production.len();
        if ALLOWED.iter().any(|(allowed, _)| *allowed == rel) {
            continue;
        }
        for (line_no, line) in &production {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            let probe = code.contains("libc::kill(") && code.contains(", 0)");
            let names_only = NAMES_THE_KILLERS.iter().any(|(named, _)| *named == rel);
            let sends = SENDERS
                .iter()
                .filter(|sender| !(names_only && TOOL_NAMES.contains(sender)))
                .any(|sender| code.contains(sender));
            if !probe && sends {
                offenders.entry(rel.clone()).or_default().push(*line_no);
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these send a signal outside `procguard::signal`, so nothing refuses \
         pid 0, 1, -1, our own group or a recycled pid, and nothing logs why: \
         {offenders:?}"
    );
    for (allowed, _) in ALLOWED {
        assert!(
            root.parent().expect("manifest dir").join(allowed).is_file(),
            "ALLOWED names {allowed}, which is not a file any more"
        );
    }
    for (named, _) in NAMES_THE_KILLERS {
        let path = root.parent().expect("manifest dir").join(named);
        assert!(
            path.is_file(),
            "NAMES_THE_KILLERS names {named}, which is not a file any more"
        );
        // The excuse covers naming the tools, never running one.
        let text = std::fs::read_to_string(&path).expect("read source");
        for (line_no, line) in strip_test_items(&text) {
            let code = line.trim_start();
            assert!(
                !(code.contains("Command::new") || code.contains("process::Command")),
                "{named}:{line_no} spawns a process, which its exemption does not cover"
            );
        }
    }
    assert!(scanned > 10_000, "read only {scanned} production lines");
}

/// How a child created outside `procguard::spawn` relates to this process's
/// lifetime. Nothing here is held in a Job Object on Windows; the class says
/// why that is right for the site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outside {
    /// A PTY child: `portable-pty` builds the process, so its tree relies on
    /// pseudoconsole teardown (the owner accepted that on 2026-12-02).
    Pty,
    /// The OS opener (`ShellExecuteExW` in-process on Windows): what a person
    /// opened, which must stay.
    Opener,
    /// Meant to outlive this process: `procguard::spawn_detached` (which asks
    /// to break away from an outer job on Windows), or a Unix `setsid` child.
    Detached,
    /// `procguard::run_passthrough`: shares the terminal of the person who
    /// ran the CLI and is waited for.
    Passthrough,
    /// The one way to start a child through the seam as a person's:
    /// `run_person_launch`, or the ownership it produces.
    PersonLaunch,
    /// Not registered with procguard because it has a teardown of its own
    /// that the seam cannot give it, on a platform with no Job Object.
    OwnTeardown,
    /// The seam itself: where one of the above is defined, or read.
    Definition,
}

/// Every production line that creates a child outside `procguard::spawn`, or
/// marks one as a person's: `(file, token, how many lines, class, why)`.
///
/// `procguard::spawn` puts each `Ownership::Owned` child in a kill-on-close
/// Job Object of its own (Windows), so these are the sites where a child can
/// outlive Waylode, by design or by omission. A new one fails here until it is
/// classified, and so does a listed one that has moved or gone.
///
/// **What this cannot see.** It reads tokens. A new `run_captured` call that
/// starts a GUI program is not on any line this scans: it is `Owned`, and
/// what it opens dies with Waylode. A launcher for something a person keeps
/// must be written as `run_person_launch`; review is the only catch.
const OUTSIDE_THE_SEAM: &[(&str, &str, usize, Outside, &str)] = &[
    (
        "src/cli/open.rs",
        "spawn_detached(",
        1,
        Outside::Detached,
        "`waylode open` starts the desktop app from a terminal and exits; the app must stay",
    ),
    (
        "src/cli/worktree.rs",
        "run_passthrough(",
        1,
        Outside::Passthrough,
        "the `waylode worktree` passthrough: inherited stdio, waited for, and ended by the \
         same Ctrl+C as the CLI because it shares the person's console",
    ),
    (
        "src/desktop/awake/sleep_guard.rs",
        ".spawn_locked(",
        1,
        Outside::OwnTeardown,
        "macOS only: `sudo -n pmset`, which must never be killed mid-write, so it is bounded \
         by `wait_privileged_child` and signalled only through `procguard::signal`",
    ),
    (
        "src/desktop/editor.rs",
        "run_person_launch(",
        1,
        Outside::PersonLaunch,
        "`run_launcher`: the editor a person chose to open a file in stays open when Waylode \
         quits",
    ),
    (
        "src/commands/enterprise.rs",
        ".opener()",
        1,
        Outside::Opener,
        "opens the policy console in the person's browser, which outlives Waylode: in-process \
         `ShellExecuteExW` on Windows, `xdg-open` on Linux, and not used on macOS",
    ),
    (
        "src/desktop/shell.rs",
        ".opener()",
        4,
        Outside::Opener,
        "open a path or URL with the OS default app, and reveal in the file manager: \
         in-process `ShellExecuteExW` on Windows, so there is no child of ours to hold",
    ),
    (
        "src/engine/process/runner.rs",
        "Ownership::PersonLaunched",
        1,
        Outside::PersonLaunch,
        "`run_person_launch` builds it from its caller's reason; nothing else may",
    ),
    (
        "src/engine/process/runner.rs",
        "run_person_launch(",
        1,
        Outside::Definition,
        "the definition: `run_captured` with the child marked as a person's",
    ),
    (
        "src/terminal/host/client.rs",
        "LockedSpawn::spawn_locked(",
        1,
        Outside::Detached,
        "Unix only (`setsid` in `pre_exec`): the terminal host, waylode-ptyd, is started once and \
         meant to outlive this app with the terminals it holds, so it is kept out of procguard",
    ),
    (
        "src/terminal/host/bridge.rs",
        ".spawn_locked(",
        1,
        Outside::Detached,
        "Unix only (`setsid` in `pre_exec`): on a remote runner, waylode-ptyd keeps its terminals \
         when the SSH connection that started it drops, as the local one does when the app quits \
         (owner, 2026-12-22)",
    ),
    (
        "src/engine/git_cli.rs",
        "spawn_detached(",
        1,
        Outside::Definition,
        "the definition of `git_spawn_detached`, for the merge tool below",
    ),
    (
        "src/engine/git_cli.rs",
        "LockedSpawn::spawn_locked(",
        1,
        Outside::Detached,
        "the body of `git_spawn_detached`: after the git seam's own admission, `git mergetool` is \
         started for a person and reaped when it ends",
    ),
    (
        "src/engine/git_writer.rs",
        "spawn_detached(",
        1,
        Outside::Detached,
        "`launch_mergetool`: the merge tool a person opened on a conflict may hold work that is not \
         saved, so it stays open when Waylode quits (owner, 2026-12-22)",
    ),
    (
        "src/isolation/egress_bridge.rs",
        ".spawn_locked(",
        1,
        Outside::Passthrough,
        "Linux `bwrap --unshare-net --unshare-pid --die-with-parent` in-sandbox egress bridge: \
         spawns the wrapped terminal command with inherited PTY stdio, waits for it, and exits \
         with its status; `--die-with-parent` reaps the sandbox PID namespace on parent death",
    ),
    (
        "src/harness/hosted.rs",
        ".spawn_locked(",
        1,
        Outside::Detached,
        "Unix only (`setsid` in `pre_exec`): the hosted Manvi is meant to outlive this app, \
         and is kept out of procguard so the quit sweep never reaches it",
    ),
    (
        "src/procguard/mod.rs",
        ".spawn_locked(",
        4,
        Outside::Definition,
        "`LockedSpawn`'s `output_locked` and `status_locked` bodies, `spawn_outliving` \
         behind `spawn_detached` on Unix (Windows spawns it through `spawn_under_lock`, \
         which keeps its own flags word), and the Windows `taskkill` helper, which is \
         bounded, killed and reaped in place",
    ),
    (
        "src/procguard/mod.rs",
        ".status_locked(",
        1,
        Outside::Definition,
        "the body of `run_passthrough`",
    ),
    (
        "src/procguard/mod.rs",
        "Ownership::PersonLaunched",
        1,
        Outside::Definition,
        "the Windows seam reading the ownership: such a child is put in no job",
    ),
    (
        "src/procguard/mod.rs",
        "run_passthrough(",
        1,
        Outside::Definition,
        "the definition of the CLI passthrough",
    ),
    (
        "src/procguard/mod.rs",
        "spawn_detached(",
        1,
        Outside::Definition,
        "the definition of the detached spawn",
    ),
    (
        "src/build_cache.rs",
        ".output_locked(",
        1,
        Outside::Passthrough,
        "`waylode-rustc` asks the compiler cargo named for its version (`-vV`) and waits for it; \
         it is cargo's build step, in cargo's process group or job, and ends with the build",
    ),
    (
        "src/build_cache.rs",
        ".spawn_locked(",
        1,
        Outside::Passthrough,
        "`waylode-rustc` runs the compile it stands for: stdin and stdout inherited, stderr \
         forwarded as it arrives, waited for and its status returned, so cargo's own \
         interruption and jobserver reach it",
    ),
    (
        "src/build_cache.rs",
        ".status_locked(",
        1,
        Outside::Passthrough,
        "Windows only: `waylode-rustc` hands an invocation it does not cache to the compiler or \
         the person's own wrapper with inherited stdio and waits for it (Unix replaces itself \
         with `exec`)",
    ),
    (
        "src/hooks/git_wrapper.rs",
        ".status_locked(",
        1,
        Outside::Passthrough,
        "`waylode-hook git-wrapper`, off until chosen: runs the `git commit` it stands for with \
         inherited stdio, waits for it and returns its status, in the terminal's process group",
    ),
    (
        "src/hooks/git_wrapper.rs",
        ".output_locked(",
        3,
        Outside::Passthrough,
        "the same wrapper's short git calls around that commit (HEAD before and after, and the \
         session note, once more with a stand-in identity): each is waited for in the terminal's \
         process group and ends with the command",
    ),
    (
        "src/terminal/mod.rs",
        ".spawn_command(",
        1,
        Outside::Pty,
        "the terminal session's shell: `portable-pty` builds the process and its attribute \
         list, so no job is attached; console clients end with the pseudoconsole, and a \
         descendant that left that console survives a crash of the owner",
    ),
];

const OUTSIDE_TOKENS: &[&str] = &[
    ".spawn_command(",
    ".opener()",
    "spawn_detached(",
    "run_passthrough(",
    "run_person_launch(",
    "Ownership::PersonLaunched",
    ".spawn_locked(",
    // The path-style call (`LockedSpawn::spawn_locked(&mut command)`) has no
    // leading dot, so the method token above never sees it.
    "LockedSpawn::spawn_locked(",
    ".output_locked(",
    ".status_locked(",
    // `clippy.toml` bans the `std` spawn methods only, so a tokio child would
    // reach neither the ban nor the seam. None exists; naming the type keeps
    // the first one from arriving unclassified.
    "tokio::process::Command",
];

#[test]
fn every_child_creator_outside_the_seam_is_classified() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&root, &mut files);
    assert!(files.len() > 50, "only found {} files", files.len());
    let test_only = test_only_files(&root, &files);
    assert!(!test_only.is_empty(), "no test-only module files resolved");

    let mut found: BTreeMap<(String, &str), Vec<usize>> = BTreeMap::new();
    let mut scanned = 0usize;
    for file in &files {
        if test_only.contains(file) {
            continue;
        }
        let rel = file
            .trim_prefix(env!("CARGO_MANIFEST_DIR"))
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).expect("read source");
        let production = strip_test_items(&text);
        scanned += production.len();
        for (line_no, line) in &production {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for token in OUTSIDE_TOKENS {
                if line.contains(token) {
                    found
                        .entry((rel.clone(), token))
                        .or_default()
                        .push(*line_no);
                }
            }
        }
    }
    assert!(scanned > 10_000, "read only {scanned} production lines");

    let mut listed: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for (file, token, count, class, why) in OUTSIDE_THE_SEAM {
        assert!(
            OUTSIDE_TOKENS.contains(token),
            "{file}: {token} is not a token this scan looks for"
        );
        assert!(
            why.len() > 20,
            "{file} {token} ({class:?}) is listed without a reason"
        );
        assert!(
            listed.insert((file.to_string(), token), *count).is_none(),
            "{file} {token} is listed twice"
        );
    }
    let unlisted: Vec<String> = found
        .iter()
        .filter(|(site, _)| !listed.contains_key(*site))
        .map(|((file, token), lines)| format!("{file} {token} at lines {lines:?}"))
        .collect();
    assert!(
        unlisted.is_empty(),
        "these create a child outside `procguard::spawn`, or mark one as a person's, and \
         are not classified in OUTSIDE_THE_SEAM. Route the child through the seam as \
         `Ownership::Owned`, or list the site with the reason it may outlive Waylode:\n{}",
        unlisted.join("\n")
    );
    let drifted: Vec<String> = listed
        .iter()
        .filter_map(|((file, token), count)| {
            let lines = found
                .get(&(file.clone(), *token))
                .map_or(&[][..], Vec::as_slice);
            (lines.len() != *count).then(|| {
                format!(
                    "{file} {token}: listed {count}, found {} at {lines:?}",
                    lines.len()
                )
            })
        })
        .collect();
    assert!(
        drifted.is_empty(),
        "OUTSIDE_THE_SEAM no longer matches the source (a site was added, moved out or \
         removed; a listed site that no longer exists must be deleted):\n{}",
        drifted.join("\n")
    );
    // The one producer of a person's child is the runner; everything else
    // that says so is the seam reading it.
    let producers: Vec<&str> = OUTSIDE_THE_SEAM
        .iter()
        .filter(|(file, token, ..)| {
            *token == "Ownership::PersonLaunched" && *file != "src/procguard/mod.rs"
        })
        .map(|(file, ..)| *file)
        .collect();
    assert_eq!(producers, ["src/engine/process/runner.rs"]);
}

/// `creation_flags` is a setter, not an OR: a second call anywhere replaces
/// `CREATE_NO_WINDOW`, or the `CREATE_SUSPENDED` the seam sets while it puts an
/// owned child in its job. So only procguard may call it, on `std` or `tokio`
/// commands alike.
#[test]
fn creation_flags_are_set_only_by_procguard() {
    const SETTERS: &[(&str, usize, &str)] = &[
        (
            "src/procguard/mod.rs",
            3,
            "the seam: `hide_console` (CREATE_NO_WINDOW when there is no console), `prepare`'s \
             owned-child word (that | CREATE_SUSPENDED), and `spawn_locked_with_flags`, the one \
             place a caller's own flags (`spawn_outliving`'s CREATE_BREAKAWAY_FROM_JOB and its \
             retry without it, a test's DETACHED_PROCESS) are composed with the console flag",
        ),
        (
            "src/runner/transport/mod.rs",
            1,
            "the SSH runner's own `apply_no_window` (CREATE_NO_WINDOW, unconditionally), which \
             predates the seam's `hide_console`; the seam sets the word again at the spawn, so \
             this one adds nothing and is only kept so the SSH runner's builders are unchanged",
        ),
    ];
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&root, &mut files);
    assert!(files.len() > 50, "only found {} files", files.len());
    let test_only = test_only_files(&root, &files);
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for file in &files {
        if test_only.contains(file) {
            continue;
        }
        let rel = file
            .trim_prefix(env!("CARGO_MANIFEST_DIR"))
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file).expect("read source");
        let count = strip_test_items(&text)
            .iter()
            .filter(|(_, line)| {
                !line.trim_start().starts_with("//") && line.contains(".creation_flags(")
            })
            .count();
        if count > 0 {
            found.insert(rel, count);
        }
    }
    let expected: BTreeMap<String, usize> = SETTERS
        .iter()
        .map(|(file, count, _)| (file.to_string(), *count))
        .collect();
    assert_eq!(
        found, expected,
        "a new `creation_flags` call: it replaces the flags the seam relies on. Spawn \
         through `procguard::spawn` or `procguard::LockedSpawn`, whose seams \
         (`sys::hide_console`, `sys::prepare`) own the creation flags, or, to add \
         flags of your own, through `procguard::spawn_locked_with_flags`"
    );
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Whether a `#[cfg(...)]` attribute compiles its item only under test:
/// `cfg(test)`, or an `all(...)` with a bare `test` arm.
///
/// Never `any(...)` — `#[cfg(any(target_os = "macos", test))]` is production
/// code on macOS — and never `not(test)`, which is production only. Anything
/// this does not recognise is scanned as production, which can only make the
/// guards stricter.
fn cfg_requires_test(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(predicate) = compact
        .strip_prefix("#[cfg(")
        .and_then(|rest| rest.strip_suffix(")]"))
    else {
        return false;
    };
    if predicate == "test" {
        return true;
    }
    let Some(arms) = predicate
        .strip_prefix("all(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in arms.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                if &arms[start..i] == "test" {
                    return true;
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    &arms[start..] == "test"
}

/// The module name of an out-of-line declaration (`mod x;`, `pub(crate) mod
/// x;`), or `None` for anything else, inline modules included.
fn out_of_line_mod(line: &str) -> Option<&str> {
    let mut rest = line.trim();
    if let Some(after) = rest.strip_prefix("pub") {
        rest = after.trim_start();
        if rest.starts_with('(') {
            rest = rest[rest.find(')')? + 1..].trim_start();
        }
    }
    let name = rest.strip_prefix("mod ")?.strip_suffix(';')?.trim();
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')).then_some(name)
}

/// Files under `src/` that are compiled only under `cfg(test)`, though nothing
/// inside them says so.
///
/// An out-of-line test module (`#[cfg(test)] mod tests;`) is a separate file,
/// and its gate lives on the declaration in the parent: `strip_test_items`
/// removes that one line, and the file itself would otherwise be scanned as
/// production. Every module such a file declares is test-only too, cfg or not.
///
/// Resolution follows the compiler's rules, and fails loudly rather than
/// guessing: a test-only declaration that names no file, or a file the walk
/// never found, panics instead of silently exempting nothing — or the wrong
/// thing.
///
/// The exemption is by file, so it must not reach a file that production also
/// compiles: one declared both behind a test gate and by a plain `mod` is
/// production code, and claiming it here would take it out of the scan.
fn test_only_files(src_root: &Path, files: &[PathBuf]) -> BTreeSet<PathBuf> {
    let walked: BTreeSet<&PathBuf> = files.iter().collect();
    let mut test_only = BTreeSet::new();
    let mut pending: Vec<(PathBuf, bool)> = files.iter().map(|f| (f.clone(), false)).collect();
    while let Some((file, file_is_test)) = pending.pop() {
        let text = std::fs::read_to_string(&file).expect("read source");
        for decl in out_of_line_decls(&file, &text) {
            if !file_is_test && !decl.test_gated() {
                continue;
            }
            let resolved = locate_module(
                src_root,
                &file,
                decl.name,
                &decl.attrs,
                decl.inline.map(|(module, _)| module),
            )
            .unwrap_or_else(|| {
                panic!(
                    "{}: test-only `mod {};` resolves to no file",
                    file.display(),
                    decl.name
                )
            });
            // Build-script source that a test also includes is outside `src/`, so
            // no scan of `src/` could take it for production.
            if !resolved.starts_with(src_root) {
                continue;
            }
            assert!(
                walked.contains(&resolved),
                "{} declares test-only `mod {};` at {}, which the walk of \
                 src/ never found",
                file.display(),
                decl.name,
                resolved.display()
            );
            if test_only.insert(resolved.clone()) {
                pending.push((resolved, true));
            }
        }
    }

    // Only now that the closure is complete: before it, a test-only file's
    // own ungated `mod env;` would read as a production declaration.
    for file in files.iter().filter(|f| !test_only.contains(*f)) {
        let text = std::fs::read_to_string(file).expect("read source");
        for decl in out_of_line_decls(file, &text) {
            if decl.test_gated() {
                continue;
            }
            // A production declaration that names no file is the compiler's
            // error to report, not this scan's.
            let Some(target) = locate_module(
                src_root,
                file,
                decl.name,
                &decl.attrs,
                decl.inline.map(|(module, _)| module),
            ) else {
                continue;
            };
            assert!(
                !test_only.contains(&target),
                "{} is declared behind a test gate, and also by production \
                 `mod {};` in {}, so it compiles into production and must be \
                 scanned as production",
                target.display(),
                decl.name,
                file.display()
            );
        }
    }
    test_only
}

/// An out-of-line `mod name;` declaration and the attributes directly above it.
struct ModDecl<'a> {
    name: &'a str,
    attrs: Vec<&'a str>,
    /// The inline module the declaration sits in, when it is indented inside
    /// one, and whether that module is itself test-gated.
    inline: Option<(&'a str, bool)>,
}

impl ModDecl<'_> {
    /// Gated by its own attributes, or by the inline module around it.
    fn test_gated(&self) -> bool {
        self.attrs.iter().any(|a| cfg_requires_test(a))
            || self.inline.is_some_and(|(_, gated)| gated)
    }
}

/// The name of an inline module opened on `line` (`mod tests {`).
fn inline_mod(line: &str) -> Option<&str> {
    let mut rest = line.trim();
    if let Some(after) = rest.strip_prefix("pub") {
        rest = after.trim_start();
        if rest.starts_with('(') {
            rest = rest[rest.find(')')? + 1..].trim_start();
        }
    }
    let name = rest.strip_prefix("mod ")?.strip_suffix('{')?.trim();
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')).then_some(name)
}

/// Every out-of-line module declaration in `text`, with its attribute run.
/// Doc comments and blank lines between the attributes and the item are
/// passed over; any other line ends the run.
fn out_of_line_decls<'a>(file: &Path, text: &'a str) -> Vec<ModDecl<'a>> {
    let mut decls = Vec::new();
    let mut attrs: Vec<&str> = Vec::new();
    // The last inline module opened at column 0, which rustfmt guarantees is
    // where a top-level one starts: a declaration indented four spaces belongs
    // to it. Anything deeper stops the scan, as every nested one used to.
    let mut enclosing: Option<(&str, bool)> = None;
    for raw in text.lines() {
        let line = raw.trim_start();
        if line.starts_with("#[") {
            attrs.push(line);
            continue;
        }
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let item_attrs = std::mem::take(&mut attrs);
        if !raw.starts_with(char::is_whitespace) {
            if let Some(name) = inline_mod(line) {
                let gated = item_attrs.iter().any(|a| cfg_requires_test(a));
                enclosing = Some((name, gated));
                continue;
            }
        }
        let Some(name) = out_of_line_mod(line) else {
            continue;
        };
        // Nested in an inline module, the file sits under that module's
        // directory too. One level, under a module opened at column 0, is
        // placed; anything else could exempt — or fail to see — the wrong
        // file, so it stops the scan instead.
        let indent = raw.len() - line.len();
        let inline = if indent == 0 {
            None
        } else {
            assert!(
                indent == 4 && enclosing.is_some(),
                "{}: `{}` is an out-of-line module nested deeper than one \
                 inline module, which this resolver does not place; extend it \
                 rather than guess",
                file.display(),
                line.trim()
            );
            enclosing
        };
        decls.push(ModDecl {
            name,
            attrs: item_attrs,
            inline,
        });
    }
    decls
}

/// The file `mod name;` in `parent` refers to, by the compiler's rules: a
/// `#[path]` is relative to the declaring file's directory; otherwise a crate
/// root or `mod.rs` owns its own directory, and any other file a directory
/// named after its stem. `None` when no such file exists.
fn locate_module(
    src_root: &Path,
    parent: &Path,
    name: &str,
    attrs: &[&str],
    inline: Option<&str>,
) -> Option<PathBuf> {
    let dir = parent.parent().expect("a source file has a directory");
    let explicit = attrs.iter().find_map(|a| {
        let compact: String = a.chars().filter(|c| !c.is_whitespace()).collect();
        compact
            .strip_prefix("#[path=\"")?
            .strip_suffix("\"]")
            .map(str::to_owned)
    });
    if let Some(path) = explicit {
        let resolved = normalize(&dir.join(path));
        return resolved.is_file().then_some(resolved);
    }
    let stem = parent.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let crate_root = parent == src_root.join("lib.rs")
        || parent == src_root.join("main.rs")
        || dir == src_root.join("bin");
    let owned = if crate_root || stem == "mod" {
        dir.to_path_buf()
    } else {
        dir.join(stem)
    };
    // Inside an inline module the file sits under that module's directory too.
    let base = match inline {
        Some(module) => owned.join(module),
        None => owned,
    };
    [
        base.join(format!("{name}.rs")),
        base.join(name).join("mod.rs"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Folds `..` and `.` lexically, so a `#[path = "../x.rs"]` compares equal to
/// the path the directory walk produced for the same file.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Returns `(1-based line number, text)` for every line outside a test-only
/// item (see `cfg_requires_test`).
///
/// Brace-matched rather than "everything before the first `#[cfg(test)]`":
/// several modules here put production code *after* their test module, and a
/// truncating scan would report those files as clean without having read them.
fn strip_test_items(src: &str) -> Vec<(usize, &str)> {
    let lines: Vec<&str> = src.lines().collect();
    // Braces are counted in code only: a `'}'` or a "{" in a test is text, and
    // counting it ended a test module early or ran past its end.
    let code: String = slice_guard::blank_non_code(src).into_iter().collect();
    let code: Vec<&str> = code.lines().collect();
    let mut kept = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if cfg_requires_test(lines[i].trim()) {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim_start().starts_with("#[") {
                j += 1;
            }
            let mut depth: i32 = 0;
            let mut opened = false;
            while j < lines.len() {
                depth += code[j].matches('{').count() as i32;
                depth -= code[j].matches('}').count() as i32;
                if code[j].contains('{') {
                    opened = true;
                }
                if opened && depth <= 0 {
                    break;
                }
                // A `#[cfg(test)] use ...;` has no braces at all.
                if !opened && code[j].trim_end().ends_with(';') {
                    break;
                }
                j += 1;
            }
            i = j + 1;
            continue;
        }
        kept.push((i + 1, lines[i]));
        i += 1;
    }
    kept
}

/// The stripper is the load-bearing half of the check above: if it silently
/// swallowed production code, the scan would pass by not looking.
#[test]
fn the_test_stripper_keeps_production_code_on_both_sides_of_a_test_module() {
    let src = "fn before() {}\n\
               #[cfg(test)]\n\
               mod tests {\n\
               fn hidden() { let _ = 1; }\n\
               }\n\
               fn after() {}\n";
    let kept: Vec<&str> = strip_test_items(src).into_iter().map(|(_, l)| l).collect();
    assert_eq!(kept, vec!["fn before() {}", "fn after() {}"]);

    // Braces inside literals and comments are not the module's own.
    for text in [
        "let _ = s.find('}');",
        "let _ = s.find('{');",
        "let _ = \"}}\";",
        "let _ = r#\"{\"#;",
        "// }",
    ] {
        let src = format!(
            "fn before() {{}}\n#[cfg(test)]\nmod tests {{\n{text}\nfn hidden() {{}}\n}}\nfn after() {{}}\n"
        );
        let kept: Vec<&str> = strip_test_items(&src).into_iter().map(|(_, l)| l).collect();
        assert_eq!(kept, vec!["fn before() {}", "fn after() {}"], "{text}");
    }

    let attr = "#[cfg(test)]\nuse std::process::Command;\nfn after() {}\n";
    let kept: Vec<&str> = strip_test_items(attr).into_iter().map(|(_, l)| l).collect();
    assert_eq!(kept, vec!["fn after() {}"]);

    // `all(test, ...)` is test-only; `any(..., test)` is production on the
    // other arm and must stay in the scan.
    let all = "#[cfg(all(test, unix))]\nmod tests {\nfn hidden() {}\n}\nfn after() {}\n";
    let kept: Vec<&str> = strip_test_items(all).into_iter().map(|(_, l)| l).collect();
    assert_eq!(kept, vec!["fn after() {}"]);
    let any = "#[cfg(any(unix, test))]\nfn kept() {}\n";
    let kept: Vec<&str> = strip_test_items(any).into_iter().map(|(_, l)| l).collect();
    assert_eq!(kept, vec!["#[cfg(any(unix, test))]", "fn kept() {}"]);
}

#[test]
fn cfg_recognition_admits_only_test_only_predicates() {
    for attr in [
        "#[cfg(test)]",
        "#[cfg(all(test, unix))]",
        "#[cfg(all(unix, test))]",
        "#[cfg( all( not(windows), test ) )]",
    ] {
        assert!(cfg_requires_test(attr), "{attr} is test-only");
    }
    for attr in [
        "#[cfg(not(test))]",
        "#[cfg(any(target_os = \"macos\", test))]",
        "#[cfg(all(not(test), unix))]",
        "#[cfg(all(feature = \"test\", unix))]",
        "#[cfg(unix)]",
        "#[path = \"tests.rs\"]",
    ] {
        assert!(!cfg_requires_test(attr), "{attr} compiles into production");
    }

    assert_eq!(out_of_line_mod("mod tests;"), Some("tests"));
    assert_eq!(
        out_of_line_mod("pub(crate) mod test_support;"),
        Some("test_support")
    );
    assert_eq!(out_of_line_mod("pub mod env;"), Some("env"));
    assert_eq!(out_of_line_mod("mod tests {"), None);
    assert_eq!(out_of_line_mod("let module;"), None);
}

/// The resolver against the real tree, one fixture per rule it applies: a
/// `cfg(all(test, unix))` gate, a sibling `#[path]`, a `#[path]` climbing out
/// of `src/bin`, a non-`mod.rs` parent owning a stem directory, and the
/// transitive closure into a test-only file's own modules. If any of these
/// moved, the fixture is what to update — not the rule.
#[test]
fn test_only_module_files_resolve_by_the_compilers_rules() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&root, &mut files);
    let test_only = test_only_files(&root, &files);
    let rel: BTreeSet<String> = test_only
        .iter()
        .map(|f| f.trim_prefix(&root).to_string_lossy().replace('\\', "/"))
        .collect();
    for expected in [
        "lappi/tests.rs",
        "tasks/file_tasks_tests.rs",
        "workbench/intake_merge_tests.rs",
        "storage/hygiene/global/tests.rs",
        "test_support.rs",
        "test_support/env.rs",
    ] {
        assert!(
            rel.contains(expected),
            "{expected} is test-only; got {rel:?}"
        );
    }
    for production in [
        "lappi/mod.rs",
        "lib.rs",
        "bin/wayloded.rs",
        "engine/git_cli.rs",
        "engine/process/mod.rs",
        "engine/process/env.rs",
    ] {
        assert!(!rel.contains(production), "{production} is production code");
    }
}

/// A file reached through a test gate *and* a plain `mod` compiles into
/// production; exempting it would hide its spawns. Built in a scratch tree
/// because the real one has no such file, which is what makes the case easy
/// to break unnoticed.
#[test]
#[should_panic(expected = "compiles into production")]
fn a_file_production_also_declares_is_not_exempted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).expect("src dir");
    std::fs::write(
        src.join("lib.rs"),
        "#[cfg(test)]\n#[path = \"shared.rs\"]\nmod probe;\nmod shared;\n",
    )
    .expect("lib.rs");
    std::fs::write(src.join("shared.rs"), "pub fn f() {}\n").expect("shared.rs");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    test_only_files(&src, &files);
}
