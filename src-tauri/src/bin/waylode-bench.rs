//! Unified Rust benchmark orchestrator for Waylode (`waylode-bench`).
//!
//! Drives both:
//! 1. All Rust `[[bench]]` targets discovered dynamically from `src-tauri/Cargo.toml`
//!    (`waylode-bench rust [--smoke] [--json-dir <dir>]`).
//! 2. Pinned public repository fixture fetch & SHA verification
//!    (`waylode-bench fixtures [--manifest <path>] [--cache-dir <dir>]`).
//! 3. Interleaved cross-client desktop benchmarks (Waylode vs installed
//!    competitors) across `small`, `kernel`, and `monorepo` repository scales,
//!    writing schema-1 JSON reports with `min_ns`, `p50_ns`, `p95_ns`, `max_ns`,
//!    and `iqr_ns` compatible with `scripts/bench-compare.mjs`
//!    (`waylode-bench cross-client ...`).
//! 4. Shared macOS memory & WKWebView XPC attribution via
//!    `scripts/native-sample.mjs --once` (`waylode-bench memory ...`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use waylode_lib::bench_harness::{interleave, Case, Opts, Report, Sample};
use waylode_lib::bench_probe::BenchProbeRecord;
use waylode_lib::procguard::LockedSpawn;

/// Documented tolerance (ms) between Waylode's internal `--bench-probe`
/// timestamps and external macOS OS window/display probes during parity checks.
const MAX_PROBE_PARITY_DELTA_MS: f64 = 150.0;

const USAGE: &str = "\
waylode-bench: unified Rust & cross-client desktop benchmark orchestrator.

USAGE:
    waylode-bench rust [--smoke] [--json-dir <dir>] [--manifest-path <path>]
                       [--filter <substr>] [--headless-only] [--list]
    waylode-bench fixtures [--manifest <path>] [--cache-dir <dir>]
                           [--scale <small|kernel|monorepo>] [--verify-only]
    waylode-bench cross-client [--manifest <path>] [--cache-dir <dir>]
                               [--out-dir <dir>] [--rounds <N>] [--warmup <W>]
                               [--clients <csv>] [--scales <csv>]
                               [--verify-probe-parity] [--dry-run]
    waylode-bench memory [--pid <pid>] [--app <suffix>]
";

#[derive(Debug, Clone, PartialEq, Eq)]
struct BenchTarget {
    name: String,
    requires_gui: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FixtureManifest {
    schema: u32,
    #[serde(default)]
    description: String,
    repositories: Vec<FixtureRepo>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FixtureRepo {
    scale: String,
    name: String,
    url: String,
    branch: String,
    commit: String,
    approx_commits: u64,
    #[serde(default)]
    description: String,
}

#[derive(Debug, Clone)]
struct ClientSpec {
    id: &'static str,
    app_bundle: &'static str,
    ps_suffix: &'static str,
    supports_bench_probe: bool,
}

const KNOWN_CLIENTS: &[ClientSpec] = &[
    ClientSpec {
        id: "waylode",
        app_bundle: "/Applications/Waylode.app",
        ps_suffix: "/Waylode.app/Contents/MacOS/waylode",
        supports_bench_probe: true,
    },
    ClientSpec {
        id: "gitkraken",
        app_bundle: "/Applications/GitKraken.app",
        ps_suffix: "/GitKraken.app/Contents/MacOS/GitKraken",
        supports_bench_probe: false,
    },
    ClientSpec {
        id: "tower",
        app_bundle: "/Applications/Tower.app",
        ps_suffix: "/Tower.app/Contents/MacOS/Tower",
        supports_bench_probe: false,
    },
    ClientSpec {
        id: "vscode",
        app_bundle: "/Applications/Visual Studio Code.app",
        ps_suffix: "/Visual Studio Code.app/Contents/MacOS/Electron",
        supports_bench_probe: false,
    },
    ClientSpec {
        id: "cursor",
        app_bundle: "/Applications/Cursor.app",
        ps_suffix: "/Cursor.app/Contents/MacOS/Cursor",
        supports_bench_probe: false,
    },
    ClientSpec {
        id: "zed",
        app_bundle: "/Applications/Zed.app",
        ps_suffix: "/Zed.app/Contents/MacOS/zed",
        supports_bench_probe: false,
    },
    ClientSpec {
        id: "conductor",
        app_bundle: "/Applications/Conductor.app",
        ps_suffix: "/Conductor.app/Contents/MacOS/Conductor",
        supports_bench_probe: false,
    },
];

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or(manifest_dir)
}

/// Dynamically discovers every `[[bench]]` target declared in a `Cargo.toml`.
fn discover_bench_targets(cargo_toml: &str) -> Vec<BenchTarget> {
    let mut targets = Vec::new();
    let mut in_bench = false;
    let mut name: Option<String> = None;
    let mut requires_gui = false;

    let flush =
        |targets: &mut Vec<BenchTarget>, name: &mut Option<String>, requires_gui: &mut bool| {
            if let Some(n) = name.take() {
                targets.push(BenchTarget {
                    name: n,
                    requires_gui: *requires_gui,
                });
            }
            *requires_gui = false;
        };

    for raw_line in cargo_toml.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if in_bench {
                flush(&mut targets, &mut name, &mut requires_gui);
            }
            in_bench = line == "[[bench]]";
            continue;
        }
        if !in_bench {
            continue;
        }
        if let Some(rest) = line.strip_prefix("name") {
            if let Some((_, rhs)) = rest.split_once('=') {
                let val = rhs.trim().trim_matches('"');
                if !val.is_empty() {
                    name = Some(val.to_string());
                }
            }
        } else if let Some(rest) = line.strip_prefix("required-features") {
            if rest.contains("\"gui\"") {
                requires_gui = true;
            }
        }
    }
    if in_bench {
        flush(&mut targets, &mut name, &mut requires_gui);
    }
    targets
}

