//! Flag-gated CLI verifier and benchmark harness for Study 004
//! (`--features research-code-provenance` + `WAYLODE_RESEARCH_PROVENANCE=1`).
//!
//! Never compiled into default (`gui`) or headless (`--no-default-features`)
//! builds. Exits non-zero immediately unless `WAYLODE_RESEARCH_PROVENANCE=1`
//! is set in the environment.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::engine::provenance::VerificationNote;
use waylode_lib::engine::research_provenance::attribution::{
    project_commit_attribution, write_attribution_note, ActorKind,
};
use waylode_lib::engine::research_provenance::dsse::{
    build_verification_statement, generate_ephemeral_signing_key, hex_encode, sha256_hex,
    sign_statement, OidcIdentity, SigningMode,
};
use waylode_lib::engine::research_provenance::rekor::{
    build_hashedrekord_request, canonical_dsse_bytes, rfc6962_leaf_hash, verify_attestation_bundle,
    AttestationBundle, AttestationStatus, RekorConfig, RekorEntryBundle, RekorInclusionProof,
    VerificationOutcome, DEFAULT_MAX_TIMESTAMP_SKEW_SECS, STAGING_REKOR_URL,
};
use waylode_lib::engine::research_provenance::{
    attest_commit, attribute_commit, read_attestation_bundle, require_enabled, verify_commit,
    write_attestation_bundle,
};
use waylode_lib::procguard::LockedSpawn;

fn main() -> ExitCode {
    if let Err(err) = require_enabled() {
        eprintln!("error: {}", err.message());
        return ExitCode::from(2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let result = match args[0].as_str() {
        "attribute" => cmd_attribute(&args[1..]),
        "attest" => cmd_attest(&args[1..]),
        "verify" => cmd_verify(&args[1..]),
        "blame" => cmd_blame(&args[1..]),
        "bench" => cmd_bench(&args[1..]),
        other => Err(format!("unknown subcommand: {other}")),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!(
        "waylode-provenance (Study 004 research CLI; requires WAYLODE_RESEARCH_PROVENANCE=1)\n\
         \n\
         SUBCOMMANDS:\n\
         \tattribute --repo <path> --commit <sha> [--json]\n\
         \tattest    --repo <path> --commit <sha> --verdict <v> --checked-by <who> [--rekor-url <url>] [--offline] [--allow-loopback-http] [--signing-mode ephemeral|oidc|local] [--json]\n\
         \tverify    --repo <path> --commit <sha> [--require-rekor] [--json]\n\
         \tblame     --repo <path> --file <path> [--rev <rev>] [--json]\n\
         \tbench     --repos <p1,p2,...> [--runs <n>] [--rekor-url <url>] [--allow-loopback-http] [--json]"
    );
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn cmd_attribute(args: &[String]) -> Result<ExitCode, String> {
    let repo = flag_value(args, "--repo").ok_or("missing --repo")?;
    let commit = flag_value(args, "--commit").ok_or("missing --commit")?;
    let note = attribute_commit(&repo, &commit).map_err(|e| e.into_message())?;
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&note).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "attributed {} ({} files) under refs/notes/waylode/attribution",
            note.commit_sha,
            note.files.len()
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_attest(args: &[String]) -> Result<ExitCode, String> {
    let repo = flag_value(args, "--repo").ok_or("missing --repo")?;
    let commit = flag_value(args, "--commit").ok_or("missing --commit")?;
    let verdict = flag_value(args, "--verdict")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or("missing or empty --verdict")?;
    let checked_by = flag_value(args, "--checked-by")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or("missing or empty --checked-by")?;
    let offline = has_flag(args, "--offline");
    let allow_loopback = has_flag(args, "--allow-loopback-http");
    let mode_str = flag_value(args, "--signing-mode").unwrap_or_else(|| "ephemeral".to_string());
    let (signing_mode, oidc) = match mode_str.as_str() {
        "ephemeral" => (SigningMode::EphemeralEd25519, None),
        "oidc" => (
            SigningMode::OidcEphemeralEd25519,
            Some(OidcIdentity {
                issuer: "https://token.actions.githubusercontent.com".to_string(),
                subject: "repo:waylode/study-004:ref:refs/heads/main".to_string(),
            }),
        ),
        "local" => (SigningMode::LocalEd25519, None),
        other => return Err(format!("invalid --signing-mode: {other}")),
    };

    let mut rekor_cfg = RekorConfig {
        offline,
        allow_loopback_http: allow_loopback,
        ..RekorConfig::default()
    };
    if let Some(url) = flag_value(args, "--rekor-url") {
        rekor_cfg.base_url = url;
    }

    let note = VerificationNote {
        verdict,
        verified_at: now_unix_secs(),
        checked_by,
        task_id: Some("study-004".to_string()),
        details: Some("CLI attestation".to_string()),
        tree_oid: None,
    };

    let bundle = attest_commit(&repo, &commit, &note, signing_mode, None, oidc, &rekor_cfg)
        .map_err(|e| e.into_message())?;
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&bundle).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "attested {} status={:?} rekor_index={:?}",
            commit,
            bundle.status,
            bundle.rekor.as_ref().map(|r| r.log_index)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_verify(args: &[String]) -> Result<ExitCode, String> {
    let repo = flag_value(args, "--repo").ok_or("missing --repo")?;
    let commit = flag_value(args, "--commit").ok_or("missing --commit")?;
    let require_rekor = has_flag(args, "--require-rekor");
    let outcome = verify_commit(&repo, &commit, require_rekor).map_err(|e| e.into_message())?;

    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| e.to_string())?
        );
    } else {
        println!("{outcome:?}");
    }

    if outcome.is_valid() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(1))
    }
}

