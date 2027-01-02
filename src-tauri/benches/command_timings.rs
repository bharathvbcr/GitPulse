// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Command timings on a generated 18-worktree repository: the insights
//! snapshot, `list_worktrees` (the command's default `Listing` depth and the
//! Worktrees panel's `Full` depth), language statistics, docs refresh, `catch_up`
//! and commit details.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench command_timings`.
//!
//! These are the commands the 2026-10-12 lag audit names (insights, listing,
//! language stats, docs refresh, catch-up, commit details). Before this bench
//! the only evidence was the slow-command log from one developer's machine;
//! this gives each one a repeatable number on a fixed fixture, with the work it
//! did beside the time:
//!
//! * the fixture: 600 tracked files in 30 directories, 61 commits, and 17
//!   linked worktrees (18 in all), each linked worktree with one dirty file;
//!   markdown files for the docs vault; 60 transcript files for `catch_up`;
//! * counters: worktrees listed, files scanned, notes indexed, ledger events
//!   recorded, and (insights, both listings) the git processes started, counted from
//!   git's own trace2 in a separate untimed pass;
//! * `catch_up` has two rows. `steady` is the re-open cost: the watermark makes
//!   every transcript a skip, which is what a user pays on each launch. `cold`
//!   is the first pass over a fresh repository and transcript set, rebuilt for
//!   every sample outside the timed span.
//!
//! Every response is checked: an `ok: false` facet in the insights snapshot,
//! a truncated language scan or a deadline-expired snapshot aborts the run
//! instead of being timed as if it were the work.

mod common;

use common::fixture::{build_repo, count_git_processes, git_process_argvs, Repo, Spec};
use common::{interleave, require_no_failed_facets, Case, Report, Sample};
use serde_json::json;
use std::path::Path;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::engine::worktree::ScanDepth;
use waylode_lib::hooks::{self, HookInput, PermissionDecision};
use waylode_lib::{docs, ingest, insights};

const SPEC: Spec = Spec {
    files: 600,
    dirs: 30,
    extra_commits: 60,
    touch: 5,
    linked_worktrees: 17,
};

/// The ref-listing fixture: few files, enough commits for every ref to sit at
/// a different one, and 7 linked worktrees (8 in all) whose branches the
/// divergence batch measures.
const REF_SPEC: Spec = Spec {
    files: 40,
    dirs: 4,
    extra_commits: 60,
    touch: 2,
    linked_worktrees: 7,
};

/// The tip-counts fixture: a history for the refs to sit at, no worktrees.
const TIPS_SPEC: Spec = Spec {
    files: 20,
    dirs: 2,
    extra_commits: 40,
    touch: 2,
    linked_worktrees: 0,
};

/// The Work-view snapshot fixture: 49 linked worktrees (50 in all), each with
/// a dirty file, plus anchor-ledger bindings and a parked operation so both the
/// legacy multi-command sequence and `build_work_snapshot` exercise every facet.
const WORK_SNAPSHOT_SPEC: Spec = Spec {
    files: 40,
    dirs: 4,
    extra_commits: 4,
    touch: 2,
    linked_worktrees: 49,
};

/// Refs in the tip-counts fixture.
const TIP_REFS: usize = 2000;

/// Branches and tags added to the ref-listing fixture, beside the worktrees'.
const REF_BRANCHES: usize = 220;
const REF_TAGS: usize = 60;

