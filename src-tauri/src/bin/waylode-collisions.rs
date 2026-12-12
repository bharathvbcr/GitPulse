//! Standalone headless collision scanner for terminal and CI workflows.
//!
//! Runs multi-layer collision detection directly against `waylode_lib` without
//! JSON-RPC framing or desktop/Tauri dependencies:
//! - `files`: uncommitted file overlaps & shared worktrees (`insights::collision_risk` / `collision_for_path`)
//! - `claims`: pre-edit file & symbol claim conflicts (`engine::agent_bus::scan_parallel_agent_radar`)
//! - `symbols`: cross-worktree semantic graph collisions (`engine::agent_bus::scan_parallel_agent_radar`)
//! - `merge`: quarantined 3-way ODB merge conflicts (`insights::merge_conflicts::merge_conflicts`)
//!
//! Exit codes:
//! - `0`: clean, complete scan (no conflicts)
//! - `1`: confirmed conflicts found
//! - `2`: invalid CLI usage
//! - `3`: incomplete / partial scan with no confirmed conflicts
//! - `4`: scan exceeded `--timeout-ms`
//! - `10`: internal runtime error (invalid repo, output write failure, panic)

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use waylode_lib::engine::agent_bus::{
    scan_parallel_agent_radar, ClaimConflict, ParallelAgentRadarReport, SemanticLaneConflict,
};
use waylode_lib::engine::git_cli::validate_repo_path;
use waylode_lib::engine::object_quarantine::MergeCandidate;
use waylode_lib::engine::validate_repo_git_safe;
use waylode_lib::insights::merge_conflicts::{merge_conflicts, MergeConflicts};
use waylode_lib::insights::{
    collision_for_path, collision_risk, CollisionItem, CollisionRisk, SharedWorktree,
};

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const HOOK_START_MARKER: &str = "# >>> waylode-collisions pre-push hook >>>";
const HOOK_END_MARKER: &str = "# <<< waylode-collisions pre-push hook <<<";

const SARIF_SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";
const RULE_FILE_OVERLAP: &str = "WL-COL-001";
const RULE_CLAIM_CONFLICT: &str = "WL-COL-002";
const RULE_SEMANTIC_CONFLICT: &str = "WL-COL-003";
const RULE_MERGE_CONFLICT: &str = "WL-COL-004";

mod exit_status {
    pub const CLEAN: i32 = 0;
    pub const CONFLICTS: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const INCOMPLETE: i32 = 3;
    pub const TIMEOUT: i32 = 4;
    pub const RUNTIME_ERROR: i32 = 10;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Table,
    Json,
    Sarif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayerSelection {
    files: bool,
    claims: bool,
    symbols: bool,
    merge: bool,
}

impl LayerSelection {
    fn all() -> Self {
        Self {
            files: true,
            claims: true,
            symbols: true,
            merge: true,
        }
    }

    fn none() -> Self {
        Self {
            files: false,
            claims: false,
            symbols: false,
            merge: false,
        }
    }

    fn is_empty(&self) -> bool {
        !self.files && !self.claims && !self.symbols && !self.merge
    }

    fn needs_radar(&self) -> bool {
        self.claims || self.symbols
    }

    fn names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.files {
            out.push("files");
        }
        if self.claims {
            out.push("claims");
        }
        if self.symbols {
            out.push("symbols");
        }
        if self.merge {
            out.push("merge");
        }
        out
    }