fn cmd_blame(args: &[String]) -> Result<ExitCode, String> {
    let repo = flag_value(args, "--repo").ok_or("missing --repo")?;
    let file = flag_value(args, "--file").ok_or("missing --file")?;
    let rev = flag_value(args, "--rev");
    let lines =
        GitReader::get_file_blame(&repo, &file, rev.as_deref()).map_err(|e| e.into_message())?;
    if has_flag(args, "--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&lines).map_err(|e| e.to_string())?
        );
    } else {
        for l in &lines {
            println!(
                "{:>4} {} actor={} session={} attest={} rekor={:?} | {}",
                l.line_no,
                &l.commit_id[..l.commit_id.len().min(8)],
                l.provenance_actor.as_deref().unwrap_or("-"),
                l.provenance_session_id.as_deref().unwrap_or("-"),
                l.attestation_status.as_deref().unwrap_or("-"),
                l.rekor_log_index,
                l.content
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, Serialize)]
struct LatencyStats {
    runs: usize,
    min_ms: f64,
    median_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    iqr_ms: f64,
}

#[derive(Debug, Serialize)]
struct AttributionEval {
    scenario: String,
    true_positives: usize,
    false_positives: usize,
    false_negatives: usize,
    precision: f64,
    recall: f64,
    reflog_baseline_note: String,
}

#[derive(Debug, Serialize)]
struct TamperResult {
    case: String,
    detected: bool,
    detail: String,
}

#[derive(Debug, Serialize)]
struct RepoBenchReport {
    repo_name: String,
    commit_noise_floor: LatencyStats,
    unsigned_note: LatencyStats,
    local_ed25519_dsse: LatencyStats,
    rekor_online_submit: LatencyStats,
    rekor_online_successes: usize,
    rekor_online_delta_median_ms: f64,
    offline_verify_rekor_proof: LatencyStats,
    offline_verify_local_only: LatencyStats,
    offline_verify_invalid_count: usize,
    offline_fallback_refused: LatencyStats,
    offline_fallback_succeeded: usize,
    sizes_bytes: SizeComparison,
    attribution_eval: Vec<AttributionEval>,
    tamper_suite: Vec<TamperResult>,
}

/// Atomically acquired exclusive temporary directory with RAII cleanup on
/// every exit path (including errors and panics).
struct ExclusiveTempDir {
    path: PathBuf,
}

impl ExclusiveTempDir {
    fn create_in(parent: &Path, prefix: &str) -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for attempt in 0..1024u64 {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!("{prefix}-{pid}-{nanos}-{seq}-{attempt}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("create exclusive dir {}: {e}", candidate.display())),
            }
        }
        Err(format!(
            "failed to allocate exclusive temp dir under {}",
            parent.display()
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ExclusiveTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Exclusively created fixture directory inside a disposable clone so an
/// untrusted repository cannot redirect fixture writes via tracked symlinks.
struct ConfinedFixtureDir {
    rel_dir: String,
    abs_dir: PathBuf,
}

impl ConfinedFixtureDir {
    fn create_in(repo: &Path) -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for attempt in 0..1024u64 {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let rel_dir = format!(".study004-fixtures-{pid}-{nanos}-{seq}-{attempt}");
            let abs_dir = repo.join(&rel_dir);
            match std::fs::create_dir(&abs_dir) {
                Ok(()) => return Ok(Self { rel_dir, abs_dir }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "create confined fixture dir {}: {e}",
                        abs_dir.display()
                    ))
                }
            }
        }
        Err("failed to allocate confined fixture directory in clone".to_string())
    }

    fn rel_path(&self, file_name: &str) -> String {
        format!("{}/{file_name}", self.rel_dir)
    }

    /// Writes `content` to a fixture file inside the confined directory.
    /// When `create_new` is true, uses `O_CREAT | O_EXCL` (`create_new(true)`).
    /// When overwriting an existing fixture, verifies via `symlink_metadata`
    /// that neither the directory nor the target leaf is a symlink.
    fn write_file(
        &self,
        file_name: &str,
        content: &str,
        create_new: bool,
    ) -> Result<String, String> {
        if file_name.contains('/') || file_name.contains('\\') || file_name.contains("..") {
            return Err(format!("invalid fixture file name: {file_name}"));
        }
        let dir_meta = std::fs::symlink_metadata(&self.abs_dir)
            .map_err(|e| format!("stat fixture dir: {e}"))?;
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err("fixture directory is not a real directory".to_string());
        }
        let abs = self.abs_dir.join(file_name);
        let mut file = if create_new {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&abs)
                .map_err(|e| format!("create fixture {}: {e}", abs.display()))?
        } else {
            let meta = std::fs::symlink_metadata(&abs)
                .map_err(|e| format!("stat fixture {}: {e}", abs.display()))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "refusing to write non-regular fixture path {}",
                    abs.display()
                ));
            }
            OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&abs)
                .map_err(|e| format!("open fixture {}: {e}", abs.display()))?
        };
        file.write_all(content.as_bytes())
            .map_err(|e| format!("write fixture {}: {e}", abs.display()))?;
        Ok(self.rel_path(file_name))
    }
}

