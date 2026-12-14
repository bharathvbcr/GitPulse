//! End-to-end multi-agent replay benchmark across three interleaved arms:
//!
//! 1. `waylode`: full Waylode stack (`waylode-mcp` -> `waylode_worktree_create`
//!    / `add_worktree_with_devmap`, live DevMap overlay refresh via
//!    `waylode_worktree_overlay_sync`, Host-Load Governor build slots via
//!    `waylode-hook lease`, `waylode_worktree_commit`, and ODB batched landing
//!    via `waylode_worktree_merge_batch`).
//! 2. `plain_worktree`: plain `git worktree add` without CoW cache seeding or
//!    DevMap provisioning, direct `cargo check` + `cargo test`, `git commit`,
//!    and sequential `git merge`.
//! 3. `shared_checkout`: `N` concurrent agent lanes editing, building, testing,
//!    and committing in the same shared checkout.
//!
//! Run with:
//!   `cargo bench --manifest-path src-tauri/Cargo.toml --bench multi_agent_replay`
//!   (`-- --smoke` for 3 samples; `GITPULSE_BENCH_REPO=<path>` for a real-scale
//!   warmed checkout; `GITPULSE_REPLAY_LANES=4,8,10` to configure lane counts).
//!
//! All edits are deterministic local file mutations (no live LLM calls). Every
//! round captures per-lane phase timings, Host-Load Governor slot-queue wait
//! times, memory pressure samples, throughput (`lanes_per_min`), `failure_rate`,
//! and exact volume `df -k` disk deltas (`disk_delta_bytes`).

mod common;

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::time::{Duration, Instant};
use waylode_lib::mcp::{self, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::sysload::lease::{capacity, Load, DEFAULT_SLOTS};

const DEFAULT_LANES: &[usize] = &[4, 8, 10];
const DEFAULT_ROUNDS: usize = 5;
const DEFAULT_WARMUP: usize = 1;
const MAX_SYNTHETIC_LANES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    Waylode,
    PlainWorktree,
    SharedCheckout,
}

impl Arm {
    fn slug(self) -> &'static str {
        match self {
            Self::Waylode => "waylode",
            Self::PlainWorktree => "plain_worktree",
            Self::SharedCheckout => "shared_checkout",
        }
    }
}

/// Describes the target repository (either a pinned real-scale snapshot via
/// `GITPULSE_BENCH_REPO` or a self-contained synthetic Rust + frontend crate).
#[derive(Clone)]
struct ReplayTarget {
    repo_root: PathBuf,
    base_branch: String,
    base_oid: String,
    /// Relative path to `Cargo.toml` from `repo_root` (e.g. `Cargo.toml` or `src-tauri/Cargo.toml`).
    cargo_manifest_rel: PathBuf,
    /// Whether `devmap` store exists on the anchor checkout.
    has_devmap: bool,
    /// Whether this is a real checkout (`GITPULSE_BENCH_REPO`) vs synthetic fixture.
    is_real_repo: bool,
    /// Deterministic per-lane Rust files (repo-relative).
    rust_files: Vec<PathBuf>,
    /// Deterministic per-lane frontend files (repo-relative).
    frontend_files: Vec<PathBuf>,
    /// Optional path to `waylode-mcp` binary for live stdio JSON-RPC driving.
    mcp_bin: Option<PathBuf>,
    /// Optional path to `waylode-hook` binary for live POSIX `fcntl` build-slot leasing.
    hook_bin: Option<PathBuf>,
}

/// Per-lane telemetry collected during a single round.
#[derive(Default, Clone)]
struct LaneMetrics {
    succeeded: bool,
    branch: Option<String>,
    worktree_path: Option<PathBuf>,
    create_ms: f64,
    edit_ms: f64,
    overlay_ms: f64,
    slot_wait_ms: f64,
    build_ms: f64,
    commit_ms: f64,
}

/// Drives Waylode MCP tools either through a real `waylode-mcp` child process
/// (JSON-RPC over stdio) or directly through `waylode_lib::mcp::process_request`.
enum McpClient {
    Subprocess {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
        next_id: u64,
    },
    InProcess {
        era: Era,
    },
}

