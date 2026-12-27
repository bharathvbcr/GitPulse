// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end subprocess integration tests for the `gitpulse-worktree` binary.
//!
//! Exercises the compiled binary over OS pipes with an isolated trust profile:
//! 1. CLI help, version, and invalid-argument exit codes (`0` vs `2`).
//! 2. Fail-closed `REPOSITORY_TRUST_REQUIRED` refusal (`exit 1`) on untrusted repos.
//! 3. DevMap-guided `--sparse` cone expansion (`packages/app` -> `packages/shared`),
//!    selective CoW `node_modules` cloning, zero-copy `base_store_ref.json` sharing
//!    (zero `devmap.sqlite` copy), `compile-overlay`, multi-agent `claim`/`msg-send`/
//!    `msg-inbox`, cross-file 1-hop CSR `radar` collision detection, `verify`, and
//!    ODB-quarantined `merge`.

use devmap_store::Store;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use waylode_lib::procguard::LockedSpawn;

#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

mod common;
use common::{allowing_gate, gate_stub, GATE};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_waylode-worktree")
}

/// Every per-user directory, moved under `home`. On Linux the runtime and state
/// directories come from their own variables when a login session sets them, so
/// moving `HOME` alone would leave the shared spawn record on the real profile.
fn profile_env(home: &Path) -> [(&'static str, PathBuf); 5] {
    [
        ("HOME", home.to_path_buf()),
        ("APPDATA", home.join("AppData")),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_STATE_HOME", home.join(".local").join("state")),
        ("XDG_RUNTIME_DIR", home.join(".run")),
    ]
}

fn approve_in_isolated_home(repo: &Path, home: &Path) {
    fs::create_dir_all(home).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "approve_subprocess_fixture_helper", "--ignored"])
        .envs(profile_env(home))
        .env("GITPULSE_E2E_GRANT_REPO", repo)
        .status_locked()
        .unwrap();
    assert!(status.success(), "isolated fixture approval failed");
}

#[test]
#[ignore = "subprocess helper invoked by approve_in_isolated_home"]
fn approve_subprocess_fixture_helper() {
    let repo = std::env::var("GITPULSE_E2E_GRANT_REPO").expect("fixture repository");
    let view = waylode_lib::repository_trust::inspect(&repo).unwrap();
    waylode_lib::repository_trust::grant(&repo, &view.identity, true).unwrap();
}

#[test]
#[ignore = "subprocess helper invoked by exhaust_budget_in_isolated_home"]
fn exhaust_budget_subprocess_helper() {
    // Zero is fine: the record may already be spent (see with_budget_kept_spent).
    waylode_lib::engine::process::exhaust_per_user_record().expect("spend the record");
}

/// Leaves the isolated profile's per-user git spawn budget empty, as a storm
/// does: every CLI run in `home` then finds the shared bucket at zero.
#[cfg(unix)]
fn try_exhaust_budget_in_isolated_home(home: &Path) -> bool {
    fs::create_dir_all(home).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "exhaust_budget_subprocess_helper", "--ignored"])
        .envs(profile_env(home))
        .env(waylode_lib::engine::process::EXHAUST_RECORD_MARKER, home)
        .status_locked();
    matches!(status, Ok(status) if status.success())
}

/// [`try_exhaust_budget_in_isolated_home`], retried: one failed helper start
/// (a loaded host) is not a failed test.
#[cfg(unix)]
fn exhaust_budget_in_isolated_home(home: &Path) {
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if try_exhaust_budget_in_isolated_home(home) {
            return;
        }
    }
    panic!("exhausting the isolated budget failed after 5 attempts");
}

/// Runs `body` while a second thread keeps the isolated profile's per-user git
/// spawn budget spent: the shared bucket refills at a few tokens a second, so
/// one spend followed by a slow start (a loaded host) would hand the command
/// under test a budget it should not have had, and a test of "not shed when
/// the budget is spent" would pass on code that sheds.
#[cfg(unix)]
fn with_budget_kept_spent<T>(home: &Path, body: impl FnOnce() -> T) -> T {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// Stops the keeper however `body` ends, so a panicking body fails the test
    /// instead of leaving the scope waiting on a keeper that never stops.
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    exhaust_budget_in_isolated_home(home);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                // A helper that failed to start is retried on the next pass.
                try_exhaust_budget_in_isolated_home(home);
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
        let _stop = Stop(&stop);
        body()
    })
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The `devmap` every CLI run here resolves: `<home>/devmap`, which is absent
/// unless a test writes a stub there. A seeded worktree's store is brought to
/// its tree by running `devmap`; the real binary must never run from a test.
fn devmap_stub_path(home: &Path) -> PathBuf {
    home.join("devmap")
}

fn run_cli(home: &Path, args: &[&str]) -> Output {
    run_cli_with(home, args, &[])
}

fn run_cli_with(home: &Path, args: &[&str], env: &[(&str, &Path)]) -> Output {
    Command::new(bin_path())
        .args(args)
        .envs(profile_env(home))
        .env("GITPULSE_DEVMAP_BIN", devmap_stub_path(home))
        .envs(env.iter().copied())
        .output_locked()
        .expect("spawn gitpulse-worktree")
}

/// Where a new worktree goes without `--target`.
fn own_place(anchor: &Path, branch: &str) -> PathBuf {
    let name = anchor.file_name().unwrap().to_str().unwrap();
    anchor.with_file_name(format!("{name}.{}", branch.replace('/', "-")))
}

fn run_cli_json_ok(home: &Path, args: &[&str]) -> Value {
    run_cli_json_ok_with(home, args, &[])
}

fn run_cli_json_ok_with(home: &Path, args: &[&str], env: &[(&str, &Path)]) -> Value {
    let mut full_args: Vec<&str> = args.to_vec();
    if !full_args.contains(&"--json") {
        full_args.push("--json");
    }
    let out = run_cli_with(home, &full_args, env);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "gitpulse-worktree {full_args:?} failed (code {:?}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status.code()
    );
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("invalid JSON from {full_args:?}: {e}\nraw stdout: {stdout}"))
}

fn seed_monorepo_with_devmap_and_csr(anchor: &Path) {
    fs::write(
        anchor.join(".gitignore"),
        "node_modules/\n.devmap/\n.devcouncil/\n",
    )
    .unwrap();
    fs::create_dir_all(anchor.join("packages/app")).unwrap();
    fs::create_dir_all(anchor.join("packages/shared")).unwrap();
    fs::create_dir_all(anchor.join("packages/unrelated")).unwrap();

    fs::write(
        anchor.join("packages/app/main.rs"),
        "pub fn run_app() { shared_helper(); }\n",
    )
    .unwrap();
    fs::write(
        anchor.join("packages/shared/lib.rs"),
        "pub fn shared_helper() {}\n",
    )
    .unwrap();
    fs::write(
        anchor.join("packages/unrelated/huge.rs"),
        "pub fn untouched_heavy_subsystem() {}\n",
    )
    .unwrap();

    git(anchor, &["add", "."]);
    git(anchor, &["commit", "-q", "-m", "initial monorepo"]);
    let head_sha = git(anchor, &["rev-parse", "HEAD"]);

    // Ignored nested caches: only `packages/app/node_modules` should be cloned into a
    // sparse checkout scoped to `packages/app`, NEVER `packages/unrelated/node_modules`!
    fs::create_dir_all(anchor.join("packages/app/node_modules/pkg-a")).unwrap();
    fs::write(
        anchor.join("packages/app/node_modules/pkg-a/index.js"),
        "module.exports = 1;\n",
    )
    .unwrap();
    fs::create_dir_all(anchor.join("packages/unrelated/node_modules/pkg-heavy")).unwrap();
    fs::write(
        anchor.join("packages/unrelated/node_modules/pkg-heavy/index.js"),
        "module.exports = 999;\n",
    )
    .unwrap();

    let canonical_anchor = anchor.canonicalize().unwrap();
    let scanned = devmap_extract::scan_tree(&canonical_anchor).unwrap();
    let hashes: std::collections::BTreeMap<String, u64> = scanned
        .file_hashes()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
        grammar: "rust".to_string(),
        grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
    })
    .unwrap();

    let db_path = devmap_query::paths::store_path(&canonical_anchor);
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let store = Store::open(&db_path).expect("open devmap store");
    drop(store);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE pending_state SET repo_root = ?1 WHERE singleton = 1",
        [canonical_anchor.to_str().unwrap()],
    )
    .unwrap();
    let files = [
        ("packages/app/main.rs", "run_app"),
        ("packages/shared/lib.rs", "shared_helper"),
        ("packages/unrelated/huge.rs", "untouched_heavy_subsystem"),
    ];
    for (idx, (path, _)) in files.iter().enumerate() {
        let id = (idx + 1) as i64;
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
            .unwrap();
    }
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 1.0, ?1, ?2, ?3)",
        (
            &head_sha,
            r#"{"total_files":3,"total_symbols":3,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            canonical_anchor.to_str().unwrap(),
        ),
    )
    .unwrap();

    for (idx, (path, sym)) in files.iter().enumerate() {
        let id = (idx + 1) as i64;
        let bytes = fs::read(canonical_anchor.join(path)).unwrap();
        let raw_hash = *hashes.get(*path).expect("scanned file hash");
        let digest = raw_hash as i64;
        let extraction_json = serde_json::json!({
            "file_path": *path,
            "language": "rust",
            "content_hash": raw_hash,
            "parse_outcome": "Clean",
            "symbols": [{
                "name": *sym,
                "qualified_name": *sym,
                "kind": "Function",
                "span": { "start_byte": 0, "end_byte": bytes.len() },
                "is_exported": true
            }],
            "imports": [],
            "calls": []
        })
        .to_string();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
            (
                id,
                digest,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?2, 'Function', 0, ?3, 1)",
            (id, *sym, bytes.len() as i64),
        )
        .unwrap();
        let fts_rowid = id << 24;
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?2, ?3)",
            (fts_rowid, *sym, *path),
        )
        .unwrap();
    }

    // Outbound edge: `packages/app/main.rs::run_app` -> `packages/shared/lib.rs::shared_helper`
    conn.execute_batch(include_str!(
        "../../../src-tauri/tests/fixtures/devmap_edge_rows.sql"
    ))
    .unwrap();
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id,
            source_symbol, target_symbol, edge_kind, confidence,
            valid_from, valid_to)
         VALUES (0, 1, 2, 'run_app', 'shared_helper', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 1.0, ?1, 3, 3, 1, 0, 0, 0, 1, 5, 4096)",
        [&head_sha],
    )
    .unwrap();
    conn.close().unwrap();

    // Materialize the mmap CSR graph sidecar from the SQLite store's edge index.
    let store = Store::open(&db_path).unwrap();
    let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
    let csr_path = Store::csr_sidecar_path(&db_path);
    edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
    assert!(csr_path.is_file(), "CSR sidecar must exist");
}

