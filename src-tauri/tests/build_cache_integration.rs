//! End-to-end integration tests for Waylode's local content-addressed build and
//! test cache daemon, `lease_wrapper` cache env injection, incremental target
//! invalidation, and `CleanerConfig` disk-cap telemetry.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use waylode_lib::build_cache::{
    collect_health, compute_input_digest, CacheClient, CacheDaemonHandle, CacheLayout, LocalCas,
    PackageGraph, PackageNode, StoredVerdict, TargetInputSpec,
};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::storage::hygiene::global::{CacheBudget, CleanerConfig};
use waylode_lib::storage::hygiene::providers::{waylode_agent_rules, WAYLODE_CARGO_CACHE_ADVICE};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn short_tmp_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = PathBuf::from(format!("/tmp/wl-bc-int-{label}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[cfg(unix)]
#[test]
fn daemon_lru_eviction_and_concurrent_atomic_writes_respect_cleaner_cap() {
    let root = short_tmp_dir("lru");
    let mut cfg = CleanerConfig::default();
    cfg.cache_budget = CacheBudget {
        max_bytes: 2 * 1024 * 1024,
    };
    cfg.validate().expect("valid CleanerConfig cache_budget");

    let handle = CacheDaemonHandle::start(&root, cfg.cache_budget.max_bytes).expect("start daemon");
    let sock = handle.layout().socket_path.clone();

    // Concurrent atomic writes from 6 lanes for the same artifact digest.
    let payload: Arc<Vec<u8>> = Arc::new((0..12_288).map(|i| (i % 241) as u8).collect());
    let mut threads = Vec::new();
    for _ in 0..6 {
        let sock = sock.clone();
        let payload = Arc::clone(&payload);
        threads.push(thread::spawn(move || {
            let client = CacheClient::new(&sock);
            let art = client
                .put_artifact("rustc", &payload)
                .expect("concurrent put");
            let got = client
                .get_artifact(&art.digest)
                .expect("concurrent get")
                .expect("artifact present");
            assert_eq!(got, *payload);
        }));
    }
    for t in threads {
        t.join().expect("join lane");
    }

    // Write additional blobs and enforce a tight byte cap via evict RPC.
    let client = CacheClient::new(&sock);
    let b1 = client
        .put_artifact("rustc", &vec![1u8; 32 * 1024])
        .expect("put b1");
    let b2 = client
        .put_artifact("rustc", &vec![2u8; 32 * 1024])
        .expect("put b2");
    let b3 = client
        .put_artifact("rustc", &vec![3u8; 32 * 1024])
        .expect("put b3");
    let cap = b3.physical_bytes.saturating_add(b2.physical_bytes);
    let report = client.evict(Some(cap)).expect("evict");
    assert!(
        report.remaining_physical_bytes <= cap,
        "remaining {} > cap {}",
        report.remaining_physical_bytes,
        cap
    );
    assert!(report.evicted_artifacts >= 1);
    assert_eq!(client.get_artifact(&b1.digest).expect("get b1"), None);

    let health = collect_health(&root, cap);
    assert!(health.daemon_running);
    assert!(health.physical_bytes <= cap);
    assert!(health.evictions >= 1);

    handle.shutdown();

    // Stopped daemon degrades cleanly in telemetry and client calls.
    assert!(client.ping().is_err());
    let stopped_health = collect_health(&root, cap);
    assert!(!stopped_health.daemon_running);
    assert!(stopped_health.degraded_reason.is_some());

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn lease_wrapper_injects_rust_and_js_caches_with_live_daemon_and_degrades_when_stopped() {
    use waylode_lib::hooks::lease_wrapper::{
        cache_env_for_program, exec_env, CacheEnvProbe, CCACHE_DIR_ENV, NX_CACHE_DIRECTORY_ENV,
        RUSTC_WRAPPER_ENV, SCCACHE_DIR_ENV, TURBO_CACHE_DIR_ENV,
    };

    struct LiveDaemonStubBins;
    impl CacheEnvProbe for LiveDaemonStubBins {
        fn daemon_reachable(&self, socket_path: &Path) -> Result<(), String> {
            CacheClient::new(socket_path).ping()
        }
        fn ensure_writable(&self, layout: &CacheLayout) -> Result<(), String> {
            layout.ensure_dirs()
        }
        fn find_binary(&self, name: &str, _path: Option<&OsStr>) -> Option<PathBuf> {
            match name {
                "sccache" => Some(PathBuf::from("/usr/local/bin/sccache")),
                "ccache" => Some(PathBuf::from("/usr/bin/ccache")),
                _ => None,
            }
        }
    }

    let root = short_tmp_dir("lease");
    let handle = CacheDaemonHandle::start(&root, 4 * 1024 * 1024).expect("start daemon");
    let layout = handle.layout().clone();

    let base = vec![(
        OsString::from("CARGO_TARGET_DIR"),
        OsString::from("/worktree-2/.gitpulse/scratch/target-lane-2"),
    )];
    let rust_plan = cache_env_for_program(
        "cargo",
        &base,
        &layout,
        4 * 1024 * 1024,
        &LiveDaemonStubBins,
    );
    assert!(rust_plan.warnings.is_empty());
    let rust_env = exec_env(base, &[], &rust_plan.defaults);
    let get = |env: &[(OsString, OsString)], key: &str| {
        env.iter()
            .find(|(k, _)| k == OsStr::new(key))
            .map(|(_, v)| v.to_string_lossy().into_owned())
    };
    assert_eq!(
        get(&rust_env, "CARGO_TARGET_DIR").as_deref(),
        Some("/worktree-2/.gitpulse/scratch/target-lane-2")
    );
    assert_eq!(
        get(&rust_env, RUSTC_WRAPPER_ENV).as_deref(),
        Some("/usr/local/bin/sccache")
    );
    assert_eq!(
        get(&rust_env, SCCACHE_DIR_ENV).as_deref(),
        Some(layout.sccache_dir.to_string_lossy().as_ref())
    );
    assert_eq!(
        get(&rust_env, CCACHE_DIR_ENV).as_deref(),
        Some(layout.ccache_dir.to_string_lossy().as_ref())
    );

    // JS/TS tools share TURBO_CACHE_DIR and NX_CACHE_DIRECTORY inside the CAS root.
    let js_plan =
        cache_env_for_program("vitest", &[], &layout, 4 * 1024 * 1024, &LiveDaemonStubBins);
    assert!(js_plan.warnings.is_empty());
    let js_env = exec_env(vec![], &[], &js_plan.defaults);
    assert_eq!(
        get(&js_env, TURBO_CACHE_DIR_ENV).as_deref(),
        Some(layout.turbo_cache_dir.to_string_lossy().as_ref())
    );
    assert_eq!(
        get(&js_env, NX_CACHE_DIRECTORY_ENV).as_deref(),
        Some(layout.nx_cache_dir.to_string_lossy().as_ref())
    );

    // Stopping the daemon triggers graceful fallback with a stderr warning.
    handle.shutdown();
    let degraded =
        cache_env_for_program("cargo", &[], &layout, 4 * 1024 * 1024, &LiveDaemonStubBins);
    assert!(degraded.defaults.is_empty());
    assert_eq!(degraded.warnings.len(), 1);
    assert!(degraded.warnings[0].contains("falling back to uncached local execution"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn incremental_invalidation_and_verdict_cache_fail_closed() {
    let repo = short_tmp_dir("git-graph");
    fs::create_dir_all(repo.join("crates/core")).unwrap();
    fs::create_dir_all(repo.join("crates/ui")).unwrap();
    fs::create_dir_all(repo.join("crates/app")).unwrap();

    run_git(&repo, &["init"]);
    common::trust_repo(&repo);
    run_git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join("crates/core/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    fs::write(repo.join("crates/ui/lib.rs"), "pub fn u() -> i32 { 2 }\n").unwrap();
    fs::write(repo.join("crates/app/lib.rs"), "pub fn a() -> i32 { 3 }\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "base"]);
    let base_sha = run_git(&repo, &["rev-parse", "HEAD"]);

    let graph = PackageGraph::new([
        PackageNode {
            target_id: "core".into(),
            paths: vec!["crates/core".into()],
            deps: vec![],
        },
        PackageNode {
            target_id: "ui".into(),
            paths: vec!["crates/ui".into()],
            deps: vec![],
        },
        PackageNode {
            target_id: "app".into(),
            paths: vec!["crates/app".into()],
            deps: vec!["core".into()],
        },
    ]);

    let repo_id = format!("local:{}", repo.join(".git").display());
    let d_base = graph
        .compute_all_target_digests(
            &repo,
            &repo_id,
            &base_sha,
            "rustc 1.100.0",
            &["cargo".into(), "test".into()],
        )
        .expect("base digests");

    let cas_root = short_tmp_dir("verdicts");
    let mut cas = LocalCas::open_with_cap(&cas_root, 4 * 1024 * 1024).expect("open cas");
    for (target, digest) in &d_base {
        cas.put_verdict(&StoredVerdict {
            input_digest: digest.clone(),
            repo_identity: repo_id.clone(),
            target_id: target.clone(),
            toolchain_fp: "rustc 1.100.0".into(),
            command_args_hash: LocalCas::hash_bytes(b"cargo test"),
            tree_oids_json: "{}".into(),
            verdict_json: r#"{"state":"settled","outcome":"passed"}"#.into(),
            created_at: 0,
            last_accessed_at: 0,
            hit_count: 0,
        })
        .expect("store verdict");
    }

    // Modify crates/core/lib.rs: core + app invalidate; ui stays cached.
    fs::write(
        repo.join("crates/core/lib.rs"),
        "pub fn v() -> i32 { 99 }\n",
    )
    .unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "edit core"]);
    let next_sha = run_git(&repo, &["rev-parse", "HEAD"]);

    let d_next = graph
        .compute_all_target_digests(
            &repo,
            &repo_id,
            &next_sha,
            "rustc 1.100.0",
            &["cargo".into(), "test".into()],
        )
        .expect("next digests");

    assert!(cas.get_verdict(&d_next["ui"]).expect("get ui").is_some());
    assert!(cas
        .get_verdict(&d_next["core"])
        .expect("get core")
        .is_none());
    assert!(cas.get_verdict(&d_next["app"]).expect("get app").is_none());

    // Unhashable input fails closed.
    let bad = TargetInputSpec {
        repo_identity: repo_id,
        target_id: "ui".into(),
        toolchain_fingerprint: "".into(),
        command_args: vec![],
        subtree_oids: BTreeMap::new(),
        env_fingerprint: BTreeMap::new(),
    };
    assert!(compute_input_digest(&bad).is_err());

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&cas_root);
}

#[test]
fn cleaner_config_cache_budget_and_waylode_hygiene_rules() {
    let default_cfg = CleanerConfig::default();
    let json = serde_json::to_string(&default_cfg).expect("serialize default");
    assert!(
        !json.contains("cache_budget"),
        "default cache_budget should be omitted on the wire for compatibility"
    );

    let mut invalid = CleanerConfig::default();
    invalid.cache_budget.max_bytes = 512;
    assert!(invalid.validate().is_err(), "sub-1MiB cap must be rejected");

    let rules = waylode_agent_rules();
    assert!(rules.contains("Waylode-managed compiler caching"));
    assert!(rules.contains("isolated `CARGO_TARGET_DIR`"));
    assert!(WAYLODE_CARGO_CACHE_ADVICE.contains("RUSTC_WRAPPER"));
    assert!(WAYLODE_CARGO_CACHE_ADVICE.contains("~/.cargo/config.toml"));
}