    fn parse(raw: &str) -> Result<Self, String> {
        let mut sel = Self::none();
        for token in raw.split(',') {
            let trimmed = token.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.as_str() {
                "files" => sel.files = true,
                "claims" => sel.claims = true,
                "symbols" => sel.symbols = true,
                "merge" => sel.merge = true,
                other => {
                    return Err(format!(
                        "unknown layer '{other}' (expected comma-separated list from: files,claims,symbols,merge)"
                    ));
                }
            }
        }
        if sel.is_empty() {
            return Err(
                "at least one layer must be specified (files,claims,symbols,merge)".to_string(),
            );
        }
        Ok(sel)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScanOptions {
    repo: String,
    path: Option<String>,
    layers: LayerSelection,
    format: OutputFormat,
    output: Option<PathBuf>,
    timeout_ms: u64,
    quiet: bool,
    no_color: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstallHookOptions {
    repo: String,
    hooks_dir: Option<PathBuf>,
    dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Scan(ScanOptions),
    InstallHook(InstallHookOptions),
    Help,
    Version,
}

#[derive(Debug, Clone, Serialize)]
struct MergeConflictItem {
    worktree_a: String,
    worktree_b: String,
    head_a: String,
    head_b: String,
    paths: Vec<String>,
    paths_total: usize,
}

#[derive(Debug, Clone, Serialize)]
struct ScanSummary {
    file_overlaps: usize,
    shared_worktree_files: usize,
    claim_conflicts: usize,
    semantic_conflicts: usize,
    merge_conflicts: usize,
    total_conflicts: usize,
    warnings: usize,
}

#[derive(Debug, Clone, Serialize)]
struct CollisionReport {
    ok: bool,
    exit_code: i32,
    repo_path: String,
    path_filter: Option<String>,
    layers: Vec<String>,
    file_overlaps: Vec<CollisionItem>,
    shared_worktrees: Vec<SharedWorktree>,
    claim_conflicts: Vec<ClaimConflict>,
    semantic_conflicts: Vec<SemanticLaneConflict>,
    merge_conflicts: Vec<MergeConflictItem>,
    warnings: Vec<String>,
    summary: ScanSummary,
}

#[derive(Debug)]
struct RawLayerResults {
    files: Option<CollisionRisk>,
    radar: Option<Result<ParallelAgentRadarReport, String>>,
    merge: Option<MergeConflicts>,
}

fn main() {
    // Spend the per-user spawn budget shared with the app, daemon, MCP server,
    // and hook binary. First, before any spawn builds the gate; this only
    // records the choice and blocks on nothing.
    waylode_lib::engine::process::run_process_with_shared_spawn_budget();
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    waylode_lib::devmap::live::run_process_short_lived();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = std::panic::catch_unwind(|| run_cli(&args)).unwrap_or_else(|_| {
        let _ = writeln!(
            io::stderr(),
            "waylode-collisions: internal error (unexpected panic)"
        );
        exit_status::RUNTIME_ERROR
    });

    exit_reaping(code);
}

fn exit_reaping(code: i32) -> ! {
    let sweep = waylode_lib::procguard::reap_all(waylode_lib::procguard::CHILD_GRACE);
    if !sweep.is_complete() {
        log::warn!(target: "collisions", "{}", sweep.describe());
    }
    waylode_lib::procguard::exit(code);
}

fn run_cli(args: &[String]) -> i32 {
    let cmd = match parse_args(args) {
        Ok(cmd) => cmd,
        Err(msg) => {
            let _ = writeln!(io::stderr(), "waylode-collisions: {msg} (see --help)");
            return exit_status::USAGE;
        }
    };

    match cmd {
        Command::Help => {
            let _ = write!(io::stdout(), "{}", help_text());
            exit_status::CLEAN
        }
        Command::Version => {
            let _ = writeln!(
                io::stdout(),
                "waylode-collisions {}",
                env!("CARGO_PKG_VERSION")
            );
            exit_status::CLEAN
        }
        Command::InstallHook(opts) => run_install_hook(&opts),
        Command::Scan(opts) => run_scan(&opts),
    }
}

fn help_text() -> &'static str {
    "\
waylode-collisions — standalone multi-layer Git collision scanner

USAGE:
  waylode-collisions [OPTIONS]
  waylode-collisions install-hook [OPTIONS]

SCAN OPTIONS:
  --repo <path>                         Repository path (default: .)
  --path <rel>                          Filter findings to a repo-relative file path
  --layers <files,claims,symbols,merge> Comma-separated layers to scan (default: all)
  --format <table|json|sarif>           Output format (default: table)
  --output <file>                       Write report to file instead of stdout
  --timeout-ms <ms>                     Scan timeout in milliseconds (default: 60000)
  -q, --quiet                           Suppress stdout on clean scans
  --no-color                            Disable ANSI color output in table mode
  -h, --help                            Show this help message
  -V, --version                         Show version

INSTALL-HOOK OPTIONS:
  --repo <path>                         Repository path (default: .)
  --hooks-dir <path>                    Override hooks directory
  --dry-run                             Print hook changes without writing files

EXIT CODES:
  0   Clean, complete scan (no conflicts)
  1   Confirmed conflicts found
  2   Invalid CLI usage
  3   Incomplete / partial scan with no confirmed conflicts
  4   Timeout exceeded
  10  Internal runtime error
"
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    if let Some(first) = args.first() {
        if first == "install-hook" {
            return parse_install_hook_args(&args[1..]);
        }
    }

    let mut opts = ScanOptions {
        repo: ".".to_string(),
        path: None,
        layers: LayerSelection::all(),
        format: OutputFormat::Table,
        output: None,
        timeout_ms: DEFAULT_TIMEOUT_MS,
        quiet: false,
        no_color: false,
    };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "-q" | "--quiet" => {
                opts.quiet = true;
                i += 1;
            }
            "--no-color" => {
                opts.no_color = true;
                i += 1;
            }
            "--repo" => {
                let val = next_value(args, &mut i, "--repo")?;
                opts.repo = val;
            }
            "--path" => {
                let val = next_value(args, &mut i, "--path")?;
                let normalized = normalize_rel_path(&val);
                if normalized.is_empty() {
                    return Err("--path must not be empty".to_string());
                }
                opts.path = Some(normalized);
            }
            "--layers" => {
                let val = next_value(args, &mut i, "--layers")?;
                opts.layers = LayerSelection::parse(&val)?;
            }
            "--format" => {
                let val = next_value(args, &mut i, "--format")?;
                opts.format = match val.to_ascii_lowercase().as_str() {
                    "table" => OutputFormat::Table,
                    "json" => OutputFormat::Json,
                    "sarif" => OutputFormat::Sarif,
                    other => {
                        return Err(format!(
                            "unknown format '{other}' (expected: table, json, sarif)"
                        ));
                    }
                };
            }
            "--output" => {
                let val = next_value(args, &mut i, "--output")?;
                if val.is_empty() {
                    return Err("--output must not be empty".to_string());
                }
                opts.output = Some(PathBuf::from(val));
            }
            "--timeout-ms" => {
                let val = next_value(args, &mut i, "--timeout-ms")?;
                let ms = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout-ms value '{val}'"))?;
                if ms == 0 {
                    return Err("--timeout-ms must be greater than 0".to_string());
                }
                opts.timeout_ms = ms;
            }
            other => {
                return Err(format!("unknown argument '{other}'"));
            }
        }
    }

    Ok(Command::Scan(opts))
}

fn parse_install_hook_args(args: &[String]) -> Result<Command, String> {
    let mut opts = InstallHookOptions {
        repo: ".".to_string(),
        hooks_dir: None,
        dry_run: false,
    };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help),
            "--dry-run" => {
                opts.dry_run = true;
                i += 1;
            }
            "--repo" => {
                opts.repo = next_value(args, &mut i, "--repo")?;
            }
            "--hooks-dir" => {
                let val = next_value(args, &mut i, "--hooks-dir")?;
                if val.is_empty() {
                    return Err("--hooks-dir must not be empty".to_string());
                }
                opts.hooks_dir = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument for install-hook: '{other}'"));
            }
        }
    }

    Ok(Command::InstallHook(opts))
}

fn next_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    *index += 1;
    let Some(val) = args.get(*index) else {
        return Err(format!("{flag} requires a value"));
    };
    *index += 1;
    Ok(val.clone())
}

fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced.trim_start_matches("./").to_string()
}

fn run_with_timeout<T, F>(timeout: Duration, work: F) -> Result<T, i32>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    if let Err(err) = waylode_lib::supervisor::spawn_once(
        "waylode-collisions-scan",
        "collisions-cli",
        move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let _ = tx.send(result);
        },
    ) {
        let _ = writeln!(
            io::stderr(),
            "waylode-collisions: failed to spawn scan worker: {err}"
        );
        return Err(exit_status::RUNTIME_ERROR);
    }

    match rx.recv_timeout(timeout) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(_panic)) => Err(exit_status::RUNTIME_ERROR),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(exit_status::TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(exit_status::RUNTIME_ERROR),
    }
}

fn resolve_repo_arg(raw: &str) -> Result<String, String> {
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to determine current directory: {e}"))?
            .join(p)
    };
    Ok(abs.to_string_lossy().into_owned())
}