fn load_fixture_manifest(path: &Path) -> Result<FixtureManifest, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read fixture manifest {}: {e}", path.display()))?;
    let manifest: FixtureManifest = serde_json::from_str(&text)
        .map_err(|e| format!("failed to parse fixture manifest {}: {e}", path.display()))?;
    if manifest.schema != 1 {
        return Err(format!(
            "unsupported fixture manifest schema {} (expected 1)",
            manifest.schema
        ));
    }
    if manifest.repositories.is_empty() {
        return Err("fixture manifest declares zero repositories".to_string());
    }
    for repo in &manifest.repositories {
        if repo.commit.len() != 40 || !repo.commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "fixture {} ({}) has invalid pinned commit SHA: {}",
                repo.name, repo.scale, repo.commit
            ));
        }
    }
    Ok(manifest)
}

fn default_cache_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WAYLODE_BENCH_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".cache")
            .join("waylode-bench")
            .join("repos");
    }
    std::env::temp_dir().join("waylode-bench-repos")
}

fn fixture_checkout_dir(cache_dir: &Path, repo: &FixtureRepo) -> PathBuf {
    cache_dir.join(format!("{}-{}", repo.scale, repo.name))
}

fn git_rev_parse_head(dir: &Path) -> Result<String, String> {
    let out = Command::new("git")
        .args(["-C", &dir.to_string_lossy(), "rev-parse", "HEAD"])
        .output_locked()
        .map_err(|e| format!("git rev-parse HEAD failed in {}: {e}", dir.display()))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse HEAD exited {} in {}: {}",
            out.status,
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn sync_and_verify_fixture(
    cache_dir: &Path,
    repo: &FixtureRepo,
    verify_only: bool,
) -> Result<PathBuf, String> {
    let dest = fixture_checkout_dir(cache_dir, repo);
    if !verify_only {
        std::fs::create_dir_all(cache_dir)
            .map_err(|e| format!("create cache dir {}: {e}", cache_dir.display()))?;
        if !dest.join(".git").exists() {
            println!(
                "fixtures : cloning {} ({}) from {} into {}",
                repo.name,
                repo.scale,
                repo.url,
                dest.display()
            );
            let status = Command::new("git")
                .args(["clone", "--no-tags", &repo.url, &dest.to_string_lossy()])
                .status_locked()
                .map_err(|e| format!("git clone {} failed: {e}", repo.url))?;
            if !status.success() {
                return Err(format!("git clone {} exited with {status}", repo.url));
            }
        }
        let head = git_rev_parse_head(&dest).unwrap_or_default();
        if head != repo.commit {
            let fetch = Command::new("git")
                .args([
                    "-C",
                    &dest.to_string_lossy(),
                    "fetch",
                    "--depth",
                    "1",
                    "origin",
                    &repo.commit,
                ])
                .status_locked()
                .map_err(|e| format!("git fetch {} failed: {e}", repo.commit))?;
            if !fetch.success() {
                // Fallback to full fetch if the server does not allow shallow commit fetch.
                let full = Command::new("git")
                    .args([
                        "-C",
                        &dest.to_string_lossy(),
                        "fetch",
                        "origin",
                        &repo.branch,
                    ])
                    .status_locked()
                    .map_err(|e| format!("git fetch origin {} failed: {e}", repo.branch))?;
                if !full.success() {
                    return Err(format!("git fetch failed for {}", repo.name));
                }
            }
            let checkout = Command::new("git")
                .args([
                    "-C",
                    &dest.to_string_lossy(),
                    "checkout",
                    "--detach",
                    "--force",
                    &repo.commit,
                ])
                .status_locked()
                .map_err(|e| format!("git checkout {} failed: {e}", repo.commit))?;
            if !checkout.success() {
                return Err(format!(
                    "git checkout {} exited with {checkout}",
                    repo.commit
                ));
            }
        }
    }

    if !dest.join(".git").exists() {
        return Err(format!(
            "fixture {} ({}) missing at {}",
            repo.name,
            repo.scale,
            dest.display()
        ));
    }
    let actual = git_rev_parse_head(&dest)?;
    if actual != repo.commit {
        return Err(format!(
            "fixture {} ({}) HEAD mismatch: expected {}, got {}",
            repo.name, repo.scale, repo.commit, actual
        ));
    }
    println!(
        "fixtures : verified {:<10} {:<14} HEAD={}",
        repo.scale, repo.name, actual
    );
    Ok(dest)
}

/// Parses `--bench-probe` NDJSON records emitted by Waylode.
fn parse_probe_records(text: &str) -> Vec<BenchProbeRecord> {
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let json_part = trimmed
                .strip_prefix("[bench-probe]")
                .map(str::trim)
                .unwrap_or(trimmed);
            if !json_part.starts_with('{') {
                return None;
            }
            serde_json::from_str::<BenchProbeRecord>(json_part).ok()
        })
        .collect()
}