impl McpClient {
    fn open(mcp_bin: Option<&Path>) -> Self {
        if let Some(bin) = mcp_bin {
            if let Ok(mut child) = Command::new(bin)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn_locked()
            {
                if let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) {
                    let mut client = Self::Subprocess {
                        child,
                        stdin,
                        stdout: BufReader::new(stdout),
                        next_id: 1,
                    };
                    // Handshake `initialize` so the stdio server is ready for `tools/call`.
                    if client
                        .request(
                            "initialize",
                            json!({
                                "protocolVersion": mcp::PROTOCOL_VERSION,
                                "capabilities": {},
                                "clientInfo": { "name": "multi-agent-replay", "version": "1" }
                            }),
                        )
                        .is_ok()
                    {
                        return client;
                    }
                }
            }
        }
        Self::InProcess { era: Era::Unknown }
    }

    fn mode_label(&self) -> &'static str {
        match self {
            Self::Subprocess { .. } => "waylode-mcp-stdio",
            Self::InProcess { .. } => "waylode-mcp-inprocess",
        }
    }

    fn request(&mut self, method: &str, mut params: Value) -> Result<Value, String> {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": mcp::PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientInfo": { "name": "multi-agent-replay", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        match self {
            Self::Subprocess {
                stdin,
                stdout,
                next_id,
                ..
            } => {
                let id = *next_id;
                *next_id += 1;
                let frame = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                });
                let line = serde_json::to_string(&frame).map_err(|e| e.to_string())?;
                writeln!(stdin, "{line}").map_err(|e| format!("mcp write: {e}"))?;
                stdin.flush().map_err(|e| format!("mcp flush: {e}"))?;
                let mut reply = String::new();
                stdout
                    .read_line(&mut reply)
                    .map_err(|e| format!("mcp read: {e}"))?;
                if reply.trim().is_empty() {
                    return Err("mcp server closed stdout".to_string());
                }
                serde_json::from_str(&reply).map_err(|e| format!("mcp json: {e}"))
            }
            Self::InProcess { era } => {
                let req = JsonRpcRequest {
                    jsonrpc: "2.0".into(),
                    id: Some(json!(1)),
                    method: method.into(),
                    params,
                };
                let resp = mcp::process_request(req, era)
                    .ok_or_else(|| "mcp returned no response".to_string())?;
                serde_json::to_value(resp).map_err(|e| e.to_string())
            }
        }
    }

    fn call_tool(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let resp = self.request(
            "tools/call",
            json!({
                "name": tool,
                "arguments": arguments,
            }),
        )?;
        if !resp["error"].is_null() {
            return Err(format!("{tool}: JSON-RPC error {}", resp["error"]));
        }
        let result = &resp["result"];
        if result["isError"] == true {
            return Err(format!("{tool}: {}", result["content"][0]["text"]));
        }
        Ok(result["structuredContent"].clone())
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Self::Subprocess { child, .. } = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Lightweight in-process build-slot governor fallback when `waylode-hook` is not
/// built beside the benchmark binary. Bounds concurrent builds using
/// `sysload::lease::capacity` and records exact slot-queue wait times.
struct SlotGate {
    limit: usize,
    state: Mutex<usize>,
    cv: Condvar,
}

impl SlotGate {
    fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            state: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self) -> (SlotGuard<'_>, Duration) {
        let start = Instant::now();
        let mut active = self.state.lock().expect("slot gate mutex");
        while *active >= self.limit {
            active = self.cv.wait(active).expect("slot gate condvar");
        }
        *active += 1;
        (SlotGuard { gate: self }, start.elapsed())
    }
}

struct SlotGuard<'a> {
    gate: &'a SlotGate,
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        let mut active = self.gate.state.lock().expect("slot gate mutex");
        *active = active.saturating_sub(1);
        self.gate.cv.notify_one();
    }
}

fn text(path: &Path) -> &str {
    path.to_str().expect("path is UTF-8")
}

/// Reads exact volume used bytes via `df -k <path>` (APFS physical blocks on
/// macOS, filesystem used KiB on Linux).
fn volume_used_bytes(path: &Path) -> Option<u64> {
    let output = Command::new("df")
        .args(["-k", text(path)])
        .output_locked()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let data_line = stdout.lines().nth(1)?;
    let used_kib: u64 = data_line.split_whitespace().nth(2)?.parse().ok()?;
    Some(used_kib.saturating_mul(1024))
}

/// Samples host memory pressure (0..100%) using Waylode's own `sysload::OsSensor`.
fn sample_mem_pressure_pct(dir: &Path) -> f64 {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use waylode_lib::sysload::{OsSensor, Sensor};
        let sample = OsSensor::new(dir).sample();
        let v = serde_json::to_value(sample).unwrap_or(Value::Null);
        if let Some(pct) = v
            .pointer("/memory/value/used_pct")
            .or_else(|| v.pointer("/memory/value/pressure_pct"))
            .and_then(Value::as_f64)
        {
            return pct;
        }
        let used = v
            .pointer("/memory/value/used_bytes")
            .and_then(Value::as_f64);
        let total = v
            .pointer("/memory/value/total_bytes")
            .and_then(Value::as_f64);
        if let (Some(u), Some(t)) = (used, total) {
            if t > 0.0 {
                return (u / t) * 100.0;
            }
        }
        0.0
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = dir;
        0.0
    }
}

/// Discovers a sibling compiled Waylode binary (`waylode-mcp` or `waylode-hook`)
/// from an explicit env var or next to `current_exe()`.
fn discover_binary(env_var: &str, name: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env_var).map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    // Bench binaries live in `target/<profile>/deps/<bench>-<hash>`; sibling
    // crate binaries live in `target/<profile>/<name>`.
    let mut dir = exe.parent()?;
    if dir.file_name().is_some_and(|n| n == "deps") {
        dir = dir.parent()?;
    }
    let candidate = dir.join(name);
    candidate.is_file().then_some(candidate)
}