fn run_scan(opts: &ScanOptions) -> i32 {
    let abs_repo = match resolve_repo_arg(&opts.repo) {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(io::stderr(), "waylode-collisions: {err}");
            return exit_status::RUNTIME_ERROR;
        }
    };
    let repo_dir = match validate_repo_git_safe(&abs_repo) {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(io::stderr(), "waylode-collisions: {}", err.message());
            return exit_status::RUNTIME_ERROR;
        }
    };
    let repo_str = repo_dir.to_string_lossy().into_owned();
    let layers = opts.layers;
    let path_filter = opts.path.clone();

    let scan_repo = repo_str.clone();
    let scan_path = path_filter.clone();
    let raw = match run_with_timeout(Duration::from_millis(opts.timeout_ms), move || {
        execute_layers(&scan_repo, scan_path.as_deref(), layers)
    }) {
        Ok(raw) => raw,
        Err(code) => {
            if code == exit_status::TIMEOUT {
                let _ = writeln!(
                    io::stderr(),
                    "waylode-collisions: scan timed out after {}ms",
                    opts.timeout_ms
                );
            } else {
                let _ = writeln!(
                    io::stderr(),
                    "waylode-collisions: internal error while executing scan"
                );
            }
            return code;
        }
    };

    let report = build_report(&repo_str, path_filter.as_deref(), layers, raw);

    for warning in &report.warnings {
        let _ = writeln!(io::stderr(), "warning: {warning}");
    }

    let rendered = match opts.format {
        OutputFormat::Table => {
            let use_color = !opts.no_color
                && opts.output.is_none()
                && io::stdout().is_terminal()
                && std::env::var_os("NO_COLOR").is_none();
            format_table(&report, use_color)
        }
        OutputFormat::Json => match serde_json::to_string_pretty(&report) {
            Ok(s) => format!("{s}\n"),
            Err(err) => {
                let _ = writeln!(
                    io::stderr(),
                    "waylode-collisions: failed to serialize JSON: {err}"
                );
                return exit_status::RUNTIME_ERROR;
            }
        },
        OutputFormat::Sarif => {
            let sarif = build_sarif(&report);
            match serde_json::to_string_pretty(&sarif) {
                Ok(s) => format!("{s}\n"),
                Err(err) => {
                    let _ = writeln!(
                        io::stderr(),
                        "waylode-collisions: failed to serialize SARIF: {err}"
                    );
                    return exit_status::RUNTIME_ERROR;
                }
            }
        }
    };

    if let Some(ref output_path) = opts.output {
        if let Err(err) = fs::write(output_path, rendered.as_bytes()) {
            let _ = writeln!(
                io::stderr(),
                "waylode-collisions: failed to write '{}': {err}",
                output_path.display()
            );
            return exit_status::RUNTIME_ERROR;
        }
    } else if !(opts.quiet && report.exit_code == exit_status::CLEAN) {
        let _ = write!(io::stdout(), "{rendered}");
    }

    report.exit_code
}

fn execute_layers(
    repo_path: &str,
    path_filter: Option<&str>,
    layers: LayerSelection,
) -> RawLayerResults {
    let files = if layers.files {
        Some(match path_filter {
            Some(rel) => collision_for_path(repo_path, rel, None),
            None => collision_risk(repo_path),
        })
    } else {
        None
    };

    let radar = if layers.needs_radar() {
        Some(scan_parallel_agent_radar(repo_path).map_err(|e| e.into_message()))
    } else {
        None
    };

    let merge = if layers.merge {
        Some(merge_conflicts(repo_path))
    } else {
        None
    };

    RawLayerResults {
        files,
        radar,
        merge,
    }
}

