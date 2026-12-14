//! End-to-end 100,000-commit graph benchmark on a real Git repository.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench graph_e2e`
//! (`-- --smoke` for 3 samples, `-- --json <path>` for the report).
//!
//! Measures every non-overlapping stage of the 100k-commit user path separately
//! and end-to-end on a real repository built with `git fast-import` (mainline
//! with 3-commit side branches merged every 12th commit + 20 named branches):
//!
//! * `git_log_cli 100k warm`: raw `git log` CLI baseline on the same fixture so
//!   Waylode overhead can be compared directly against Git itself.
//! * `walk 100k cold` / `walk 100k warm`: `GitReader::read_commit_history_paged`
//!   (cold branch ref vs warm cached ref).
//! * `assemble 100k`: `assemble_commit_graph` (which already executes
//!   `LaneSolver::solve_with_mainline` — never double-counted).
//! * `serialize 100k`: `serde_json::to_vec` of the assembled payload, with
//!   `payload_bytes` recorded as a deterministic work counter.
//! * `e2e_rust 100k cold` / `e2e_rust 100k warm`: full `cmd_get_commit_graph`
//!   plus `serde_json::to_vec` on the same 100k-commit repository.
//!
//! When `GITPULSE_GRAPH_E2E_PAYLOAD` is set, writes the serialized 100k
//! `CommitGraphPayload` JSON to that path so `scripts/graph-e2e-webview-bench.mjs`
//! can measure real browser/WebKit `JSON.parse` + canvas first-paint on the exact
//! wire payload.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph, cmd_get_commit_graph, GraphNotes};
use waylode_lib::engine::git_cli::git_text;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::graph::{list_ref_decorations, RefScope};
use waylode_lib::procguard::LockedSpawn;

const TOTAL_COMMITS: usize = 100_000;
const NAMED_BRANCHES: usize = 20;
const COLD_BRANCHES: usize = 48;
const IMPORT_CHUNK: usize = 10_000;
const HISTORY_FORMAT: &str = "--format=format:%H%x01%P%x01%ct%x01%s%x01%an%x01%ae%x00";

/// Build a real 100,000-commit repository via `git fast-import` with a mainline,
/// a 3-commit side branch merged every 12th commit, and 20 named branches.
fn build_realistic_100k_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo-100k");
    std::fs::create_dir_all(&repo).expect("create 100k fixture root");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Bench"]);
    git(&repo, &["config", "user.email", "bench@example.com"]);
    git(&repo, &["config", "gc.auto", "0"]);

    let mut child = std::process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(&repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_locked()
        .expect("spawn git fast-import");
    let mut stdin = child.stdin.take().expect("fast-import stdin");

    let mut buf = String::with_capacity(1 << 20);
    let mut mark: usize = 0;
    let mut main_tip: usize = 0;
    let mut main_marks: Vec<usize> = Vec::with_capacity(TOTAL_COMMITS);

    while mark < TOTAL_COMMITS {
        // Every 12th mainline step (when room remains), create a 3-commit side
        // branch and merge it into `main` so the lane solver allocates and frees
        // lanes on a realistic DAG.
        if main_tip > 0 && main_marks.len().is_multiple_of(12) && mark + 4 <= TOTAL_COMMITS {
            let mut side_tip = main_tip;
            for step in 0..3 {
                mark += 1;
                let msg = format!("feat(branch): side work {mark} step {step}\n");
                buf.push_str(&format!(
                    "commit refs/heads/_side_tmp\nmark :{mark}\ncommitter Ada Lovelace <ada.lovelace@example.com> {} +0000\ndata {}\n{msg}from :{side_tip}\n\n",
                    1_700_000_000 + mark * 60,
                    msg.len()
                ));
                side_tip = mark;
            }
            mark += 1;
            let msg = format!("Merge branch 'feature/{mark}' into main (window lane merge)\n");
            buf.push_str(&format!(
                "commit refs/heads/main\nmark :{mark}\ncommitter Ada Lovelace <ada.lovelace@example.com> {} +0000\ndata {}\n{msg}from :{main_tip}\nmerge :{side_tip}\n\n",
                1_700_000_000 + mark * 60,
                msg.len()
            ));
            main_tip = mark;
            main_marks.push(mark);
        } else {
            mark += 1;
            let msg = format!("fix(graph): keep lane {mark} straight across the merge window\n");
            buf.push_str(&format!(
                "commit refs/heads/main\nmark :{mark}\ncommitter Ada Lovelace <ada.lovelace@example.com> {} +0000\ndata {}\n{msg}",
                1_700_000_000 + mark * 60,
                msg.len()
            ));
            if main_tip > 0 {
                buf.push_str(&format!("from :{main_tip}\n"));
            }
            buf.push('\n');
            main_tip = mark;
            main_marks.push(mark);
        }

        if mark.is_multiple_of(IMPORT_CHUNK) || buf.len() >= 1 << 20 {
            stdin
                .write_all(buf.as_bytes())
                .expect("write fast-import chunk");
            buf.clear();
        }
    }

    // Drop the temporary side ref and create named branches spread along main.
    for i in 0..NAMED_BRANCHES {
        let idx = (i + 1) * (main_marks.len() / (NAMED_BRANCHES + 1));
        let base = main_marks[idx];
        buf.push_str(&format!("reset refs/heads/branch-{i:02}\nfrom :{base}\n\n"));
    }
    // Distinct tip refs for cold reads so no earlier sample warmed the ref cache.
    for i in 0..COLD_BRANCHES {
        buf.push_str(&format!(
            "reset refs/heads/cold-{i:02}\nfrom :{main_tip}\n\n"
        ));
    }
    stdin.write_all(buf.as_bytes()).expect("flush fast-import");
    drop(stdin);

    let out = child.wait_with_output().expect("wait fast-import");
    assert!(
        out.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    git(&repo, &["update-ref", "-d", "refs/heads/_side_tmp"]);
    git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&repo, &["reset", "-q", "--hard", "main"]);
    git(&repo, &["commit-graph", "write", "--reachable"]);
    trust_repo(&repo);
    repo
}