#[derive(Debug, Serialize)]
struct SizeComparison {
    unsigned_note_bytes: usize,
    local_ed25519_bundle_bytes: usize,
    rekor_anchored_bundle_bytes: usize,
    attribution_note_bytes: usize,
}

fn compute_stats(samples: &[f64]) -> LatencyStats {
    if samples.is_empty() {
        return LatencyStats {
            runs: 0,
            min_ms: 0.0,
            median_ms: 0.0,
            p95_ms: 0.0,
            max_ms: 0.0,
            iqr_ms: 0.0,
        };
    }
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    let percentile = |p: f64| -> f64 {
        let idx = ((p / 100.0) * (n.saturating_sub(1) as f64)).round() as usize;
        s[idx.min(n - 1)]
    };
    let q25 = percentile(25.0);
    let q75 = percentile(75.0);
    LatencyStats {
        runs: n,
        min_ms: s[0],
        median_ms: percentile(50.0),
        p95_ms: percentile(95.0),
        max_ms: s[n - 1],
        iqr_ms: (q75 - q25).max(0.0),
    }
}

fn run_git_ok(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .map_err(|e| format!("spawn git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn cmd_bench(args: &[String]) -> Result<ExitCode, String> {
    let repos_arg = flag_value(args, "--repos").ok_or("missing --repos <p1,p2,...>")?;
    let runs: usize = flag_value(args, "--runs")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let rekor_url =
        flag_value(args, "--rekor-url").unwrap_or_else(|| STAGING_REKOR_URL.to_string());
    let allow_loopback = has_flag(args, "--allow-loopback-http");

    let mut reports = Vec::new();
    for raw_path in repos_arg.split(',').filter(|s| !s.trim().is_empty()) {
        let src = PathBuf::from(raw_path.trim());
        let name = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("repo")
            .to_string();
        reports.push(bench_single_repo(
            &src,
            &name,
            runs,
            &rekor_url,
            allow_loopback,
        )?);
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&reports).map_err(|e| e.to_string())?
    );
    Ok(ExitCode::SUCCESS)
}

fn bench_single_repo(
    src_repo: &Path,
    repo_name: &str,
    runs: usize,
    rekor_url: &str,
    allow_loopback: bool,
) -> Result<RepoBenchReport, String> {
    let bench_parent = src_repo
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let workspace =
        ExclusiveTempDir::create_in(&bench_parent, &format!(".study004-bench-{repo_name}"))?;
    let base_tmp = workspace.path();

    let clone_dir = base_tmp.join("clone");
    run_git_ok(
        base_tmp,
        &[
            "clone",
            "--local",
            "--no-hardlinks",
            src_repo.to_str().ok_or("non-utf8 repo path")?,
            clone_dir.to_str().ok_or("non-utf8 clone path")?,
        ],
    )?;
    run_git_ok(&clone_dir, &["config", "user.name", "Study004 Bench"])?;
    run_git_ok(&clone_dir, &["config", "user.email", "bench@waylode.dev"])?;

    let fixtures = ConfinedFixtureDir::create_in(&clone_dir)?;
    let clone_str = clone_dir.to_str().ok_or("non-utf8")?.to_string();
    let local_key = generate_ephemeral_signing_key().map_err(|e| e.into_message())?;

    let mut commit_ms = Vec::with_capacity(runs);
    let mut unsigned_ms = Vec::with_capacity(runs);
    let mut local_dsse_ms = Vec::with_capacity(runs);
    let mut rekor_ms = Vec::with_capacity(runs);
    let mut verify_rekor_ms = Vec::with_capacity(runs);
    let mut verify_local_ms = Vec::with_capacity(runs);
    let mut verify_invalid_count = 0usize;
    let mut offline_refused_ms = Vec::with_capacity(runs);

    let mut rekor_successes = 0usize;
    let mut offline_fallbacks = 0usize;
    let mut unsigned_size = 0usize;
    let mut local_bundle_size = 0usize;
    let mut rekor_bundle_size = 0usize;
    let mut last_anchored_sha: Option<String> = None;

    let rekor_online_cfg = RekorConfig {
        base_url: rekor_url.to_string(),
        connect_timeout: Duration::from_millis(3_000),
        request_timeout: Duration::from_millis(8_000),
        offline: false,
        allow_loopback_http: allow_loopback,
    };
    let local_only_cfg = RekorConfig {
        offline: true,
        ..RekorConfig::default()
    };
    // Bind an ephemeral loopback port and drop it immediately to produce deterministic connection refused.
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        l.local_addr().map_err(|e| e.to_string())?.port()
    };
    let unreachable_cfg = RekorConfig {
        base_url: format!("http://127.0.0.1:{closed_port}"),
        connect_timeout: Duration::from_millis(500),
        request_timeout: Duration::from_millis(1_000),
        offline: false,
        allow_loopback_http: true,
    };

    for i in 0..runs {
        let bench_rel = fixtures.write_file(
            "bench.txt",
            &format!("bench run {i} repo {repo_name}\n"),
            i == 0,
        )?;
        run_git_ok(&clone_dir, &["add", &bench_rel])?;

        let t0 = Instant::now();
        run_git_ok(&clone_dir, &["commit", "-m", &format!("bench run {i}")])?;
        commit_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let sha = run_git_ok(&clone_dir, &["rev-parse", "HEAD"])?;
        let note = VerificationNote {
            verdict: "passed".to_string(),
            verified_at: now_unix_secs(),
            checked_by: "study-004-bench".to_string(),
            task_id: Some(format!("bench-{i}")),
            details: Some("bench verification".to_string()),
            tree_oid: None,
        };

        // 1. Unsigned VerificationNote JSON (baseline provenance.rs format)
        let t_u = Instant::now();
        let note_json = serde_json::to_string(&note).map_err(|e| e.to_string())?;
        run_git_ok(
            &clone_dir,
            &[
                "notes",
                "--ref=refs/notes/gitpulse/verification",
                "add",
                "-f",
                "-m",
                &note_json,
                &sha,
            ],
        )?;
        let raw_read = run_git_ok(
            &clone_dir,
            &[
                "notes",
                "--ref=refs/notes/gitpulse/verification",
                "show",
                &sha,
            ],
        )?;
        let _: VerificationNote = serde_json::from_str(&raw_read).map_err(|e| e.to_string())?;
        unsigned_ms.push(t_u.elapsed().as_secs_f64() * 1000.0);
        unsigned_size = note_json.len();

        // 2. Local Ed25519 DSSE in-toto (offline / no Rekor)
        let t_l = Instant::now();
        let local_bundle = attest_commit(
            &clone_str,
            &sha,
            &note,
            SigningMode::LocalEd25519,
            Some(&local_key),
            None,
            &local_only_cfg,
        )
        .map_err(|e| e.into_message())?;
        local_dsse_ms.push(t_l.elapsed().as_secs_f64() * 1000.0);
        local_bundle_size = serde_json::to_vec(&local_bundle)
            .map(|v| v.len())
            .unwrap_or(0);

        // 3. Offline fault injection (unreachable Rekor): verify saved fallback
        // passes local verification and fails closed in strict mode BEFORE
        // the online run overwrites the note.
        let t_f = Instant::now();
        let fallback_bundle = attest_commit(
            &clone_str,
            &sha,
            &note,
            SigningMode::EphemeralEd25519,
            None,
            None,
            &unreachable_cfg,
        )
        .map_err(|e| e.into_message())?;
        offline_refused_ms.push(t_f.elapsed().as_secs_f64() * 1000.0);
        let fallback_local =
            verify_commit(&clone_str, &sha, false).map_err(|e| e.into_message())?;
        let fallback_strict =
            verify_commit(&clone_str, &sha, true).map_err(|e| e.into_message())?;
        if fallback_bundle.status == AttestationStatus::UnanchoredLocalOnly
            && fallback_bundle.anchor_error.is_some()
            && matches!(
                fallback_local,
                VerificationOutcome::UnanchoredLocalOnly { .. }
            )
            && matches!(fallback_strict, VerificationOutcome::Invalid { .. })
        {
            offline_fallbacks += 1;
        }

        // 4. Online Rekor submission + offline verification (count verified outcomes only)
        let t_r = Instant::now();
        let rekor_bundle = attest_commit(
            &clone_str,
            &sha,
            &note,
            SigningMode::EphemeralEd25519,
            None,
            None,
            &rekor_online_cfg,
        )
        .map_err(|e| e.into_message())?;
        rekor_ms.push(t_r.elapsed().as_secs_f64() * 1000.0);

        let t_v = Instant::now();
        let outcome = verify_commit(&clone_str, &sha, false).map_err(|e| e.into_message())?;
        let v_ms = t_v.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            VerificationOutcome::VerifiedAnchored { .. }
            | VerificationOutcome::UnauthenticatedRekorProof { .. } => {
                rekor_successes += 1;
                rekor_bundle_size = serde_json::to_vec(&rekor_bundle)
                    .map(|v| v.len())
                    .unwrap_or(0);
                last_anchored_sha = Some(sha.clone());
                verify_rekor_ms.push(v_ms);
            }
            VerificationOutcome::UnanchoredLocalOnly { .. } => {
                verify_local_ms.push(v_ms);
            }
            VerificationOutcome::Invalid { .. } => {
                verify_invalid_count += 1;
            }
        }
    }

    // 5. Rewrite-resilient hunk attribution evaluation (mixed commit, clone, rebase, squash, cherry-pick)
    let (attribution_eval, attribution_note_bytes) =
        eval_rewrite_attribution(&clone_dir, &fixtures)?;

    // 6. Tamper-injection suite
    let tamper_sha = last_anchored_sha
        .unwrap_or_else(|| run_git_ok(&clone_dir, &["rev-parse", "HEAD"]).unwrap_or_default());
    let tamper_suite = run_tamper_suite(&clone_dir, &tamper_sha)?;

    drop(workspace);

    let commit_stats = compute_stats(&commit_ms);
    let rekor_stats = compute_stats(&rekor_ms);
    let delta = rekor_stats.median_ms - commit_stats.median_ms;

    Ok(RepoBenchReport {
        repo_name: repo_name.to_string(),
        commit_noise_floor: commit_stats,
        unsigned_note: compute_stats(&unsigned_ms),
        local_ed25519_dsse: compute_stats(&local_dsse_ms),
        rekor_online_submit: rekor_stats,
        rekor_online_successes: rekor_successes,
        rekor_online_delta_median_ms: delta,
        offline_verify_rekor_proof: compute_stats(&verify_rekor_ms),
        offline_verify_local_only: compute_stats(&verify_local_ms),
        offline_verify_invalid_count: verify_invalid_count,
        offline_fallback_refused: compute_stats(&offline_refused_ms),
        offline_fallback_succeeded: offline_fallbacks,
        sizes_bytes: SizeComparison {
            unsigned_note_bytes: unsigned_size,
            local_ed25519_bundle_bytes: local_bundle_size,
            rekor_anchored_bundle_bytes: rekor_bundle_size,
            attribution_note_bytes,
        },
        attribution_eval,
        tamper_suite,
    })
}