fn build_report(
    repo_path: &str,
    path_filter: Option<&str>,
    layers: LayerSelection,
    raw: RawLayerResults,
) -> CollisionReport {
    let mut warnings = Vec::new();
    let mut file_overlaps = Vec::new();
    let mut shared_worktrees = Vec::new();
    let mut claim_conflicts = Vec::new();
    let mut semantic_conflicts = Vec::new();
    let mut merge_items = Vec::new();

    if let Some(risk) = raw.files {
        if !risk.ok {
            let reason = if risk.error.is_empty() {
                "file collision scan reported ok: false".to_string()
            } else {
                format!("file collision scan incomplete: {}", risk.error)
            };
            warnings.push(reason);
        } else if !risk.error.is_empty() {
            warnings.push(format!("file collision scan error: {}", risk.error));
        }
        if risk.unscanned_worktrees > 0 {
            warnings.push(format!(
                "file collision scan skipped {} unscanned worktree(s)",
                risk.unscanned_worktrees
            ));
        }
        if risk.failed_worktrees > 0 {
            warnings.push(format!(
                "file collision scan failed on {} worktree(s)",
                risk.failed_worktrees
            ));
        }
        if risk.truncated {
            warnings.push("file collision scan output was truncated".to_string());
        }
        if !risk.truncated_worktrees.is_empty() {
            warnings.push(format!(
                "file status truncated in {} worktree(s)",
                risk.truncated_worktrees.len()
            ));
        }
        if !risk.sessions_ok {
            let detail = if risk.sessions_error.is_empty() {
                "live agent sessions could not be fully observed".to_string()
            } else {
                format!("live sessions incomplete: {}", risk.sessions_error)
            };
            warnings.push(detail);
        }
        if !risk.claims_error.is_empty() {
            warnings.push(format!("claims_error: {}", risk.claims_error));
        }
        if risk.claims_truncated {
            warnings.push("claims_truncated: file claims list was truncated".to_string());
        }

        file_overlaps = risk
            .items
            .into_iter()
            .filter(|item| matches_path_filter(&item.path, path_filter))
            .collect();

        for mut wt in risk.shared_worktrees {
            if let Some(filter) = path_filter {
                wt.files.retain(|f| normalize_rel_path(f) == filter);
            }
            if !wt.scanned {
                warnings.push(format!("shared worktree '{}' was not scanned", wt.path));
            }
            if wt.truncated {
                warnings.push(format!("shared worktree '{}' file list truncated", wt.path));
            }
            if !wt.files.is_empty() {
                shared_worktrees.push(wt);
            }
        }
    }

    if let Some(radar_res) = raw.radar {
        match radar_res {
            Ok(radar) => {
                if radar.worktrees_unscanned > 0 {
                    warnings.push(format!(
                        "worktrees_unscanned: {} worktree(s) were not scanned by radar",
                        radar.worktrees_unscanned
                    ));
                }
                if radar.truncated {
                    warnings.push("radar scan output was truncated".to_string());
                }
                for err in &radar.scan_errors {
                    warnings.push(format!("scan_errors [{}]: {}", err.worktree, err.error));
                }

                if layers.claims {
                    for mut conflict in radar.claim_conflicts {
                        if let Some(filter) = path_filter {
                            conflict
                                .overlapping_files
                                .retain(|f| normalize_rel_path(f) == filter);
                            if conflict.overlapping_files.is_empty()
                                && conflict.overlapping_symbols.is_empty()
                            {
                                continue;
                            }
                        }
                        claim_conflicts.push(conflict);
                    }
                }

                if layers.symbols {
                    semantic_conflicts = radar.semantic_conflicts;
                }
            }
            Err(err) => {
                warnings.push(format!("radar scan failed: {err}"));
            }
        }
    }

    if let Some(mc) = raw.merge {
        if !mc.ok {
            let reason = if mc.error.is_empty() {
                "merge conflict scan reported ok: false".to_string()
            } else {
                format!("merge conflict scan incomplete: {}", mc.error)
            };
            warnings.push(reason);
        } else if !mc.error.is_empty() {
            warnings.push(format!("merge conflict scan error: {}", mc.error));
        }
        if mc.truncated {
            warnings.push(format!(
                "merge conflict scan truncated ({}/{} pairs checked)",
                mc.pairs_checked, mc.pairs_total
            ));
        }
        if mc.unknown > 0 {
            warnings.push(format!(
                "merge conflict scan had {} unknown pair verdict(s)",
                mc.unknown
            ));
        }

        for pair in mc.items {
            match pair.verdict {
                MergeCandidate::Conflict { paths, paths_total } => {
                    let filtered_paths: Vec<String> = match path_filter {
                        Some(filter) => paths
                            .into_iter()
                            .filter(|p| normalize_rel_path(p) == filter)
                            .collect(),
                        None => paths,
                    };
                    if path_filter.is_some() && filtered_paths.is_empty() {
                        continue;
                    }
                    let count = if path_filter.is_some() {
                        filtered_paths.len()
                    } else {
                        paths_total
                    };
                    merge_items.push(MergeConflictItem {
                        worktree_a: pair.a_path,
                        worktree_b: pair.b_path,
                        head_a: pair.a_head,
                        head_b: pair.b_head,
                        paths: filtered_paths,
                        paths_total: count,
                    });
                }
                MergeCandidate::Unknown { reason } => {
                    warnings.push(format!(
                        "merge check unknown for {} <-> {}: {}",
                        pair.a_path, pair.b_path, reason
                    ));
                }
                MergeCandidate::Clean { .. } => {}
            }
        }
    }

    let shared_worktree_files: usize = shared_worktrees.iter().map(|w| w.files.len()).sum();
    let total_conflicts = file_overlaps.len()
        + shared_worktree_files
        + claim_conflicts.len()
        + semantic_conflicts.len()
        + merge_items.len();

    let exit_code = determine_exit_code(total_conflicts, warnings.len());
    let ok = exit_code == exit_status::CLEAN;

    CollisionReport {
        ok,
        exit_code,
        repo_path: repo_path.to_string(),
        path_filter: path_filter.map(str::to_string),
        layers: layers.names().into_iter().map(str::to_string).collect(),
        file_overlaps: file_overlaps.clone(),
        shared_worktrees: shared_worktrees.clone(),
        claim_conflicts: claim_conflicts.clone(),
        semantic_conflicts: semantic_conflicts.clone(),
        merge_conflicts: merge_items.clone(),
        warnings: warnings.clone(),
        summary: ScanSummary {
            file_overlaps: file_overlaps.len(),
            shared_worktree_files,
            claim_conflicts: claim_conflicts.len(),
            semantic_conflicts: semantic_conflicts.len(),
            merge_conflicts: merge_items.len(),
            total_conflicts,
            warnings: warnings.len(),
        },
    }
}

fn matches_path_filter(path: &str, filter: Option<&str>) -> bool {
    match filter {
        Some(target) => normalize_rel_path(path) == target,
        None => true,
    }
}

fn determine_exit_code(total_conflicts: usize, warning_count: usize) -> i32 {
    if total_conflicts > 0 {
        exit_status::CONFLICTS
    } else if warning_count > 0 {
        exit_status::INCOMPLETE
    } else {
        exit_status::CLEAN
    }
}