/// Checks parity between Waylode's `--bench-probe` timestamp and an external OS
/// display/window probe within [`MAX_PROBE_PARITY_DELTA_MS`].
fn check_probe_parity(probe_ms: f64, external_ms: f64) -> Result<f64, String> {
    let delta = (external_ms - probe_ms).abs();
    if delta > MAX_PROBE_PARITY_DELTA_MS {
        return Err(format!(
            "probe parity exceeded tolerance: internal={probe_ms:.2}ms external={external_ms:.2}ms delta={delta:.2}ms > {MAX_PROBE_PARITY_DELTA_MS:.1}ms"
        ));
    }
    Ok(delta)
}

/// Invokes the shared `scripts/native-sample.mjs --once` collector so both
/// standalone soaks and lab runs use the exact same macOS process-tree +
/// `launchctl` + `footprint` WKWebView XPC attribution logic.
fn sample_memory_via_native_sample(
    pid: Option<u32>,
    app_suffix: Option<&str>,
) -> Result<Value, String> {
    let script = repo_root().join("scripts").join("native-sample.mjs");
    let mut cmd = Command::new("node");
    cmd.arg(&script).arg("--once");
    if let Some(p) = pid {
        cmd.arg("--pid").arg(p.to_string());
    }
    if let Some(suffix) = app_suffix {
        cmd.arg("--app").arg(suffix);
    }
    let out = cmd
        .output_locked()
        .map_err(|e| format!("failed to run {}: {e}", script.display()))?;
    if !out.status.success() {
        return Err(format!(
            "native-sample.mjs exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("invalid JSON from native-sample.mjs: {e}"))
}

fn run_rust_benches(args: &[String]) -> i32 {
    let mut smoke = false;
    let mut list_only = false;
    let mut headless_only = false;
    let mut filter: Option<String> = None;
    let mut manifest_path = repo_root().join("src-tauri").join("Cargo.toml");
    let mut json_dir = std::env::var_os("GITPULSE_BENCH_JSON_DIR").map(PathBuf::from);

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--smoke" => smoke = true,
            "--list" => list_only = true,
            "--headless-only" => headless_only = true,
            "--json-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench rust: --json-dir requires a path");
                    return 2;
                }
                json_dir = Some(PathBuf::from(&args[i]));
            }
            "--manifest-path" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench rust: --manifest-path requires a path");
                    return 2;
                }
                manifest_path = PathBuf::from(&args[i]);
            }
            "--filter" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench rust: --filter requires a substring");
                    return 2;
                }
                filter = Some(args[i].clone());
            }
            other => {
                eprintln!("waylode-bench rust: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }

    let cargo_toml = match std::fs::read_to_string(&manifest_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "waylode-bench rust: failed to read {}: {e}",
                manifest_path.display()
            );
            return 2;
        }
    };
    let mut targets = discover_bench_targets(&cargo_toml);
    if headless_only {
        targets.retain(|t| !t.requires_gui);
    }
    if let Some(sub) = &filter {
        targets.retain(|t| t.name.contains(sub.as_str()));
    }
    if targets.is_empty() {
        eprintln!("waylode-bench rust: no [[bench]] targets matched");
        return 2;
    }

    if list_only {
        for t in &targets {
            println!("{}", t.name);
        }
        return 0;
    }

    if let Some(dir) = &json_dir {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!(
                "waylode-bench rust: failed to create {}: {e}",
                dir.display()
            );
            return 2;
        }
    }

    println!(
        "waylode-bench: running {} Rust [[bench]] target(s){}",
        targets.len(),
        if smoke { " (smoke)" } else { "" }
    );

    let mut failed = Vec::new();
    for target in &targets {
        println!("::group::cargo bench --bench {}", target.name);
        let mut cmd = Command::new("cargo");
        cmd.arg("bench")
            .arg("--manifest-path")
            .arg(&manifest_path)
            .arg("--locked");
        if headless_only {
            cmd.arg("--no-default-features");
        }
        cmd.arg("--bench").arg(&target.name).arg("--");
        if smoke {
            cmd.arg("--smoke");
        }
        if let Some(dir) = &json_dir {
            cmd.env("GITPULSE_BENCH_JSON_DIR", dir);
        }
        let status = cmd.status_locked();
        println!("::endgroup::");
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => {
                eprintln!(
                    "waylode-bench: bench `{}` failed with status {s}",
                    target.name
                );
                failed.push(target.name.clone());
            }
            Err(e) => {
                eprintln!(
                    "waylode-bench: failed to spawn cargo for `{}`: {e}",
                    target.name
                );
                failed.push(target.name.clone());
            }
        }
    }

    if failed.is_empty() {
        println!(
            "waylode-bench: all {} Rust bench target(s) passed.",
            targets.len()
        );
        0
    } else {
        eprintln!(
            "waylode-bench: {}/{} Rust bench target(s) failed: {}",
            failed.len(),
            targets.len(),
            failed.join(", ")
        );
        1
    }
}