fn eval_rewrite_attribution(
    repo: &Path,
    fixtures: &ConfinedFixtureDir,
) -> Result<(Vec<AttributionEval>, usize), String> {
    let base_sha = run_git_ok(repo, &["rev-parse", "HEAD"])?;

    // Seed base file with human lines inside the confined fixture directory.
    let file_rel = fixtures.write_file(
        "attr_eval.rs",
        "fn base_a() -> i32 { 1 }\nfn base_b() -> i32 { 2 }\n",
        true,
    )?;
    run_git_ok(repo, &["add", &file_rel])?;
    run_git_ok(repo, &["commit", "-m", "seed attr eval file"])?;
    let seed_sha = run_git_ok(repo, &["rev-parse", "HEAD"])?;

    // Create a turn checkpoint under refs/gitpulse/turns/bench/0001 containing agent-authored hunks.
    let agent_lines = [
        "fn agent_fn_1() -> i32 { 101 }",
        "fn agent_fn_2() -> i32 { 102 }",
        "fn agent_fn_3() -> i32 { 103 }",
        "fn agent_fn_4() -> i32 { 104 }",
    ];
    let human_lines = [
        "fn human_fn_1() -> i32 { 201 }",
        "fn human_fn_2() -> i32 { 202 }",
    ];

    let cp_content = format!(
        "fn base_a() -> i32 {{ 1 }}\n{}\n{}\nfn base_b() -> i32 {{ 2 }}\n{}\n{}\n",
        agent_lines[0], agent_lines[1], agent_lines[2], agent_lines[3]
    );
    fixtures.write_file("attr_eval.rs", &cp_content, false)?;
    run_git_ok(repo, &["add", &file_rel])?;
    let cp_tree = run_git_ok(repo, &["write-tree"])?;
    let cp_commit = run_git_ok(
        repo,
        &[
            "commit-tree",
            &cp_tree,
            "-p",
            &seed_sha,
            "-m",
            "turn checkpoint\n\nWaylode-Session: sess-study004-agent\n",
        ],
    )?;
    run_git_ok(
        repo,
        &[
            "update-ref",
            "refs/gitpulse/turns/study004/0000000000000001",
            &cp_commit,
        ],
    )?;

    // Now human adds their own hunk on top before committing (mixed commit).
    let mixed_content = format!(
        "fn base_a() -> i32 {{ 1 }}\n{}\n{}\nfn base_b() -> i32 {{ 2 }}\n{}\n{}\n{}\n{}\n",
        agent_lines[0],
        agent_lines[1],
        agent_lines[2],
        agent_lines[3],
        human_lines[0],
        human_lines[1]
    );
    fixtures.write_file("attr_eval.rs", &mixed_content, false)?;
    run_git_ok(repo, &["add", &file_rel])?;
    run_git_ok(repo, &["commit", "-m", "mixed agent+human commit"])?;
    let mixed_sha = run_git_ok(repo, &["rev-parse", "HEAD"])?;

    let mixed_note = project_commit_attribution(repo, &mixed_sha).map_err(|e| e.into_message())?;
    write_attribution_note(repo, &mixed_sha, &mixed_note).map_err(|e| e.into_message())?;
    let note_bytes = serde_json::to_vec(&mixed_note)
        .map(|v| v.len())
        .unwrap_or(0);

    let mut evals = Vec::new();
    evals.push(score_attribution(
        "mixed_human_agent_commit",
        repo,
        &mixed_sha,
        &file_rel,
        &agent_lines,
        &human_lines,
        "unmeasured analytical baseline (reflog attribution has no sub-hunk separation)",
    )?);

    // Scenario 2: Rebase onto a new unrelated commit (changes commit SHA).
    run_git_ok(repo, &["checkout", "-b", "rebase-target", &seed_sha])?;
    let other_rel = fixtures.write_file("other.txt", "upstream change\n", true)?;
    run_git_ok(repo, &["add", &other_rel])?;
    run_git_ok(repo, &["commit", "-m", "upstream commit"])?;
    run_git_ok(repo, &["cherry-pick", &mixed_sha])?;
    let cherry_sha = run_git_ok(repo, &["rev-parse", "HEAD"])?;
    // Delete turn checkpoint ref to prove attribution survives via refs/notes/waylode/attribution alone!
    run_git_ok(
        repo,
        &[
            "update-ref",
            "-d",
            "refs/gitpulse/turns/study004/0000000000000001",
        ],
    )?;
    let cherry_note =
        project_commit_attribution(repo, &cherry_sha).map_err(|e| e.into_message())?;
    write_attribution_note(repo, &cherry_sha, &cherry_note).map_err(|e| e.into_message())?;
    evals.push(score_attribution(
        "cherry_pick_and_rebase",
        repo,
        &cherry_sha,
        &file_rel,
        &agent_lines,
        &human_lines,
        "unmeasured analytical baseline (rewritten SHA has no prior reflog match)",
    )?);

    // Scenario 3: Squash (two commits squashed into one).
    fixtures.write_file(
        "attr_eval.rs",
        &format!("{mixed_content}fn human_followup() -> i32 {{ 203 }}\n"),
        false,
    )?;
    run_git_ok(repo, &["add", &file_rel])?;
    run_git_ok(repo, &["commit", "-m", "followup human edit"])?;
    run_git_ok(repo, &["reset", "--soft", "HEAD~2"])?;
    run_git_ok(repo, &["commit", "-m", "squashed commit"])?;
    let squash_sha = run_git_ok(repo, &["rev-parse", "HEAD"])?;
    let squash_note =
        project_commit_attribution(repo, &squash_sha).map_err(|e| e.into_message())?;
    write_attribution_note(repo, &squash_sha, &squash_note).map_err(|e| e.into_message())?;
    let human_with_followup = [
        human_lines[0],
        human_lines[1],
        "fn human_followup() -> i32 { 203 }",
    ];
    evals.push(score_attribution(
        "squash_commit",
        repo,
        &squash_sha,
        &file_rel,
        &agent_lines,
        &human_with_followup,
        "unmeasured analytical baseline (commit-level only; no hunk separation)",
    )?);

    // Scenario 4: Clone (fresh clone fetches refs/notes/waylode/attribution; zero reflog).
    let clone2_ws = ExclusiveTempDir::create_in(repo.parent().ok_or("no parent")?, "clone-verify")?;
    let clone2 = clone2_ws.path().join("repo");
    run_git_ok(
        clone2_ws.path(),
        &[
            "clone",
            "--local",
            repo.to_str().ok_or("non-utf8")?,
            clone2.to_str().ok_or("non-utf8")?,
        ],
    )?;
    run_git_ok(
        &clone2,
        &[
            "fetch",
            "origin",
            "refs/notes/waylode/attribution:refs/notes/waylode/attribution",
        ],
    )?;
    evals.push(score_attribution(
        "fresh_clone_with_notes",
        &clone2,
        &squash_sha,
        &file_rel,
        &agent_lines,
        &human_with_followup,
        "unmeasured analytical baseline (fresh clone has empty reflog)",
    )?);

    let _ = run_git_ok(repo, &["checkout", &base_sha]);
    Ok((evals, note_bytes))
}