fn format_table(report: &CollisionReport, color: bool) -> String {
    let (red, yellow, green, bold, dim, reset) = if color {
        (
            "\x1b[31m", "\x1b[33m", "\x1b[32m", "\x1b[1m", "\x1b[2m", "\x1b[0m",
        )
    } else {
        ("", "", "", "", "", "")
    };

    let mut out = String::new();
    let status_badge = match report.exit_code {
        exit_status::CLEAN => format!("{green}{bold}CLEAN{reset}"),
        exit_status::CONFLICTS => format!("{red}{bold}CONFLICTS{reset}"),
        exit_status::INCOMPLETE => format!("{yellow}{bold}INCOMPLETE{reset}"),
        _ => format!("{red}{bold}ERROR{reset}"),
    };

    out.push_str(&format!(
        "{bold}waylode-collisions{reset} [{status_badge}] repo={} layers={}\n",
        report.repo_path,
        report.layers.join(",")
    ));

    if !report.file_overlaps.is_empty() {
        out.push_str(&format!(
            "\n{bold}File Overlaps ({}){reset}\n",
            report.file_overlaps.len()
        ));
        out.push_str(&format!(
            "  {:<40} {:<30} {}\n",
            "PATH", "WORKTREES", "DETAIL"
        ));
        for item in &report.file_overlaps {
            let parties: Vec<String> = item
                .worktrees
                .iter()
                .map(|p| {
                    p.branch
                        .as_deref()
                        .map(|b| format!("{b} ({})", short_path(&p.path)))
                        .unwrap_or_else(|| short_path(&p.path))
                })
                .collect();
            let detail = item
                .entity
                .as_ref()
                .map(|e| {
                    if e.shared_symbols.is_empty() {
                        e.reason.clone()
                    } else {
                        format!("symbols: {}", e.shared_symbols.join(", "))
                    }
                })
                .unwrap_or_else(|| "overlapping dirty edits".to_string());
            out.push_str(&format!(
                "  {red}{:<40}{reset} {:<30} {}\n",
                item.path,
                parties.join(", "),
                detail
            ));
        }
    }

    if !report.shared_worktrees.is_empty() {
        out.push_str(&format!(
            "\n{bold}Shared Worktree Files ({}){reset}\n",
            report.summary.shared_worktree_files
        ));
        for wt in &report.shared_worktrees {
            for file in &wt.files {
                out.push_str(&format!(
                    "  {red}{:<40}{reset} {} ({} live sessions)\n",
                    file,
                    short_path(&wt.path),
                    wt.sessions.len()
                ));
            }
        }
    }

    if !report.claim_conflicts.is_empty() {
        out.push_str(&format!(
            "\n{bold}Claim Conflicts ({}){reset}\n",
            report.claim_conflicts.len()
        ));
        out.push_str(&format!(
            "  {:<28} {:<30} {}\n",
            "AGENTS", "FILES", "SYMBOLS"
        ));
        for c in &report.claim_conflicts {
            let agents = format!(
                "{} ({}) <-> {} ({})",
                c.agent_a, c.branch_a, c.agent_b, c.branch_b
            );
            let files = if c.overlapping_files.is_empty() {
                "-".to_string()
            } else {
                c.overlapping_files.join(", ")
            };
            let symbols = if c.overlapping_symbols.is_empty() {
                "-".to_string()
            } else {
                c.overlapping_symbols.join(", ")
            };
            out.push_str(&format!(
                "  {red}{:<28}{reset} {:<30} {}\n",
                agents, files, symbols
            ));
        }
    }

    if !report.semantic_conflicts.is_empty() {
        out.push_str(&format!(
            "\n{bold}Semantic Conflicts ({}){reset}\n",
            report.semantic_conflicts.len()
        ));
        out.push_str(&format!(
            "  {:<36} {:<20} {}\n",
            "WORKTREES", "RELATION", "NODES"
        ));
        for s in &report.semantic_conflicts {
            let pair = format!(
                "{} <-> {}",
                s.branch_a.as_deref().unwrap_or(&short_path(&s.worktree_a)),
                s.branch_b.as_deref().unwrap_or(&short_path(&s.worktree_b))
            );
            let nodes = format!(
                "direct={}, 1-hop={}",
                s.direct_dirty_node_overlap, s.caller_callee_linked_nodes
            );
            out.push_str(&format!(
                "  {yellow}{:<36}{reset} {:<20} {}\n",
                pair, s.relation, nodes
            ));
        }
    }

    if !report.merge_conflicts.is_empty() {
        out.push_str(&format!(
            "\n{bold}Merge Conflicts ({}){reset}\n",
            report.merge_conflicts.len()
        ));
        out.push_str(&format!("  {:<36} {:<10} {}\n", "PAIR", "COUNT", "PATHS"));
        for m in &report.merge_conflicts {
            let pair = format!(
                "{} <-> {}",
                short_path(&m.worktree_a),
                short_path(&m.worktree_b)
            );
            out.push_str(&format!(
                "  {red}{:<36}{reset} {:<10} {}\n",
                pair,
                m.paths_total,
                m.paths.join(", ")
            ));
        }
    }

    if !report.warnings.is_empty() {
        out.push_str(&format!(
            "\n{yellow}{bold}Warnings ({}){reset}\n",
            report.warnings.len()
        ));
        for w in &report.warnings {
            out.push_str(&format!("  {yellow}!{reset} {w}\n"));
        }
    }

    out.push_str(&format!(
        "\n{dim}Summary: {} conflict(s) (files={}, shared={}, claims={}, symbols={}, merge={}), {} warning(s){reset}\n",
        report.summary.total_conflicts,
        report.summary.file_overlaps,
        report.summary.shared_worktree_files,
        report.summary.claim_conflicts,
        report.summary.semantic_conflicts,
        report.summary.merge_conflicts,
        report.summary.warnings
    ));

    out
}