fn run_fixtures(args: &[String]) -> i32 {
    let mut manifest_path = repo_root()
        .join("src-tauri")
        .join("benches")
        .join("fixtures.json");
    let mut cache_dir = default_cache_dir();
    let mut verify_only = false;
    let mut scale_filter: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--manifest" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench fixtures: --manifest requires a path");
                    return 2;
                }
                manifest_path = PathBuf::from(&args[i]);
            }
            "--cache-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench fixtures: --cache-dir requires a path");
                    return 2;
                }
                cache_dir = PathBuf::from(&args[i]);
            }
            "--scale" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench fixtures: --scale requires a value");
                    return 2;
                }
                scale_filter = Some(args[i].clone());
            }
            "--verify-only" => verify_only = true,
            other => {
                eprintln!("waylode-bench fixtures: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }

    let manifest = match load_fixture_manifest(&manifest_path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("waylode-bench fixtures: {e}");
            return 2;
        }
    };

    let repos: Vec<&FixtureRepo> = manifest
        .repositories
        .iter()
        .filter(|r| scale_filter.as_deref().is_none_or(|s| r.scale == s))
        .collect();
    if repos.is_empty() {
        eprintln!("waylode-bench fixtures: no repositories matched filter");
        return 2;
    }

    let mut failed = 0;
    for repo in repos {
        if let Err(e) = sync_and_verify_fixture(&cache_dir, repo, verify_only) {
            eprintln!("waylode-bench fixtures: {e}");
            failed += 1;
        }
    }
    if failed > 0 {
        1
    } else {
        0
    }
}