fn clone_repo(source: &Path, dest: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    let args = ["-cRp"];
    #[cfg(not(target_os = "macos"))]
    let args = ["-a", "--reflink=auto"];
    let status = std::process::Command::new("cp")
        .args(args)
        .arg(source)
        .arg(dest)
        .status_locked()
        .expect("spawn cp");
    assert!(status.success(), "cp {args:?} failed");
    trust_repo(dest);
    dest.to_path_buf()
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("graph_e2e");
    let temp = tempfile::tempdir().expect("temp dir");

    let build_started = std::time::Instant::now();
    let repo = build_realistic_100k_repo(temp.path());
    let build_elapsed = build_started.elapsed();
    let repo_str = repo.to_str().expect("utf-8").to_string();

    // Prepare real inputs for the isolated assemble & serialize stages.
    let raw_commits = GitReader::read_commit_history_paged(
        &repo_str,
        0,
        TOTAL_COMMITS,
        Some("main"),
        None,
        RefScope::Named,
    )
    .expect("walk 100k");
    assert_eq!(
        raw_commits.len(),
        TOTAL_COMMITS,
        "fixture must contain exactly {TOTAL_COMMITS} commits"
    );
    let refs = list_ref_decorations(&repo_str, RefScope::Named)
        .expect("list refs")
        .decorations;
    let head_id = GitReader::head_id(&repo_str).expect("head_id");
    let assembled = assemble_commit_graph(
        raw_commits.clone(),
        TOTAL_COMMITS,
        &CommitFilter::default(),
        refs.clone(),
        Some("main"),
        Some(head_id.clone()),
        GraphNotes::default(),
    );
    let serialized = serde_json::to_vec(&assembled).expect("serialize 100k payload");
    let payload_bytes = serialized.len() as u64;

    if let Ok(out_path) = std::env::var("GITPULSE_GRAPH_E2E_PAYLOAD") {
        if let Some(parent) = Path::new(&out_path).parent() {
            std::fs::create_dir_all(parent).expect("create payload parent dir");
        }
        std::fs::write(&out_path, &serialized).expect("write serialized 100k payload");
    }

    // 1. Raw `git log` CLI baseline comparison on the same 100k fixture.
    let cli_repo = repo.clone();
    let cli_case = Case::new("git_log_cli 100k warm", move || {
        let out = git_text(
            &cli_repo,
            &[
                "log",
                &format!("-n{TOTAL_COMMITS}"),
                "--topo-order",
                HISTORY_FORMAT,
                "main",
            ],
        )
        .expect("raw git log");
        let records = out
            .split('\0')
            .filter(|r| !r.trim_matches('\n').is_empty())
            .count() as u64;
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", records)
            .counter("bytes", out.len() as u64)
    });

    // 2. Cold & warm `git log` walk via GitReader::read_commit_history_paged.
    let cold_walk_idx = AtomicUsize::new(0);
    let cold_walk_path = repo_str.clone();
    let walk_cold = Case::new("walk 100k cold", move || {
        let idx = cold_walk_idx.fetch_add(1, Ordering::Relaxed) % COLD_BRANCHES;
        let rev = format!("cold-{idx:02}");
        let commits = GitReader::read_commit_history_paged(
            &cold_walk_path,
            0,
            TOTAL_COMMITS,
            Some(&rev),
            None,
            RefScope::Named,
        )
        .expect("cold walk");
        std::hint::black_box(&commits);
        Sample::default().counter("rows", commits.len() as u64)
    });

    let warm_walk_path = repo_str.clone();
    let walk_warm = Case::new("walk 100k warm", move || {
        let commits = GitReader::read_commit_history_paged(
            &warm_walk_path,
            0,
            TOTAL_COMMITS,
            Some("main"),
            None,
            RefScope::Named,
        )
        .expect("warm walk");
        std::hint::black_box(&commits);
        Sample::default().counter("rows", commits.len() as u64)
    });

    // 3. `assemble_commit_graph` (already executes LaneSolver::solve_with_mainline).
    let assemble_commits = raw_commits.clone();
    let assemble_refs = refs.clone();
    let assemble_head = head_id.clone();
    let assemble_case = Case::new("assemble 100k (incl lane solve)", move || {
        let payload = assemble_commit_graph(
            assemble_commits.clone(),
            TOTAL_COMMITS,
            &CommitFilter::default(),
            assemble_refs.clone(),
            Some("main"),
            Some(assemble_head.clone()),
            GraphNotes::default(),
        );
        let connections: usize = payload.rows.iter().map(|r| r.connections.len()).sum();
        std::hint::black_box(&payload);
        Sample::default()
            .counter("rows", payload.rows.len() as u64)
            .counter("connections", connections as u64)
    });

    // 4. `serde_json::to_vec` IPC serialization.
    let serialize_case = Case::new("serialize 100k", move || {
        let out = serde_json::to_vec(&assembled).expect("serialize");
        std::hint::black_box(&out);
        Sample::default()
            .counter("rows", assembled.rows.len() as u64)
            .counter("payload_bytes", out.len() as u64)
    });

    // 5. Full Rust end-to-end (`cmd_get_commit_graph` + `serde_json::to_vec`), cold & warm.
    let cold_e2e_idx = AtomicUsize::new(0);
    let cold_e2e_src = repo.clone();
    let cold_e2e_root = temp.path().to_path_buf();
    let e2e_cold = Case::new("e2e_rust 100k cold", move || {
        let idx = cold_e2e_idx.fetch_add(1, Ordering::Relaxed);
        let clone_dir = cold_e2e_root.join(format!("e2e-cold-{idx}"));
        let cloned = clone_repo(&cold_e2e_src, &clone_dir);
        let cloned_str = cloned.to_str().expect("utf-8").to_string();
        let started = std::time::Instant::now();
        let payload = tauri::async_runtime::block_on(cmd_get_commit_graph(
            cloned_str,
            TOTAL_COMMITS,
            None,
            Some("main".to_string()),
            None,
            Some(RefScope::Named),
            None,
            None,
        ))
        .expect("cmd_get_commit_graph cold");
        let wire = serde_json::to_vec(&payload).expect("serialize cold");
        let elapsed = started.elapsed();
        let rows = payload.rows.len() as u64;
        let bytes = wire.len() as u64;
        std::hint::black_box(&wire);
        let _ = std::fs::remove_dir_all(&clone_dir);
        Sample::default()
            .counter("rows", rows)
            .counter("payload_bytes", bytes)
            .elapsed(elapsed)
    });

    let warm_e2e_path = repo_str.clone();
    let e2e_warm = Case::new("e2e_rust 100k warm", move || {
        let payload = tauri::async_runtime::block_on(cmd_get_commit_graph(
            warm_e2e_path.clone(),
            TOTAL_COMMITS,
            None,
            Some("main".to_string()),
            None,
            Some(RefScope::Named),
            None,
            None,
        ))
        .expect("cmd_get_commit_graph warm");
        let wire = serde_json::to_vec(&payload).expect("serialize warm");
        let rows = payload.rows.len() as u64;
        let bytes = wire.len() as u64;
        std::hint::black_box(&wire);
        Sample::default()
            .counter("rows", rows)
            .counter("payload_bytes", bytes)
    });

    let rounds = report.opts.samples(5);
    let warmup = report.opts.warmup(1);
    let rows = interleave(
        vec![
            cli_case,
            walk_cold,
            walk_warm,
            assemble_case,
            serialize_case,
            e2e_cold,
            e2e_warm,
        ],
        rounds,
        warmup,
    );

    report.note(format!(
        "real {TOTAL_COMMITS}-commit Git repo built via fast-import in {build_elapsed:.1?} \
         (mainline + 3-commit side branch merged every 12th commit, {NAMED_BRANCHES} named \
         branches, commit-graph written, payload_bytes={payload_bytes})"
    ));
    report.extend(rows);
    report.finish();
}