fn parse_lanes() -> Vec<usize> {
    let mut cli_raw = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--lanes" {
            cli_raw = args.next();
        }
    }
    let raw = cli_raw.or_else(|| std::env::var("GITPULSE_REPLAY_LANES").ok());
    if let Some(raw) = raw {
        let parsed: Vec<usize> = raw
            .split(',')
            .filter_map(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| (2..=32).contains(&n))
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    DEFAULT_LANES.to_vec()
}

fn median_f64(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values[values.len() / 2]
}

fn build_synthetic_fixture(root: &Path, max_lanes: usize) -> ReplayTarget {
    let main = root.join("main");
    std::fs::create_dir_all(main.join("src")).expect("mkdir src");
    std::fs::create_dir_all(main.join("web/src")).expect("mkdir web/src");

    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Bench"]);
    git(&main, &["config", "user.email", "bench@example.com"]);
    git(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(
        main.join(".git/info/exclude"),
        ".devcouncil/\n.devmap/\n.gitpulse/\nnode_modules/\ntarget/\n",
    )
    .expect("write exclude");

    std::fs::write(
        main.join("Cargo.toml"),
        "[package]\nname = \"replay_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");

    let mut lib_rs = String::new();
    let mut rust_files = Vec::new();
    let mut frontend_files = Vec::new();
    for i in 0..max_lanes.max(MAX_SYNTHETIC_LANES) {
        lib_rs.push_str(&format!("pub mod lane_{i:02};\n"));
        let rs_rel = PathBuf::from(format!("src/lane_{i:02}.rs"));
        std::fs::write(
            main.join(&rs_rel),
            format!(
                "pub fn compute_{i:02}(x: u64) -> u64 {{\n    x.wrapping_add({i})\n}}\n\n\
                 #[cfg(test)]\nmod tests {{\n    use super::*;\n    #[test]\n    \
                 fn lane_{i:02}_works() {{\n        assert_eq!(compute_{i:02}(10), {});\n    }}\n}}\n",
                10 + i
            ),
        )
        .expect("write lane rust file");
        rust_files.push(rs_rel);

        let web_rel = PathBuf::from(format!("web/src/lane_{i:02}.ts"));
        std::fs::write(
            main.join(&web_rel),
            format!("export const LANE_{i:02}_REV = 0;\nexport function label_{i:02}() {{ return \"lane-{i:02}\"; }}\n"),
        )
        .expect("write lane frontend file");
        frontend_files.push(web_rel);
    }
    std::fs::write(main.join("src/lib.rs"), lib_rs).expect("write src/lib.rs");
    std::fs::write(
        main.join("package.json"),
        "{\"name\":\"replay-fixture\",\"version\":\"0.1.0\"}\n",
    )
    .expect("write package.json");

    git(&main, &["add", "-A"]);
    git(
        &main,
        &["commit", "-q", "-m", "chore: initial replay fixture"],
    );
    trust_repo(&main);

    // Warm `target/` so incremental `cargo check` and `cargo test` in CoW worktrees
    // reuse compiled artifacts while plain `git worktree` starts cold.
    let warm = Command::new("cargo")
        .args(["test", "--offline", "--no-run"])
        .current_dir(&main)
        .output_locked()
        .expect("warm cargo test --no-run");
    assert!(
        warm.status.success(),
        "warming synthetic fixture failed: {}",
        String::from_utf8_lossy(&warm.stderr)
    );

    // Seed an ignored `node_modules` directory so CoW cache cloning exercises both caches.
    let nm = main.join("node_modules");
    for d in 0..40 {
        let pkg = nm.join(format!("pkg-{d:02}"));
        std::fs::create_dir_all(&pkg).expect("mkdir node_modules pkg");
        for f in 0..10 {
            std::fs::write(
                pkg.join(format!("mod{f}.js")),
                format!("module.exports = {};\n", d * 10 + f),
            )
            .expect("write node_modules file");
        }
    }

    // Build DevMap store if `devmap` CLI is available on PATH or `GITPULSE_DEVMAP_BIN`.
    let devmap = std::env::var("GITPULSE_DEVMAP_BIN").unwrap_or_else(|_| "devmap".to_string());
    let has_devmap = Command::new(&devmap)
        .args(["build", "--manifest"])
        .current_dir(&main)
        .output_locked()
        .is_ok_and(|out| out.status.success() && devmap_query::paths::store_path(&main).is_file());

    let base_oid = git(&main, &["rev-parse", "HEAD"]).trim().to_string();
    ReplayTarget {
        repo_root: main,
        base_branch: "main".to_string(),
        base_oid,
        cargo_manifest_rel: PathBuf::from("Cargo.toml"),
        has_devmap,
        is_real_repo: false,
        rust_files,
        frontend_files,
        mcp_bin: discover_binary("WAYLODE_MCP_BIN", "waylode-mcp"),
        hook_bin: discover_binary("WAYLODE_HOOK_BIN", "waylode-hook"),
    }
}

fn load_real_target(path: PathBuf, max_lanes: usize) -> ReplayTarget {
    trust_repo(&path);
    let base_branch = git(&path, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();
    let base_oid = git(&path, &["rev-parse", "HEAD"]).trim().to_string();
    let cargo_manifest_rel = if path.join("src-tauri/Cargo.toml").is_file() {
        PathBuf::from("src-tauri/Cargo.toml")
    } else if path.join("Cargo.toml").is_file() {
        PathBuf::from("Cargo.toml")
    } else {
        panic!(
            "GITPULSE_BENCH_REPO={} has neither src-tauri/Cargo.toml nor Cargo.toml",
            path.display()
        );
    };
    let has_devmap = devmap_query::paths::store_path(&path).is_file();

    let tracked = git(&path, &["ls-files"]);
    let mut rust_files: Vec<PathBuf> = tracked
        .lines()
        .filter(|l| {
            l.ends_with(".rs")
                && !l.contains("/tests/")
                && !l.contains("/benches/")
                && !l.contains("/vendored/")
                && !l.contains("/framework/")
        })
        .take(max_lanes.max(MAX_SYNTHETIC_LANES))
        .map(PathBuf::from)
        .collect();
    if rust_files.len() < max_lanes {
        panic!(
            "GITPULSE_BENCH_REPO={} has only {} candidate .rs files, need at least {max_lanes}",
            path.display(),
            rust_files.len()
        );
    }
    rust_files.truncate(max_lanes.max(MAX_SYNTHETIC_LANES));

    let mut frontend_files: Vec<PathBuf> = tracked
        .lines()
        .filter(|l| {
            (l.ends_with(".ts") || l.ends_with(".svelte") || l.ends_with(".js"))
                && l.starts_with("src/")
                && !l.ends_with(".test.ts")
        })
        .take(max_lanes.max(MAX_SYNTHETIC_LANES))
        .map(PathBuf::from)
        .collect();
    while frontend_files.len() < max_lanes.max(MAX_SYNTHETIC_LANES) {
        let idx = frontend_files.len();
        frontend_files.push(PathBuf::from(format!("replay_web/lane_{idx:02}.ts")));
    }

    ReplayTarget {
        repo_root: path,
        base_branch,
        base_oid,
        cargo_manifest_rel,
        has_devmap,
        is_real_repo: true,
        rust_files,
        frontend_files,
        mcp_bin: discover_binary("WAYLODE_MCP_BIN", "waylode-mcp"),
        hook_bin: discover_binary("WAYLODE_HOOK_BIN", "waylode-hook"),
    }
}

/// Deterministic multi-file Rust + frontend edits for lane `lane_idx` in `round_id`.
fn apply_lane_edits(
    target: &ReplayTarget,
    worktree: &Path,
    lane_idx: usize,
    round_id: usize,
) -> Result<Vec<String>, String> {
    let rs_rel = &target.rust_files[lane_idx];
    let fe_rel = &target.frontend_files[lane_idx];
    let rs_abs = worktree.join(rs_rel);
    let fe_abs = worktree.join(fe_rel);

    if target.is_real_repo {
        let mut rs_body = std::fs::read_to_string(&rs_abs)
            .map_err(|e| format!("read {}: {e}", rs_rel.display()))?;
        rs_body.push_str(&format!(
            "\n// waylode-replay lane={lane_idx} round={round_id}\n"
        ));
        std::fs::write(&rs_abs, rs_body).map_err(|e| format!("write {}: {e}", rs_rel.display()))?;
    } else {
        // Synthetic fixture: mutate the return expression AND matching test so
        // `cargo check` and `cargo test` genuinely recompile and verify the edit.
        let delta = (round_id % 97) + 1;
        let expected = 10 + lane_idx + delta;
        let body = format!(
            "// waylode-replay lane={lane_idx} round={round_id}\n\
             pub fn compute_{lane_idx:02}(x: u64) -> u64 {{\n    x.wrapping_add({})\n}}\n\n\
             #[cfg(test)]\nmod tests {{\n    use super::*;\n    #[test]\n    \
             fn lane_{lane_idx:02}_works() {{\n        assert_eq!(compute_{lane_idx:02}(10), {expected});\n    }}\n}}\n",
            lane_idx + delta
        );
        std::fs::write(&rs_abs, body).map_err(|e| format!("write {}: {e}", rs_rel.display()))?;
    }

    if let Some(parent) = fe_abs.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    if fe_abs.is_file() {
        let mut fe_body = std::fs::read_to_string(&fe_abs)
            .map_err(|e| format!("read {}: {e}", fe_rel.display()))?;
        fe_body.push_str(&format!(
            "\n// waylode-replay lane={lane_idx} round={round_id}\n"
        ));
        std::fs::write(&fe_abs, fe_body).map_err(|e| format!("write {}: {e}", fe_rel.display()))?;
    } else {
        std::fs::write(
            &fe_abs,
            format!("export const LANE_{lane_idx:02}_ROUND = {round_id};\n"),
        )
        .map_err(|e| format!("write {}: {e}", fe_rel.display()))?;
    }

    Ok(vec![
        rs_rel.to_string_lossy().into_owned(),
        fe_rel.to_string_lossy().into_owned(),
    ])
}

/// Runs incremental `cargo check` and `cargo test` for a lane.
/// In the `waylode` arm, routes commands through `waylode-hook lease` (or the
/// in-process `SlotGate`) and returns `(slot_wait_ms, build_ms)`.
fn run_lane_build_and_test(
    target: &ReplayTarget,
    worktree: &Path,
    lane_idx: usize,
    use_governor_slots: bool,
    slot_gate: &SlotGate,
) -> Result<(f64, f64), String> {
    let manifest = worktree.join(&target.cargo_manifest_rel);
    let manifest_str = text(&manifest);
    let check_args = vec![
        "check".to_string(),
        "--offline".to_string(),
        "--manifest-path".to_string(),
        manifest_str.to_string(),
    ];
    let test_args = if target.is_real_repo {
        vec![
            "test".to_string(),
            "--offline".to_string(),
            "--manifest-path".to_string(),
            manifest_str.to_string(),
            "--lib".to_string(),
            "--no-run".to_string(),
        ]
    } else {
        vec![
            "test".to_string(),
            "--offline".to_string(),
            "--manifest-path".to_string(),
            manifest_str.to_string(),
            format!("lane_{lane_idx:02}_works"),
            "--".to_string(),
            "--exact".to_string(),
        ]
    };

    let mut total_wait_ms = 0.0;
    let mut total_build_ms = 0.0;

    for cargo_args in [&check_args, &test_args] {
        if use_governor_slots {
            if let Some(hook_bin) = target.hook_bin.as_deref() {
                // Real `waylode-hook lease -- cargo ...` POSIX `fcntl` build slot.
                let started = Instant::now();
                let out = Command::new(hook_bin)
                    .arg("lease")
                    .arg("--")
                    .arg("cargo")
                    .args(cargo_args)
                    .current_dir(worktree)
                    .env("CARGO_NET_OFFLINE", "true")
                    .env("WAYLODE_LEASE_POLL_MS", "20")
                    .env("WAYLODE_LEASE_ANNOUNCE_MS", "20")
                    .output_locked()
                    .map_err(|e| format!("spawn waylode-hook lease: {e}"))?;
                let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
                if !out.status.success() {
                    return Err(format!(
                        "cargo {} failed ({}): {}",
                        cargo_args[0],
                        out.status,
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
                // Count wait announcements if the hook queued before exec'ing cargo.
                let stderr = String::from_utf8_lossy(&out.stderr);
                let waited_lines = stderr
                    .lines()
                    .filter(|l| l.contains("waiting for a build slot"))
                    .count();
                let est_wait_ms = (waited_lines as f64) * 20.0;
                total_wait_ms += est_wait_ms.min(elapsed_ms);
                total_build_ms += elapsed_ms;
            } else {
                let (_guard, waited) = slot_gate.acquire();
                total_wait_ms += waited.as_secs_f64() * 1000.0;
                let started = Instant::now();
                let out = Command::new("cargo")
                    .args(cargo_args)
                    .current_dir(worktree)
                    .env("CARGO_NET_OFFLINE", "true")
                    .output_locked()
                    .map_err(|e| format!("spawn cargo: {e}"))?;
                total_build_ms += started.elapsed().as_secs_f64() * 1000.0;
                if !out.status.success() {
                    return Err(format!(
                        "cargo {} failed ({}): {}",
                        cargo_args[0],
                        out.status,
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
            }
        } else {
            let started = Instant::now();
            let out = Command::new("cargo")
                .args(cargo_args)
                .current_dir(worktree)
                .env("CARGO_NET_OFFLINE", "true")
                .output_locked()
                .map_err(|e| format!("spawn cargo: {e}"))?;
            total_build_ms += started.elapsed().as_secs_f64() * 1000.0;
            if !out.status.success() {
                return Err(format!(
                    "cargo {} failed ({}): {}",
                    cargo_args[0],
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
        }
    }

    Ok((total_wait_ms, total_build_ms))
}

fn git_try(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Bench")
        .env("GIT_AUTHOR_EMAIL", "bench@example.com")
        .env("GIT_COMMITTER_NAME", "Bench")
        .env("GIT_COMMITTER_EMAIL", "bench@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output_locked()
        .map_err(|e| format!("spawn git {args:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Resets the anchor repo back to `base_oid` and prunes all created worktrees
/// and temporary replay branches while preserving ignored caches (`target/`,
/// `node_modules/`, `.devcouncil/`).
fn reset_after_round(target: &ReplayTarget, worktrees: &[PathBuf], branches: &[String]) {
    for wt in worktrees {
        let _ = git_try(
            &target.repo_root,
            &["worktree", "remove", "--force", text(wt)],
        );
        let _ = std::fs::remove_dir_all(wt);
    }
    let _ = git_try(&target.repo_root, &["worktree", "prune"]);
    let _ = git_try(
        &target.repo_root,
        &["checkout", "--force", &target.base_branch],
    );
    let _ = git_try(&target.repo_root, &["reset", "--hard", &target.base_oid]);
    // Clean only untracked non-ignored files so warmed `target/` and `node_modules/` survive.
    let _ = git_try(&target.repo_root, &["clean", "-fd"]);
    for branch in branches {
        let _ = git_try(&target.repo_root, &["branch", "-D", branch]);
    }
    // Remove any leftover `.gitpulse/worktrees` dirs created by `waylode_worktree_create`.
    let lanes_dir = target.repo_root.join(".gitpulse/worktrees");
    if lanes_dir.is_dir() {
        let _ = std::fs::remove_dir_all(&lanes_dir);
    }
}

fn run_arm_round(
    target: &ReplayTarget,
    scratch_root: &Path,
    arm: Arm,
    lanes: usize,
    round_id: usize,
) -> Sample {
    let disk_before = volume_used_bytes(&target.repo_root).unwrap_or(0);
    let stop_sampler = Arc::new(AtomicBool::new(false));
    let peak_mem_x100 = Arc::new(AtomicU64::new(0));
    let sampler = {
        let dir = target.repo_root.clone();
        let stop = Arc::clone(&stop_sampler);
        let peak = Arc::clone(&peak_mem_x100);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let pct = (sample_mem_pressure_pct(&dir) * 100.0).round() as u64;
                peak.fetch_max(pct, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };

    let cap = capacity(
        DEFAULT_SLOTS,
        &Load::Unknown("replay-harness-local".to_string()),
    );
    let slot_gate = Arc::new(SlotGate::new(cap.slots as usize));
    let round_dir = scratch_root.join(format!("{}-n{lanes}-r{round_id}", arm.slug()));
    std::fs::create_dir_all(&round_dir).expect("mkdir round dir");

    let round_started = Instant::now();
    let barrier = Arc::new(Barrier::new(lanes));
    let results: Arc<Mutex<Vec<LaneMetrics>>> = Arc::new(Mutex::new(Vec::with_capacity(lanes)));

    let mut handles = Vec::with_capacity(lanes);
    for lane_idx in 0..lanes {
        let target = target.clone();
        let round_dir = round_dir.clone();
        let barrier = Arc::clone(&barrier);
        let results = Arc::clone(&results);
        let slot_gate = Arc::clone(&slot_gate);

        handles.push(std::thread::spawn(move || {
            let mut m = LaneMetrics::default();
            let branch = format!(
                "bench/replay-{}-n{lanes}-r{round_id}-l{lane_idx:02}",
                arm.slug()
            );
            let mut lane_mcp = (arm == Arm::Waylode)
                .then(|| McpClient::open(target.mcp_bin.as_deref()));
            barrier.wait();

            match arm {
                Arm::Waylode => {
                    let client = lane_mcp.as_mut().expect("waylode arm has mcp client");
                    let t0 = Instant::now();
                    let created = client.call_tool(
                        "waylode_worktree_create",
                        json!({
                            "repo_path": text(&target.repo_root),
                            "branch": branch,
                            "base": target.base_branch,
                            "share_cache": true,
                            "zero_copy": false,
                            "layout": "lane",
                        }),
                    );
                    m.create_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    let Ok(created_val) = created else {
                        results.lock().expect("results lock").push(m);
                        return;
                    };
                    let Some(wt_str) = created_val["worktree_path"].as_str() else {
                        results.lock().expect("results lock").push(m);
                        return;
                    };
                    let wt_path = PathBuf::from(wt_str);
                    m.branch = Some(branch.clone());
                    m.worktree_path = Some(wt_path.clone());

                    let t_edit = Instant::now();
                    let Ok(edited_paths) = apply_lane_edits(&target, &wt_path, lane_idx, round_id)
                    else {
                        results.lock().expect("results lock").push(m);
                        return;
                    };
                    m.edit_ms = t_edit.elapsed().as_secs_f64() * 1000.0;

                    if target.has_devmap {
                        let t_ov = Instant::now();
                        let _ = client.call_tool(
                            "waylode_worktree_overlay_sync",
                            json!({
                                "repo_path": text(&target.repo_root),
                                "worktree_path": wt_str,
                            }),
                        );
                        m.overlay_ms = t_ov.elapsed().as_secs_f64() * 1000.0;
                    }

                    match run_lane_build_and_test(&target, &wt_path, lane_idx, true, &slot_gate) {
                        Ok((wait_ms, build_ms)) => {
                            m.slot_wait_ms = wait_ms;
                            m.build_ms = build_ms;
                        }
                        Err(_) => {
                            results.lock().expect("results lock").push(m);
                            return;
                        }
                    }

                    let t_commit = Instant::now();
                    let committed = client.call_tool(
                        "waylode_worktree_commit",
                        json!({
                            "repo_path": text(&target.repo_root),
                            "worktree_path": wt_str,
                            "paths": edited_paths,
                            "message": format!("feat(replay): waylode lane {lane_idx} round {round_id}"),
                        }),
                    );
                    m.commit_ms = t_commit.elapsed().as_secs_f64() * 1000.0;
                    m.succeeded = committed.is_ok();
                }
                Arm::PlainWorktree => {
                    let wt_path = round_dir.join(format!("wt-{lane_idx:02}"));
                    let t0 = Instant::now();
                    let created = git_try(
                        &target.repo_root,
                        &[
                            "worktree",
                            "add",
                            "-q",
                            "-b",
                            &branch,
                            text(&wt_path),
                            &target.base_branch,
                        ],
                    );
                    m.create_ms = t0.elapsed().as_secs_f64() * 1000.0;
                    if created.is_err() {
                        results.lock().expect("results lock").push(m);
                        return;
                    }
                    m.branch = Some(branch.clone());
                    m.worktree_path = Some(wt_path.clone());

                    let t_edit = Instant::now();
                    let Ok(edited_paths) = apply_lane_edits(&target, &wt_path, lane_idx, round_id)
                    else {
                        results.lock().expect("results lock").push(m);
                        return;
                    };
                    m.edit_ms = t_edit.elapsed().as_secs_f64() * 1000.0;

                    match run_lane_build_and_test(&target, &wt_path, lane_idx, false, &slot_gate) {
                        Ok((wait_ms, build_ms)) => {
                            m.slot_wait_ms = wait_ms;
                            m.build_ms = build_ms;
                        }
                        Err(_) => {
                            results.lock().expect("results lock").push(m);
                            return;
                        }
                    }

                    let t_commit = Instant::now();
                    let mut add_args = vec!["add", "--"];
                    let refs: Vec<&str> = edited_paths.iter().map(String::as_str).collect();
                    add_args.extend(refs);
                    let msg = format!("feat(replay): plain lane {lane_idx} round {round_id}");
                    let committed = git_try(&wt_path, &add_args)
                        .and_then(|_| git_try(&wt_path, &["commit", "-q", "-m", &msg]));
                    m.commit_ms = t_commit.elapsed().as_secs_f64() * 1000.0;
                    m.succeeded = committed.is_ok();
                }
                Arm::SharedCheckout => {
                    // All N lanes operate concurrently in the single anchor checkout.
                    let t_edit = Instant::now();
                    let Ok(edited_paths) =
                        apply_lane_edits(&target, &target.repo_root, lane_idx, round_id)
                    else {
                        results.lock().expect("results lock").push(m);
                        return;
                    };
                    m.edit_ms = t_edit.elapsed().as_secs_f64() * 1000.0;

                    match run_lane_build_and_test(
                        &target,
                        &target.repo_root,
                        lane_idx,
                        false,
                        &slot_gate,
                    ) {
                        Ok((wait_ms, build_ms)) => {
                            m.slot_wait_ms = wait_ms;
                            m.build_ms = build_ms;
                        }
                        Err(_) => {
                            results.lock().expect("results lock").push(m);
                            return;
                        }
                    }

                    let t_commit = Instant::now();
                    let mut add_args = vec!["add", "--"];
                    let refs: Vec<&str> = edited_paths.iter().map(String::as_str).collect();
                    add_args.extend(refs);
                    let msg = format!("feat(replay): shared lane {lane_idx} round {round_id}");
                    let committed = git_try(&target.repo_root, &add_args)
                        .and_then(|_| git_try(&target.repo_root, &["commit", "-q", "-m", &msg]));
                    m.commit_ms = t_commit.elapsed().as_secs_f64() * 1000.0;
                    m.succeeded = committed.is_ok();
                }
            }

            results.lock().expect("results lock").push(m);
        }));
    }

    for h in handles {
        h.join().expect("lane thread panicked");
    }

    let lane_results = results.lock().expect("results lock").clone();
    let mut landed_lanes = 0usize;
    let t_land = Instant::now();

    match arm {
        Arm::Waylode => {
            let ready_branches: Vec<Value> = lane_results
                .iter()
                .filter(|m| m.succeeded)
                .filter_map(|m| m.branch.as_deref())
                .map(|b| json!({ "branch": b }))
                .collect();
            if !ready_branches.is_empty() {
                let mut client = McpClient::open(target.mcp_bin.as_deref());
                if let Ok(merged) = client.call_tool(
                    "waylode_worktree_merge_batch",
                    json!({
                        "repo_path": text(&target.repo_root),
                        "target_branch": target.base_branch,
                        "lanes": ready_branches,
                        "remove_worktrees": false,
                    }),
                ) {
                    landed_lanes = merged["landed_count"].as_u64().unwrap_or(0) as usize;
                }
            }
        }
        Arm::PlainWorktree => {
            for m in lane_results.iter().filter(|m| m.succeeded) {
                if let Some(branch) = m.branch.as_deref() {
                    if git_try(&target.repo_root, &["merge", "--no-edit", "-q", branch]).is_ok() {
                        landed_lanes += 1;
                    }
                }
            }
        }
        Arm::SharedCheckout => {
            landed_lanes = lane_results.iter().filter(|m| m.succeeded).count();
        }
    }
    let land_ms = t_land.elapsed().as_secs_f64() * 1000.0;
    let round_elapsed = round_started.elapsed();

    // Measure peak APFS / volume `df` used bytes BEFORE tearing down worktrees.
    let disk_peak = volume_used_bytes(&target.repo_root).unwrap_or(disk_before);
    let disk_delta_bytes = disk_peak.saturating_sub(disk_before);

    stop_sampler.store(true, Ordering::Release);
    let _ = sampler.join();
    let mem_pressure_peak = (peak_mem_x100.load(Ordering::Relaxed) as f64) / 100.0;

    // Tear down all worktrees and restore anchor repo state outside the timed span.
    let created_wts: Vec<PathBuf> = lane_results
        .iter()
        .filter_map(|m| m.worktree_path.clone())
        .collect();
    let created_branches: Vec<String> = lane_results
        .iter()
        .filter_map(|m| m.branch.clone())
        .collect();
    reset_after_round(target, &created_wts, &created_branches);
    let _ = std::fs::remove_dir_all(&round_dir);

    let wall_mins = (round_elapsed.as_secs_f64() / 60.0).max(1e-9);
    let lanes_per_min = (landed_lanes as f64) / wall_mins;
    let failure_rate = ((lanes.saturating_sub(landed_lanes)) as f64) / (lanes as f64);

    let mut create_ms: Vec<f64> = lane_results.iter().map(|m| m.create_ms).collect();
    let mut edit_ms: Vec<f64> = lane_results.iter().map(|m| m.edit_ms).collect();
    let mut overlay_ms: Vec<f64> = lane_results.iter().map(|m| m.overlay_ms).collect();
    let mut slot_wait_ms: Vec<f64> = lane_results.iter().map(|m| m.slot_wait_ms).collect();
    let mut build_ms: Vec<f64> = lane_results.iter().map(|m| m.build_ms).collect();
    let mut commit_ms: Vec<f64> = lane_results.iter().map(|m| m.commit_ms).collect();

    Sample::default()
        .counter("lanes", lanes as u64)
        .metric("lanes_per_min", lanes_per_min)
        .metric("landed_lanes", landed_lanes as f64)
        .metric("failure_rate", failure_rate)
        .metric("disk_delta_bytes", disk_delta_bytes as f64)
        .metric("mem_pressure_peak", mem_pressure_peak)
        .metric("t_create_ms", median_f64(&mut create_ms))
        .metric("t_edit_ms", median_f64(&mut edit_ms))
        .metric("t_overlay_ms", median_f64(&mut overlay_ms))
        .metric("t_slot_wait_ms", median_f64(&mut slot_wait_ms))
        .metric("t_build_ms", median_f64(&mut build_ms))
        .metric("t_commit_ms", median_f64(&mut commit_ms))
        .metric("t_land_ms", land_ms)
        .elapsed(round_elapsed)
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut report = Report::new("multi_agent_replay");
    let lanes_list = parse_lanes();
    let max_lanes = lanes_list.iter().copied().max().unwrap_or(10);

    let temp = tempfile::tempdir().expect("temp dir");
    let scratch_root = temp.path().join("scratch");
    std::fs::create_dir_all(&scratch_root).expect("mkdir scratch");

    let target = match std::env::var_os("GITPULSE_BENCH_REPO").map(PathBuf::from) {
        Some(path) => {
            let t = load_real_target(path, max_lanes);
            report.note(format!(
                "real repository {}: manifest {}, devmap {}, mcp {}, hook {}, lanes {:?}",
                t.repo_root.display(),
                t.cargo_manifest_rel.display(),
                t.has_devmap,
                t.mcp_bin.as_deref().map_or("in-process", |p| text(p)),
                t.hook_bin
                    .as_deref()
                    .map_or("in-process-slot-gate", |p| text(p)),
                lanes_list
            ));
            t
        }
        None => {
            let fixture_root = temp.path().join("fixture");
            let t = build_synthetic_fixture(&fixture_root, max_lanes);
            report.note(format!(
                "synthetic fixture ({} lanes max): warmed target/, node_modules, devmap {}, mcp {}, hook {}, lanes {:?}",
                max_lanes,
                t.has_devmap,
                t.mcp_bin
                    .as_deref()
                    .map_or("in-process", |p| text(p)),
                t.hook_bin
                    .as_deref()
                    .map_or("in-process-slot-gate", |p| text(p)),
                lanes_list
            ));
            t
        }
    };

    let probe = McpClient::open(target.mcp_bin.as_deref());
    report.note(format!("mcp transport: {}", probe.mode_label()));
    drop(probe);

    let rounds = report.opts.samples(DEFAULT_ROUNDS);
    let warmup = report.opts.warmup(DEFAULT_WARMUP);
    let round_counter = Arc::new(AtomicU64::new(0));

    for &lanes in &lanes_list {
        let mut cases = Vec::new();
        for arm in [Arm::Waylode, Arm::PlainWorktree, Arm::SharedCheckout] {
            let target = target.clone();
            let scratch_root = scratch_root.clone();
            let round_counter = Arc::clone(&round_counter);
            let name = format!("replay N={lanes} {}", arm.slug());
            cases.push(Case::new(name, move || {
                let r = round_counter.fetch_add(1, Ordering::Relaxed) as usize;
                run_arm_round(&target, &scratch_root, arm, lanes, r)
            }));
        }
        let rows = interleave(cases, rounds, warmup);
        report.extend(rows);
    }

    report.finish();
}