fn score_attribution(
    scenario: &str,
    repo: &Path,
    commit_sha: &str,
    file_rel: &str,
    expected_agent_lines: &[&str],
    expected_human_lines: &[&str],
    reflog_baseline_note: &str,
) -> Result<AttributionEval, String> {
    let lines =
        GitReader::get_file_blame(repo.to_str().ok_or("non-utf8")?, file_rel, Some(commit_sha))
            .map_err(|e| e.into_message())?;

    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_count = 0usize;

    for l in &lines {
        let trimmed = l.content.trim();
        let is_agent_truth = expected_agent_lines.contains(&trimmed);
        let is_human_truth = expected_human_lines.contains(&trimmed);
        if !is_agent_truth && !is_human_truth {
            continue;
        }
        let pred_agent = l.provenance_actor.as_deref() == Some(ActorKind::Agent.as_str());
        match (is_agent_truth, pred_agent) {
            (true, true) => tp += 1,
            (true, false) => fn_count += 1,
            (false, true) => fp += 1,
            (false, false) => {}
        }
    }

    let precision = if tp + fp == 0 {
        0.0
    } else {
        tp as f64 / (tp + fp) as f64
    };
    let recall = if tp + fn_count == 0 {
        0.0
    } else {
        tp as f64 / (tp + fn_count) as f64
    };

    Ok(AttributionEval {
        scenario: scenario.to_string(),
        true_positives: tp,
        false_positives: fp,
        false_negatives: fn_count,
        precision,
        recall,
        reflog_baseline_note: reflog_baseline_note.to_string(),
    })
}