#[test]
fn cli_help_version_invalid_args_and_untrusted_refusal() {
    let home = tempfile::tempdir().unwrap();

    let help = run_cli(home.path(), &["--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("compile-overlay"));

    let version = run_cli(home.path(), &["--version"]);
    assert_eq!(version.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("waylode-worktree "));

    let bad = run_cli(home.path(), &["--json", "create", "--repo", "/tmp/x"]);
    assert_eq!(bad.status.code(), Some(2));
    let bad_json: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(bad_json["ok"], false);
    assert!(bad_json["error"].as_str().unwrap().contains("--branch"));

    // Untrusted repository MUST fail closed with exit 1 and REPOSITORY_TRUST_REQUIRED.
    let untrusted_dir = tempfile::tempdir().unwrap();
    git(untrusted_dir.path(), &["init", "-q", "-b", "main"]);
    let untrusted = run_cli(
        home.path(),
        &[
            "--json",
            "status",
            "--repo",
            untrusted_dir.path().to_str().unwrap(),
        ],
    );
    assert_eq!(untrusted.status.code(), Some(1));
    let err_json: Value = serde_json::from_slice(&untrusted.stdout).unwrap();
    assert_eq!(err_json["ok"], false);
    assert!(
        err_json["error"]
            .as_str()
            .unwrap()
            .contains("REPOSITORY_TRUST_REQUIRED"),
        "expected trust refusal, got: {err_json}"
    );
    // The crate is built without the desktop code, but it still sends a person
    // to the app, not to a command a desktop install does not have.
    let refusal = err_json["error"].as_str().unwrap();
    assert!(refusal.contains("in Waylode and trust it"), "{refusal}");
    assert!(!refusal.contains("waylode-mcp trust"), "{refusal}");
}

/// A plain `create` (build caches shared, the default) from an indexed main
/// checkout seeds the new worktree's DevMap store and, before the command
/// returns, runs that worktree's own `devmap build`. Before, it seeded nothing
/// (so DevMap's hook cold-built the worktree), and a seed alone would stay the
/// main checkout's generation: DevMap's hook builds only where no store
/// exists.
#[cfg(unix)]
#[test]
fn cli_create_seeds_the_worktree_store_and_builds_it_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("monorepo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "E2E Agent"]);
    git(&anchor, &["config", "user.email", "agent@example.com"]);
    seed_monorepo_with_devmap_and_csr(&anchor);
    approve_in_isolated_home(&anchor, home.path());

    // A `devmap` that reports every store not fresh, logs `<cwd> <argv>`.
    let log = home.path().join("devmap-argv.log");
    let stub = devmap_stub_path(home.path());
    fs::write(
        &stub,
        format!(
            "#!/bin/sh\n\
             printf '%s %s\\n' \"$PWD\" \"$*\" >> '{log}'\n\
             if [ \"$1\" = status ]; then printf '%s\\n' '{{\"is_fresh\":false,\"schema_outdated\":false}}'; exit 0; fi\n\
             if [ \"$1\" = build ]; then printf '%s\\n' '{{\"ok\":true}}'; exit 0; fi\n\
             exit 2\n",
            log = log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

    let wt = own_place(&anchor, "agent/seeded");
    let created = run_cli_json_ok(
        home.path(),
        &[
            "create",
            "--repo",
            anchor.to_str().unwrap(),
            "--branch",
            "agent/seeded",
        ],
    );
    assert_eq!(created["devmap_seeded"], true, "{created}");
    assert_eq!(created["devmap_refresh"]["kind"], "built", "{created}");
    let wt = wt.canonicalize().unwrap();
    assert!(devmap_query::paths::store_path(&wt).is_file());

    let seen = fs::read_to_string(&log).unwrap_or_default();
    let built_here = seen.lines().any(|line| {
        line.split_once(' ').is_some_and(|(cwd, argv)| {
            Path::new(cwd).canonicalize().ok().as_deref() == Some(wt.as_path())
                && argv.split_whitespace().next() == Some("build")
        })
    });
    assert!(
        built_here,
        "no devmap build ran in {} before create returned; devmap saw:\n{seen}",
        wt.display()
    );
}

/// The inline refresh of a create is the user's own one-shot command, so it is
/// not shed when the per-user git spawn budget is empty (a loaded host, or
/// agents spending it): it builds, and the answer says `built`, not
/// `deferred` with exit 3 (card ft-63446aee, criterion C5). This is the
/// load-proof form of the assertion in
/// `cli_create_seeds_the_worktree_store_and_builds_it_in_place`: the budget is
/// spent first instead of left to whatever else is running.
/// A trusted monorepo in an isolated profile whose devmap stub builds, with
/// the profile's per-user git spawn budget not yet spent.
#[cfg(unix)]
fn spent_budget_fixture() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("monorepo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "E2E Agent"]);
    git(&anchor, &["config", "user.email", "agent@example.com"]);
    seed_monorepo_with_devmap_and_csr(&anchor);
    approve_in_isolated_home(&anchor, home.path());
    let stub = devmap_stub_path(home.path());
    fs::write(
        &stub,
        "#!/bin/sh\n\
         if [ \"$1\" = status ]; then printf '%s\\n' '{\"is_fresh\":false,\"schema_outdated\":false}'; exit 0; fi\n\
         if [ \"$1\" = build ]; then printf '%s\\n' '{\"ok\":true}'; exit 0; fi\n\
         exit 2\n",
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    (home, workspace, anchor)
}

/// Runs the CLI with the budget kept spent and asserts the one-shot command
/// was not shed: the seeded store built and the exit status is 0.
#[cfg(unix)]
fn assert_built_with_the_budget_spent(home: &Path, args: &[&str]) -> Value {
    let out = with_budget_kept_spent(home, || run_cli(home, args));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let answer: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("invalid JSON: {e}\nstdout: {stdout}\nstderr: {stderr}"));
    assert_eq!(
        answer["devmap_refresh"]["kind"], "built",
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    answer
}

/// The inline refresh of a create is the user's own one-shot command, so it is
/// not shed when the per-user git spawn budget is empty (a loaded host, or
/// agents spending it): it builds, and the answer says `built`, not
/// `deferred` with exit 3 (card ft-63446aee, criterion C5). This is the
/// load-proof form of the assertion in
/// `cli_create_seeds_the_worktree_store_and_builds_it_in_place`: the budget is
/// kept spent for the whole run instead of left to whatever else is running.
#[cfg(unix)]
#[test]
fn cli_create_builds_the_seeded_store_even_when_the_git_spawn_budget_is_spent() {
    let (home, _workspace, anchor) = spent_budget_fixture();
    // Copy-mode provisioning rebuilds a missing anchor CSR sidecar, which needs
    // a git read (`check-ignore`) on a thread of its own.
    let anchor_csr = Store::csr_sidecar_path(&devmap_query::paths::store_path(
        anchor.canonicalize().unwrap(),
    ));
    fs::remove_file(&anchor_csr).expect("the fixture seeds an anchor CSR");
    assert_built_with_the_budget_spent(
        home.path(),
        &[
            "create",
            "--repo",
            anchor.to_str().unwrap(),
            "--branch",
            "agent/spent-budget",
            "--json",
        ],
    );
    assert!(
        anchor_csr.is_file(),
        "the anchor CSR sidecar was not rebuilt: its thread was shed"
    );
}

/// `switch --create` makes a worktree like `create` does and is admitted the same way.
#[cfg(unix)]
#[test]
fn cli_switch_create_builds_the_seeded_store_even_when_the_git_spawn_budget_is_spent() {
    let (home, _workspace, anchor) = spent_budget_fixture();
    let answer = assert_built_with_the_budget_spent(
        home.path(),
        &[
            "switch",
            "--repo",
            anchor.to_str().unwrap(),
            "--branch",
            "agent/spent-switch",
            "--create",
            "--json",
        ],
    );
    assert_eq!(answer["created"], true, "{answer}");
}

/// `isolate` provisions the caches and the devmap store of an existing
/// worktree on two threads of its own; they carry the command's admission
/// class, so a spent budget does not shed them (they start in the process
/// default, background).
#[cfg(unix)]
#[test]
fn cli_isolate_builds_the_seeded_store_even_when_the_git_spawn_budget_is_spent() {
    let (home, workspace, anchor) = spent_budget_fixture();
    let wt = workspace.path().join("wt-spent-isolate");
    git(
        &anchor,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent/spent-isolate",
            wt.to_str().unwrap(),
        ],
    );
    let answer = assert_built_with_the_budget_spent(
        home.path(),
        &[
            "isolate",
            "--repo",
            anchor.to_str().unwrap(),
            "--worktree",
            wt.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(answer["devmap_seeded"], true, "{answer}");
}

/// A refresh that did not bring the seeded store to the worktree's tree is not
/// a success. The worktree exists and its path is still reported, but the
/// answer says `ok: false` with the refresh outcome, `devmap_seeded` is not
/// claimed, and the exit status is 3, "done but incomplete" (card ft-63446aee,
/// owner decision 2026-11-19), the status gitpulse-mcp uses for an answer that
/// says it is incomplete: before, the outcome was dropped and a failed build
/// exited 0 with `devmap_seeded: true`. Exit 1 stays for a create that failed.
#[cfg(unix)]
#[test]
fn cli_create_reports_a_failed_seeded_refresh_and_exits_three() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("monorepo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "E2E Agent"]);
    git(&anchor, &["config", "user.email", "agent@example.com"]);
    seed_monorepo_with_devmap_and_csr(&anchor);
    approve_in_isolated_home(&anchor, home.path());

    // A `devmap` that sees a stale store and then fails to build it.
    let stub = devmap_stub_path(home.path());
    fs::write(
        &stub,
        "#!/bin/sh\n\
         if [ \"$1\" = status ]; then printf '%s\\n' '{\"is_fresh\":false,\"schema_outdated\":false}'; exit 0; fi\n\
         if [ \"$1\" = build ]; then echo 'index exploded' >&2; exit 1; fi\n\
         exit 2\n",
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

    let wt = own_place(&anchor, "agent/failed-refresh");
    let out = run_cli(
        home.path(),
        &[
            "create",
            "--repo",
            anchor.to_str().unwrap(),
            "--branch",
            "agent/failed-refresh",
            "--json",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(3),
        "a failed refresh must exit 3 (done but incomplete):\nstdout: {stdout}\nstderr: {stderr}"
    );
    let answer: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("invalid JSON: {e}\nraw stdout: {stdout}"));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["devmap_refresh"]["kind"], "failed", "{answer}");
    assert_eq!(answer["devmap_seeded"], false, "{answer}");
    assert!(
        answer["devmap_refresh"]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("index exploded")),
        "{answer}"
    );
    assert!(
        answer["worktree_path"].as_str().is_some(),
        "the created worktree must still be named: {answer}"
    );
    assert!(wt.exists(), "the worktree itself was created");
    assert!(
        stderr.contains("devmap refresh failed"),
        "stderr must name the outcome: {stderr}"
    );
}

/// A create that did not make the worktree is a failure, not "done but
/// incomplete": git refuses the branch name, so the status is 1, the answer has
/// no worktree and no refresh outcome, and nothing is on disk (ft-63446aee).
#[test]
fn cli_create_that_fails_to_add_the_worktree_still_exits_one() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("monorepo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "E2E Agent"]);
    git(&anchor, &["config", "user.email", "agent@example.com"]);
    seed_monorepo_with_devmap_and_csr(&anchor);
    approve_in_isolated_home(&anchor, home.path());
    git(&anchor, &["branch", "agent/taken"]);

    let wt = own_place(&anchor, "agent/taken");
    let out = run_cli(
        home.path(),
        &[
            "create",
            "--repo",
            anchor.to_str().unwrap(),
            "--branch",
            "agent/taken",
            "--json",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a create that fails must exit 1:\nstdout: {stdout}\nstderr: {stderr}"
    );
    let answer: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("invalid JSON: {e}\nraw stdout: {stdout}"));
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(answer.get("devmap_refresh").is_none(), "{answer}");
    assert!(!wt.exists(), "no worktree must be left behind");
}

/// WAYLODE_DEVMAP_BIN (or legacy GITPULSE_DEVMAP_BIN) names the build under
/// test (a gate run against a devmap newer than the installed one); otherwise
/// the installed binary.
fn real_devmap_binary() -> PathBuf {
    waylode_lib::env_compat::var_os_compat("WAYLODE_DEVMAP_BIN", "GITPULSE_DEVMAP_BIN")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            std::env::var_os("HOME").map(PathBuf::from).and_then(|h| {
                [".local/bin/devmap", ".cargo/bin/devmap"]
                    .into_iter()
                    .map(|rel| h.join(rel))
                    .find(|p| p.is_file())
            })
        })
        .unwrap_or_else(|| {
            PathBuf::from(
                waylode_lib::devmap::cli::resolve_binary()
                    .expect("installed devmap binary")
                    .path,
            )
        })
}

/// The production shape of a zero-copy lane, end to end: the donor is indexed
/// by a real `devmap build` (the parsing frontend), and the lane is provisioned
/// and synced by this binary, which links devmap with the parsing frontend off.
/// Every other stacked test writes its donor generation by hand in the same
/// build that checks it, so none of them would notice the two builds
/// disagreeing about whether a donor is fresh (payload identities, content
/// hashes or the discovery inventory). Before devmap answered that question
/// without `parse`, `create --zero-copy` refused here outright.
#[test]
fn cli_zero_copy_lane_from_a_donor_indexed_by_a_real_devmap_build() {
    let real_devmap = real_devmap_binary();
    let home = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_devmap, devmap_stub_path(home.path())).unwrap();
    #[cfg(not(unix))]
    fs::copy(&real_devmap, devmap_stub_path(home.path())).unwrap();

    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("donor");
    fs::create_dir_all(anchor.join("src")).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "E2E Agent"]);
    git(&anchor, &["config", "user.email", "agent@example.com"]);
    fs::write(anchor.join(".gitignore"), ".devmap/\n.devcouncil/\n").unwrap();
    fs::write(
        anchor.join("src/lib.rs"),
        "pub fn callee() -> u8 { 1 }\npub fn caller() -> u8 { callee() }\n",
    )
    .unwrap();
    fs::write(anchor.join("src/util.py"), "def helper():\n    return 2\n").unwrap();
    git(&anchor, &["add", "-A"]);
    git(&anchor, &["commit", "-q", "-m", "donor"]);

    let build = Command::new(&real_devmap)
        .arg("build")
        .current_dir(&anchor)
        .envs(profile_env(home.path()))
        .output_locked()
        .expect("spawn devmap build");
    assert!(
        build.status.success(),
        "devmap build failed: {}\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    approve_in_isolated_home(&anchor, home.path());

    let lane = own_place(&anchor, "agent/real-donor");
    let created = run_cli_json_ok(
        home.path(),
        &[
            "create",
            "--repo",
            anchor.to_str().unwrap(),
            "--branch",
            "agent/real-donor",
            "--zero-copy",
            "--agent",
            "claude-real",
        ],
    );
    assert_eq!(created["ok"], true, "{created}");
    assert_eq!(created["zero_copy_devmap"], true, "{created}");

    fs::write(
        lane.join("src/lib.rs"),
        "pub fn callee() -> u8 { 1 }\npub fn caller() -> u8 { callee() + 1 }\n",
    )
    .unwrap();
    let overlay = run_cli_json_ok(
        home.path(),
        &["compile-overlay", "--worktree", lane.to_str().unwrap()],
    );
    assert_eq!(overlay["report"]["modified_files"], 1, "{overlay}");
}

#[test]
fn cli_end_to_end_zero_copy_sparse_overlay_agent_bus_radar_and_merge() {
    let real_devmap = real_devmap_binary();

    let home = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_devmap, devmap_stub_path(home.path())).unwrap();
    #[cfg(not(unix))]
    fs::copy(&real_devmap, devmap_stub_path(home.path())).unwrap();

    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("monorepo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "E2E Agent"]);
    git(&anchor, &["config", "user.email", "agent@example.com"]);

    seed_monorepo_with_devmap_and_csr(&anchor);
    approve_in_isolated_home(&anchor, home.path());

    let anchor_str = anchor.to_str().unwrap();

    // 1. `expand-cone`: asking only for `packages/app` automatically pulls in `packages/shared`!
    let cone = run_cli_json_ok(
        home.path(),
        &[
            "expand-cone",
            "--repo",
            anchor_str,
            "--paths",
            "packages/app",
        ],
    );
    assert_eq!(
        cone["materialized_cone_dirs"],
        serde_json::json!(["packages/app", "packages/shared"])
    );

    // 2. `create --sparse packages/app --zero-copy --agent claude-a`
    let wt_a_target = own_place(&anchor, "agent/lane-a");
    let created_a = run_cli_json_ok(
        home.path(),
        &[
            "create",
            "--repo",
            anchor_str,
            "--branch",
            "agent/lane-a",
            "--sparse",
            "packages/app",
            "--zero-copy",
            "--agent",
            "claude-a",
        ],
    );
    assert_eq!(created_a["ok"], true);
    assert_eq!(created_a["zero_copy_devmap"], true);
    assert_eq!(
        created_a["sparse_cone"],
        serde_json::json!(["packages/app", "packages/shared"])
    );

    // Verify sparse file materialization + selective cache cloning + zero SQLite copy!
    assert!(wt_a_target.join("packages/app/main.rs").is_file());
    assert!(wt_a_target.join("packages/shared/lib.rs").is_file());
    assert!(
        !wt_a_target.join("packages/unrelated/huge.rs").exists(),
        "unrelated directory must NOT be materialized in sparse worktree"
    );
    assert!(
        wt_a_target
            .join("packages/app/node_modules/pkg-a/index.js")
            .is_file(),
        "in-cone node_modules must be selectively CoW-cloned"
    );
    assert!(
        !wt_a_target.join("packages/unrelated/node_modules").exists(),
        "out-of-cone node_modules must NOT be cloned"
    );
    assert!(
        !devmap_query::paths::store_path(&wt_a_target).exists(),
        "zero-copy worktree must NOT duplicate devmap.sqlite"
    );
    assert!(
        !devmap_query::paths::stack_delta_path(&wt_a_target).exists(),
        "freshly provisioned stacked worktree must NOT write delta.sqlite before sync"
    );
    assert!(
        devmap_query::paths::stack_lease_path(&wt_a_target).is_file(),
        "zero-copy worktree must write canonical stack_lease.json"
    );

    // 3. Create parallel zero-copy `agent/lane-b` scoped to `packages/shared`
    let wt_b_target = own_place(&anchor, "agent/lane-b");
    let created_b = run_cli_json_ok(
        home.path(),
        &[
            "create",
            "--repo",
            anchor_str,
            "--branch",
            "agent/lane-b",
            "--sparse",
            "packages/shared",
            "--zero-copy",
            "--agent",
            "codex-b",
        ],
    );
    assert_eq!(created_b["zero_copy_devmap"], true);

    // 4. Coordinate across lanes via `claim`, `msg-send`, and `msg-inbox`
    let claim_b = run_cli_json_ok(
        home.path(),
        &[
            "claim",
            "--repo",
            wt_b_target.to_str().unwrap(),
            "--agent",
            "codex-b",
            "--branch",
            "agent/lane-b",
            "--worktree",
            wt_b_target.to_str().unwrap(),
            "--files",
            "packages/shared/lib.rs",
            "--symbols",
            "shared_helper",
        ],
    );
    assert_eq!(claim_b["ok"], true);

    let sent = run_cli_json_ok(
        home.path(),
        &[
            "msg-send",
            "--repo",
            wt_b_target.to_str().unwrap(),
            "--from",
            "codex-b",
            "--to",
            "claude-a",
            "--kind",
            "interface_change",
            "--body",
            "Changing shared_helper() signature to take Context",
            "--branch",
            "agent/lane-b",
        ],
    );
    assert_eq!(sent["message"]["seq"], 1);

    let inbox_a = run_cli_json_ok(
        home.path(),
        &[
            "msg-inbox",
            "--repo",
            wt_a_target.to_str().unwrap(),
            "--agent",
            "claude-a",
        ],
    );
    assert_eq!(inbox_a["inbox"]["messages"].as_array().unwrap().len(), 1);

    // 5. Cross-file edits + `compile-overlay` + 3-layer `radar`!
    // Agent A edits `packages/app/main.rs`; Agent B edits `packages/shared/lib.rs`.
    // Zero overlapping file paths, yet 1-hop CSR graph links `run_app -> shared_helper`!
    // B changes the declaration: a body edit alone does not concern the caller.
    fs::write(
        wt_a_target.join("packages/app/main.rs"),
        "pub fn run_app() { shared_helper(); /* lane-a edit */ }\n",
    )
    .unwrap();
    fs::write(
        wt_b_target.join("packages/shared/lib.rs"),
        "pub fn shared_helper(context: u32) { /* lane-b edit */ }\n",
    )
    .unwrap();

    let ov_a = run_cli_json_ok(
        home.path(),
        &[
            "compile-overlay",
            "--worktree",
            wt_a_target.to_str().unwrap(),
        ],
    );
    assert_eq!(ov_a["report"]["modified_files"], 1);
    assert_eq!(ov_a["report"]["dirty_nodes"], 1);

    let ov_b = run_cli_json_ok(
        home.path(),
        &[
            "compile-overlay",
            "--worktree",
            wt_b_target.to_str().unwrap(),
        ],
    );
    assert_eq!(ov_b["report"]["modified_files"], 1);
    assert_eq!(ov_b["report"]["dirty_nodes"], 1);

    let radar = run_cli_json_ok(home.path(), &["radar", "--repo", anchor_str]);
    assert_eq!(radar["radar"]["csr_graph_available"], true);
    let sem = radar["radar"]["semantic_conflicts"].as_array().unwrap();
    assert!(
        sem.iter().any(|c| c["relation"] == "caller_callee_1hop"
            && c["caller_callee_linked_nodes"].as_u64().unwrap_or(0) >= 1),
        "expected cross-file 1-hop caller/callee semantic conflict in radar: {radar}"
    );

    // 6. Commit in `lane-a`, `verify` (not yet integrated), `merge` into `main`, and `release`!
    git(&wt_a_target, &["add", "packages/app/main.rs"]);
    git(
        &wt_a_target,
        &["commit", "-q", "-m", "feat(app): update run_app"],
    );

    let pre_verify = run_cli_json_ok(
        home.path(),
        &["verify", "--repo", anchor_str, "--branch", "agent/lane-a"],
    );
    assert_eq!(pre_verify["verification"]["is_integrated"], false);

    let gate = allowing_gate(home.path());
    let merged = run_cli_json_ok_with(
        home.path(),
        &[
            "merge",
            "--repo",
            anchor_str,
            "--source",
            "agent/lane-a",
            "--target",
            "main",
            "--message",
            "feat: squash merge agent/lane-a",
        ],
        &[(GATE, &gate)],
    );
    assert_eq!(merged["ok"], true, "merge result: {merged}");
    assert_eq!(merged["worktree_removed"], true, "merge result: {merged}");
    assert!(!wt_a_target.exists(), "merged worktree must be removed");
    assert!(
        fs::read_to_string(anchor.join("packages/app/main.rs"))
            .unwrap()
            .contains("lane-a edit"),
        "main checkout must receive squashed sparse-worktree commit while preserving full monorepo"
    );
    assert!(
        anchor.join("packages/unrelated/huge.rs").is_file(),
        "sparse worktree commit must preserve untouched monorepo files outside the sparse cone!"
    );

    // `merge` tore down `agent/lane-a` and its worktree, automatically releasing `claude-a`'s
    // lane claim; an explicit follow-up `release` for `claude-a` is a clean idempotent no-op,
    // while `codex-b` (still unmerged) releases with `released == true`.
    let released_a = run_cli_json_ok(
        home.path(),
        &["release", "--repo", anchor_str, "--agent", "claude-a"],
    );
    assert_eq!(released_a["released"], false);

    let released_b = run_cli_json_ok(
        home.path(),
        &["release", "--repo", anchor_str, "--agent", "codex-b"],
    );
    assert_eq!(released_b["released"], true);
}

#[test]
fn cli_refuses_every_subcommand_on_untrusted_repository() {
    let home = tempfile::tempdir().unwrap();
    let untrusted_dir = tempfile::tempdir().unwrap();
    let repo = untrusted_dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.com"]);
    fs::write(repo.join("README.md"), "untrusted\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "init"]);

    let repo_str = repo.to_str().unwrap();
    let cases: &[&[&str]] = &[
        &["--json", "status", "--repo", repo_str],
        &["--json", "create", "--repo", repo_str, "--branch", "feat/x"],
        &[
            "--json",
            "expand-cone",
            "--repo",
            repo_str,
            "--paths",
            "README.md",
        ],
        &["--json", "compile-overlay", "--worktree", repo_str],
        &[
            "--json",
            "claim",
            "--repo",
            repo_str,
            "--agent",
            "rogue",
            "--branch",
            "agent/rogue",
            "--files",
            "README.md",
        ],
        &["--json", "release", "--repo", repo_str, "--agent", "rogue"],
        &[
            "--json", "msg-send", "--repo", repo_str, "--from", "rogue", "--kind", "status",
            "--body", "bypass",
        ],
        &[
            "--json",
            "msg-inbox",
            "--repo",
            repo_str,
            "--agent",
            "rogue",
        ],
        &["--json", "radar", "--repo", repo_str, "--publish"],
        &["--json", "verify", "--repo", repo_str, "--branch", "main"],
        &[
            "--json", "merge", "--repo", repo_str, "--source", "main", "--target", "main",
        ],
        &["--json", "prune", "--repo", repo_str],
    ];

    for args in cases {
        let out = run_cli(home.path(), args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "subcommand {args:?} must fail with exit 1 on untrusted repo; stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(payload["ok"], false, "subcommand {args:?}: {payload}");
        assert!(
            payload["error"]
                .as_str()
                .unwrap_or_default()
                .contains("REPOSITORY_TRUST_REQUIRED"),
            "subcommand {args:?} bypassed trust gate: {payload}"
        );
    }
}

/// The read-only radar scan admits an unapproved inert checkout (a CI clone),
/// while `--publish`, which writes a GitHub check run, is refused there; and
/// once the checkout's Git config names a program, the scan is refused too.
#[test]
fn cli_radar_scan_admits_inert_repository_but_publish_needs_approval() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.com"]);
    fs::write(repo.join("README.md"), "inert\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "init"]);
    let repo_str = repo.to_str().unwrap();

    let scan = run_cli_json_ok(home.path(), &["--json", "radar", "--repo", repo_str]);
    assert_ne!(scan["ok"], false, "inert scan must be admitted: {scan}");

    let refused = |args: &[&str]| {
        let out = run_cli(home.path(), args);
        assert_eq!(out.status.code(), Some(1), "{args:?} must exit 1");
        let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            payload["error"]
                .as_str()
                .unwrap_or_default()
                .contains("REPOSITORY_TRUST_REQUIRED"),
            "{args:?}: {payload}"
        );
    };
    refused(&["--json", "radar", "--repo", repo_str, "--publish"]);

    git(repo, &["config", "core.hooksPath", "hooks-elsewhere"]);
    refused(&["--json", "radar", "--repo", repo_str]);
}

/// Repo-free `radar-publish` never opens a local repository or reads
/// `.git/config`, so it works from a non-repo directory with an unapproved
/// isolated profile while rejecting malformed `--repo-slug` inputs and
/// preserving Check Run -> Commit Status fallback.
#[test]
fn cli_radar_publish_validates_slug_formats_payloads_and_falls_back_without_repo_trust() {
    let home = tempfile::tempdir().unwrap();
    let non_repo = tempfile::tempdir().unwrap();
    let report_path = non_repo.path().join("radar-report.json");
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let details_url = "https://github.com/bharathvbcr/GitPulse/actions/runs/999";

    // Saved `waylode-worktree --json radar` envelope with one confirmed ODB collision.
    let saved_envelope = serde_json::json!({
        "ok": false,
        "collision": true,
        "failed_layers": ["odb"],
        "error": "ODB merge collision (1)",
        "radar": {
            "worktrees_scanned": 1,
            "worktrees_unscanned": 0,
            "lanes_registered": 0,
            "csr_graph_available": false,
            "csr_generation": null,
            "claim_conflicts": [],
            "semantic_conflicts": [],
            "odb_merge_conflicts": [{
                "worktree_a": "/tmp/ci-runner",
                "branch_a": "feat/pr-10",
                "worktree_b": "peer-ref:refs/waylode/pr/11/head",
                "branch_b": "refs/waylode/pr/11/head",
                "state": "conflict",
                "paths": ["src/lib.rs"],
                "paths_total": 1,
                "reason": null
            }],
            "truncated": false,
            "scan_errors": []
        }
    });
    fs::write(
        &report_path,
        serde_json::to_string_pretty(&saved_envelope).unwrap(),
    )
    .unwrap();
    let report_str = report_path.to_str().unwrap();

    // 1. Invalid `--repo-slug` inputs must be rejected with exit 1.
    for bad_slug in [
        "not-a-slug",
        "../evil/repo",
        "owner/..",
        "-owner/repo",
        "owner/-repo",
        "a/b/c",
        "owner/repo?x=1",
    ] {
        let out = Command::new(bin_path())
            .current_dir(non_repo.path())
            .args([
                "--json",
                "radar-publish",
                "--report",
                report_str,
                "--repo-slug",
                bad_slug,
                "--head-sha",
                sha,
                "--dry-run",
            ])
            .envs(profile_env(home.path()))
            .output_locked()
            .expect("run radar-publish with bad slug");
        assert_eq!(
            out.status.code(),
            Some(1),
            "bad slug {bad_slug:?} must exit 1; stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(payload["ok"], false, "bad slug {bad_slug:?}: {payload}");
        assert!(
            payload["error"]
                .as_str()
                .unwrap_or_default()
                .contains("--repo-slug"),
            "bad slug {bad_slug:?} error should mention --repo-slug: {payload}"
        );
    }

    // 2. Dry-run Check Run formatting succeeds without any local repo or trust.
    let cr_out = Command::new(bin_path())
        .current_dir(non_repo.path())
        .args([
            "--json",
            "radar-publish",
            "--report",
            report_str,
            "--repo-slug",
            "bharathvbcr/GitPulse",
            "--head-sha",
            sha,
            "--publish-target",
            "check-run",
            "--check-name",
            "waylode/collision-radar",
            "--details-url",
            details_url,
            "--dry-run",
        ])
        .envs(profile_env(home.path()))
        .output_locked()
        .expect("run radar-publish check-run dry-run");
    assert_eq!(
        cr_out.status.code(),
        Some(0),
        "check-run dry-run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cr_out.stdout),
        String::from_utf8_lossy(&cr_out.stderr)
    );
    let cr: Value = serde_json::from_slice(&cr_out.stdout).unwrap();
    assert_eq!(cr["ok"], true);
    assert_eq!(cr["dry_run"], true);
    assert_eq!(cr["target"], "check_run");
    assert_eq!(cr["endpoint"], "repos/bharathvbcr/GitPulse/check-runs");
    assert_eq!(cr["payload"]["name"], "waylode/collision-radar");
    assert_eq!(cr["payload"]["head_sha"], sha);
    assert_eq!(cr["payload"]["conclusion"], "failure");
    assert_eq!(cr["payload"]["details_url"], details_url);

    // 3. Dry-run Commit Status formatting succeeds without any local repo or trust.
    let cs_out = Command::new(bin_path())
        .current_dir(non_repo.path())
        .args([
            "--json",
            "radar-publish",
            "--report",
            report_str,
            "--repo-slug",
            "bharathvbcr/GitPulse",
            "--head-sha",
            sha,
            "--publish-target",
            "commit-status",
            "--check-name",
            "waylode/collision-radar",
            "--details-url",
            details_url,
            "--dry-run",
        ])
        .envs(profile_env(home.path()))
        .output_locked()
        .expect("run radar-publish commit-status dry-run");
    assert_eq!(
        cs_out.status.code(),
        Some(0),
        "commit-status dry-run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&cs_out.stdout),
        String::from_utf8_lossy(&cs_out.stderr)
    );
    let cs: Value = serde_json::from_slice(&cs_out.stdout).unwrap();
    assert_eq!(cs["ok"], true);
    assert_eq!(cs["dry_run"], true);
    assert_eq!(cs["target"], "commit_status");
    assert_eq!(
        cs["endpoint"],
        format!("repos/bharathvbcr/GitPulse/statuses/{sha}")
    );
    assert_eq!(cs["payload"]["context"], "waylode/collision-radar");
    assert_eq!(cs["payload"]["state"], "failure");
    assert_eq!(cs["payload"]["target_url"], details_url);

    // 4. Live transport auto-fallback from Check Run (403) to Commit Status
    //    via a stub `gh` binary in PATH, still without any local repository.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake_bin = tempfile::tempdir().unwrap();
        let gh_path = fake_bin.path().join("gh");
        let gh_script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "gh version 2.70.0"
  exit 0
fi
cat >/dev/null
case "$*" in
  *"/check-runs"*)
    echo "HTTP 403: Resource not accessible by integration" >&2
    exit 1
    ;;
  *"/statuses/"*)
    echo '{"state":"failure","context":"waylode/collision-radar"}'
    exit 0
    ;;
  *)
    echo "unexpected gh args: $*" >&2
    exit 1
    ;;
esac
"#;
        fs::write(&gh_path, gh_script).unwrap();
        fs::set_permissions(&gh_path, fs::Permissions::from_mode(0o755)).unwrap();

        let existing_path = std::env::var("PATH").unwrap_or_default();
        let test_path = format!("{}:{existing_path}", fake_bin.path().display());

        let pub_out = Command::new(bin_path())
            .current_dir(non_repo.path())
            .args([
                "--json",
                "radar-publish",
                "--report",
                report_str,
                "--repo-slug",
                "bharathvbcr/GitPulse",
                "--head-sha",
                sha,
                "--check-name",
                "waylode/collision-radar",
                "--details-url",
                details_url,
            ])
            .envs(profile_env(home.path()))
            .env("PATH", test_path)
            .output_locked()
            .expect("run radar-publish auto fallback");
        assert_eq!(
            pub_out.status.code(),
            Some(0),
            "radar-publish auto fallback failed: stdout={} stderr={}",
            String::from_utf8_lossy(&pub_out.stdout),
            String::from_utf8_lossy(&pub_out.stderr)
        );
        let published: Value = serde_json::from_slice(&pub_out.stdout).unwrap();
        assert_eq!(published["ok"], true);
        assert_eq!(published["target"], "commit_status");
        assert_eq!(
            published["endpoint"],
            format!("repos/bharathvbcr/GitPulse/statuses/{sha}")
        );
        assert!(
            published["fallback_from_error"]
                .as_str()
                .unwrap_or_default()
                .contains("403"),
            "expected fallback_from_error to record 403: {published}"
        );
    }
}