/// Measures one cross-client round on macOS for a client + repository.
/// For Waylode, uses `--bench-probe=<file>` and optionally pairs it with an
/// external OS window-readiness probe (`--verify-probe-parity`).
/// For competitors, uses external OS window/process probes and the shared
/// `scripts/native-sample.mjs --once` memory collector.
fn measure_desktop_client_round(
    client: &ClientSpec,
    repo_dir: &Path,
    metric: &str,
    verify_probe_parity: bool,
    dry_run: bool,
) -> Sample {
    if dry_run {
        let base_us = match (client.id, metric) {
            ("waylode", "cold_start") => 180_000,
            ("waylode", "graph_first_paint") => 42_000,
            ("waylode", "scroll_raf_cadence") => 8_300,
            ("waylode", "status_refresh") => 14_000,
            (_, "cold_start") => 950_000,
            (_, "graph_first_paint") => 260_000,
            (_, "scroll_raf_cadence") => 16_700,
            (_, "status_refresh") => 85_000,
            _ => 50_000,
        };
        let mut sample = Sample::default()
            .elapsed(Duration::from_micros(base_us))
            .counter("rounds", 1);
        if verify_probe_parity && client.supports_bench_probe && metric == "cold_start" {
            let probe_ms = base_us as f64 / 1000.0;
            let external_ms = probe_ms + 12.0;
            let delta = check_probe_parity(probe_ms, external_ms)
                .expect("dry-run probe parity stays within tolerance");
            sample = sample.metric("probe_parity_delta_ms", delta);
        }
        return sample;
    }

    // Live macOS desktop lab measurement path.
    let probe_file = std::env::temp_dir().join(format!(
        "waylode-probe-{}-{}-{}.jsonl",
        client.id,
        metric,
        std::process::id()
    ));
    let _ = std::fs::remove_file(&probe_file);

    let started = Instant::now();
    let mut cmd = if client.supports_bench_probe {
        let bin = Path::new(client.app_bundle).join("Contents/MacOS/waylode");
        let mut c = Command::new(bin);
        c.arg(format!("--bench-probe={}", probe_file.display()))
            .arg(repo_dir);
        c
    } else {
        let mut c = Command::new("open");
        c.args(["-n", "-a", client.app_bundle, "--args"])
            .arg(repo_dir);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn_locked().unwrap_or_else(|e| {
        panic!(
            "failed to launch {} ({}): {e}",
            client.id, client.app_bundle
        )
    });

    // External OS window readiness check (macOS System Events).
    let external_elapsed = wait_for_external_window_ready(client.id, Duration::from_secs(30));
    let mut measured = external_elapsed;
    let mut sample = Sample::default().counter("rounds", 1);

    if client.supports_bench_probe {
        if let Ok(text) = std::fs::read_to_string(&probe_file) {
            let records = parse_probe_records(&text);
            let target_event = match metric {
                "cold_start" => "cold_start_mounted",
                "graph_first_paint" => "graph_first_paint",
                "scroll_raf_cadence" => "scroll_raf_cadence",
                "status_refresh" => "status_refresh",
                _ => "cold_start_mounted",
            };
            if let Some(rec) = records.iter().find(|r| r.event == target_event) {
                let probe_dur = Duration::from_nanos(rec.monotonic_ns);
                measured = probe_dur;
                if verify_probe_parity && metric == "cold_start" {
                    let probe_ms = probe_dur.as_secs_f64() * 1000.0;
                    let ext_ms = external_elapsed.as_secs_f64() * 1000.0;
                    match check_probe_parity(probe_ms, ext_ms) {
                        Ok(delta) => {
                            sample = sample.metric("probe_parity_delta_ms", delta);
                        }
                        Err(msg) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            panic!("{msg}");
                        }
                    }
                }
            }
        }
    }

    // Collect attributed memory via the shared `scripts/native-sample.mjs --once`
    // collector (includes macOS `launchctl` + `footprint` WKWebView XPC attribution).
    if let Ok(mem) = sample_memory_via_native_sample(Some(child.id()), Some(client.ps_suffix)) {
        if let Some(app_rss) = mem.pointer("/sample/app/rssKib").and_then(Value::as_f64) {
            sample = sample.metric("app_rss_mib", app_rss / 1024.0);
        }
        if let Some(helpers_rss) = mem
            .pointer("/sample/helpers/rssKib")
            .and_then(Value::as_f64)
        {
            sample = sample.metric("helpers_rss_mib", helpers_rss / 1024.0);
        }
        if mem.pointer("/sample/webkit/status").and_then(Value::as_str) == Some("measured") {
            if let Some(wk_rss) = mem.pointer("/sample/webkit/rssKib").and_then(Value::as_f64) {
                sample = sample.metric("webkit_rss_mib", wk_rss / 1024.0);
            }
            if let Some(total) = mem
                .pointer("/summary/totalAttributedRssMib/last")
                .and_then(Value::as_f64)
            {
                sample = sample.metric("total_attributed_rss_mib", total);
            }
        }
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&probe_file);

    sample.elapsed(if measured.is_zero() {
        started.elapsed()
    } else {
        measured
    })
}