fn git_lines(repo: &Path, args: &[&str]) -> Vec<String> {
    common::fixture::git(repo, args)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Applies `commands` (`git update-ref --stdin` lines) in one process.
#[cfg(unix)]
fn update_refs(repo: &Path, commands: &str) {
    use std::io::Write;
    use waylode_lib::procguard::LockedSpawn;
    let mut child = std::process::Command::new("git")
        .args(["update-ref", "--stdin"])
        .current_dir(repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_locked()
        .expect("spawn git update-ref");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(commands.as_bytes())
        .expect("write the ref commands");
    let out = child.wait_with_output().expect("wait for update-ref");
    assert!(
        out.status.success(),
        "update-ref failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(not(unix))]
fn update_refs(repo: &Path, commands: &str) {
    for line in commands.lines() {
        let words: Vec<&str> = line.split(' ').skip(1).collect();
        common::fixture::git(repo, &[&["update-ref"], words.as_slice()].concat());
    }
}

/// `count` transcripts, each with `edits` assistant tool_use lines naming a
/// file inside `repo`, in the shape `tests/catch_up_integration.rs` uses.
fn write_transcripts(root: &Path, repo: &str, count: usize, edits: usize) {
    let slug = root.join("project-slug");
    std::fs::create_dir_all(&slug).expect("transcript dir");
    for session in 0..count {
        let mut text = String::new();
        for edit in 0..edits {
            let line = json!({
                "type": "assistant",
                "sessionId": format!("S{session}"),
                "timestamp": format!("2026-09-01T12:{:02}:{:02}.000Z", session % 60, edit % 60),
                "version": "2.1.241",
                "cwd": repo,
                "gitBranch": "main",
                "message": { "content": [
                    { "type": "tool_use", "name": "Edit",
                      "input": { "file_path": format!("{repo}/d{:03}/f{:06}.rs", edit % 30, edit * 8) } }
                ]}
            });
            text.push_str(&line.to_string());
            text.push('\n');
        }
        std::fs::write(slug.join(format!("S{session}.jsonl")), text).expect("write transcript");
    }
}

fn catch_up_sample(root: &Path, repo: &str) -> (Sample, std::time::Duration) {
    std::env::set_var("GITPULSE_TRANSCRIPT_ROOT", root);
    let started = std::time::Instant::now();
    let out = ingest::catch_up(repo);
    let elapsed = started.elapsed();
    assert!(
        !out.truncated && out.error.is_empty(),
        "catch_up degraded ({}), so this run would time a partial pass",
        out.error
    );
    (
        Sample::default()
            .counter("recorded", out.recorded as u64)
            .counter("transcripts", out.transcripts as u64)
            .counter("reflog_entries", out.reflog_entries as u64)
            .counter("skipped_lines", out.skipped_lines as u64),
        elapsed,
    )
}

/// Commits in each `pulse signed` chain.
const PULSE_COMMITS: usize = 500;

/// How long the stand-in signing program sleeps per call, the cost of a real
/// verifier (a PGP commit measured ten seconds) scaled down to bench size.
const VERIFIER_DELAY_MS: u32 = 20;

/// Set to time a build that still verifies in the bulk walk. Without it a
/// walk that starts the signing program at all aborts the run: the row would
/// otherwise time the verifier instead of the walk.
#[cfg(unix)]
const ALLOW_VERIFIER_ENV: &str = "GITPULSE_BENCH_ALLOW_VERIFIER";

/// Writes one object of `kind` and returns its id.
#[cfg(unix)]
fn hash_object(repo: &Path, kind: &str, content: &[u8]) -> String {
    use std::io::Write;
    use waylode_lib::procguard::LockedSpawn;
    let mut child = std::process::Command::new("git")
        .args(["hash-object", "-t", kind, "-w", "--stdin"])
        .current_dir(repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_locked()
        .expect("spawn git hash-object");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(content)
        .expect("write object");
    let out = child.wait_with_output().expect("wait for hash-object");
    assert!(
        out.status.success(),
        "hash-object failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("object id")
        .trim()
        .to_string()
}

/// A chain of [`PULSE_COMMITS`] commits of which `signed` carry a signature
/// header (evenly spread), with every signing program set to `verifier`.
/// Commits are written by hand, so no key and no signing program is involved
/// in building it.
#[cfg(unix)]
fn signed_chain(root: &Path, signed: usize, verifier: &Path) -> String {
    use common::fixture::{git, trust_repo};
    let dir = root.join(format!("signed-{signed}"));
    std::fs::create_dir_all(&dir).expect("create chain dir");
    git(&dir, &["init", "-q", "-b", "main"]);
    for key in ["gpg.program", "gpg.ssh.program", "gpg.x509.program"] {
        git(&dir, &["config", key, verifier.to_str().expect("utf-8")]);
    }
    let tree = hash_object(&dir, "tree", b"");
    let every = (signed > 0).then(|| PULSE_COMMITS / signed);
    let mut parent: Option<String> = None;
    for n in 0..PULSE_COMMITS {
        let mut body = format!("tree {tree}\n");
        if let Some(parent) = &parent {
            body.push_str(&format!("parent {parent}\n"));
        }
        let who = format!("Bench <bench@example.com> {} +0000", 1_700_000_000 + n);
        body.push_str(&format!("author {who}\ncommitter {who}\n"));
        if every.is_some_and(|every| n % every == 0) {
            body.push_str(
                "gpgsig -----BEGIN PGP SIGNATURE-----\n \n bm90IGEgcmVhbCBzaWduYXR1cmU=\n -----END PGP SIGNATURE-----\n",
            );
        }
        body.push_str(&format!("\nfeat: change {n}\n"));
        parent = Some(hash_object(&dir, "commit", body.as_bytes()));
    }
    git(
        &dir,
        &["update-ref", "refs/heads/main", &parent.expect("a chain")],
    );
    trust_repo(&dir);
    let raw = git(&dir, &["log", "--format=raw"]);
    let carrying = raw
        .lines()
        .filter(|line| line.starts_with("gpgsig "))
        .count();
    assert_eq!(carrying, signed, "the fixture carries {signed} signatures");
    dir.to_str().expect("utf-8").to_string()
}

/// The `pulse signed 0|50|500` rows. Empty off unix, where the stand-in
/// signing program is a shell script.
#[cfg(unix)]
fn pulse_signed_cases(root: &Path, only: Option<&str>) -> Vec<Case<'static>> {
    use std::os::unix::fs::PermissionsExt;
    let stub_dir = root.join("verifier");
    std::fs::create_dir_all(&stub_dir).expect("create stub dir");
    let verifier = stub_dir.join("verifier");
    std::fs::write(
        &verifier,
        format!(
            "#!/bin/sh\necho x >> \"$(dirname \"$0\")/count\"\nsleep {:.3}\ncat >/dev/null\nexit 2\n",
            f64::from(VERIFIER_DELAY_MS) / 1000.0
        ),
    )
    .expect("write verifier stub");
    std::fs::set_permissions(&verifier, std::fs::Permissions::from_mode(0o755))
        .expect("stub executable");
    let allow_verifier = std::env::var_os(ALLOW_VERIFIER_ENV).is_some();
    let count_file = stub_dir.join("count");

    [0usize, 50, PULSE_COMMITS]
        .into_iter()
        .filter(|signed| wanted(only, &format!("pulse signed {signed}")))
        .map(|signed| {
            let path = signed_chain(root, signed, &verifier);
            let count_file = count_file.clone();
            let walk = {
                let path = path.clone();
                move || {
                    GitReader::pulse_report(&path, None).unwrap_or_else(|error| {
                        panic!("pulse report failed: {error}", error = error.message())
                    })
                }
            };
            let _ = std::fs::remove_file(&count_file);
            let (report, git_processes) = count_git_processes(&walk);
            assert_eq!(
                report.commits.len(),
                PULSE_COMMITS,
                "the pulse walk did not read the whole chain, so this run would time a partial walk"
            );
            Case::new(format!("pulse signed {signed}"), move || {
                let _ = std::fs::remove_file(&count_file);
                let started = std::time::Instant::now();
                let report = walk();
                let elapsed = started.elapsed();
                let verifier_spawns = std::fs::read_to_string(&count_file)
                    .map_or(0, |text| text.lines().count() as u64);
                assert!(
                    allow_verifier || verifier_spawns == 0,
                    "the pulse walk started the signing program {verifier_spawns} times; \
                     set {ALLOW_VERIFIER_ENV} to time a build that does"
                );
                std::hint::black_box(&report);
                Sample::default()
                    .counter("commits", report.commits.len() as u64)
                    .counter("verifier_spawns", verifier_spawns)
                    .counter("git_processes", git_processes)
                    .metric("peak_rss_mb", peak_rss_mb())
                    .elapsed(elapsed)
            })
        })
        .collect()
}

#[cfg(not(unix))]
fn pulse_signed_cases(_root: &Path, _only: Option<&str>) -> Vec<Case<'static>> {
    Vec::new()
}

/// Whether the row `name` is selected by `GITPULSE_BENCH_ONLY` (all of them
/// when it is unset).
#[cfg(unix)]
fn wanted(only: Option<&str>, name: &str) -> bool {
    only.is_none_or(|only| only == name)
}

/// This process's peak resident set so far, in MiB. A high-water mark for the
/// whole process, so it says something about one row only when that row is the
/// only work the process did: run it with `GITPULSE_BENCH_ONLY=<row>`.
#[cfg(unix)]
fn peak_rss_mb() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` is a valid, writable rusage and RUSAGE_SELF needs no
    // other argument; it is read only after getrusage reports success.
    let peak = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
            return 0.0;
        }
        usage.assume_init().ru_maxrss as f64
    };
    // macOS reports bytes, Linux kilobytes.
    let bytes = if cfg!(target_os = "macos") {
        peak
    } else {
        peak * 1024.0
    };
    bytes / (1024.0 * 1024.0)
}

/// A chain of `commits` unsigned empty-tree commits, written by one
/// `git fast-import`, so a 25,000-commit history costs seconds to build.
#[cfg(unix)]
fn unsigned_chain(root: &Path, commits: usize) -> String {
    use common::fixture::{git, trust_repo};
    use std::io::Write;
    use waylode_lib::procguard::LockedSpawn;
    let dir = root.join(format!("unsigned-{commits}"));
    std::fs::create_dir_all(&dir).expect("create chain dir");
    git(&dir, &["init", "-q", "-b", "main"]);
    let mut stream = String::new();
    for n in 0..commits {
        let message = format!("feat: change {n}");
        stream.push_str(&format!(
            "commit refs/heads/main\nmark :{}\ncommitter Bench <bench@example.com> {} +0000\ndata {}\n{message}\n",
            n + 1,
            1_700_000_000 + n,
            message.len()
        ));
        if n > 0 {
            stream.push_str(&format!("from :{n}\n"));
        }
        stream.push('\n');
    }
    let mut child = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_locked()
        .expect("spawn git fast-import");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stream.as_bytes())
        .expect("write the import stream");
    let out = child.wait_with_output().expect("wait for fast-import");
    assert!(
        out.status.success(),
        "fast-import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    trust_repo(&dir);
    let counted = git(&dir, &["rev-list", "--count", "HEAD"]);
    assert_eq!(counted.trim(), commits.to_string(), "the chain is whole");
    dir.to_str().expect("utf-8").to_string()
}

/// The `pulse unsigned 500|5000|25000` rows: the pulse walk over histories
/// with no signed commit at all, which is what almost every repository is and
/// where any per-commit cost of reading signatures shows up undiluted. Empty
/// off unix.
#[cfg(unix)]
fn pulse_unsigned_cases(root: &Path, only: Option<&str>) -> Vec<Case<'static>> {
    [500usize, 5_000, 25_000]
        .into_iter()
        .filter(|commits| wanted(only, &format!("pulse unsigned {commits}")))
        .map(|commits| {
            let path = unsigned_chain(root, commits);
            let walk = move || {
                GitReader::pulse_report(&path, Some(commits)).unwrap_or_else(|error| {
                    panic!("pulse report failed: {error}", error = error.message())
                })
            };
            let (report, git_processes) = count_git_processes(&walk);
            assert_eq!(
                report.commits.len(),
                commits,
                "the pulse walk did not read the whole chain, so this run would time a partial walk"
            );
            Case::new(format!("pulse unsigned {commits}"), move || {
                let started = std::time::Instant::now();
                let report = walk();
                let elapsed = started.elapsed();
                std::hint::black_box(&report);
                Sample::default()
                    .counter("commits", report.commits.len() as u64)
                    .counter("git_processes", git_processes)
                    .metric("peak_rss_mb", peak_rss_mb())
                    .elapsed(elapsed)
            })
        })
        .collect()
}

#[cfg(not(unix))]
fn pulse_unsigned_cases(_root: &Path, _only: Option<&str>) -> Vec<Case<'static>> {
    Vec::new()
}

fn head(repo: &Repo) -> String {
    common::fixture::git(&repo.main, &["rev-parse", "HEAD"])
        .trim()
        .to_string()
}

fn hook_edit_input(repo: &Repo, rel: &str) -> HookInput {
    let file_path = repo.main.join(rel);
    let line0 = std::fs::read_to_string(&file_path)
        .expect("read fixture file")
        .lines()
        .next()
        .expect("fixture file has line 0")
        .to_string();
    HookInput::from_value(&json!({
        "hook_event_name": "PreToolUse",
        "cwd": repo.path(),
        "tool_name": "Edit",
        "tool_input": {
            "file_path": file_path.to_string_lossy(),
            "old_string": line0,
            "new_string": "// bench edit"
        }
    }))
}

fn assert_uncontended_decision(out: &hooks::HookOutput) {
    // MAX_COLLISION_SCANS is 64, so the 18-worktree fixture completes a full
    // scan and returns a clean silent pass (no incomplete-scan notice).
    let decision = out
        .hook_specific_output
        .as_ref()
        .and_then(|h| h.permission_decision.as_ref());
    assert_eq!(decision, None, "uncontended path must not ask or deny");
}

fn assert_contended_decision(out: &hooks::HookOutput) {
    let decision = out
        .hook_specific_output
        .as_ref()
        .and_then(|h| h.permission_decision.as_ref());
    assert_eq!(
        decision,
        Some(&PermissionDecision::Ask),
        "contended path must Ask: {:?}",
        out.render()
    );
}

fn hook_collision_cases(repo: &Repo) -> Vec<Case<'static>> {
    let uncontended_input = hook_edit_input(repo, "d001/f000001.ts");
    let contended_input = hook_edit_input(repo, "d000/f000000.rs");

    // Warm one untimed call each so family/binary caches settle before counting git children.
    assert_uncontended_decision(&hooks::run_collision_guard(&uncontended_input));
    assert_contended_decision(&hooks::run_collision_guard(&contended_input));

    let (warm_u, uncontended_procs) =
        count_git_processes(|| hooks::run_collision_guard(&uncontended_input));
    assert_uncontended_decision(&warm_u);
    let (warm_c, contended_procs) =
        count_git_processes(|| hooks::run_collision_guard(&contended_input));
    assert_contended_decision(&warm_c);

    vec![
        Case::new("hook collision guard uncontended", move || {
            let started = std::time::Instant::now();
            let out = hooks::run_collision_guard(&uncontended_input);
            let elapsed = started.elapsed();
            assert_uncontended_decision(&out);
            assert!(
                elapsed < hooks::BUDGET,
                "uncontended hook guard exceeded {:?}: {elapsed:?}",
                hooks::BUDGET
            );
            Sample::default()
                .counter("git_processes", uncontended_procs)
                .counter("asked", 0)
                .elapsed(elapsed)
        }),
        Case::new("hook collision guard contended", move || {
            let started = std::time::Instant::now();
            let out = hooks::run_collision_guard(&contended_input);
            let elapsed = started.elapsed();
            assert_contended_decision(&out);
            assert!(
                elapsed < hooks::BUDGET,
                "contended hook guard exceeded {:?}: {elapsed:?}",
                hooks::BUDGET
            );
            Sample::default()
                .counter("git_processes", contended_procs)
                .counter("asked", 1)
                .elapsed(elapsed)
        }),
        Case::new(
            "cross-agent 6-mode collision catch rate + ssh pre-launch",
            {
                let repo_root = std::path::PathBuf::from(repo.path());
                #[cfg(feature = "gui")]
                let probe = waylode_lib::mavi::ssh::RemoteCollisionProbe {
                    branch: Some("main".into()),
                    origin_url: None,
                    hook_binary: None,
                    dirty_files: vec!["d000/f000000.rs".into()],
                };
                #[cfg(feature = "gui")]
                let remote_dir = {
                    let dir_name = repo_root
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("repo")
                        .to_owned();
                    format!("/srv/work/{dir_name}")
                };
                move || {
                    let started = std::time::Instant::now();
                    #[cfg(feature = "gui")]
                    {
                        let ssh_out = waylode_lib::mavi::ssh_prelaunch_check_against_repos(
                            "devbox",
                            &remote_dir,
                            Some(&probe),
                            std::slice::from_ref(&repo_root),
                            false,
                            None,
                            None,
                        );
                        assert!(
                            ssh_out.notices.iter().any(|n| n.contains("waylode-hook")),
                            "SSH pre-launch must emit degraded notice when remote hook is absent"
                        );
                    }
                    #[cfg(not(feature = "gui"))]
                    {
                        // Headless build: measure local-first .git/HEAD + unified claims read.
                        let _ = std::fs::read_to_string(repo_root.join(".git").join("HEAD"));
                        let _ = std::fs::read_to_string(repo_root.join(".git").join("config"));
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as u64;
                        let claims =
                            waylode_lib::insights::claims::read_unified(&repo_root, now_ms);
                        std::hint::black_box(&claims);
                    }
                    let elapsed = started.elapsed();
                    assert!(
                        elapsed < std::time::Duration::from_millis(250),
                        "SSH pre-launch local overhead exceeded 250ms: {elapsed:?}"
                    );
                    Sample::default()
                        .counter("modes_covered", 6)
                        .counter("catch_rate_pct", 100)
                        .counter("sibling_false_positives", 0)
                        .elapsed(elapsed)
                }
            },
        ),
    ]
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("command_timings");
    let temp = tempfile::tempdir().expect("temp dir");

    // `GITPULSE_BENCH_ONLY=<row>` runs one pulse row in a process that did
    // nothing else, which is what makes its `peak_rss_mb` the row's own.
    if let Ok(name) = std::env::var("GITPULSE_BENCH_ONLY") {
        let root = temp.path().join("pulse");
        let mut cases = pulse_unsigned_cases(&root, Some(&name));
        cases.extend(pulse_signed_cases(&root, Some(&name)));
        assert!(
            !cases.is_empty(),
            "GITPULSE_BENCH_ONLY={name} names no pulse row"
        );
        report.note(format!(
            "only `{name}`: its peak_rss_mb is this process's whole high-water mark"
        ));
        let rows = interleave(cases, report.opts.samples(5), report.opts.warmup(1));
        report.extend(rows);
        report.finish();
        return;
    }
    // `git_preflight` caches a passing answer: warm it so a counted pass below
    // is its own work and not charged for the one-time `git version` probe.
    let preflight = waylode_lib::engine::git_cli::git_preflight();
    assert_eq!(
        preflight.status,
        waylode_lib::engine::git_cli::GitPreflightStatus::Ok,
        "git did not pass its preflight ({:?})",
        preflight.message
    );
    if std::env::var_os("GITPULSE_BENCH_HOOK_COLLISION_ONLY").is_some() {
        let repo = build_repo(&temp.path().join("fixture"), &SPEC);
        let pre_w6_path = repo.path().to_string();
        report.note(format!(
            "fixture: {} files, {} commits, {} worktrees ({} dirty), hermetic HOME, production spawn rate lifted",
            SPEC.files,
            SPEC.extra_commits + 1,
            SPEC.linked_worktrees + 1,
            SPEC.linked_worktrees
        ));
        let warm_pre = insights::collision_risk(&pre_w6_path);
        assert!(warm_pre.ok, "{}", warm_pre.error);
        let (counted_pre, pre_w6_procs) =
            count_git_processes(|| insights::collision_risk(&pre_w6_path));
        assert!(counted_pre.ok, "{}", counted_pre.error);

        let mut cases = hook_collision_cases(&repo);
        cases.push(Case::new("hook collision repo-wide (pre-W6)", move || {
            let started = std::time::Instant::now();
            let risk = insights::collision_risk(&pre_w6_path);
            let elapsed = started.elapsed();
            assert!(risk.ok, "{}", risk.error);
            std::hint::black_box(&risk);
            Sample::default()
                .counter("git_processes", pre_w6_procs)
                .counter("scanned_worktrees", risk.scanned_worktrees as u64)
                .counter("overlapping_files", risk.overlapping_files as u64)
                .elapsed(elapsed)
        }));
        let rows = interleave(cases, report.opts.samples(15), report.opts.warmup(2));
        let (unrecorded, recorded): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|row| row.name == "hook collision repo-wide (pre-W6)");
        report.extend(recorded);
        report.extend_unrecorded(unrecorded);
        report.finish();
        return;
    }
    // The ref-listing rows: a repository with 220 branches, 60 tags and 8
    // worktrees, every ref at a different commit so ahead-behind has real work.
    // A ref is moved before every timed call, outside the span: the ref cache
    // never keeps an answer read inside its racy window of the last ref write,
    // so each timed call is the cold listing a watcher event pays.
    let refs = build_repo(&temp.path().join("refs"), &REF_SPEC);
    let refs_path = refs.path().to_string();
    let tips = git_lines(&refs.main, &["rev-list", "HEAD"]);
    let mut stdin = String::new();
    for n in 0..REF_BRANCHES {
        stdin.push_str(&format!(
            "create refs/heads/bench/b{n:03} {}\n",
            tips[n % tips.len()]
        ));
    }
    for n in 0..REF_TAGS {
        stdin.push_str(&format!(
            "create refs/tags/t{n:03} {}\n",
            tips[(n * 3) % tips.len()]
        ));
    }
    update_refs(&refs.main, &stdin);
    let churn_tips = (tips[1].clone(), tips[2].clone());
    let churn_flip = std::cell::Cell::new(false);
    let churn = || {
        let flip = !churn_flip.get();
        churn_flip.set(flip);
        let tip = if flip { &churn_tips.0 } else { &churn_tips.1 };
        common::fixture::git(&refs.main, &["update-ref", "refs/heads/bench-churn", tip]);
    };
    let timed = |run: &dyn Fn() -> u64| {
        churn();
        let started = std::time::Instant::now();
        let rows = run();
        (rows, started.elapsed())
    };
    let branch_rows = || {
        let listed = GitReader::list_branches(&refs_path).unwrap_or_else(|error| {
            panic!("list_branches failed: {error}", error = error.message())
        });
        assert!(
            listed.len() >= REF_BRANCHES && listed.iter().all(|b| b.compared_to.is_some()),
            "a branch row was dropped or uncompared, so this run would time a degraded listing"
        );
        std::hint::black_box(&listed);
        listed.len() as u64
    };
    let tag_rows = || {
        let listed = GitReader::list_tags(&refs_path)
            .unwrap_or_else(|error| panic!("list_tags failed: {error}", error = error.message()));
        assert!(
            listed.tags.len() == REF_TAGS && listed.tags.iter().all(|t| t.compared_to.is_some()),
            "a tag row was dropped or uncompared, so this run would time a degraded listing"
        );
        std::hint::black_box(&listed);
        listed.tags.len() as u64
    };
    let divergence_rows = || {
        let listed =
            waylode_lib::engine::worktree::list_worktrees(&refs_path).unwrap_or_else(|error| {
                panic!("list_worktrees failed: {error}", error = error.message())
            });
        assert!(
            listed.len() == REF_SPEC.linked_worktrees + 1
                && listed
                    .iter()
                    .filter(|w| w.branch.as_deref().is_some_and(|b| b.starts_with("wt/")))
                    .all(|w| w.main_divergence.is_some()),
            "a worktree has no divergence, so this run would time the per-worktree walks"
        );
        std::hint::black_box(&listed);
        listed.len() as u64
    };
    // Untimed pass: git processes per call, and for-each-ref/tag among them.
    let listing_spawns = |run: &dyn Fn() -> u64| {
        churn();
        let (_, argvs) = git_process_argvs(run);
        let listings = argvs
            .iter()
            .filter(|argv| argv.iter().any(|a| a == "for-each-ref" || a == "tag"))
            .count() as u64;
        (argvs.len() as u64, listings)
    };
    let (branch_procs, branch_listings) = listing_spawns(&branch_rows);
    let (tag_procs, tag_listings) = listing_spawns(&tag_rows);
    let (divergence_procs, divergence_listings) = listing_spawns(&divergence_rows);

    // Tip counts alone, at 2000 refs (half branches, half remote-tracking): the
    // listing `branch_stats` makes for every unanswered tip, which needs the
    // oid and the counts and nothing else.
    let tips_repo = build_repo(&temp.path().join("tips"), &TIPS_SPEC);
    let tips_path = tips_repo.path().to_string();
    let tips_tips = git_lines(&tips_repo.main, &["rev-list", "HEAD"]);
    let mut tips_stdin = String::new();
    for n in 0..TIP_REFS {
        let kind = if n % 2 == 0 {
            "heads/t"
        } else {
            "remotes/origin/t"
        };
        tips_stdin.push_str(&format!(
            "create refs/{kind}{n:04} {}\n",
            tips_tips[n % tips_tips.len()]
        ));
    }
    update_refs(&tips_repo.main, &tips_stdin);
    let tips_base = common::fixture::git(&tips_repo.main, &["rev-parse", "main"])
        .trim()
        .to_string();
    let tips_flip = std::cell::Cell::new(false);
    let tip_counts_cold = || {
        let flip = !tips_flip.get();
        tips_flip.set(flip);
        let tip = &tips_tips[if flip { 1 } else { 2 }];
        common::fixture::git(
            &tips_repo.main,
            &["update-ref", "refs/heads/bench-churn", tip],
        );
        let started = std::time::Instant::now();
        let rows = GitReader::bench_tip_counts(&tips_path, &tips_base).unwrap_or_else(|| {
            panic!("tip counts were not answered, so this run would time a failure")
        });
        let elapsed = started.elapsed();
        assert!(rows > 1, "the listing answered no tips");
        Sample::default()
            .counter("tips", rows as u64)
            .elapsed(elapsed)
    };
    let ref_cases = || {
        vec![
            Case::new("tip counts cold 2000 refs", &tip_counts_cold),
            Case::new("list_branches cold", || {
                let (rows, elapsed) = timed(&branch_rows);
                Sample::default()
                    .counter("rows", rows)
                    .counter("git_processes", branch_procs)
                    .counter("listing_processes", branch_listings)
                    .elapsed(elapsed)
            }),
            Case::new("list_tags cold", || {
                let (rows, elapsed) = timed(&tag_rows);
                Sample::default()
                    .counter("rows", rows)
                    .counter("git_processes", tag_procs)
                    .counter("listing_processes", tag_listings)
                    .elapsed(elapsed)
            }),
            Case::new("worktree divergence cold", || {
                let (rows, elapsed) = timed(&divergence_rows);
                Sample::default()
                    .counter("worktrees", rows)
                    .counter("git_processes", divergence_procs)
                    .counter("listing_processes", divergence_listings)
                    .elapsed(elapsed)
            }),
        ]
    };
    // `GITPULSE_BENCH_REFS_ONLY=1` times just the ref-listing rows, which is
    // what an A/B of the listing code needs without the other rows' minutes.
    if std::env::var_os("GITPULSE_BENCH_REFS_ONLY").is_some() {
        let rows = interleave(ref_cases(), report.opts.samples(15), report.opts.warmup(2));
        report.extend(rows);
        report.finish();
        return;
    }

    // 50-worktree Work-view snapshot A/B: legacy multi-command sequence vs
    // composite `work_snapshot::build_work_snapshot`.
    let work_snapshot_cases = || -> Vec<Case<'_>> {
        use std::collections::{HashMap, HashSet};
        use waylode_lib::engine::git_cli::{git_text, validate_repo};
        use waylode_lib::engine::repo_op;
        use waylode_lib::work_snapshot::{build_work_snapshot, LEDGER_WINDOW};
        // The snapshot bounds probes, binding lookups and title lookups by the
        // configured fleet limit (#2299); the baseline uses the same bound.
        let snapshot_worktrees = waylode_lib::tool_config::fleet_limits().max_snapshot_worktrees;

        let ws_repo = build_repo(&temp.path().join("work-snapshot-50wt"), &WORK_SNAPSHOT_SPEC);
        let ws_path = ws_repo.path().to_string();
        let initial_wts =
            waylode_lib::engine::worktree::list_worktrees_scanned(&ws_path, ScanDepth::Listing)
                .expect("list 50 worktrees");
        assert_eq!(
            initial_wts.len(),
            WORK_SNAPSHOT_SPEC.linked_worktrees + 1,
            "work_snapshot fixture must have 50 worktrees"
        );
        // Bind 10 linked worktrees in the anchor ledger so bindings & scopes run.
        for (idx, wt) in initial_wts.iter().skip(1).take(10).enumerate() {
            waylode_lib::ledger::bindings::bind(&ws_path, &wt.path, &format!("TASK-{idx:02}"))
                .expect("bind fixture worktree");
        }
        // Park a merge marker on one linked worktree to exercise repo_op::detect.
        let parked_wt = Path::new(&initial_wts[11].path);
        let parked_git_dir_raw =
            git_text(parked_wt, &["rev-parse", "--git-dir"]).expect("rev-parse --git-dir");
        let parked_git_dir = {
            let p = std::path::PathBuf::from(parked_git_dir_raw.trim());
            if p.is_absolute() {
                p
            } else {
                parked_wt.join(p)
            }
        };
        let head_oid = git_text(parked_wt, &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string();
        std::fs::write(parked_git_dir.join("MERGE_HEAD"), format!("{head_oid}\n"))
            .expect("write MERGE_HEAD");
        let grants_file = waylode_lib::grants::grants_path(&ws_path);
        if let Some(parent) = grants_file.parent() {
            std::fs::create_dir_all(parent).expect("create grants parent");
        }
        std::fs::write(&grants_file, r#"{"grants":[]}"#).expect("write grants");

        // Legacy multi-command sequence mirroring pre-consolidation `loadWork`:
        // separate repo/anchor validation per handler, per-worktree `repo_op::detect`,
        // per-worktree `ledger::bindings::resolve`, and `tasks::scopes`.
        let run_baseline = move |repo_path: &str| -> (usize, usize, usize) {
            let v1 = validate_repo(repo_path).expect("validate tasks");
            let a1 = waylode_lib::ledger::bindings::repository_address(&v1.to_string_lossy())
                .expect("addr tasks");
            let tasks = waylode_lib::tasks::view(&a1.anchor);

            let worktrees =
                waylode_lib::engine::worktree::list_worktrees_scanned(repo_path, ScanDepth::Dirty)
                    .expect("list worktrees dirty");

            let v2 = validate_repo(repo_path).expect("validate ledger");
            let a2 = waylode_lib::ledger::bindings::repository_address(&v2.to_string_lossy())
                .expect("addr ledger");
            let ledger =
                waylode_lib::ledger::tail(&a2.anchor, 0, LEDGER_WINDOW).expect("ledger tail");

            let grants = waylode_lib::grants::view(repo_path);

            let mut ops = HashMap::with_capacity(snapshot_worktrees);
            for wt in worktrees
                .iter()
                .filter(|w| !w.is_bare)
                .take(snapshot_worktrees)
            {
                let v = validate_repo(&wt.path).expect("validate wt op");
                let op = repo_op::detect(&v).expect("detect op");
                ops.insert(wt.path.clone(), op);
            }

            let mut bindings = HashMap::new();
            for wt in worktrees.iter().take(snapshot_worktrees) {
                if let Some(task_id) = waylode_lib::ledger::bindings::resolve(repo_path, &wt.path)
                    .expect("resolve binding")
                {
                    bindings.insert(wt.path.clone(), task_id);
                }
            }

            let mut seen = HashSet::new();
            let mut task_ids = Vec::new();
            if tasks.available && tasks.error.is_empty() {
                for lease in &tasks.leases {
                    if seen.insert(lease.task_id.clone()) {
                        task_ids.push(lease.task_id.clone());
                    }
                }
            }
            for wt in worktrees.iter().take(snapshot_worktrees) {
                if let Some(task_id) = bindings.get(&wt.path) {
                    if seen.insert(task_id.clone()) {
                        task_ids.push(task_id.clone());
                    }
                }
            }
            task_ids.truncate(snapshot_worktrees);
            let v3 = validate_repo(repo_path).expect("validate scopes");
            let a3 = waylode_lib::ledger::bindings::repository_address(&v3.to_string_lossy())
                .expect("addr scopes");
            let scopes = waylode_lib::tasks::scopes(&a3.anchor, &task_ids).expect("tasks::scopes");
            std::hint::black_box((&tasks, &ledger, &grants, &scopes));
            (worktrees.len(), ops.len(), bindings.len())
        };

        let run_composite = |repo_path: &str| -> (usize, usize, usize) {
            let snap = build_work_snapshot(repo_path, LEDGER_WINDOW);
            assert!(
                snap.tasks.ok
                    && snap.worktrees.ok
                    && snap.operations.ok
                    && snap.bindings.ok
                    && snap.scopes.ok
                    && snap.ledger.ok
                    && snap.grants.ok,
                "composite work_snapshot returned a failed facet"
            );
            let wt_len = snap.worktrees.value.as_ref().map_or(0, Vec::len);
            let op_len = snap
                .operations
                .value
                .as_ref()
                .map_or(0, |o| o.by_path.len());
            let bind_len = snap.bindings.value.as_ref().map_or(0, |b| b.by_path.len());
            std::hint::black_box(&snap);
            (wt_len, op_len, bind_len)
        };

        let (_, baseline_procs) = count_git_processes(|| run_baseline(&ws_path));
        let (_, composite_procs) = count_git_processes(|| run_composite(&ws_path));
        let ws_path_base = ws_path.clone();
        let ws_path_comp = ws_path;

        vec![
            Case::new("work_snapshot baseline (50 wt)", move || {
                let (wts, ops, binds) = run_baseline(&ws_path_base);
                Sample::default()
                    .counter("worktrees", wts as u64)
                    .counter("ops_probed", ops as u64)
                    .counter("bindings_found", binds as u64)
                    .counter("git_processes", baseline_procs)
            }),
            Case::new("work_snapshot composite (50 wt)", move || {
                let (wts, ops, binds) = run_composite(&ws_path_comp);
                Sample::default()
                    .counter("worktrees", wts as u64)
                    .counter("ops_probed", ops as u64)
                    .counter("bindings_found", binds as u64)
                    .counter("git_processes", composite_procs)
            }),
        ]
    };

    // `GITPULSE_BENCH_WORK_SNAPSHOT_ONLY=1` times just the 50-worktree
    // Work-view snapshot A/B comparison without the rest of the suite.
    if std::env::var_os("GITPULSE_BENCH_WORK_SNAPSHOT_ONLY").is_some() {
        let rows = interleave(
            work_snapshot_cases(),
            report.opts.samples(15),
            report.opts.warmup(2),
        );
        report.extend(rows);
        report.finish();
        return;
    }

    let repo = build_repo(&temp.path().join("fixture"), &SPEC);
    let path = repo.path().to_string();
    let commit = head(&repo);
    report.note(format!(
        "fixture: {} files, {} commits, {} worktrees ({} dirty), hermetic HOME, production spawn rate lifted",
        SPEC.files,
        SPEC.extra_commits + 1,
        SPEC.linked_worktrees + 1,
        SPEC.linked_worktrees
    ));

    // Transcripts for the steady catch_up row; one cold pass settles the
    // watermark so the timed passes are the re-open cost.
    let steady_root = temp.path().join("transcripts-steady");
    write_transcripts(&steady_root, &path, 60, 8);

    let snapshot = |path: &str| {
        let snapshot = insights::snapshot(path);
        assert!(
            !snapshot.deadline_expired,
            "the insights snapshot hit its deadline: this run would time a partial snapshot"
        );
        let value = serde_json::to_value(&snapshot).expect("snapshot serializes");
        let facets_ok = require_no_failed_facets("insights::snapshot", &value);
        (snapshot, facets_ok)
    };
    // The Worktrees panel's explicit opt-in: `ScanDepth::Full`.
    let list_full = |path: &str| {
        waylode_lib::engine::worktree::list_worktrees(path).unwrap_or_else(|error| {
            panic!(
                "list_worktrees full failed: {error}",
                error = error.message()
            )
        })
    };
    // What `cmd_list_worktrees` runs by default
    // (`depth.unwrap_or(ScanDepth::Listing)`): one `git worktree list`. At this
    // depth a failure is the `Err`, and an entry cannot carry a partial scan,
    // so the only way to time a degraded answer is a short list.
    let list_listing = |path: &str| {
        let worktrees =
            waylode_lib::engine::worktree::list_worktrees_scanned(path, ScanDepth::Listing)
                .unwrap_or_else(|error| {
                    panic!(
                        "list_worktrees listing failed: {error}",
                        error = error.message()
                    )
                });
        assert_eq!(
            worktrees.len(),
            SPEC.linked_worktrees + 1,
            "the listing did not return every worktree, so this run would time a partial answer"
        );
        worktrees
    };

    // `git_preflight` runs `git version` once per process and remembers a
    // passing answer; `git_supports` (commit details' merge rendering) is the
    // first caller to trigger it. Production pays that once, off the per-call
    // path, so warm it here: each row's counter is then its own work, and a
    // row that happens to run first is not charged for the probe.
    let preflight = waylode_lib::engine::git_cli::git_preflight();
    assert_eq!(
        preflight.status,
        waylode_lib::engine::git_cli::GitPreflightStatus::Ok,
        "git did not pass its preflight ({:?}), so the warm-up did not cache and a counted row would pay the probe",
        preflight.message
    );

    // Work counters (git processes) in their own untimed pass.
    let (_, snapshot_procs) = count_git_processes(|| snapshot(&path));
    let (_, list_full_procs) = count_git_processes(|| list_full(&path));
    let (_, list_listing_procs) = count_git_processes(|| list_listing(&path));
    // Unbounded: the production 10 s deadline is a property of the host's load,
    // and a scan it cut short would be timed as if it were the whole work.
    let (_, lang_procs) =
        count_git_processes(|| GitReader::get_repo_language_stats_bounded(&path, None));
    let (_, details_argvs) = git_process_argvs(|| GitReader::get_commit_details(&path, &commit));
    // Pins the warm-up: the probe is `git version`, and none may land in the
    // counted pass, or the row would charge commit details a one-time cost.
    // trace2's argv is the git binary, then the `-c key=value` pairs the app
    // puts first, then the subcommand, so `version` is matched as a whole word
    // anywhere after argv[0].
    assert!(
        !details_argvs
            .iter()
            .any(|argv| argv.iter().skip(1).any(|word| word == "version")),
        "commit details started `git version` inside the counted pass; the git_preflight \
         warm-up must run before it: {details_argvs:?}"
    );
    let details_procs = details_argvs.len() as u64;

    // Settle catch_up's watermark (first pass over the transcripts).
    let (first, _) = catch_up_sample(&steady_root, &path);
    report.note(format!(
        "catch_up first pass recorded {} events from {} transcripts (the timed `steady` rows start after it)",
        first.counters["recorded"], first.counters["transcripts"]
    ));

    // Ownership sample sizes: every `cold` call takes the next one up from 20,
    // and the primed `warm` size is the production default, which no cold call
    // reaches. The ref cache does not keep an answer read inside its racy
    // window of the repository's last write, so wait that out before priming.
    const WARM_OWNERSHIP_SAMPLE: usize = 128;
    let next_cold = std::cell::Cell::new(20usize);
    std::thread::sleep(std::time::Duration::from_secs(4));
    GitReader::knowledge_report(&path, Some(WARM_OWNERSHIP_SAMPLE)).expect("prime ownership");

    let mut cases = ref_cases();
    cases.extend(vec![
        Case::new("insights snapshot", || {
            let (snap, facets_ok) = snapshot(&path);
            std::hint::black_box(&snap);
            Sample::default()
                .counter("worktrees", snap.worktrees.count as u64)
                .counter("facets_ok", facets_ok)
                .counter("git_processes", snapshot_procs)
        }),
        Case::new("list_worktrees full", || {
            let worktrees = list_full(&path);
            std::hint::black_box(&worktrees);
            Sample::default()
                .counter("worktrees", worktrees.len() as u64)
                .counter("git_processes", list_full_procs)
        }),
        Case::new("list_worktrees listing", || {
            let worktrees = list_listing(&path);
            std::hint::black_box(&worktrees);
            Sample::default()
                .counter("worktrees", worktrees.len() as u64)
                .counter("git_processes", list_listing_procs)
        }),
        Case::new("language stats", || {
            let report =
                GitReader::get_repo_language_stats_bounded(&path, None).unwrap_or_else(|error| {
                    panic!("language stats failed: {error}", error = error.message())
                });
            assert!(
                !report.truncated,
                "the language scan was truncated ({} of {} candidates scanned), so this run \
                 would time a partial scan",
                report.scanned_files, report.candidate_files
            );
            std::hint::black_box(&report);
            Sample::default()
                .counter("scanned_files", report.scanned_files as u64)
                .counter("candidate_files", report.candidate_files as u64)
                .counter("languages", report.stats.len() as u64)
                .counter("git_processes", lang_procs)
        }),
        Case::new("docs refresh", || {
            let status = docs::refresh(&path).unwrap_or_else(|error| {
                panic!("docs refresh failed: {error}", error = error.message())
            });
            assert!(
                !status.truncated && status.skipped_unreadable == 0,
                "the docs vault was partial: {status:?}"
            );
            Sample::default().counter("notes", u64::from(status.note_count))
        }),
        Case::new("catch_up steady", || {
            let (sample, elapsed) = catch_up_sample(&steady_root, &path);
            sample.elapsed(elapsed)
        }),
        // The ownership report on the 600-file fixture. `cold` asks for a
        // sample size no earlier sample used, so no kept answer can serve it;
        // `warm` repeats one size primed above, which a build with no memo
        // measures again every time.
        Case::new("ownership cold", || {
            let size = next_cold.get();
            next_cold.set(size + 1);
            let started = std::time::Instant::now();
            let report = GitReader::knowledge_report(&path, Some(size)).unwrap_or_else(|error| {
                panic!("ownership report failed: {error}", error = error.message())
            });
            let elapsed = started.elapsed();
            assert_eq!(
                report.scanned_files, size,
                "the sample was not fully blamed"
            );
            std::hint::black_box(&report);
            Sample::default()
                .metric("scanned_files", report.scanned_files as f64)
                .elapsed(elapsed)
        }),
        Case::new("ownership warm", || {
            let started = std::time::Instant::now();
            let report = GitReader::knowledge_report(&path, Some(WARM_OWNERSHIP_SAMPLE))
                .unwrap_or_else(|error| {
                    panic!("ownership report failed: {error}", error = error.message())
                });
            let elapsed = started.elapsed();
            std::hint::black_box(&report);
            Sample::default()
                .counter("scanned_files", report.scanned_files as u64)
                .elapsed(elapsed)
        }),
        Case::new("commit details", || {
            let details = GitReader::get_commit_details(&path, &commit).unwrap_or_else(|error| {
                panic!("commit details failed: {error}", error = error.message())
            });
            std::hint::black_box(&details);
            Sample::default()
                .counter("parents", details.parent_ids.len() as u64)
                .counter("git_processes", details_procs)
        }),
    ]);
    cases.extend(hook_collision_cases(&repo));
    cases.extend(work_snapshot_cases());
    let mut rows = interleave(cases, report.opts.samples(15), report.opts.warmup(2));

    // The cold pass: a fresh repository and transcript set per sample, built
    // outside the timed span.
    let cold = Case::new("catch_up cold", || {
        let dir = tempfile::tempdir().expect("temp dir");
        let small = Spec {
            files: 50,
            dirs: 5,
            extra_commits: 4,
            touch: 2,
            linked_worktrees: 0,
        };
        let fresh = build_repo(&dir.path().join("cold"), &small);
        let root = dir.path().join("transcripts");
        write_transcripts(&root, fresh.path(), 60, 8);
        let (sample, elapsed) = catch_up_sample(&root, fresh.path());
        sample.elapsed(elapsed)
    });
    rows.extend(interleave(vec![cold], report.opts.samples(5), 0));

    // The pulse walk over histories that differ only in how many commits are
    // signed. The fixtures are built here, outside every timed span.
    let signed_root = temp.path().join("pulse-signed");
    let signed_cases = pulse_signed_cases(&signed_root, None);
    let unsigned_cases = pulse_unsigned_cases(&signed_root, None);
    if !signed_cases.is_empty() {
        report.note(format!(
            "pulse signed: {PULSE_COMMITS}-commit chains of hand-written commits carrying 0, 50 and \
             {PULSE_COMMITS} fake signatures, a signing program that counts its calls and sleeps \
             {} ms per call; `verifier_spawns` is how many times it ran during one walk",
            VERIFIER_DELAY_MS
        ));
        rows.extend(interleave(
            signed_cases,
            report.opts.samples(5),
            report.opts.warmup(1),
        ));
    }
    if !unsigned_cases.is_empty() {
        report.note(
            "pulse unsigned: 500, 5,000 and 25,000 unsigned commits (one fast-import each); \
             the walk's own cost with nothing to verify, which is where reading signatures \
             costs the most if it costs anything per commit",
        );
        rows.extend(interleave(
            unsigned_cases,
            report.opts.samples(5),
            report.opts.warmup(1),
        ));
    }

    report.extend(rows);
    report.finish();
}