#[test]
fn cli_cross_process_concurrent_claims_messages_and_auto_release_on_merge() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("concurrent-repo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "Concurrency Agent"]);
    git(
        &anchor,
        &["config", "user.email", "concurrency@example.com"],
    );
    fs::write(anchor.join("lib.rs"), "pub fn base() {}\n").unwrap();
    git(&anchor, &["add", "."]);
    git(&anchor, &["commit", "-q", "-m", "init"]);
    approve_in_isolated_home(&anchor, home.path());

    let anchor_str = anchor.to_str().unwrap();

    // Spawn 12 parallel OS processes claiming distinct files simultaneously.
    let mut claim_children = Vec::new();
    for i in 0..12 {
        let agent = format!("agent-{i:02}");
        let branch = format!("agent/lane-{i:02}");
        let file = format!("src/mod_{i:02}.rs");
        let child = Command::new(bin_path())
            .args([
                "--json", "claim", "--repo", anchor_str, "--agent", &agent, "--branch", &branch,
                "--files", &file,
            ])
            .envs(profile_env(home.path()))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn parallel claim");
        claim_children.push(child);
    }
    for child in claim_children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "parallel claim failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Spawn 12 parallel OS processes sending broadcast messages simultaneously.
    let mut msg_children = Vec::new();
    for i in 0..12 {
        let agent = format!("agent-{i:02}");
        let body = format!("hello-{i:02}");
        let child = Command::new(bin_path())
            .args([
                "--json", "msg-send", "--repo", anchor_str, "--from", &agent, "--kind", "status",
                "--body", &body,
            ])
            .envs(profile_env(home.path()))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn parallel msg-send");
        msg_children.push(child);
    }
    for child in msg_children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "parallel msg-send failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let status = run_cli_json_ok(home.path(), &["status", "--repo", anchor_str]);
    let active_lanes = status["active_lanes"].as_array().unwrap();
    assert_eq!(
        active_lanes.len(),
        12,
        "all 12 concurrent cross-process claims must survive without lost updates: {active_lanes:?}"
    );

    let inbox = run_cli_json_ok(
        home.path(),
        &["msg-inbox", "--repo", anchor_str, "--agent", "observer"],
    );
    let messages = inbox["inbox"]["messages"].as_array().unwrap();
    assert_eq!(
        messages.len(),
        12,
        "all 12 concurrent cross-process messages must survive without lost updates"
    );
    let mut seqs: Vec<u64> = messages
        .iter()
        .map(|m| m["seq"].as_u64().unwrap())
        .collect();
    seqs.sort_unstable();
    assert_eq!(
        seqs,
        (1..=12).collect::<Vec<u64>>(),
        "concurrent cross-process message seq IDs must be strictly unique 1..=12"
    );

    // Create an agent worktree with `--agent merge-worker`, commit, and `merge` without manual `release` —
    // teardown MUST automatically release `merge-worker`'s lane slot!
    let wt_target = own_place(&anchor, "agent/merge-worker");
    run_cli_json_ok(
        home.path(),
        &[
            "create",
            "--repo",
            anchor_str,
            "--branch",
            "agent/merge-worker",
            "--agent",
            "merge-worker",
        ],
    );
    fs::write(wt_target.join("worker.rs"), "pub fn worker() {}\n").unwrap();
    git(&wt_target, &["add", "worker.rs"]);
    git(&wt_target, &["commit", "-q", "-m", "feat: worker"]);

    let gate = allowing_gate(home.path());
    let merged = run_cli_json_ok_with(
        home.path(),
        &[
            "merge",
            "--repo",
            anchor_str,
            "--source",
            "agent/merge-worker",
            "--target",
            "main",
        ],
        &[(GATE, &gate)],
    );
    assert_eq!(merged["worktree_removed"], true, "merge result: {merged}");

    let post_merge_status = run_cli_json_ok(home.path(), &["status", "--repo", anchor_str]);
    let remaining_agents: Vec<&str> = post_merge_status["active_lanes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["agent_id"].as_str())
        .collect();
    assert!(
        !remaining_agents.contains(&"merge-worker"),
        "merge teardown must auto-release merge-worker lane slot, remaining={remaining_agents:?}"
    );
}

#[test]
fn cli_campaign_init_audit_and_tamper_conviction_e2e() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let anchor = workspace.path().join("campaign-repo");
    fs::create_dir_all(&anchor).unwrap();
    git(&anchor, &["init", "-q", "-b", "main"]);
    git(&anchor, &["config", "user.name", "Campaign E2E"]);
    git(&anchor, &["config", "user.email", "campaign@example.com"]);
    fs::write(anchor.join("src_a.rs"), "pub fn a() {}\n").unwrap();
    git(&anchor, &["add", "."]);
    git(&anchor, &["commit", "-q", "-m", "genesis"]);
    approve_in_isolated_home(&anchor, home.path());

    let anchor_str = anchor.to_str().unwrap();

    // 1. Initialize authenticated campaign state over CLI.
    let init = run_cli_json_ok(
        home.path(),
        &["campaign", "--repo", anchor_str, "--action", "init"],
    );
    assert_eq!(init["ok"], true, "{init}");
    let state_path = PathBuf::from(init["state_path"].as_str().unwrap());
    let key_path = state_path.parent().unwrap().join("campaign.key");
    assert!(state_path.is_file(), "campaign.json must exist");
    assert!(key_path.is_file(), "campaign.key must exist");
    let genesis_snapshot = fs::read_to_string(&state_path).unwrap();

    // Duplicate `init` must fail closed rather than resetting an active campaign.
    let dup_init = run_cli(
        home.path(),
        &[
            "--json", "campaign", "--repo", anchor_str, "--action", "init",
        ],
    );
    assert_eq!(dup_init.status.code(), Some(1));

    // 2. Register lane, acquire lease, post bulletin, and verify `status` + `audit`.
    run_cli_json_ok(
        home.path(),
        &[
            "campaign",
            "--repo",
            anchor_str,
            "--action",
            "register-lane",
            "--lane",
            "worker-1",
            "--role",
            "worker",
        ],
    );
    run_cli_json_ok(
        home.path(),
        &[
            "campaign",
            "--repo",
            anchor_str,
            "--action",
            "acquire-lease",
            "--lane",
            "worker-1",
            "--mode",
            "write",
            "--files",
            "src_a.rs",
        ],
    );
    run_cli_json_ok(
        home.path(),
        &[
            "campaign",
            "--repo",
            anchor_str,
            "--action",
            "bulletin",
            "--lane",
            "worker-1",
            "--kind",
            "status",
            "--body",
            "editing src_a.rs",
        ],
    );

    let audit_ok = run_cli_json_ok(
        home.path(),
        &["campaign", "--repo", anchor_str, "--action", "audit"],
    );
    assert_eq!(audit_ok["ok"], true, "{audit_ok}");
    assert_eq!(audit_ok["key_permissions_valid"], true, "{audit_ok}");
    assert_eq!(audit_ok["hmac_authenticated"], true, "{audit_ok}");
    assert_eq!(audit_ok["odb_anchor_verified"], true, "{audit_ok}");
    let odb_oid = audit_ok["odb_state_ref_oid"]
        .as_str()
        .expect("odb_state_ref_oid");
    assert_eq!(odb_oid.len(), 40);

    // 3. Loosened key permissions (0644) must fail CLI `audit` with exit 1.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).unwrap();
        let bad_perm = run_cli(
            home.path(),
            &[
                "--json", "campaign", "--repo", anchor_str, "--action", "audit",
            ],
        );
        assert_eq!(bad_perm.status.code(), Some(1));
        let err_payload: Value = serde_json::from_slice(&bad_perm.stdout).unwrap();
        assert_eq!(err_payload["ok"], false);
        assert!(
            err_payload["error"]
                .as_str()
                .unwrap_or_default()
                .contains("0600"),
            "expected 0600 permission error, got: {err_payload}"
        );
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    // 4. Replaying valid HMAC-signed genesis `campaign.json` must fail ODB rollback detection.
    fs::write(&state_path, &genesis_snapshot).unwrap();
    let rollback = run_cli(
        home.path(),
        &[
            "--json", "campaign", "--repo", anchor_str, "--action", "status",
        ],
    );
    assert_eq!(rollback.status.code(), Some(1));
    let rollback_payload: Value = serde_json::from_slice(&rollback.stdout).unwrap();
    assert_eq!(rollback_payload["ok"], false);
    assert!(
        rollback_payload["error"]
            .as_str()
            .unwrap_or_default()
            .contains("refs/gitpulse/campaign/state"),
        "expected ODB rollback refusal, got: {rollback_payload}"
    );
}