fn short_path(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn build_sarif(report: &CollisionReport) -> Value {
    let rules = vec![
        json!({
            "id": RULE_FILE_OVERLAP,
            "name": "FileOverlap",
            "shortDescription": {
                "text": "Overlapping uncommitted file edits across worktrees"
            },
            "fullDescription": {
                "text": "Multiple Git worktrees or live agent sessions have uncommitted modifications to the same repository file."
            },
            "defaultConfiguration": { "level": "error" }
        }),
        json!({
            "id": RULE_CLAIM_CONFLICT,
            "name": "ClaimConflict",
            "shortDescription": {
                "text": "Conflicting file or symbol claim between parallel agent lanes"
            },
            "fullDescription": {
                "text": "Two active agent lanes declared overlapping file or symbol claims."
            },
            "defaultConfiguration": { "level": "error" }
        }),
        json!({
            "id": RULE_SEMANTIC_CONFLICT,
            "name": "SemanticConflict",
            "shortDescription": {
                "text": "Cross-worktree semantic symbol or call-graph collision"
            },
            "fullDescription": {
                "text": "Dirty symbol overlays in sibling worktrees touch the same symbol or 1-hop caller/callee neighbors."
            },
            "defaultConfiguration": { "level": "warning" }
        }),
        json!({
            "id": RULE_MERGE_CONFLICT,
            "name": "MergeConflict",
            "shortDescription": {
                "text": "Quarantined 3-way ODB merge conflict between worktrees"
            },
            "fullDescription": {
                "text": "A read-only quarantined git merge-tree check detected conflicting committed changes between two worktree HEADs."
            },
            "defaultConfiguration": { "level": "error" }
        }),
    ];

    let mut results = Vec::new();

    for item in &report.file_overlaps {
        let parties: Vec<String> = item
            .worktrees
            .iter()
            .map(|p| p.branch.clone().unwrap_or_else(|| short_path(&p.path)))
            .collect();
        let mut physical = json!({
            "artifactLocation": {
                "uri": normalize_rel_path(&item.path)
            }
        });
        let mut logical_locations = Vec::new();
        let mut msg = format!(
            "File '{}' has overlapping uncommitted edits across worktrees: {}",
            item.path,
            parties.join(", ")
        );

        if let Some(ref entity) = item.entity {
            if let Some(&(start, end)) = entity.contended_lines.first() {
                if start >= 1 {
                    let end_line = end.saturating_sub(1).max(start);
                    physical["region"] = json!({
                        "startLine": start,
                        "endLine": end_line
                    });
                }
            }
            for sym in &entity.shared_symbols {
                logical_locations.push(json!({
                    "name": sym,
                    "kind": "symbol"
                }));
            }
            if !entity.shared_symbols.is_empty() {
                msg.push_str(&format!(
                    " (conflicting symbols: {})",
                    entity.shared_symbols.join(", ")
                ));
            }
        }

        let mut location = json!({ "physicalLocation": physical });
        if !logical_locations.is_empty() {
            location["logicalLocations"] = Value::Array(logical_locations);
        }

        results.push(json!({
            "ruleId": RULE_FILE_OVERLAP,
            "level": "error",
            "message": { "text": msg },
            "locations": [location]
        }));
    }

    for wt in &report.shared_worktrees {
        for file in &wt.files {
            results.push(json!({
                "ruleId": RULE_FILE_OVERLAP,
                "level": "error",
                "message": {
                    "text": format!(
                        "File '{}' is dirty in worktree '{}' shared by {} live sessions",
                        file,
                        short_path(&wt.path),
                        wt.sessions.len()
                    )
                },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": {
                            "uri": normalize_rel_path(file)
                        }
                    }
                }]
            }));
        }
    }

    for claim in &report.claim_conflicts {
        let logical_locations: Vec<Value> = claim
            .overlapping_symbols
            .iter()
            .map(|sym| json!({ "name": sym, "kind": "symbol" }))
            .collect();

        if claim.overlapping_files.is_empty() {
            let mut location = json!({
                "physicalLocation": {
                    "artifactLocation": { "uri": "." }
                }
            });
            if !logical_locations.is_empty() {
                location["logicalLocations"] = Value::Array(logical_locations);
            }
            results.push(json!({
                "ruleId": RULE_CLAIM_CONFLICT,
                "level": "error",
                "message": {
                    "text": format!(
                        "Claim conflict between {} ({}) and {} ({}) on symbols: {}",
                        claim.agent_a,
                        claim.branch_a,
                        claim.agent_b,
                        claim.branch_b,
                        claim.overlapping_symbols.join(", ")
                    )
                },
                "locations": [location]
            }));
        } else {
            for file in &claim.overlapping_files {
                let mut location = json!({
                    "physicalLocation": {
                        "artifactLocation": { "uri": normalize_rel_path(file) }
                    }
                });
                if !logical_locations.is_empty() {
                    location["logicalLocations"] = Value::Array(logical_locations.clone());
                }
                let sym_suffix = if claim.overlapping_symbols.is_empty() {
                    String::new()
                } else {
                    format!(" (symbols: {})", claim.overlapping_symbols.join(", "))
                };
                results.push(json!({
                    "ruleId": RULE_CLAIM_CONFLICT,
                    "level": "error",
                    "message": {
                        "text": format!(
                            "Claim conflict on '{}' between {} ({}) and {} ({}){}",
                            file,
                            claim.agent_a,
                            claim.branch_a,
                            claim.agent_b,
                            claim.branch_b,
                            sym_suffix
                        )
                    },
                    "locations": [location]
                }));
            }
        }
    }

    for sem in &report.semantic_conflicts {
        let a_label = sem
            .branch_a
            .clone()
            .unwrap_or_else(|| short_path(&sem.worktree_a));
        let b_label = sem
            .branch_b
            .clone()
            .unwrap_or_else(|| short_path(&sem.worktree_b));
        results.push(json!({
            "ruleId": RULE_SEMANTIC_CONFLICT,
            "level": "warning",
            "message": {
                "text": format!(
                    "Semantic collision ({}) between '{}' and '{}' (direct_dirty_node_overlap={}, caller_callee_linked_nodes={})",
                    sem.relation,
                    a_label,
                    b_label,
                    sem.direct_dirty_node_overlap,
                    sem.caller_callee_linked_nodes
                )
            },
            "locations": [{
                "physicalLocation": {
                    "artifactLocation": { "uri": "." }
                },
                "logicalLocations": [
                    { "name": a_label, "kind": "namespace" },
                    { "name": b_label, "kind": "namespace" }
                ]
            }]
        }));
    }

    for merge in &report.merge_conflicts {
        let mut seen = BTreeSet::new();
        if merge.paths.is_empty() {
            results.push(json!({
                "ruleId": RULE_MERGE_CONFLICT,
                "level": "error",
                "message": {
                    "text": format!(
                        "Merge conflict between {} ({}) and {} ({})",
                        short_path(&merge.worktree_a),
                        &merge.head_a.chars().take(8).collect::<String>(),
                        short_path(&merge.worktree_b),
                        &merge.head_b.chars().take(8).collect::<String>(),
                    )
                },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": "." }
                    }
                }]
            }));
        } else {
            for path in &merge.paths {
                let norm = normalize_rel_path(path);
                if !seen.insert(norm.clone()) {
                    continue;
                }
                results.push(json!({
                    "ruleId": RULE_MERGE_CONFLICT,
                    "level": "error",
                    "message": {
                        "text": format!(
                            "ODB merge conflict in '{}' between {} ({}) and {} ({})",
                            norm,
                            short_path(&merge.worktree_a),
                            &merge.head_a.chars().take(8).collect::<String>(),
                            short_path(&merge.worktree_b),
                            &merge.head_b.chars().take(8).collect::<String>(),
                        )
                    },
                    "locations": [{
                        "physicalLocation": {
                            "artifactLocation": { "uri": norm }
                        }
                    }]
                }));
            }
        }
    }

    let notifications: Vec<Value> = report
        .warnings
        .iter()
        .map(|w| {
            json!({
                "level": "warning",
                "message": { "text": w }
            })
        })
        .collect();

    let mut invocation = json!({
        "executionSuccessful": true
    });
    if !notifications.is_empty() {
        invocation["toolExecutionNotifications"] = Value::Array(notifications);
    }

    json!({
        "$schema": SARIF_SCHEMA_URI,
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "waylode-collisions",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://github.com/bharathvbcr/GitPulse",
                    "rules": rules
                }
            },
            "results": results,
            "invocations": [invocation]
        }]
    })
}

fn managed_hook_block() -> String {
    format!(
        "{HOOK_START_MARKER}\n\
if command -v waylode-collisions >/dev/null 2>&1; then\n\
  waylode-collisions --quiet || exit $?\n\
fi\n\
{HOOK_END_MARKER}\n"
    )
}

fn merge_hook_content(existing: Option<&str>) -> String {
    let block = managed_hook_block();
    match existing {
        None => format!("#!/usr/bin/env sh\nset -e\n\n{block}"),
        Some(content) => {
            if let (Some(start), Some(end_rel)) = (
                content.find(HOOK_START_MARKER),
                content.find(HOOK_END_MARKER),
            ) {
                let end = end_rel + HOOK_END_MARKER.len();
                let end_with_nl = if content[end..].starts_with('\n') {
                    end + 1
                } else {
                    end
                };
                format!("{}{}{}", &content[..start], block, &content[end_with_nl..])
            } else if content.ends_with('\n') {
                format!("{content}\n{block}")
            } else {
                format!("{content}\n\n{block}")
            }
        }
    }
}