fn wait_for_external_window_ready(client_id: &str, timeout: Duration) -> Duration {
    let started = Instant::now();
    #[cfg(target_os = "macos")]
    {
        let app_name = match client_id {
            "waylode" => "Waylode",
            "gitkraken" => "GitKraken",
            "tower" => "Tower",
            "vscode" => "Code",
            "cursor" => "Cursor",
            "zed" => "Zed",
            "conductor" => "Conductor",
            other => other,
        };
        let script = format!(
            "tell application \"System Events\" to count windows of process \"{app_name}\""
        );
        while started.elapsed() < timeout {
            if let Ok(out) = Command::new("osascript")
                .args(["-e", &script])
                .output_locked()
            {
                if out.status.success() {
                    let count: usize = String::from_utf8_lossy(&out.stdout)
                        .trim()
                        .parse()
                        .unwrap_or(0);
                    if count > 0 {
                        return started.elapsed();
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (client_id, timeout);
    }
    started.elapsed()
}

fn run_cross_client(args: &[String]) -> i32 {
    let mut manifest_path = repo_root()
        .join("src-tauri")
        .join("benches")
        .join("fixtures.json");
    let mut cache_dir = default_cache_dir();
    let mut out_dir = repo_root()
        .join("docs")
        .join("perf-data")
        .join("cross-client");
    let mut rounds: usize = 5;
    let mut warmup: usize = 1;
    let mut client_filter: Option<Vec<String>> = None;
    let mut scale_filter: Option<Vec<String>> = None;
    let mut verify_probe_parity = false;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--manifest" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench cross-client: --manifest requires a path");
                    return 2;
                }
                manifest_path = PathBuf::from(&args[i]);
            }
            "--cache-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench cross-client: --cache-dir requires a path");
                    return 2;
                }
                cache_dir = PathBuf::from(&args[i]);
            }
            "--out-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench cross-client: --out-dir requires a path");
                    return 2;
                }
                out_dir = PathBuf::from(&args[i]);
            }
            "--rounds" => {
                i += 1;
                rounds = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
                if rounds == 0 {
                    eprintln!("waylode-bench cross-client: --rounds must be > 0");
                    return 2;
                }
            }
            "--warmup" => {
                i += 1;
                warmup = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(1);
            }
            "--clients" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench cross-client: --clients requires a csv list");
                    return 2;
                }
                client_filter = Some(
                    args[i]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                );
            }
            "--scales" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench cross-client: --scales requires a csv list");
                    return 2;
                }
                scale_filter = Some(
                    args[i]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                );
            }
            "--verify-probe-parity" => verify_probe_parity = true,
            "--dry-run" => dry_run = true,
            other => {
                eprintln!("waylode-bench cross-client: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }

    let manifest = match load_fixture_manifest(&manifest_path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("waylode-bench cross-client: {e}");
            return 2;
        }
    };

    let repos: Vec<&FixtureRepo> = manifest
        .repositories
        .iter()
        .filter(|r| {
            scale_filter
                .as_ref()
                .is_none_or(|list| list.iter().any(|s| s == &r.scale))
        })
        .collect();
    if repos.is_empty() {
        eprintln!("waylode-bench cross-client: no repository scales matched");
        return 2;
    }

    let clients: Vec<&ClientSpec> = KNOWN_CLIENTS
        .iter()
        .filter(|c| match &client_filter {
            Some(list) => list.iter().any(|id| id == c.id),
            None => dry_run || c.id == "waylode" || Path::new(c.app_bundle).exists(),
        })
        .collect();
    if clients.is_empty() {
        eprintln!("waylode-bench cross-client: no desktop clients available");
        return 2;
    }

    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!(
            "waylode-bench cross-client: create {}: {e}",
            out_dir.display()
        );
        return 2;
    }

    let metrics = [
        "cold_start",
        "graph_first_paint",
        "scroll_raf_cadence",
        "status_refresh",
    ];

    for repo in repos {
        let repo_dir = if dry_run {
            fixture_checkout_dir(&cache_dir, repo)
        } else {
            match sync_and_verify_fixture(&cache_dir, repo, true) {
                Ok(dir) => dir,
                Err(e) => {
                    eprintln!("waylode-bench cross-client: {e}");
                    return 1;
                }
            }
        };

        let bench_name = format!("cross-client-{}", repo.scale);
        let opts = Opts {
            smoke: rounds <= 3,
            json: Some(out_dir.join(format!("{bench_name}.json"))),
        };
        let mut report = Report::new_with_opts(bench_name, opts);
        report.note(format!(
            "fixture={} ({}) commit={} clients=[{}] dry_run={} probe_parity={}",
            repo.name,
            repo.scale,
            repo.commit,
            clients.iter().map(|c| c.id).collect::<Vec<_>>().join(","),
            dry_run,
            verify_probe_parity,
        ));
        report.note(
            "measurement asymmetry: Waylode records internal --bench-probe timestamps paired with external OS window probes; competitors use external OS window/input probes and shared scripts/native-sample.mjs memory attribution",
        );

        for metric in metrics {
            let mut cases: Vec<Case<'_>> = Vec::new();
            for client in &clients {
                let repo_dir = repo_dir.clone();
                let client = (*client).clone();
                let row_name = format!("{metric} / {}", client.id);
                cases.push(
                    Case::new(row_name, move || {
                        measure_desktop_client_round(
                            &client,
                            &repo_dir,
                            metric,
                            verify_probe_parity,
                            dry_run,
                        )
                    })
                    .ungated(),
                );
            }
            report.extend(interleave(cases, rounds, warmup));
        }

        report.finish();
    }

    0
}