fn run_tamper_suite(repo: &Path, commit_sha: &str) -> Result<Vec<TamperResult>, String> {
    let tree_oid = run_git_ok(repo, &["rev-parse", &format!("{commit_sha}^{{tree}}")])?;
    let Some(base_bundle) =
        read_attestation_bundle(repo, commit_sha).map_err(|e| e.into_message())?
    else {
        return Err("missing base attestation bundle for tamper suite".to_string());
    };

    // Verify the unmodified control receipt first; if the control is already
    // invalid, fail the suite instead of crediting spurious tamper detections.
    let control_outcome = verify_attestation_bundle(
        &base_bundle,
        &tree_oid,
        false,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
    );
    if !control_outcome.is_valid() {
        return Err(format!(
            "tamper suite control receipt failed verification: {control_outcome:?}"
        ));
    }

    let mut results = Vec::new();
    let check_case =
        |name: &str, bundle: &AttestationBundle, expected_tree: &str, req_rekor: bool| {
            let outcome = verify_attestation_bundle(
                bundle,
                expected_tree,
                req_rekor,
                DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
            );
            TamperResult {
                case: name.to_string(),
                detected: !outcome.is_valid(),
                detail: format!("{outcome:?}"),
            }
        };

    // 1. Wrong tree_oid (subject mismatch / owner decision 10 enforcement)
    let fake_tree = "0".repeat(tree_oid.len());
    results.push(check_case(
        "tree_oid_mismatch",
        &base_bundle,
        &fake_tree,
        false,
    ));

    // 2. Forged signature / wrong key
    let mut forged_key = base_bundle.clone();
    let rogue_key = SigningKey::from_bytes(&[0x42; 32]);
    forged_key.public_key_pem =
        waylode_lib::engine::research_provenance::dsse::encode_ed25519_spki_pem(
            &rogue_key.verifying_key(),
        );
    results.push(check_case(
        "forged_key_substitution",
        &forged_key,
        &tree_oid,
        false,
    ));

    // 3. Altered verdict in DSSE payload without re-signing
    let mut altered_verdict = base_bundle.clone();
    if let Ok(raw) = B64.decode(&altered_verdict.dsse.payload) {
        let tampered = String::from_utf8_lossy(&raw).replace("passed", "failed");
        altered_verdict.dsse.payload = B64.encode(tampered.as_bytes());
    }
    results.push(check_case(
        "altered_verdict",
        &altered_verdict,
        &tree_oid,
        false,
    ));

    if let Some(rekor) = &base_bundle.rekor {
        // 4a. Envelope substitution (re-signed statement attached to original Rekor entry)
        let mut substituted_bundle = base_bundle.clone();
        let attacker_key = SigningKey::from_bytes(&[0x99; 32]);
        let substituted_note = VerificationNote {
            verdict: "passed".to_string(),
            verified_at: rekor.integrated_time,
            checked_by: "attacker".to_string(),
            task_id: None,
            details: None,
            tree_oid: None,
        };
        let sub_stmt = build_verification_statement(
            &substituted_note,
            commit_sha,
            &tree_oid,
            SigningMode::EphemeralEd25519,
            None,
            None,
        );
        let (sub_env, sub_pem) =
            sign_statement(&sub_stmt, &attacker_key).map_err(|e| e.into_message())?;
        substituted_bundle.dsse = sub_env;
        substituted_bundle.public_key_pem = sub_pem;
        substituted_bundle.envelope_sha256 =
            sha256_hex(&canonical_dsse_bytes(&substituted_bundle.dsse)?);
        results.push(check_case(
            "envelope_substitution",
            &substituted_bundle,
            &tree_oid,
            false,
        ));

        // 4b. Backdated timestamp with matching Rekor entry digest & valid Merkle
        // proof so verification actually reaches the timestamp skew check.
        let backdated_key = SigningKey::from_bytes(&[0x98; 32]);
        let integrated_ts = rekor.integrated_time;
        let backdated_note = VerificationNote {
            verdict: "passed".to_string(),
            verified_at: integrated_ts - 86_400,
            checked_by: "attacker".to_string(),
            task_id: None,
            details: None,
            tree_oid: None,
        };
        let bd_stmt = build_verification_statement(
            &backdated_note,
            commit_sha,
            &tree_oid,
            SigningMode::EphemeralEd25519,
            None,
            None,
        );
        let (bd_env, bd_pem) =
            sign_statement(&bd_stmt, &backdated_key).map_err(|e| e.into_message())?;
        let bd_env_bytes = canonical_dsse_bytes(&bd_env)?;
        let bd_env_sha = sha256_hex(&bd_env_bytes);
        let bd_rekor_req = build_hashedrekord_request(&bd_env_bytes, &backdated_key);
        let bd_body_bytes = serde_json::to_vec(&bd_rekor_req).map_err(|e| e.to_string())?;
        let bd_root = rfc6962_leaf_hash(&bd_body_bytes);
        let bd_checkpoint = format!(
            "rekor.bench.local - 1\n1\n{}\n\n— rekor.bench.local AAAA\n",
            B64.encode(bd_root)
        );
        let bd_bundle = AttestationBundle {
            schema_version: 1,
            status: AttestationStatus::Anchored,
            dsse: bd_env,
            public_key_pem: bd_pem,
            envelope_sha256: bd_env_sha,
            created_at: backdated_note.verified_at,
            rekor: Some(RekorEntryBundle {
                rekor_url: rekor.rekor_url.clone(),
                entry_uuid: "0".repeat(64),
                log_id: rekor.log_id.clone(),
                log_index: 0,
                integrated_time: integrated_ts,
                body_b64: B64.encode(&bd_body_bytes),
                signed_entry_timestamp_b64: None,
                inclusion_proof: RekorInclusionProof {
                    log_index: 0,
                    root_hash: hex_encode(&bd_root),
                    tree_size: 1,
                    hashes: Vec::new(),
                    checkpoint: bd_checkpoint,
                },
            }),
            anchor_error: None,
        };
        let bd_outcome = verify_attestation_bundle(
            &bd_bundle,
            &tree_oid,
            false,
            DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
        );
        let bd_detected = matches!(
            &bd_outcome,
            VerificationOutcome::Invalid { reason } if reason.contains("timestamp mismatch")
        );
        results.push(TamperResult {
            case: "backdated_timestamp".to_string(),
            detected: bd_detected,
            detail: format!("{bd_outcome:?}"),
        });

        // 5. Corrupted Merkle inclusion proof root hash
        let mut bad_root = base_bundle.clone();
        if let Some(r) = bad_root.rekor.as_mut() {
            r.inclusion_proof.root_hash = "f".repeat(64);
        }
        results.push(check_case(
            "corrupted_merkle_root",
            &bad_root,
            &tree_oid,
            false,
        ));

        // 6. Truncated Merkle inclusion proof
        let mut trunc_proof = base_bundle.clone();
        if let Some(r) = trunc_proof.rekor.as_mut() {
            if !r.inclusion_proof.hashes.is_empty() {
                r.inclusion_proof.hashes.pop();
            } else {
                r.inclusion_proof.tree_size = r.inclusion_proof.tree_size.saturating_add(10);
            }
        }
        results.push(check_case(
            "truncated_merkle_proof",
            &trunc_proof,
            &tree_oid,
            false,
        ));
    }

    // 7. Unanchored bundle rejected when require_rekor=true (fail-closed)
    let mut unanchored = base_bundle.clone();
    unanchored.status = AttestationStatus::UnanchoredLocalOnly;
    unanchored.rekor = None;
    results.push(check_case(
        "unanchored_rejected_when_rekor_required",
        &unanchored,
        &tree_oid,
        true,
    ));

    // 8. Git-note round trip: store tampered bundle, verify_commit rejects it,
    // then restore original bundle and re-verify the control.
    let repo_str = repo.to_str().ok_or("non-utf8 repo path")?;
    write_attestation_bundle(repo, commit_sha, &altered_verdict).map_err(|e| e.into_message())?;
    let note_tamper_outcome =
        verify_commit(repo_str, commit_sha, false).map_err(|e| e.into_message())?;
    write_attestation_bundle(repo, commit_sha, &base_bundle).map_err(|e| e.into_message())?;
    let restored_outcome =
        verify_commit(repo_str, commit_sha, false).map_err(|e| e.into_message())?;
    results.push(TamperResult {
        case: "git_note_tamper_round_trip".to_string(),
        detected: !note_tamper_outcome.is_valid() && restored_outcome.is_valid(),
        detail: format!("tampered={note_tamper_outcome:?}; restored={restored_outcome:?}"),
    });

    Ok(results)
}