fn resolve_common_git_dir_fs(repo_dir: &Path) -> Result<PathBuf, String> {
    let dot_git = repo_dir.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let raw = fs::read_to_string(&dot_git)
            .map_err(|e| format!("failed to read '{}': {e}", dot_git.display()))?;
        let target = raw
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("malformed gitfile '{}'", dot_git.display()))?;
        let p = PathBuf::from(target);
        if p.is_absolute() {
            p
        } else {
            repo_dir.join(p)
        }
    } else if repo_dir.join("HEAD").is_file() && repo_dir.join("objects").is_dir() {
        repo_dir.to_path_buf()
    } else {
        return Err(format!("'{}' is not a git repository", repo_dir.display()));
    };

    let commondir_file = git_dir.join("commondir");
    if commondir_file.is_file() {
        if let Ok(rel) = fs::read_to_string(&commondir_file) {
            let trimmed = rel.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                return Ok(if p.is_absolute() { p } else { git_dir.join(p) });
            }
        }
    }
    Ok(git_dir)
}

fn read_local_hooks_path(common_dir: &Path) -> Option<String> {
    let config = fs::read_to_string(common_dir.join("config")).ok()?;
    let mut in_core = false;
    for raw_line in config.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_core = section.trim().eq_ignore_ascii_case("core");
            continue;
        }
        if in_core {
            if let Some((k, v)) = line.split_once('=') {
                if k.trim().eq_ignore_ascii_case("hooksPath") {
                    let val = v.trim().trim_matches('"').trim_matches('\'');
                    if !val.is_empty() && val != "/dev/null" {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    None
}

fn resolve_hooks_dir(repo_dir: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = explicit {
        return Ok(if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            repo_dir.join(dir)
        });
    }

    let common_dir = resolve_common_git_dir_fs(repo_dir)?;
    if let Some(configured) = read_local_hooks_path(&common_dir) {
        let p = PathBuf::from(configured);
        return Ok(if p.is_absolute() { p } else { repo_dir.join(p) });
    }

    Ok(common_dir.join("hooks"))
}

fn run_install_hook(opts: &InstallHookOptions) -> i32 {
    let abs_repo = match resolve_repo_arg(&opts.repo) {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(io::stderr(), "waylode-collisions: {err}");
            return exit_status::RUNTIME_ERROR;
        }
    };
    let repo_dir = match validate_repo_path(&abs_repo) {
        Ok(path) => path,
        Err(err) => {
            let _ = writeln!(io::stderr(), "waylode-collisions: {err}");
            return exit_status::RUNTIME_ERROR;
        }
    };

    let hooks_dir = match resolve_hooks_dir(&repo_dir, opts.hooks_dir.as_deref()) {
        Ok(dir) => dir,
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "waylode-collisions: failed to resolve git hooks directory: {err}"
            );
            return exit_status::RUNTIME_ERROR;
        }
    };

    let hook_path = hooks_dir.join("pre-push");
    let existing = match fs::read_to_string(&hook_path) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "waylode-collisions: failed to read '{}': {err}",
                hook_path.display()
            );
            return exit_status::RUNTIME_ERROR;
        }
    };

    let updated = merge_hook_content(existing.as_deref());

    if opts.dry_run {
        let action = if existing.is_some() {
            "update"
        } else {
            "create"
        };
        let _ = writeln!(
            io::stdout(),
            "[dry-run] Would {action} {}\n\n{updated}",
            hook_path.display()
        );
        return exit_status::CLEAN;
    }

    if let Err(err) = fs::create_dir_all(&hooks_dir) {
        let _ = writeln!(
            io::stderr(),
            "waylode-collisions: failed to create '{}': {err}",
            hooks_dir.display()
        );
        return exit_status::RUNTIME_ERROR;
    }

    if let Err(err) = fs::write(&hook_path, updated.as_bytes()) {
        let _ = writeln!(
            io::stderr(),
            "waylode-collisions: failed to write '{}': {err}",
            hook_path.display()
        );
        return exit_status::RUNTIME_ERROR;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(&hook_path) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = fs::set_permissions(&hook_path, perms);
        }
    }

    let action = if existing.is_some() {
        "Updated"
    } else {
        "Installed"
    };
    let _ = writeln!(
        io::stdout(),
        "{action} pre-push collision hook at {}",
        hook_path.display()
    );
    exit_status::CLEAN
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_lib::insights::merge_conflicts::PairVerdict;
    use waylode_lib::insights::{CollisionParty, EntityCollisionKind, EntityCollisionVerdict};

    #[test]
    fn parse_args_defaults_and_flags() {
        let default_cmd = parse_args(&[]).expect("default args");
        assert_eq!(
            default_cmd,
            Command::Scan(ScanOptions {
                repo: ".".to_string(),
                path: None,
                layers: LayerSelection::all(),
                format: OutputFormat::Table,
                output: None,
                timeout_ms: DEFAULT_TIMEOUT_MS,
                quiet: false,
                no_color: false,
            })
        );

        let args: Vec<String> = [
            "--repo",
            "/tmp/r",
            "--path",
            "./src/lib.rs",
            "--layers",
            "files,merge",
            "--format",
            "sarif",
            "--output",
            "/tmp/out.sarif",
            "--timeout-ms",
            "15000",
            "--quiet",
            "--no-color",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = parse_args(&args).expect("full flags");
        assert_eq!(
            parsed,
            Command::Scan(ScanOptions {
                repo: "/tmp/r".to_string(),
                path: Some("src/lib.rs".to_string()),
                layers: LayerSelection {
                    files: true,
                    claims: false,
                    symbols: false,
                    merge: true,
                },
                format: OutputFormat::Sarif,
                output: Some(PathBuf::from("/tmp/out.sarif")),
                timeout_ms: 15000,
                quiet: true,
                no_color: true,
            })
        );
    }

    #[test]
    fn parse_args_rejects_invalid_usage() {
        for bad in [
            vec!["--unknown"],
            vec!["--format", "xml"],
            vec!["--layers", "bogus"],
            vec!["--timeout-ms", "0"],
            vec!["--timeout-ms", "abc"],
            vec!["--repo"],
            vec!["install-hook", "--bogus"],
        ] {
            let owned: Vec<String> = bad.into_iter().map(str::to_string).collect();
            assert!(parse_args(&owned).is_err(), "expected error for {owned:?}");
        }
    }

    #[test]
    fn exit_code_precedence_conflicts_beat_incomplete() {
        assert_eq!(determine_exit_code(0, 0), exit_status::CLEAN);
        assert_eq!(determine_exit_code(0, 2), exit_status::INCOMPLETE);
        assert_eq!(determine_exit_code(1, 0), exit_status::CONFLICTS);
        assert_eq!(determine_exit_code(1, 3), exit_status::CONFLICTS);
    }

    #[test]
    fn run_with_timeout_returns_timeout_code() {
        let res = run_with_timeout(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_millis(200));
            42
        });
        assert_eq!(res, Err(exit_status::TIMEOUT));
    }

    #[test]
    fn sarif_output_maps_all_four_layers_and_schema() {
        let report = CollisionReport {
            ok: false,
            exit_code: exit_status::CONFLICTS,
            repo_path: "/repo".to_string(),
            path_filter: None,
            layers: vec![
                "files".into(),
                "claims".into(),
                "symbols".into(),
                "merge".into(),
            ],
            file_overlaps: vec![CollisionItem {
                path: "src/app.rs".to_string(),
                worktrees: vec![
                    CollisionParty {
                        path: "/repo".to_string(),
                        branch: Some("main".to_string()),
                        agent_kind: "claude".to_string(),
                    },
                    CollisionParty {
                        path: "/repo-wt".to_string(),
                        branch: Some("feat/a".to_string()),
                        agent_kind: "codex".to_string(),
                    },
                ],
                entity: Some(EntityCollisionVerdict {
                    path: "src/app.rs".to_string(),
                    kind: EntityCollisionKind::SharedSymbol,
                    reason: "shared symbol".to_string(),
                    shared_symbols: vec!["handle_request".to_string()],
                    contended_lines: vec![(10, 15)],
                    stale: false,
                }),
            }],
            shared_worktrees: Vec::new(),
            claim_conflicts: vec![ClaimConflict {
                agent_a: "lane-a".to_string(),
                branch_a: "feat/a".to_string(),
                agent_b: "lane-b".to_string(),
                branch_b: "feat/b".to_string(),
                overlapping_files: vec!["src/claims.rs".to_string()],
                overlapping_symbols: vec!["verify_claim".to_string()],
            }],
            semantic_conflicts: vec![SemanticLaneConflict {
                worktree_a: "/repo".to_string(),
                branch_a: Some("main".to_string()),
                worktree_b: "/repo-wt".to_string(),
                branch_b: Some("feat/a".to_string()),
                relation: "caller_callee_1hop".to_string(),
                direct_dirty_node_overlap: 0,
                caller_callee_linked_nodes: 2,
            }],
            merge_conflicts: vec![MergeConflictItem {
                worktree_a: "/repo".to_string(),
                worktree_b: "/repo-wt".to_string(),
                head_a: "1111111111111111".to_string(),
                head_b: "2222222222222222".to_string(),
                paths: vec!["src/merge.rs".to_string()],
                paths_total: 1,
            }],
            warnings: vec!["worktrees_unscanned: 1 worktree(s)".to_string()],
            summary: ScanSummary {
                file_overlaps: 1,
                shared_worktree_files: 0,
                claim_conflicts: 1,
                semantic_conflicts: 1,
                merge_conflicts: 1,
                total_conflicts: 4,
                warnings: 1,
            },
        };

        let sarif = build_sarif(&report);
        assert_eq!(sarif["$schema"], SARIF_SCHEMA_URI);
        assert_eq!(sarif["version"], "2.1.0");
        let run = &sarif["runs"][0];
        assert_eq!(run["tool"]["driver"]["name"], "waylode-collisions");
        assert_eq!(run["tool"]["driver"]["rules"].as_array().unwrap().len(), 4);

        let results = run["results"].as_array().unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(results[0]["ruleId"], RULE_FILE_OVERLAP);
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/app.rs"
        );
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["region"]["startLine"],
            10
        );
        assert_eq!(
            results[0]["locations"][0]["logicalLocations"][0]["name"],
            "handle_request"
        );

        assert_eq!(results[1]["ruleId"], RULE_CLAIM_CONFLICT);
        assert_eq!(
            results[1]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/claims.rs"
        );
        assert_eq!(
            results[1]["locations"][0]["logicalLocations"][0]["name"],
            "verify_claim"
        );

        assert_eq!(results[2]["ruleId"], RULE_SEMANTIC_CONFLICT);
        assert_eq!(results[3]["ruleId"], RULE_MERGE_CONFLICT);
        assert_eq!(
            results[3]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/merge.rs"
        );

        assert_eq!(
            run["invocations"][0]["toolExecutionNotifications"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn merge_hook_content_is_idempotent() {
        let first = merge_hook_content(None);
        assert!(first.starts_with("#!/usr/bin/env sh\n"));
        assert!(first.contains("waylode-collisions --quiet"));

        let second = merge_hook_content(Some(&first));
        assert_eq!(first, second);

        let existing = "#!/usr/bin/env bash\necho existing\n";
        let appended = merge_hook_content(Some(existing));
        assert!(appended.contains("echo existing"));
        assert!(appended.contains("waylode-collisions --quiet"));
        assert_eq!(merge_hook_content(Some(&appended)), appended);
    }

    #[test]
    fn merge_verdict_unknown_produces_warning_and_incomplete_exit() {
        let mc = MergeConflicts {
            ok: true,
            error: String::new(),
            worktrees: 2,
            pairs_total: 1,
            pairs_checked: 1,
            same_head_pairs: 0,
            clean: 0,
            conflict: 0,
            unknown: 1,
            truncated: false,
            items: vec![PairVerdict {
                a_path: "/a".into(),
                b_path: "/b".into(),
                a_head: "aaa".into(),
                b_head: "bbb".into(),
                verdict: MergeCandidate::Unknown {
                    reason: "unrelated histories".into(),
                },
            }],
        };
        let report = build_report(
            "/a",
            None,
            LayerSelection {
                files: false,
                claims: false,
                symbols: false,
                merge: true,
            },
            RawLayerResults {
                files: None,
                radar: None,
                merge: Some(mc),
            },
        );
        assert_eq!(report.exit_code, exit_status::INCOMPLETE);
        assert!(!report.warnings.is_empty());
    }
}