/// The Manvi this run was given, or the one on the path, or else a stand-in
/// that refuses what Manvi refuses unless the request says the command is
/// Waylode's own.
fn refusing_gate(dir: &Path) -> PathBuf {
    let named = [GATE, "GITPULSE_MANVI_BIN"]
        .iter()
        .find_map(|name| std::env::var_os(name).map(PathBuf::from));
    let on_the_path = || {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join("manvi"))
            .find(|bin| bin.is_file())
    };
    named.or_else(on_the_path).unwrap_or_else(|| {
        gate_stub(
            dir,
            "refusing-gate",
            r#"    *'"host_argv"'*) reply "$line" "$allow" ;;
    *'git worktree '*|*'git read-tree '*|*'git update-ref '*|*'push --force'*|*'--manifest-path /'*) reply "$line" "$deny" ;;
"#,
        )
    })
}

/// An approved one-commit repository in a folder of its own.
struct Fixture {
    home: tempfile::TempDir,
    folder: tempfile::TempDir,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let repo = folder.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("base.txt"), "base\n").unwrap();
        fs::write(repo.join(".gitignore"), "ignored/\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        approve_in_isolated_home(&repo, home.path());
        Self { home, folder, repo }
    }

    fn repo(&self) -> &str {
        self.repo.to_str().unwrap()
    }

    /// Runs the tool under `gate`: its exit code, and its answer.
    fn run(&self, gate: &Path, args: &[&str]) -> (i32, Value) {
        let mut all = vec!["--json", args[0], "--repo", self.repo()];
        all.extend_from_slice(&args[1..]);
        let out = run_cli_with(self.home.path(), &all, &[(GATE, gate)]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let answer = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from {args:?}: {e}\nstdout: {stdout}\nstderr: {}",
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code().unwrap(), answer)
    }

    /// A lane with one commit of its own, made by git itself.
    fn lane(&self, branch: &str) -> PathBuf {
        let at = own_place(&self.repo, branch);
        git(
            &self.repo,
            &["worktree", "add", "-q", "-b", branch, at.to_str().unwrap()],
        );
        let file = format!("{}.txt", branch.replace('/', "-"));
        fs::write(at.join(&file), "lane\n").unwrap();
        git(&at, &["add", &file]);
        git(&at, &["commit", "-q", "-m", branch]);
        at
    }

    fn has_branch(&self, branch: &str) -> bool {
        !git(&self.repo, &["branch", "--list", branch]).is_empty()
    }
}