fn run_memory(args: &[String]) -> i32 {
    let mut pid: Option<u32> = None;
    let mut app: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pid" => {
                i += 1;
                pid = args.get(i).and_then(|s| s.parse().ok());
                if pid.is_none() {
                    eprintln!("waylode-bench memory: --pid requires an integer");
                    return 2;
                }
            }
            "--app" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("waylode-bench memory: --app requires a suffix");
                    return 2;
                }
                app = Some(args[i].clone());
            }
            other => {
                eprintln!("waylode-bench memory: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }

    match sample_memory_via_native_sample(pid, app.as_deref()) {
        Ok(json) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json).unwrap_or_else(|_| json.to_string())
            );
            0
        }
        Err(e) => {
            eprintln!("waylode-bench memory: {e}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(subcommand) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        std::process::exit(0);
    };
    let code = match subcommand {
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            0
        }
        "rust" => run_rust_benches(&args[1..]),
        "fixtures" => run_fixtures(&args[1..]),
        "cross-client" => run_cross_client(&args[1..]),
        "memory" => run_memory(&args[1..]),
        other => {
            eprintln!("waylode-bench: unknown subcommand `{other}`\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn discovers_all_24_bench_targets_from_cargo_toml() {
        let cargo_path = repo_root().join("src-tauri").join("Cargo.toml");
        let text = std::fs::read_to_string(&cargo_path).expect("read src-tauri/Cargo.toml");
        let targets = discover_bench_targets(&text);
        let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            targets.len(),
            24,
            "expected all 24 [[bench]] targets, got {}: {:?}",
            targets.len(),
            names
        );
        for required in [
            "host_load",
            "process_spawn",
            "adv_w4b_fork_aftermath",
            "graph_diff",
            "watcher",
            "repo_read",
            "worktree_create",
        ] {
            assert!(
                names.contains(&required),
                "missing expected bench `{required}` in {names:?}"
            );
        }
    }

    #[test]
    fn loads_pinned_fixture_manifest_with_three_scales() {
        let manifest_path = repo_root()
            .join("src-tauri")
            .join("benches")
            .join("fixtures.json");
        let manifest = load_fixture_manifest(&manifest_path).expect("valid fixtures.json");
        let scales: BTreeMap<&str, &str> = manifest
            .repositories
            .iter()
            .map(|r| (r.scale.as_str(), r.commit.as_str()))
            .collect();
        assert!(scales.contains_key("small"));
        assert!(scales.contains_key("kernel"));
        assert!(scales.contains_key("monorepo"));
        assert_eq!(scales.len(), 3);
    }

    #[test]
    fn parses_probe_records_and_checks_parity_tolerance() {
        let ndjson = r#"
{"event":"cold_start_process","epoch_ms":1700000000000,"monotonic_ns":1000}
[bench-probe] {"event":"cold_start_mounted","epoch_ms":1700000000180,"monotonic_ns":180000000}
"#;
        let records = parse_probe_records(ndjson);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].event, "cold_start_process");
        assert_eq!(records[1].event, "cold_start_mounted");
        assert_eq!(records[1].monotonic_ns, 180_000_000);

        assert!(check_probe_parity(180.0, 195.0).is_ok());
        assert!(check_probe_parity(180.0, 500.0).is_err());
    }

    #[test]
    fn cross_client_dry_run_emits_schema_1_reports_with_iqr() {
        let out = tempfile::tempdir().expect("tempdir");
        let code = run_cross_client(&[
            "--out-dir".to_string(),
            out.path().to_string_lossy().into_owned(),
            "--rounds".to_string(),
            "3".to_string(),
            "--warmup".to_string(),
            "1".to_string(),
            "--clients".to_string(),
            "waylode,gitkraken".to_string(),
            "--verify-probe-parity".to_string(),
            "--dry-run".to_string(),
        ]);
        assert_eq!(code, 0);
        for scale in ["small", "kernel", "monorepo"] {
            let file = out.path().join(format!("cross-client-{scale}.json"));
            let text = std::fs::read_to_string(&file).expect("report written");
            let report: Value = serde_json::from_str(&text).expect("valid JSON");
            assert_eq!(report["schema"], 1);
            assert_eq!(report["bench"], format!("cross-client-{scale}"));
            let rows = report["rows"].as_object().expect("rows object");
            assert_eq!(rows.len(), 8);
            for (name, row) in rows {
                assert!(row["min_ns"].as_u64().is_some(), "{name} missing min_ns");
                assert!(row["p50_ns"].as_u64().is_some(), "{name} missing p50_ns");
                assert!(row["p95_ns"].as_u64().is_some(), "{name} missing p95_ns");
                assert!(row["max_ns"].as_u64().is_some(), "{name} missing max_ns");
                assert!(row["iqr_ns"].as_u64().is_some(), "{name} missing iqr_ns");
            }
        }
    }
}