/// `answer` is a refusal by the gate that also says `instead`.
fn assert_refused((code, answer): (i32, Value), instead: &str) {
    assert_eq!(code, 1, "{answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    let error = answer.to_string();
    assert!(error.contains("Blocked by "), "{answer}");
    assert!(error.contains(instead), "{answer}");
}

#[test]
fn create_and_switch_make_a_worktree_in_waylodes_own_place_under_manvi() {
    let f = Fixture::new();
    let gate = refusing_gate(f.home.path());
    let create = |branch: &str, more: &[&str]| {
        let mut args = vec!["create", "--branch", branch];
        args.extend_from_slice(more);
        let (code, answer) = f.run(&gate, &args);
        assert_eq!(code, 0, "{branch}: {answer}");
        assert!(own_place(&f.repo, branch).join("base.txt").is_file());
    };
    create("feat/seeded", &["--devmap-mode", "none"]);
    create("feat/based", &["--base", "main", "--devmap-mode", "none"]);
    create("feat/zero-copy", &["--zero-copy"]);
    create(
        "feat/then-run",
        &["--devmap-mode", "none", "--exec", "echo ran > ran.txt"],
    );
    assert!(own_place(&f.repo, "feat/then-run")
        .join("ran.txt")
        .is_file());

    let switch = [
        "switch",
        "--branch",
        "feat/switched",
        "--create",
        "--devmap-mode",
        "none",
    ];
    for created in [true, false] {
        let (code, answer) = f.run(&gate, &switch);
        assert_eq!(code, 0, "{answer}");
        assert_eq!(answer["created"], created, "{answer}");
    }
    assert!(own_place(&f.repo, "feat/switched").is_dir());
}

#[test]
fn a_chosen_target_works_when_allowed_and_leaves_nothing_when_refused() {
    let f = Fixture::new();
    let chosen = f.folder.path().join("chosen");
    let args = [
        "create",
        "--branch",
        "feat/chosen",
        "--devmap-mode",
        "none",
        "--target",
        chosen.to_str().unwrap(),
    ];
    let gate = refusing_gate(f.home.path());
    assert_refused(f.run(&gate, &args), "Leave out --target");
    assert!(!chosen.exists());
    assert!(!f.has_branch("feat/chosen"));

    let (code, answer) = f.run(&allowing_gate(f.home.path()), &args);
    assert_eq!(code, 0, "{answer}");
    assert!(chosen.join("base.txt").is_file());
    assert!(f.has_branch("feat/chosen"));
}

#[test]
fn a_switched_off_worktree_family_is_named_and_leaves_nothing() {
    let f = Fixture::new();
    let tools = f.home.path().join("tools.json");
    fs::write(&tools, r#"{"version":1,"mcp":{"worktrees":false}}"#).unwrap();
    let gate = refusing_gate(f.home.path());
    for args in [
        ["create", "--branch", "feat/off"].as_slice(),
        ["switch", "--branch", "feat/off", "--create"].as_slice(),
    ] {
        let mut all = vec!["--json", args[0], "--repo", f.repo()];
        all.extend_from_slice(&args[1..]);
        let out = run_cli_with(
            f.home.path(),
            &all,
            &[(GATE, &gate), ("WAYLODE_TOOL_CONFIG", &tools)],
        );
        let answer = serde_json::from_slice(&out.stdout).unwrap();
        assert_refused(
            (out.status.code().unwrap(), answer),
            "The worktree tools are turned off",
        );
        assert!(!own_place(&f.repo, "feat/off").exists());
        assert!(!f.has_branch("feat/off"));
    }
}

/// The caller's own words are judged as the caller's, before anything exists.
#[test]
fn a_refused_exec_or_build_exits_with_an_error_and_runs_nothing() {
    let f = Fixture::new();
    let gate = refusing_gate(f.home.path());
    let push = "echo ran > ran.txt; git push --force origin main";
    assert_refused(
        f.run(&gate, &["create", "--branch", "feat/exec", "--exec", push]),
        "push",
    );
    assert!(!own_place(&f.repo, "feat/exec").exists());
    assert!(!f.has_branch("feat/exec"));
    assert!(!f.repo.join("ran.txt").exists());

    let outside = f.folder.path().join("outside/Cargo.toml");
    let manifest = ["--manifest-path", outside.to_str().unwrap()];
    assert_refused(
        f.run(&gate, &["build", "--", "build", manifest[0], manifest[1]]),
        "--manifest-path",
    );
    assert!(!f.repo.join("target").exists());
}

#[test]
fn a_refused_prune_exits_with_an_error_and_says_what_to_do() {
    let f = Fixture::new();
    let lane = f.lane("feat/lane");
    git(&f.repo, &["merge", "-q", "feat/lane"]);
    let gate = refusing_gate(f.home.path());
    assert_refused(
        f.run(&gate, &["prune", "--branch", "feat/lane"]),
        "The person can remove it in the Worktrees panel",
    );
    fs::write(lane.join("unsaved.txt"), "x").unwrap();
    assert_refused(
        f.run(&gate, &["prune", "--branch", "feat/lane", "--force"]),
        "only a person may do it",
    );
    assert!(lane.join("unsaved.txt").is_file());
}

/// A worktree that has to stay does not keep the others: they go, and the answer
/// names the one that stays and why.
#[test]
fn a_prune_goes_on_past_a_worktree_that_stays() {
    let f = Fixture::new();
    for branch in ["feat/one", "feat/two", "feat/three"] {
        f.lane(branch);
        git(&f.repo, &["merge", "-q", "--no-edit", branch]);
    }
    let locked = own_place(&f.repo, "feat/two");
    git(&f.repo, &["worktree", "lock", locked.to_str().unwrap()]);

    let (code, answer) = f.run(&allowing_gate(f.home.path()), &["prune"]);

    assert_eq!(code, 1, "{answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(
        answer["pruned_worktrees"].as_array().map(Vec::len),
        Some(2),
        "{answer}"
    );
    let kept = answer["kept_worktrees"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{answer}");
    assert!(
        kept[0]["path"].as_str().unwrap().ends_with("two"),
        "{answer}"
    );
    assert!(
        answer["error"].as_str().unwrap().contains("locked"),
        "{answer}"
    );
    assert!(locked.is_dir());
    assert!(!own_place(&f.repo, "feat/one").exists());
    assert!(!own_place(&f.repo, "feat/three").exists());
}

/// Merges `branch` under `gate`: it lands, the worktree stays, and the answer and
/// stderr give the reason. Returns what they say.
fn merge_that_keeps(f: &Fixture, gate: &Path, branch: &str) -> String {
    let lane = own_place(&f.repo, branch);
    let args = [
        "--json",
        "merge",
        "--repo",
        f.repo(),
        "--source",
        branch,
        "--target",
        "main",
    ];
    let out = run_cli_with(f.home.path(), &args, &[(GATE, gate)]);
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0), "{answer}");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["worktree_removed"], false, "{answer}");
    let landed = f.repo.join(format!("{}.txt", branch.replace('/', "-")));
    assert!(landed.is_file(), "{answer}");
    assert!(lane.is_dir(), "{answer}");
    let said = answer["worktree_stays"].as_str().unwrap().to_string();
    let why = answer["worktree_kept_reason"].as_str().unwrap();
    let merged = format!("{branch} was merged into main. Its worktree and branch stay: {why}");
    assert!(said.starts_with(&merged), "{said}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(&said), "{stderr}");
    said
}

#[test]
fn a_merge_whose_removal_is_refused_says_where_a_person_can_remove_the_worktree() {
    let f = Fixture::new();
    let lane = f.lane("feat/lane");
    fs::create_dir(lane.join("ignored")).unwrap();
    fs::write(lane.join("ignored/kept.txt"), "x").unwrap();
    let said = merge_that_keeps(&f, &refusing_gate(f.home.path()), "feat/lane");
    assert!(said.contains("Blocked by "), "{said}");
    assert!(said.contains("Worktrees panel"), "{said}");
    assert!(said.contains("Git ignores"), "{said}");
    assert!(lane.join("ignored/kept.txt").is_file());
}

/// The branch's name stands in the reason and decides nothing.
#[test]
fn a_merge_that_keeps_the_worktree_for_another_reason_does_not_offer_to_remove_it() {
    let f = Fixture::new();
    let branch = "kept/Manvi-process-refused";
    f.lane(branch);
    git(
        &f.repo,
        &[
            "config",
            "--local",
            "--add",
            "gitpulse.lockedBranch",
            "kept",
        ],
    );
    let said = merge_that_keeps(&f, &allowing_gate(f.home.path()), branch);
    assert!(said.contains("locked-in"), "{said}");
    assert_eq!(said.matches(branch).count(), 2, "{said}");
    assert!(!said.contains("Worktrees panel"), "{said}");
    assert!(!said.contains("Git ignores"), "{said}");
}

#[test]
fn checkpoint_restore_restores_when_allowed_and_says_what_to_do_when_refused() {
    let f = Fixture::new();
    let base = f.repo.join("base.txt");
    // This process approves the fixture for itself: capturing reads the repository.
    let view = waylode_lib::repository_trust::inspect(f.repo()).unwrap();
    waylode_lib::repository_trust::grant(f.repo(), &view.identity, false).unwrap();
    fs::write(&base, "checkpoint-state\n").unwrap();
    let cap = waylode_lib::engine::turn_checkpoint::capture_turn_checkpoint(
        f.repo(),
        &waylode_lib::engine::turn_checkpoint::CaptureRequest {
            event: waylode_lib::engine::turn_checkpoint::TurnEvent::TurnEnd,
            session_id: Some("cli-sess"),
            label: Some("cli checkpoint"),
        },
        &waylode_lib::engine::turn_checkpoint::CaptureConfig::production(),
    );
    let cp_ref = cap.ref_name.expect("checkpoint ref");
    fs::write(&base, "dirty-after-checkpoint\n").unwrap();
    let plain = ["checkpoint-restore", "--ref", &cp_ref];
    let forced = ["checkpoint-restore", "--ref", &cp_ref, "--force"];

    let manvi = refusing_gate(f.home.path());
    for args in [plain.as_slice(), forced.as_slice()] {
        assert_refused(
            f.run(&manvi, args),
            "Restore the checkpoint in the Waylode app",
        );
        assert_eq!(
            fs::read_to_string(&base).unwrap(),
            "dirty-after-checkpoint\n"
        );
    }

    let allowing = allowing_gate(f.home.path());
    let (code, answer) = f.run(&allowing, &plain);
    assert_eq!(code, 1, "unsaved work must be refused: {answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    let (code, answer) = f.run(&allowing, &forced);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["restore"]["checkpoint_ref"], cp_ref.as_str());
    assert_eq!(fs::read_to_string(&base).unwrap(), "checkpoint-state\n");
}

#[test]
fn land_batch_lands_when_allowed_and_says_what_to_do_when_refused() {
    let f = Fixture::new();
    let repo = &f.repo;
    let branch = |name: &str, file: &str, text: &str| {
        git(repo, &["checkout", "-q", "-b", name, "main"]);
        fs::write(repo.join(file), text).unwrap();
        git(repo, &["add", file]);
        git(repo, &["commit", "-q", "-m", name]);
        git(repo, &["checkout", "-q", "main"]);
    };
    branch("batch/one", "one.txt", "one\n");
    branch("batch/conflict", "base.txt", "conflict-branch\n");
    branch("batch/two", "two.txt", "two\n");
    fs::write(repo.join("base.txt"), "conflict-main\n").unwrap();
    git(repo, &["add", "base.txt"]);
    git(repo, &["commit", "-q", "-m", "advance main"]);
    git(repo, &["branch", "integration", "main"]);
    let land_unverified_on = |gate: &Path, target: &str| {
        let branches = "batch/one,batch/conflict,batch/two";
        let args = [
            "land-batch",
            "--branches",
            branches,
            "--target",
            target,
            "--squash",
        ];
        f.run(gate, &args)
    };

    let before = git(repo, &["rev-parse", "integration"]);
    let manvi = refusing_gate(f.home.path());
    let answer = land_unverified_on(&manvi, "integration");
    assert!(
        answer.1["error"]
            .as_str()
            .unwrap()
            .contains("Land it in the Waylode app"),
        "{}",
        answer.1
    );
    assert_refused(answer, "Land it in the Waylode app.");
    assert_eq!(git(repo, &["rev-parse", "integration"]), before);

    // `main` is protected by default: an unverified batch lands nothing on it.
    let allowing = allowing_gate(f.home.path());
    let main_before = git(repo, &["rev-parse", "main"]);
    let (code, refused) = land_unverified_on(&allowing, "main");
    assert_eq!(code, 1, "refused={refused:#}");
    assert_eq!(refused["ok"], false, "refused={refused:#}");
    assert_eq!(refused["failed"], 3, "refused={refused:#}");
    for outcome in refused["outcomes"].as_array().expect("outcomes") {
        assert_eq!(outcome["error_code"], "rejected", "{outcome:#}");
    }
    assert_eq!(git(repo, &["rev-parse", "main"]), main_before);

    let (code, batch) = land_unverified_on(&allowing, "integration");
    assert_eq!(code, 1, "one branch conflicts: batch={batch:#}");
    assert_eq!(batch["ok"], false, "batch={batch:#}");
    assert_eq!(batch["succeeded"], 2, "batch={batch:#}");
    assert_eq!(batch["failed"], 1);
    assert_eq!(batch["outcomes"][0]["ok"], true);
    assert_eq!(batch["outcomes"][1]["ok"], false);
    assert_eq!(batch["outcomes"][1]["error_code"], "conflict");
    assert_eq!(batch["outcomes"][2]["ok"], true);
    assert_eq!(git(repo, &["show", "integration:one.txt"]), "one");
    assert_eq!(git(repo, &["show", "integration:two.txt"]), "two");
}

#[test]
fn cli_create_with_a_required_preflight_refuses_a_claimed_file_without_creating_worktree_or_branch()
{
    let f = Fixture::new();
    let gate = allowing_gate(f.home.path());

    // Another agent claims `base.txt`.
    let (claim_code, claim_out) = f.run(
        &gate,
        &[
            "claim",
            "--agent",
            "agent-other",
            "--branch",
            "feat/other-lane",
            "--files",
            "base.txt",
        ],
    );
    assert_eq!(claim_code, 0, "claim failed: {claim_out}");

    // With the preflight required, a worktree for `base.txt` is refused with
    // EXIT_COLLISION (10), and no branch or worktree is left behind.
    let branch = "feat/colliding-lane";
    let (code, answer) = f.run(
        &gate,
        &[
            "create",
            "--branch",
            branch,
            "--sparse",
            "base.txt",
            "--require-preflight",
            "--devmap-mode",
            "none",
        ],
    );
    assert_eq!(code, 10, "expected EXIT_COLLISION (10): {answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["refused"], true, "{answer}");
    assert_eq!(answer["code"], "preflight_conflict", "{answer}");
    assert!(
        !f.has_branch(branch),
        "refused create must not create branch {branch}"
    );
    assert!(
        !own_place(&f.repo, branch).exists(),
        "refused create must not create worktree directory"
    );
}

#[test]
fn cli_required_preflight_without_scope_exits_three_and_force_audits_the_override() {
    let f = Fixture::new();
    let gate = allowing_gate(f.home.path());

    // 1. Unscoped `create` (no --files / --sparse / --symbols / --task-id) refuses with EXIT_INCOMPLETE (3).
    let (code, answer) = f.run(
        &gate,
        &[
            "create",
            "--branch",
            "feat/unscoped-create",
            "--require-preflight",
            "--devmap-mode",
            "none",
        ],
    );
    assert_eq!(code, 3, "unscoped create must exit 3: {answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["refused"], true, "{answer}");
    assert_eq!(answer["code"], "preflight_degraded", "{answer}");
    assert!(!f.has_branch("feat/unscoped-create"));
    assert!(!own_place(&f.repo, "feat/unscoped-create").exists());

    // 2. Unscoped `switch --create` also refuses with EXIT_INCOMPLETE (3).
    let (code, answer) = f.run(
        &gate,
        &[
            "switch",
            "--branch",
            "feat/unscoped-switch",
            "--create",
            "--require-preflight",
            "--devmap-mode",
            "none",
        ],
    );
    assert_eq!(code, 3, "unscoped switch --create must exit 3: {answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["refused"], true, "{answer}");
    assert_eq!(answer["code"], "preflight_degraded", "{answer}");
    assert!(!f.has_branch("feat/unscoped-switch"));
    assert!(!own_place(&f.repo, "feat/unscoped-switch").exists());

    // 3. Another agent claims `base.txt` -> `switch --create --files base.txt` refuses with EXIT_COLLISION (10).
    let (claim_code, claim_out) = f.run(
        &gate,
        &[
            "claim",
            "--agent",
            "agent-other",
            "--branch",
            "feat/other-lane",
            "--files",
            "base.txt",
        ],
    );
    assert_eq!(claim_code, 0, "claim failed: {claim_out}");

    let (code, answer) = f.run(
        &gate,
        &[
            "switch",
            "--branch",
            "feat/colliding-switch",
            "--create",
            "--require-preflight",
            "--files",
            "base.txt",
            "--devmap-mode",
            "none",
        ],
    );
    assert_eq!(code, 10, "colliding switch --create must exit 10: {answer}");
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["refused"], true, "{answer}");
    assert_eq!(answer["code"], "preflight_conflict", "{answer}");
    assert!(!f.has_branch("feat/colliding-switch"));

    // 4. Explicit `--force --override-reason` proceeds (exit 0) and records an override audit entry.
    let (code, forced) = f.run(
        &gate,
        &[
            "create",
            "--branch",
            "feat/forced-lane",
            "--files",
            "base.txt",
            "--require-preflight",
            "--force",
            "--override-reason",
            "coordinated handoff from agent-other",
            "--devmap-mode",
            "none",
        ],
    );
    assert_eq!(code, 0, "forced create must exit 0: {forced}");
    assert_eq!(forced["ok"], true, "{forced}");
    assert!(f.has_branch("feat/forced-lane"));
    assert!(own_place(&f.repo, "feat/forced-lane").is_dir());

    fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
        let entries = fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.file_name().and_then(|n| n.to_str()) == Some(name) {
                return Some(p);
            }
            if p.is_dir() {
                if let Some(found) = find_file(&p, name) {
                    return Some(found);
                }
            }
        }
        None
    }
    let audit_path = find_file(f.home.path(), "override-audit.jsonl").unwrap_or_else(|| {
        panic!(
            "override-audit.jsonl missing under isolated home {}",
            f.home.path().display()
        )
    });
    let audit_text = fs::read_to_string(&audit_path).unwrap();
    assert!(
        audit_text.contains("coordinated handoff from agent-other")
            && audit_text.contains("cli.waylode_worktree.create"),
        "override audit must record caller and reason: {audit_text}"
    );
}

/// A branch Waylode is restacking is no conflict with another lane: the refusal
/// says "not now" with EXIT_INCOMPLETE (3), and `--force` does not lift it.
#[test]
fn cli_required_preflight_exits_three_while_the_branch_is_being_restacked() {
    let f = Fixture::new();
    let gate = allowing_gate(f.home.path());
    let branch = "feat/held";
    // The hold a restack takes, by a process that is alive: this one.
    let lanes = f.repo.join(".git").join("gitpulse").join("lanes");
    fs::create_dir_all(&lanes).unwrap();
    let hold = serde_json::json!({
        "holds": [{
            "branch": branch,
            "worktree": null,
            "pid": std::process::id(),
            "start_ns": null,
            "identity": null
        }]
    });
    fs::write(lanes.join("restack-holds.json"), hold.to_string()).unwrap();

    let create: &[&str] = &["create"];
    let switch: &[&str] = &["switch", "--create"];
    for command in [create, switch] {
        let mut args = command.to_vec();
        args.extend_from_slice(&[
            "--branch",
            branch,
            "--files",
            "base.txt",
            "--require-preflight",
            "--force",
            "--devmap-mode",
            "none",
        ]);
        let (code, answer) = f.run(&gate, &args);
        assert_eq!(answer["code"], "branch_held", "{answer}");
        assert_eq!(code, 3, "{answer}");
        assert_eq!(answer["ok"], false, "{answer}");
        assert_eq!(answer["refused"], true, "{answer}");
        assert_eq!(answer["incomplete"], true, "{answer}");
        assert_eq!(answer["collision"], false, "{answer}");
        assert!(!f.has_branch(branch), "{answer}");
        assert!(!own_place(&f.repo, branch).exists(), "{answer}");
    }
}

#[test]
fn cli_preflight_and_plan_wave_work_read_only_on_plain_git() {
    let f = Fixture::new();
    let gate = allowing_gate(f.home.path());
    let head_before = git(&f.repo, &["rev-parse", "HEAD"]);
    let branches_before = git(&f.repo, &["branch", "--list"]);

    // 1. Clean scoped preflight -> exit 0.
    let (code, clean) = f.run(&gate, &["preflight", "--files", "base.txt", "--isolate"]);
    assert_eq!(code, 0, "clean preflight must exit 0: {clean}");
    assert_eq!(clean["ok"], true, "{clean}");
    assert_eq!(clean["blocked"], false, "{clean}");

    // 2. Unscoped isolated preflight -> exit 3 (EXIT_INCOMPLETE).
    let (code, unscoped) = f.run(&gate, &["preflight", "--isolate"]);
    assert_eq!(
        code, 3,
        "unscoped isolated preflight must exit 3: {unscoped}"
    );
    assert_eq!(unscoped["ok"], false, "{unscoped}");
    assert_eq!(unscoped["incomplete"], true, "{unscoped}");

    // 3. Colliding claim -> preflight exits 10 (EXIT_COLLISION).
    let (claim_code, claim_out) = f.run(
        &gate,
        &[
            "claim", "--agent", "agent-a", "--branch", "feat/a", "--files", "base.txt",
        ],
    );
    assert_eq!(claim_code, 0, "claim failed: {claim_out}");

    let (code, conflict) = f.run(&gate, &["preflight", "--files", "base.txt", "--isolate"]);
    assert_eq!(code, 10, "colliding preflight must exit 10: {conflict}");
    assert_eq!(conflict["ok"], false, "{conflict}");
    assert_eq!(conflict["blocked"], true, "{conflict}");
    assert_eq!(conflict["collision"], true, "{conflict}");

    // 4. `plan-wave` with inline JSON and file input produces deterministic waves on plain Git.
    let candidates_json = serde_json::json!([
        { "id": "t1", "title": "Edit A", "rank": 0, "files": ["src/a.rs"] },
        { "id": "t2", "title": "Edit A too", "rank": 1, "files": ["src/a.rs"] },
        { "id": "t3", "title": "Edit B", "rank": 2, "files": ["src/b.rs"] }
    ])
    .to_string();
    let (code, wave_inline) = f.run(
        &gate,
        &[
            "plan-wave",
            "--candidates",
            &candidates_json,
            "--max-batch-size",
            "4",
        ],
    );
    assert_eq!(code, 0, "plan-wave inline must exit 0: {wave_inline}");
    assert_eq!(wave_inline["ok"], true, "{wave_inline}");
    let waves = wave_inline["waves"].as_array().expect("waves array");
    assert_eq!(
        waves.len(),
        2,
        "overlapping t1/t2 must split into 2 waves while disjoint t3 joins wave 1: {wave_inline}"
    );
    let wave1_ids: Vec<&str> = waves[0]["candidate_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        wave1_ids.contains(&"t1") && wave1_ids.contains(&"t3"),
        "{wave_inline}"
    );
    assert!(!wave1_ids.contains(&"t2"), "{wave_inline}");

    let candidates_file = f.folder.path().join("candidates.json");
    fs::write(&candidates_file, &candidates_json).unwrap();
    let (code, wave_file) = f.run(
        &gate,
        &[
            "plan-wave",
            "--candidates-file",
            candidates_file.to_str().unwrap(),
            "--max-batch-size",
            "4",
        ],
    );
    assert_eq!(code, 0, "plan-wave file must exit 0: {wave_file}");
    assert_eq!(
        wave_inline["waves"], wave_file["waves"],
        "inline and file inputs must be deterministic"
    );

    // Verify neither preflight nor plan-wave mutated Git refs.
    assert_eq!(git(&f.repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&f.repo, &["branch", "--list"]), branches_before);
}

/// Nothing that could create a worktree before the preflight existed is refused
/// by it: the finding is in the answer, and the worktree is there.
#[test]
fn cli_create_and_switch_report_a_preflight_finding_and_create_all_the_same() {
    let f = Fixture::new();
    let gate = allowing_gate(f.home.path());
    let create = |branch: &str, more: &[&str]| {
        let mut args = vec!["create", "--branch", branch, "--devmap-mode", "none"];
        args.extend_from_slice(more);
        let (code, answer) = f.run(&gate, &args);
        assert_eq!(code, 0, "{branch}: {answer}");
        assert_eq!(answer["ok"], true, "{branch}: {answer}");
        assert!(f.has_branch(branch), "{branch}: {answer}");
        answer
    };

    let unnamed = create("feat/unnamed", &[]);
    assert_eq!(unnamed["preflight"]["state"], "not_checked", "{unnamed}");

    let (claimed, claim) = f.run(
        &gate,
        &[
            "claim",
            "--agent",
            "agent-other",
            "--branch",
            "feat/other-lane",
            "--files",
            "base.txt",
        ],
    );
    assert_eq!(claimed, 0, "{claim}");

    let warned = create("feat/warned", &["--files", "base.txt"]);
    assert_eq!(warned["preflight"]["state"], "warning", "{warned}");
    assert_eq!(
        warned["preflight"]["code"], "preflight_conflict",
        "{warned}"
    );
    assert_eq!(
        warned["preflight"]["offending_paths"],
        serde_json::json!(["base.txt"]),
        "{warned}"
    );

    let (code, switched) = f.run(
        &gate,
        &[
            "switch",
            "--branch",
            "feat/warned-switch",
            "--create",
            "--files",
            "base.txt",
            "--devmap-mode",
            "none",
        ],
    );
    assert_eq!(code, 0, "{switched}");
    assert_eq!(switched["created"], true, "{switched}");
    assert_eq!(switched["preflight"]["state"], "warning", "{switched}");
}

/// The agent a lane is made for may already hold the files: its own claim is not
/// another lane's.
#[test]
fn cli_required_preflight_passes_over_the_agents_own_claim() {
    let f = Fixture::new();
    let gate = allowing_gate(f.home.path());
    let (claimed, claim) = f.run(
        &gate,
        &[
            "claim", "--agent", "agent-x", "--branch", "feat/own", "--files", "base.txt",
        ],
    );
    assert_eq!(claimed, 0, "{claim}");
    let create = |agent: &str| {
        f.run(
            &gate,
            &[
                "create",
                "--branch",
                "feat/own",
                "--agent",
                agent,
                "--files",
                "base.txt",
                "--require-preflight",
                "--devmap-mode",
                "none",
            ],
        )
    };
    let (code, other) = create("agent-y");
    assert_eq!(code, 10, "{other}");
    let (code, own) = create("agent-x");
    assert_eq!(code, 0, "{own}");
    assert_eq!(own["preflight"]["state"], "clear", "{own}");
}
