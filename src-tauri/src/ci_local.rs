//! CI:local — run the repository's own CI pipeline on this machine.
//!
//! Mirrors `.github/workflows/ci.yml` step-for-step for the ecosystems a
//! checkout actually has (package.json → frontend checks; Cargo.toml → Rust
//! checks), so "did CI pass?" can be answered before pushing instead of
//! after. Steps run sequentially and stop at the first failure, matching
//! GitHub Actions' default step semantics; everything that did not run is
//! reported as skipped rather than laundered into a pass.
//!
//! Every step is judged by the harness command gate before it runs, and
//! reaches the ledger with its verdict. The gate fails closed on non-git
//! commands, so each step declares its own command line as the allowlist: the
//! harness can then answer with a clean allow instead of demoting
//! `command.not_allowed`, while the hard rungs still refuse a step that would
//! force-push or touch a credential path. On top of that every subprocess gets
//! hard per-step timeouts, capped output, no shell interpolation, and honest
//! status accounting.
//!
//! A completed run is recorded as a git-native verification note on HEAD — but
//! only when the working tree is clean. A dirty tree means the run exercised
//! HEAD *plus* uncommitted changes, and a note saying HEAD passed would be a
//! claim about a tree that was never tested.

use crate::analyzer::deps::npm_program;
use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::process::{capture_command, CapturedOutput};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Per-step hard cap. Generous by design (a cold `cargo clippy` on a large
/// tree can take minutes) but bounded so a wedged toolchain cannot pin the
/// blocking pool forever.
const STEP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Tail of combined output kept per step. Full logs belong to the terminal;
/// the report needs enough to name the failure.
const OUTPUT_TAIL_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiStepResult {
    pub name: String,
    /// The exact command line, rendered for display.
    pub command: String,
    /// `passed` | `failed` | `skipped`.
    pub status: String,
    /// Skip reason or failure detail; empty on a pass.
    pub detail: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiLocalReport {
    pub steps: Vec<CiStepResult>,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total_duration_ms: u64,
    /// The commit this run was recorded against, empty when it was not
    /// recorded.
    ///
    /// A run that produced a verification note is a durable, git-native claim
    /// that survives a re-clone; a run that did not is a number on a screen.
    /// The two must be distinguishable, which is why this is a sha and not a
    /// boolean.
    #[serde(default)]
    pub recorded_commit: String,
    /// Empty when the run was recorded; otherwise why it was not.
    ///
    /// Separate from `recorded_commit` so "recorded nothing because the tree
    /// was dirty" never reads the same as "recorded nothing because writing
    /// the note failed".
    #[serde(default)]
    pub not_recorded_reason: String,
    /// Empty unless this checkout is an agent attempt's worktree and telling
    /// its task about the result failed; then why. Separate from
    /// `not_recorded_reason`, which is about the git note: a note can be
    /// written while the task never hears of it, and the reverse.
    #[serde(default)]
    pub signal_error: String,
    /// How test steps were scoped — affected files vs full suite — and why.
    ///
    /// Absent from older clients; always present on new reports so a pass
    /// from a fail-closed full suite cannot be read as "affected tests passed".
    #[serde(default)]
    pub test_scope: CiTestScope,
}

/// How the planner scoped test steps for one CI:local run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiTestScope {
    /// `affected` when path-filtered; `full_suite` otherwise (including every
    /// fail-closed path).
    pub mode: String,
    /// Why the full suite was chosen, or a short description of the filter.
    /// Never empty when `fail_closed` is true — the reason is the product.
    pub reason: String,
    /// Changed-file seeds that fed `affected_tests`.
    pub seeds: Vec<String>,
    /// Test **files** that will run when `mode` is `affected`; empty on full suite.
    pub test_files: Vec<String>,
    /// True when the graph could not be trusted and the full suite was offered.
    pub fail_closed: bool,
}

impl Default for CiTestScope {
    fn default() -> Self {
        Self {
            mode: "full_suite".into(),
            reason: String::new(),
            seeds: Vec::new(),
            test_files: Vec::new(),
            fail_closed: false,
        }
    }
}

impl CiTestScope {
    fn full_suite(reason: impl Into<String>, seeds: Vec<String>) -> Self {
        Self {
            mode: "full_suite".into(),
            reason: reason.into(),
            seeds,
            test_files: Vec::new(),
            fail_closed: true,
        }
    }

    /// True when test steps ran only the affected files, so a pass says nothing
    /// about the rest of the suite. A fail-closed run executed the full suite.
    fn is_narrowed(&self) -> bool {
        self.mode == "affected" && !self.fail_closed
    }

    fn affected(test_files: Vec<String>, seeds: Vec<String>) -> Self {
        let n = test_files.len();
        Self {
            mode: "affected".into(),
            reason: format!("running {n} test file(s) reached by the changed-file set"),
            seeds,
            test_files,
            fail_closed: false,
        }
    }
}

/// Ecosystem a CI step or changed file belongs to, used for runner filtering
/// and pruning untouched build/lint/format steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CiEcosystem {
    Frontend,
    Rust,
    Go,
    Python,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiStep {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    /// Ecosystem scope for pruning. `None` marks unscoped custom steps (e.g.
    /// from `.waylode/ci.toml`) that must always be retained.
    pub ecosystem: Option<CiEcosystem>,
}

/// Planned pipeline plus the test-scope decision HealthPanel / coverage can read
/// without re-deriving it from argv.
#[derive(Debug, Clone)]
pub struct CiPlan {
    pub steps: Vec<CiStep>,
    pub test_scope: CiTestScope,
}

impl CiStep {
    fn rendered_command(&self) -> String {
        let mut line = self.program.clone();
        for arg in &self.args {
            if arg.contains(' ') || arg.is_empty() {
                line.push_str(&format!(" {:?}", arg));
            } else {
                line.push(' ');
                line.push_str(arg);
            }
        }
        line
    }
}

/// Finds the workspace's primary Cargo manifest: repo root first, then the
/// Tauri backend directory — the same layout ci.yml assumes (`src-tauri/Cargo.toml`).
fn find_cargo_manifest(repo_root: &Path) -> Option<PathBuf> {
    [
        repo_root.join("Cargo.toml"),
        repo_root.join("src-tauri").join("Cargo.toml"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn should_skip_manifest_scan_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "node_modules" | "vendor" | "dist" | "build" | "__pycache__"
        )
}

fn scan_sub_manifests(dir: &Path, filename: &str, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if should_skip_manifest_scan_dir(&name) {
                continue;
            }
            let manifest = path.join(filename);
            if manifest.is_file() {
                out.push(manifest);
            }
            dirs.push(path);
        }
    }
    dirs.sort();
    for sub in dirs {
        scan_sub_manifests(&sub, filename, depth - 1, out);
    }
}

/// Finds Cargo manifests for planning: primary manifest when present at root
/// or `src-tauri/`, otherwise deterministic workspace sub-crate manifests up to depth 2.
fn find_cargo_manifests(repo_root: &Path) -> Vec<(Option<String>, PathBuf)> {
    if let Some(primary) = find_cargo_manifest(repo_root) {
        return vec![(None, primary)];
    }
    let mut subs = Vec::new();
    scan_sub_manifests(repo_root, "Cargo.toml", 2, &mut subs);
    subs.sort();
    subs.into_iter()
        .map(|manifest| {
            let label = manifest
                .parent()
                .and_then(|p| p.strip_prefix(repo_root).ok())
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty());
            (label, manifest)
        })
        .collect()
}

/// Finds Go module manifests (`go.mod`): root first, otherwise sub-modules up to depth 2.
fn find_go_modules(repo_root: &Path) -> Vec<Option<String>> {
    if repo_root.join("go.mod").is_file() {
        return vec![None];
    }
    let mut subs = Vec::new();
    scan_sub_manifests(repo_root, "go.mod", 2, &mut subs);
    subs.sort();
    subs.into_iter()
        .filter_map(|gomod| {
            gomod
                .parent()
                .and_then(|p| p.strip_prefix(repo_root).ok())
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .filter(|s| !s.is_empty())
                .map(Some)
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarativeCiConfig {
    pub nextest: Option<bool>,
    pub replace_auto: bool,
    pub steps: Vec<CiStep>,
}

fn strip_toml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some('"') => {
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                }
            }
            Some(_) => {}
            None => {
                if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                } else if ch == '#' {
                    return &line[..idx];
                }
            }
        }
    }
    line
}

fn parse_toml_string(raw: &str) -> Result<String, CommandError> {
    let s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some(other) => {
                        return Err(format!(
                            "Unsupported escape `\\{other}` in .waylode/ci.toml string"
                        )
                        .into())
                    }
                    None => return Err("Trailing backslash in .waylode/ci.toml string".into()),
                }
            } else {
                out.push(ch);
            }
        }
        Ok(out)
    } else if let Some(inner) = s
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        Ok(inner.to_string())
    } else {
        Err(format!("Expected quoted string in .waylode/ci.toml, got `{s}`").into())
    }
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, CommandError> {
    let s = raw.trim();
    let Some(inner) = s.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) else {
        return Err(format!("Expected string array `[...]` in .waylode/ci.toml, got `{s}`").into());
    };
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some('"') => {
                if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    quote = None;
                }
            }
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                }
            }
            Some(_) => {}
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                ',' => {
                    let elem = inner[start..idx].trim();
                    if !elem.is_empty() {
                        items.push(parse_toml_string(elem)?);
                    }
                    start = idx + 1;
                }
                _ => {}
            },
        }
    }
    if quote.is_some() {
        return Err("Unclosed string inside array in .waylode/ci.toml".into());
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        items.push(parse_toml_string(tail)?);
    }
    Ok(items)
}

fn split_ci_command(cmd: &str) -> Result<(String, Vec<String>), CommandError> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Err("Empty `command` in .waylode/ci.toml".into());
    }
    if trimmed.contains([';', '|', '&', '>', '<', '`', '\n', '\r', '\0']) || trimmed.contains("$(")
    {
        return Err(format!(
            "Unsupported shell metacharacters in .waylode/ci.toml command `{trimmed}`; use `program` + `args`"
        )
        .into());
    }
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    let Some(next) = chars.next() else {
                        return Err("Trailing backslash in .waylode/ci.toml command".into());
                    };
                    cur.push(next);
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                ' ' | '\t' => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                '\'' | '"' => {
                    in_word = true;
                    quote = Some(ch);
                }
                _ => {
                    in_word = true;
                    cur.push(ch);
                }
            },
            Some(_) => {}
        }
    }
    if quote.is_some() {
        return Err("Unclosed quote in .waylode/ci.toml `command`".into());
    }
    if in_word {
        words.push(cur);
    }
    let program = words.remove(0);
    Ok((program, words))
}

#[derive(Default)]
struct RawStepTable {
    name: Option<String>,
    program: Option<String>,
    args: Option<Vec<String>>,
    command: Option<String>,
    ecosystem: Option<CiEcosystem>,
}

fn parse_declarative_ecosystem(raw: &str) -> Result<CiEcosystem, CommandError> {
    let val = parse_toml_string(raw)?;
    match val.trim().to_ascii_lowercase().as_str() {
        "frontend" => Ok(CiEcosystem::Frontend),
        "rust" => Ok(CiEcosystem::Rust),
        "go" => Ok(CiEcosystem::Go),
        "python" => Ok(CiEcosystem::Python),
        other => Err(format!(
            "Unknown ecosystem `{other}` in .waylode/ci.toml (expected frontend, rust, go, or python)"
        )
        .into()),
    }
}

const ALLOWED_DECLARATIVE_CI_PROGRAMS: &[&str] = &[
    "cargo",
    "rustup",
    "go",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "vitest",
    "jest",
    "mocha",
    "playwright",
    "tsc",
    "pytest",
    "ruff",
    "mypy",
    "cmake",
    "ctest",
    "make",
    "just",
    "gradle",
    "mvn",
    "swift",
    "xcodebuild",
    "dotnet",
];

fn validate_declarative_step(step: &CiStep) -> Result<(), CommandError> {
    let program = step.program.trim();
    if program.is_empty() {
        return Err(format!(
            "`.waylode/ci.toml` step `{}` has empty `program`",
            step.name
        )
        .into());
    }
    if program.contains('/') || program.contains('\\') || program.contains("..") {
        return Err(format!(
            "`.waylode/ci.toml` step `{}` program `{program}` must be a bare CI tool name without path separators",
            step.name
        )
        .into());
    }
    let lower = program.to_ascii_lowercase();
    if !ALLOWED_DECLARATIVE_CI_PROGRAMS.contains(&lower.as_str()) {
        return Err(format!(
            "`.waylode/ci.toml` step `{}` program `{program}` is not in the allowed CI toolchain allowlist",
            step.name
        )
        .into());
    }
    if matches!(lower.as_str(), "bun" | "npm" | "pnpm" | "yarn")
        && step
            .args
            .iter()
            .any(|a| matches!(a.as_str(), "-e" | "--eval" | "-p" | "--print" | "eval"))
    {
        return Err(format!(
            "`.waylode/ci.toml` step `{}` disallows inline eval flags on `{program}`",
            step.name
        )
        .into());
    }
    Ok(())
}

fn finalize_step_table(raw: RawStepTable) -> Result<CiStep, CommandError> {
    let name = raw
        .name
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| CommandError::from("`.waylode/ci.toml` [[step]] is missing `name`"))?;
    let ecosystem = raw.ecosystem;
    let step = match (raw.program, raw.args, raw.command) {
        (Some(program), args, None) => CiStep {
            name,
            program,
            args: args.unwrap_or_default(),
            ecosystem,
        },
        (None, None, Some(cmd)) => {
            let (program, args) = split_ci_command(&cmd)?;
            CiStep {
                name,
                program,
                args,
                ecosystem,
            }
        }
        (Some(_), _, Some(_)) => {
            return Err(format!(
                "`.waylode/ci.toml` step `{name}` cannot set both `program` and `command`"
            )
            .into());
        }
        _ => {
            return Err(format!(
                "`.waylode/ci.toml` step `{name}` must set `program` (with optional `args`) or `command`"
            )
            .into());
        }
    };
    validate_declarative_step(&step)?;
    Ok(step)
}

/// Parses `.waylode/ci.toml` when present in `repo_root`, requiring explicit
/// repository trust before reading declarative CI commands.
pub fn load_declarative_ci_config(
    repo_root: &Path,
) -> Result<Option<DeclarativeCiConfig>, CommandError> {
    let path = repo_root.join(".waylode").join("ci.toml");
    if !path.is_file() {
        return Ok(None);
    }
    crate::repository_trust::require(repo_root)?;
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    parse_declarative_ci_toml(&raw).map(Some)
}

fn parse_declarative_ci_toml(text: &str) -> Result<DeclarativeCiConfig, CommandError> {
    let mut cfg = DeclarativeCiConfig::default();
    let mut current: Option<RawStepTable> = None;

    for (line_no, raw_line) in text.lines().enumerate() {
        let clean = strip_toml_comment(raw_line).trim();
        if clean.is_empty() {
            continue;
        }
        if clean.starts_with('[') {
            if let Some(prev) = current.take() {
                cfg.steps.push(finalize_step_table(prev)?);
            }
            match clean {
                "[[step]]" | "[[steps]]" => {
                    current = Some(RawStepTable::default());
                }
                _ => {
                    return Err(format!(
                        "Unsupported section `{clean}` on line {} of .waylode/ci.toml",
                        line_no + 1
                    )
                    .into());
                }
            }
            continue;
        }
        let Some((key, val)) = clean.split_once('=') else {
            return Err(format!(
                "Invalid assignment `{clean}` on line {} of .waylode/ci.toml",
                line_no + 1
            )
            .into());
        };
        let key = key.trim();
        let val = val.trim();
        if let Some(step) = current.as_mut() {
            match key {
                "name" => step.name = Some(parse_toml_string(val)?),
                "program" => step.program = Some(parse_toml_string(val)?),
                "args" => step.args = Some(parse_toml_string_array(val)?),
                "command" => step.command = Some(parse_toml_string(val)?),
                "ecosystem" => step.ecosystem = Some(parse_declarative_ecosystem(val)?),
                _ => {
                    return Err(format!(
                        "Unknown step key `{key}` on line {} of .waylode/ci.toml",
                        line_no + 1
                    )
                    .into());
                }
            }
        } else {
            match key {
                "nextest" => {
                    cfg.nextest = Some(match val {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(format!(
                                "Expected boolean for `nextest` on line {} of .waylode/ci.toml",
                                line_no + 1
                            )
                            .into())
                        }
                    });
                }
                "replace_auto" => {
                    cfg.replace_auto = match val {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(format!(
                            "Expected boolean for `replace_auto` on line {} of .waylode/ci.toml",
                            line_no + 1
                        )
                            .into())
                        }
                    };
                }
                _ => {
                    return Err(format!(
                        "Unknown top-level key `{key}` on line {} of .waylode/ci.toml",
                        line_no + 1
                    )
                    .into());
                }
            }
        }
    }
    if let Some(last) = current.take() {
        cfg.steps.push(finalize_step_table(last)?);
    }
    Ok(cfg)
}

fn nextest_installed() -> bool {
    crate::engine::process::find_external_tool("cargo-nextest").is_some()
}

/// Upgrades planned `cargo test` steps to `cargo nextest run` when `cargo-nextest`
/// is installed (and not disabled in `.waylode/ci.toml`).
fn apply_nextest_if_installed(steps: &mut [CiStep], use_nextest: bool) {
    if !use_nextest {
        return;
    }
    for step in steps.iter_mut() {
        if step.program != "cargo" || step.args.first().map(String::as_str) != Some("test") {
            continue;
        }
        let mut new_args = vec!["nextest".to_string(), "run".to_string()];
        let mut iter = step.args.iter().skip(1);
        while let Some(arg) = iter.next() {
            if arg == "--" {
                // cargo nextest run takes test filters directly (without `--`).
                new_args.extend(iter.cloned());
                break;
            }
            new_args.push(arg.clone());
        }
        step.args = new_args;
        if let Some(rest) = step.name.strip_prefix("Rust tests (") {
            step.name = format!("Rust tests (nextest — {rest}");
        } else {
            step.name = "Rust tests (nextest)".to_string();
        }
    }
}

/// Plans the steps this checkout would run, purely from its manifests.
/// No toolchain probing happens here: a missing binary surfaces as that
/// step's failure when it runs, exactly like CI on a broken runner image.
///
/// Prefer [`plan_ci_with_affected`] when changed-file seeds are known — that
/// path can narrow test steps to the files the code map reaches, or fall back
/// to this full suite loudly when the graph cannot be trusted.
pub fn plan_ci_steps(repo_root: &Path) -> Vec<CiStep> {
    plan_ci_from_manifest(repo_root, false)
}

/// Plans manifest-derived CI steps, emitting `cargo nextest run` directly for
/// Rust test steps when `use_nextest` is true.
pub fn plan_ci_from_manifest(repo_root: &Path, use_nextest: bool) -> Vec<CiStep> {
    let declarative = load_declarative_ci_config(repo_root).ok().flatten();
    if let Some(cfg) = &declarative {
        if cfg.replace_auto {
            let mut steps = cfg.steps.clone();
            apply_nextest_if_installed(&mut steps, use_nextest);
            return steps;
        }
    }

    let mut steps = Vec::new();
    if repo_root.join("package.json").is_file() {
        steps.push(CiStep {
            name: "Frontend type-check".into(),
            program: npm_program().to_string(),
            args: vec!["run".into(), "check".into()],
            ecosystem: Some(CiEcosystem::Frontend),
        });
        steps.push(CiStep {
            name: "Frontend unit tests".into(),
            program: npm_program().to_string(),
            args: vec!["test".into()],
            ecosystem: Some(CiEcosystem::Frontend),
        });
        steps.push(CiStep {
            name: "Frontend build".into(),
            program: npm_program().to_string(),
            args: vec!["run".into(), "build".into()],
            ecosystem: Some(CiEcosystem::Frontend),
        });
    }
    for (sub_label, manifest) in find_cargo_manifests(repo_root) {
        let manifest = manifest.to_string_lossy().to_string();
        let suffix = sub_label
            .as_deref()
            .map(|l| format!(" ({l})"))
            .unwrap_or_default();
        steps.push(CiStep {
            name: format!("Rust format check{suffix}"),
            program: "cargo".into(),
            args: vec![
                "fmt".into(),
                "--manifest-path".into(),
                manifest.clone(),
                "--all".into(),
                "--".into(),
                "--check".into(),
            ],
            ecosystem: Some(CiEcosystem::Rust),
        });
        steps.push(CiStep {
            name: format!("Rust lint (clippy){suffix}"),
            program: "cargo".into(),
            args: vec![
                "clippy".into(),
                "--manifest-path".into(),
                manifest.clone(),
                "--all-targets".into(),
                "--".into(),
                "-D".into(),
                "warnings".into(),
            ],
            ecosystem: Some(CiEcosystem::Rust),
        });
        if use_nextest {
            let test_name = match sub_label.as_deref() {
                Some(l) => format!("Rust tests (nextest — {l})"),
                None => "Rust tests (nextest)".to_string(),
            };
            steps.push(CiStep {
                name: test_name,
                program: "cargo".into(),
                args: vec![
                    "nextest".into(),
                    "run".into(),
                    "--manifest-path".into(),
                    manifest,
                ],
                ecosystem: Some(CiEcosystem::Rust),
            });
        } else {
            steps.push(CiStep {
                name: format!("Rust tests{suffix}"),
                program: "cargo".into(),
                args: vec!["test".into(), "--manifest-path".into(), manifest],
                ecosystem: Some(CiEcosystem::Rust),
            });
        }
    }
    for sub_dir in find_go_modules(repo_root) {
        let suffix = sub_dir
            .as_deref()
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        let mut vet_args = vec!["vet".to_string()];
        let mut test_args = vec!["test".to_string()];
        if let Some(dir) = sub_dir {
            vet_args.push("-C".into());
            vet_args.push(dir.clone());
            test_args.push("-C".into());
            test_args.push(dir);
        }
        vet_args.push("./...".into());
        test_args.push("./...".into());
        steps.push(CiStep {
            name: format!("Go vet{suffix}"),
            program: "go".into(),
            args: vet_args,
            ecosystem: Some(CiEcosystem::Go),
        });
        steps.push(CiStep {
            name: format!("Go tests{suffix}"),
            program: "go".into(),
            args: test_args,
            ecosystem: Some(CiEcosystem::Go),
        });
    }
    if python_test_runner_available(repo_root) {
        steps.push(CiStep {
            name: "Python tests".into(),
            program: "pytest".into(),
            args: Vec::new(),
            ecosystem: Some(CiEcosystem::Python),
        });
    }
    if let Some(cfg) = declarative {
        let mut custom = cfg.steps;
        apply_nextest_if_installed(&mut custom, use_nextest);
        steps.extend(custom);
    }
    steps
}

/// True when this checkout looks like it has a pytest-driven suite the
/// planner can invoke without inventing a toolchain.
fn python_test_runner_available(repo_root: &Path) -> bool {
    repo_root.join("pytest.ini").is_file()
        || repo_root.join("conftest.py").is_file()
        || repo_root
            .join("pyproject.toml")
            .is_file()
            .then(|| std::fs::read_to_string(repo_root.join("pyproject.toml")).ok())
            .flatten()
            .is_some_and(|text| text.contains("[tool.pytest") || text.contains("pytest"))
}

/// Changed-file paths that seed affected-tests: current path plus rename source.
pub fn seed_paths_from_statuses(statuses: &[crate::engine::git_reader::FileStatus]) -> Vec<String> {
    let mut seeds = Vec::with_capacity(statuses.len());
    for status in statuses {
        if let Some(old) = status.old_path.as_ref() {
            if !old.is_empty() {
                seeds.push(old.clone());
            }
        }
        if !status.path.is_empty() {
            seeds.push(status.path.clone());
        }
    }
    seeds.sort();
    seeds.dedup();
    seeds
}

fn test_runner_family(path: &str) -> Option<CiEcosystem> {
    let lower = path.replace('\\', "/").to_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    if file.ends_with(".py") {
        Some(CiEcosystem::Python)
    } else if file.ends_with(".rs") {
        Some(CiEcosystem::Rust)
    } else if file.ends_with(".go") {
        Some(CiEcosystem::Go)
    } else if file.ends_with(".ts")
        || file.ends_with(".tsx")
        || file.ends_with(".js")
        || file.ends_with(".jsx")
        || file.ends_with(".mts")
        || file.ends_with(".cts")
        || file.ends_with(".svelte")
    {
        Some(CiEcosystem::Frontend)
    } else {
        None
    }
}

/// Classification of a changed seed path for ecosystem pruning and shared-config
/// retention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeedClassification {
    /// Cross-ecosystem CI configuration (e.g. `.waylode/ci.toml`).
    GlobalSharedConfig,
    /// Belongs to one ecosystem; `shared_config` retains full build/lint/format
    /// checks for that ecosystem without package narrowing.
    Ecosystem {
        ecosystem: CiEcosystem,
        shared_config: bool,
    },
    /// Unrecognized path; planner must fail closed to the full suite.
    Unknown,
}

fn classify_seed_path(path: &str) -> SeedClassification {
    let norm = path.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    let lower = trimmed.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);

    if lower == ".waylode/ci.toml" {
        return SeedClassification::GlobalSharedConfig;
    }

    // Rust shared configuration files.
    if matches!(
        file,
        "cargo.toml"
            | "cargo.lock"
            | "rust-toolchain"
            | "rust-toolchain.toml"
            | "clippy.toml"
            | ".clippy.toml"
            | "rustfmt.toml"
            | ".rustfmt.toml"
            | "deny.toml"
            | "build.rs"
    ) || lower.ends_with("/.cargo/config.toml")
        || lower == ".cargo/config.toml"
        || lower.ends_with("/.cargo/config")
        || lower == ".cargo/config"
    {
        return SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Rust,
            shared_config: true,
        };
    }

    // Frontend shared configuration files.
    if matches!(
        file,
        "package.json"
            | "package-lock.json"
            | "bun.lock"
            | "bun.lockb"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "tsconfig.json"
            | "jsconfig.json"
    ) || (file.starts_with("tsconfig.") && file.ends_with(".json"))
        || file.starts_with("vite.config.")
        || file.starts_with("vitest.config.")
        || file.starts_with("svelte.config.")
        || file.starts_with("eslint.config.")
        || file.starts_with(".eslintrc")
        || file.starts_with("prettier.config.")
        || file.starts_with(".prettierrc")
        || file.starts_with("tailwind.config.")
        || file.starts_with("postcss.config.")
        || file.starts_with("playwright.config.")
    {
        return SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Frontend,
            shared_config: true,
        };
    }

    // Go shared configuration files.
    if matches!(
        file,
        "go.mod" | "go.sum" | "go.work" | "go.work.sum" | ".golangci.yml" | ".golangci.yaml"
    ) {
        return SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Go,
            shared_config: true,
        };
    }

    // Python shared configuration files.
    if matches!(
        file,
        "pyproject.toml"
            | "pytest.ini"
            | "setup.py"
            | "setup.cfg"
            | "requirements.txt"
            | "poetry.lock"
            | "uv.lock"
            | "conftest.py"
            | "ruff.toml"
            | ".ruff.toml"
            | "mypy.ini"
    ) || (file.starts_with("requirements-") && file.ends_with(".txt"))
    {
        return SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Python,
            shared_config: true,
        };
    }

    // Source files by extension.
    if file.ends_with(".rs") {
        SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Rust,
            shared_config: false,
        }
    } else if file.ends_with(".go") {
        SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Go,
            shared_config: false,
        }
    } else if file.ends_with(".py") || file.ends_with(".pyi") {
        SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Python,
            shared_config: false,
        }
    } else if file.ends_with(".ts")
        || file.ends_with(".tsx")
        || file.ends_with(".js")
        || file.ends_with(".jsx")
        || file.ends_with(".mts")
        || file.ends_with(".cts")
        || file.ends_with(".mjs")
        || file.ends_with(".cjs")
        || file.ends_with(".svelte")
        || file.ends_with(".css")
        || file.ends_with(".scss")
        || file.ends_with(".html")
        || file.ends_with(".vue")
    {
        SeedClassification::Ecosystem {
            ecosystem: CiEcosystem::Frontend,
            shared_config: false,
        }
    } else {
        SeedClassification::Unknown
    }
}

fn is_valid_cargo_ident(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn parse_cargo_package_name(toml_text: &str) -> Option<String> {
    let mut in_package = false;
    for raw_line in toml_text.lines() {
        let clean = strip_toml_comment(raw_line).trim();
        if clean.is_empty() {
            continue;
        }
        if clean.starts_with('[') {
            in_package = clean == "[package]";
            continue;
        }
        if !in_package {
            continue;
        }
        let Some((key, val)) = clean.split_once('=') else {
            continue;
        };
        if key.trim() == "name" {
            let parsed = parse_toml_string(val).ok()?;
            return is_valid_cargo_ident(&parsed).then_some(parsed);
        }
    }
    None
}

/// Resolves the Cargo package name for a repository-relative Rust file path by
/// walking upward to the nearest `Cargo.toml` with a `[package]` section within
/// `repo_root`.
fn cargo_package_name_for_path(repo_root: &Path, rel_path: &str) -> Option<String> {
    let norm = rel_path.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./");
    let full = repo_root.join(trimmed);
    let mut dir = full.parent()?;
    loop {
        let candidate = dir.join("Cargo.toml");
        if candidate.is_file() {
            if let Ok(text) = std::fs::read_to_string(&candidate) {
                if let Some(pkg) = parse_cargo_package_name(&text) {
                    return Some(pkg);
                }
            }
            // A virtual workspace Cargo.toml without [package] has no package name.
            return None;
        }
        if dir == repo_root {
            break;
        }
        dir = dir.parent()?;
        if !dir.starts_with(repo_root) {
            break;
        }
    }
    None
}

fn is_test_step_name(name: &str) -> bool {
    matches!(
        name,
        "Frontend unit tests" | "Rust tests" | "Go tests" | "Python tests"
    ) || name.starts_with("Frontend unit tests (")
        || name.starts_with("Rust tests (")
        || name.starts_with("Go tests (")
        || name.starts_with("Python tests (")
}

fn annotate_full_suite_steps(steps: &mut [CiStep], reason: &str) {
    let short = if reason.chars().count() > 120 {
        format!("{}…", reason.chars().take(119).collect::<String>())
    } else {
        reason.to_string()
    };
    for step in steps.iter_mut() {
        if is_test_step_name(&step.name) && !step.name.contains("full suite") {
            let is_nextest = step.name.contains("nextest")
                || (step.program == "cargo"
                    && step.args.first().map(String::as_str) == Some("nextest"));
            if is_nextest {
                step.name = format!(
                    "{} (nextest — full suite — {short})",
                    base_test_step_name(&step.name)
                );
            } else {
                step.name = format!("{} (full suite — {short})", base_test_step_name(&step.name));
            }
        }
    }
}

fn base_test_step_name(name: &str) -> &str {
    if name.starts_with("Frontend unit tests") {
        "Frontend unit tests"
    } else if name.starts_with("Rust tests") {
        "Rust tests"
    } else if name.starts_with("Go tests") {
        "Go tests"
    } else if name.starts_with("Python tests") {
        "Python tests"
    } else {
        name
    }
}

/// Cargo integration-test target name for `tests/foo.rs` → `foo`. Cargo names an
/// auto-discovered target by its file stem verbatim, so `tests/my-test.rs` is
/// `--test my-test`; `my_test` would be "no test target named".
fn rust_integration_test_name(path: &str) -> Option<String> {
    let norm = path.replace('\\', "/");
    let file = norm.rsplit('/').next()?;
    if !file.ends_with(".rs") {
        return None;
    }
    let parent = norm.rsplit_once('/')?.0;
    let in_tests_dir = parent == "tests" || parent.ends_with("/tests");
    if !in_tests_dir {
        return None;
    }
    Some(file.trim_end_matches(".rs").to_string())
}

/// Classification of a single Rust unit-test file under `src/`.
enum RustUnitFile {
    /// Named module stem usable as a `test(<stem>)` or `-- <stem>` filter.
    Module(String),
    /// Root or `mod.rs` stem (`mod`, `lib`, `main`) requiring package-level
    /// lib/bin scoping instead of a stem substring filter.
    PackageRoot,
}

/// Classifies a unit-test file under `src/`, or explains why it cannot be
/// narrowed safely.
///
/// Only a file under a `src/` directory holds unit tests; `tests/sub/x.rs`
/// (not a cargo target), `benches/`, `examples/` and `build.rs` do not, and a
/// substring filter built from their stems would run something unrelated.
fn classify_rust_unit_file(path: &str) -> Result<RustUnitFile, String> {
    let norm = path.replace('\\', "/");
    let (parent, file) = norm.rsplit_once('/').unwrap_or(("", norm.as_str()));
    let dirs: Vec<&str> = parent.split('/').collect();
    let in_src = dirs.contains(&"src")
        && !dirs
            .iter()
            .any(|d| matches!(*d, "tests" | "benches" | "examples"));
    if !in_src {
        return Err(format!(
            "affected Rust file {path} is not a unit-test file under src/ or an integration target"
        ));
    }
    let stem = file.strip_suffix(".rs").unwrap_or(file).replace('-', "_");
    let identifier = !stem.is_empty()
        && !stem.starts_with(|c: char| c.is_ascii_digit())
        && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !identifier {
        return Err(format!(
            "affected Rust unit-test file {path} has no module name a cargo filter could match"
        ));
    }
    if NON_FILTER_STEMS.contains(&stem.as_str()) {
        return Ok(RustUnitFile::PackageRoot);
    }
    Ok(RustUnitFile::Module(stem))
}

fn frontend_test_args(paths: &[String]) -> Vec<String> {
    let mut args = vec!["test".into(), "--".into()];
    args.extend(paths.iter().cloned());
    args
}

/// How a narrowed Rust test invocation can honestly name a set of affected
/// Rust test files without silently dropping targets.
#[derive(Debug, PartialEq, Eq)]
enum RustScope {
    /// Integration targets only (`cargo test --test a --test b`).
    Integration(Vec<String>),
    /// Exactly one unit-test file (`cargo test -- <stem>`).
    UnitFilter(String),
    /// Package-scoped fallback (`cargo test -p <pkg> ...`) when `use_nextest`
    /// is false and paths are multi-file, mixed, or root-stem (`mod`/`lib`/`main`).
    Packages(Vec<String>),
    /// Nextest filterset expression (`cargo nextest run -E <expr>`).
    NextestFilterset(String),
}

/// Stems that are not module names: `src/x/mod.rs`, `src/lib.rs` and
/// `src/main.rs` would become the cargo filter `mod`/`lib`/`main`, which matches
/// (nearly) no test, so the step would exit 0 having run nothing.
const NON_FILTER_STEMS: &[&str] = &["mod", "lib", "main"];

fn rust_scope(repo_root: &Path, paths: &[String], use_nextest: bool) -> Result<RustScope, String> {
    if paths.is_empty() {
        return Err("no affected Rust test files to scope".into());
    }
    let mut integration = Vec::new();
    let mut unit_modules = Vec::new();
    let mut root_paths = Vec::new();
    let mut unit_paths = Vec::new();

    for path in paths {
        if let Some(name) = rust_integration_test_name(path) {
            if !is_valid_cargo_ident(&name) {
                return Err(format!(
                    "affected Rust integration target {path} has an unsupported target name"
                ));
            }
            integration.push(name);
        } else {
            match classify_rust_unit_file(path)? {
                RustUnitFile::Module(stem) => {
                    unit_modules.push(stem);
                    unit_paths.push(path.as_str());
                }
                RustUnitFile::PackageRoot => {
                    root_paths.push(path.as_str());
                }
            }
        }
    }
    integration.sort();
    integration.dedup();
    unit_modules.sort();
    unit_modules.dedup();
    root_paths.sort_unstable();
    root_paths.dedup();

    if use_nextest {
        let mut root_pkgs = Vec::new();
        for path in &root_paths {
            let pkg = cargo_package_name_for_path(repo_root, path).ok_or_else(|| {
                format!(
                    "affected Rust file {path} has no resolvable Cargo package for nextest filterset"
                )
            })?;
            root_pkgs.push(pkg);
        }
        root_pkgs.sort();
        root_pkgs.dedup();

        let total_clauses = integration.len() + unit_modules.len() + root_pkgs.len();
        let mut clauses = Vec::with_capacity(total_clauses);
        for target in integration {
            clauses.push(format!("binary({target})"));
        }
        for module in unit_modules {
            clauses.push(format!("test({module})"));
        }
        for pkg in root_pkgs {
            if total_clauses > 1 {
                clauses.push(format!("(package({pkg}) & (kind(lib) | kind(bin)))"));
            } else {
                clauses.push(format!("package({pkg}) & (kind(lib) | kind(bin))"));
            }
        }
        return Ok(RustScope::NextestFilterset(clauses.join(" | ")));
    }

    // Standard `cargo test` mode: prefer exact integration/single-unit filters,
    // then fall back to package-scoped `-p <pkg>` before widening to full suite.
    if unit_modules.is_empty() && root_paths.is_empty() {
        return Ok(RustScope::Integration(integration));
    }
    if integration.is_empty() && root_paths.is_empty() && unit_modules.len() == 1 {
        return Ok(RustScope::UnitFilter(unit_modules.remove(0)));
    }

    let mut pkgs = Vec::new();
    for path in paths {
        let Some(pkg) = cargo_package_name_for_path(repo_root, path) else {
            return Err(format!(
                "affected Rust test files cannot be path-filtered together and {path} has no resolvable Cargo package"
            ));
        };
        pkgs.push(pkg);
    }
    pkgs.sort();
    pkgs.dedup();
    if pkgs.is_empty() {
        return Err("no Cargo packages resolved for affected Rust test files".into());
    }
    Ok(RustScope::Packages(pkgs))
}

fn rust_test_args(manifest: &str, scope: &RustScope) -> Vec<String> {
    match scope {
        RustScope::NextestFilterset(expr) => vec![
            "nextest".into(),
            "run".into(),
            "--manifest-path".into(),
            manifest.to_string(),
            "-E".into(),
            expr.clone(),
        ],
        RustScope::Integration(names) => {
            let mut args = vec![
                "test".into(),
                "--manifest-path".into(),
                manifest.to_string(),
            ];
            for name in names {
                args.push("--test".into());
                args.push(name.clone());
            }
            args
        }
        RustScope::UnitFilter(stem) => vec![
            "test".into(),
            "--manifest-path".into(),
            manifest.to_string(),
            "--".into(),
            stem.clone(),
        ],
        RustScope::Packages(pkgs) => {
            let mut args = vec![
                "test".into(),
                "--manifest-path".into(),
                manifest.to_string(),
            ];
            for pkg in pkgs {
                args.push("-p".into());
                args.push(pkg.clone());
            }
            args
        }
    }
}

fn narrow_clippy_args(args: &[String], pkgs: &[String]) -> Vec<String> {
    if pkgs.is_empty() || args.iter().any(|a| a == "-p" || a == "--package") {
        return args.to_vec();
    }
    let mut out = Vec::with_capacity(args.len() + pkgs.len() * 2);
    let mut inserted = false;
    for arg in args {
        if !inserted && (arg == "--all-targets" || arg == "--") {
            for pkg in pkgs {
                out.push("-p".into());
                out.push(pkg.clone());
            }
            inserted = true;
        }
        out.push(arg.clone());
    }
    if !inserted {
        for pkg in pkgs {
            out.push("-p".into());
            out.push(pkg.clone());
        }
    }
    out
}

fn python_test_args(paths: &[String]) -> Vec<String> {
    paths.to_vec()
}

fn go_test_args(paths: &[String]) -> Vec<String> {
    let mut pkgs: Vec<String> = paths
        .iter()
        .map(|p| {
            let norm = p.replace('\\', "/");
            let trimmed = norm.trim_start_matches("./");
            match trimmed.rsplit_once('/') {
                Some((dir, _)) if !dir.is_empty() => format!("./{dir}"),
                _ => ".".to_string(),
            }
        })
        .collect();
    pkgs.sort();
    pkgs.dedup();
    let mut args = vec!["test".to_string()];
    args.extend(pkgs);
    args
}

/// Compose a plan from an already-fetched affected-tests report.
///
/// Separated from the IO that builds the report so every fail-closed branch is
/// reachable without a real map.
pub fn plan_ci_from_affected(
    repo_root: &Path,
    seeds: &[String],
    affected: &crate::codeintel::CodeintelAffectedTests,
    use_nextest: bool,
) -> CiPlan {
    let mut steps = plan_ci_from_manifest(repo_root, use_nextest);
    let seed_owned = seeds.to_vec();

    if seeds.is_empty() {
        let reason = "no changed files to seed affected tests — running the full suite";
        annotate_full_suite_steps(&mut steps, reason);
        return CiPlan {
            steps,
            test_scope: CiTestScope::full_suite(reason, seed_owned),
        };
    }

    if affected.fail_closed {
        let reason = affected
            .fail_closed_reason
            .clone()
            .or_else(|| affected.reason.clone())
            .unwrap_or_else(|| "affected-tests graph is untrusted".into());
        let loud = format!("affected tests unavailable — full suite: {reason}");
        annotate_full_suite_steps(&mut steps, &loud);
        return CiPlan {
            steps,
            test_scope: CiTestScope::full_suite(loud, seed_owned),
        };
    }

    let test_files: Vec<String> = affected
        .tests
        .items
        .iter()
        .map(|t| t.path.replace('\\', "/"))
        .collect();

    if test_files.is_empty() {
        let reason =
            "affected-tests walk completed but reached no test files — running the full suite";
        annotate_full_suite_steps(&mut steps, reason);
        return CiPlan {
            steps,
            test_scope: CiTestScope::full_suite(reason, seed_owned),
        };
    }

    let mut touched_ecosystems: std::collections::BTreeSet<CiEcosystem> =
        std::collections::BTreeSet::new();
    let mut rust_shared_config = false;
    let mut global_shared_config = false;
    let mut unknown_seeds = Vec::new();
    let mut rust_seed_paths = Vec::new();

    for seed in seeds {
        match classify_seed_path(seed) {
            SeedClassification::GlobalSharedConfig => {
                global_shared_config = true;
                rust_shared_config = true;
                touched_ecosystems.insert(CiEcosystem::Frontend);
                touched_ecosystems.insert(CiEcosystem::Rust);
                touched_ecosystems.insert(CiEcosystem::Go);
                touched_ecosystems.insert(CiEcosystem::Python);
            }
            SeedClassification::Ecosystem {
                ecosystem,
                shared_config,
            } => {
                touched_ecosystems.insert(ecosystem);
                if ecosystem == CiEcosystem::Rust {
                    if shared_config {
                        rust_shared_config = true;
                    } else {
                        rust_seed_paths.push(seed.as_str());
                    }
                }
            }
            SeedClassification::Unknown => {
                unknown_seeds.push(seed.clone());
            }
        }
    }

    if !unknown_seeds.is_empty() {
        let reason = format!(
            "changed file(s) map to an unknown ecosystem: {} — running the full suite",
            unknown_seeds.join(", ")
        );
        annotate_full_suite_steps(&mut steps, &reason);
        return CiPlan {
            steps,
            test_scope: CiTestScope::full_suite(reason, seed_owned),
        };
    }

    let mut by_family: std::collections::BTreeMap<CiEcosystem, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut uncovered = Vec::new();
    for path in &test_files {
        match test_runner_family(path) {
            Some(family) => {
                touched_ecosystems.insert(family);
                by_family.entry(family).or_default().push(path.clone());
            }
            None => uncovered.push(path.clone()),
        }
    }
    if !uncovered.is_empty() {
        let reason = format!(
            "affected test file(s) have no planned runner: {} — running the full suite",
            uncovered.join(", ")
        );
        annotate_full_suite_steps(&mut steps, &reason);
        return CiPlan {
            steps,
            test_scope: CiTestScope::full_suite(reason, seed_owned),
        };
    }

    let rust_scope = match by_family
        .get(&CiEcosystem::Rust)
        .map(|p| rust_scope(repo_root, p, use_nextest))
    {
        Some(Err(why)) => {
            let reason = format!("{why} — running the full suite");
            annotate_full_suite_steps(&mut steps, &reason);
            return CiPlan {
                steps,
                test_scope: CiTestScope::full_suite(reason, seed_owned),
            };
        }
        Some(Ok(scope)) => Some(scope),
        None => None,
    };

    let has_frontend = steps.iter().any(|s| s.name == "Frontend unit tests");
    let has_rust = steps
        .iter()
        .any(|s| base_test_step_name(&s.name) == "Rust tests");
    let has_go = steps
        .iter()
        .any(|s| base_test_step_name(&s.name) == "Go tests");
    let has_python = steps.iter().any(|s| s.name == "Python tests");
    for family in by_family.keys() {
        let covered = match family {
            CiEcosystem::Frontend => has_frontend,
            CiEcosystem::Rust => has_rust,
            CiEcosystem::Go => has_go,
            CiEcosystem::Python => has_python,
        };
        if !covered {
            let reason = match family {
                CiEcosystem::Frontend => {
                    "affected Frontend test file(s) but no matching CI runner is planned — running the full suite"
                }
                CiEcosystem::Rust => {
                    "affected Rust test file(s) but no matching CI runner is planned — running the full suite"
                }
                CiEcosystem::Go => {
                    "affected Go test file(s) but no matching CI runner is planned — running the full suite"
                }
                CiEcosystem::Python => {
                    "affected Python test file(s) but no matching CI runner is planned — running the full suite"
                }
            }
            .to_string();
            annotate_full_suite_steps(&mut steps, &reason);
            return CiPlan {
                steps,
                test_scope: CiTestScope::full_suite(reason, seed_owned),
            };
        }
    }

    // Resolve affected Rust Cargo packages for clippy narrowing when no Rust or
    // global shared config file changed.
    let clippy_packages: Option<Vec<String>> = if touched_ecosystems.contains(&CiEcosystem::Rust)
        && !rust_shared_config
        && !global_shared_config
    {
        let mut pkgs = Vec::new();
        let mut all_resolved = true;
        for path in rust_seed_paths.iter().copied().chain(
            by_family
                .get(&CiEcosystem::Rust)
                .into_iter()
                .flat_map(|v| v.iter().map(String::as_str)),
        ) {
            match cargo_package_name_for_path(repo_root, path) {
                Some(pkg) => pkgs.push(pkg),
                None => {
                    all_resolved = false;
                    break;
                }
            }
        }
        pkgs.sort();
        pkgs.dedup();
        (all_resolved && !pkgs.is_empty()).then_some(pkgs)
    } else {
        None
    };

    let manifest = find_cargo_manifest(repo_root).map(|p| p.to_string_lossy().to_string());
    steps.retain(|s| {
        if is_test_step_name(&s.name) {
            return match base_test_step_name(&s.name) {
                "Frontend unit tests" => by_family.contains_key(&CiEcosystem::Frontend),
                "Rust tests" => by_family.contains_key(&CiEcosystem::Rust),
                "Go tests" => by_family.contains_key(&CiEcosystem::Go),
                "Python tests" => by_family.contains_key(&CiEcosystem::Python),
                _ => true,
            };
        }
        // Unscoped declarative custom steps (`ecosystem: None`) are always retained.
        match s.ecosystem {
            Some(eco) => touched_ecosystems.contains(&eco),
            None => true,
        }
    });

    for step in steps.iter_mut() {
        if step.name.starts_with("Rust lint (clippy)") {
            if let Some(pkgs) = clippy_packages.as_deref() {
                step.args = narrow_clippy_args(&step.args, pkgs);
            }
            continue;
        }
        match base_test_step_name(&step.name) {
            "Frontend unit tests" => {
                if let Some(paths) = by_family.get(&CiEcosystem::Frontend) {
                    step.name = format!("Frontend unit tests ({} affected)", paths.len());
                    step.args = frontend_test_args(paths);
                }
            }
            "Rust tests" => {
                if let (Some(paths), Some(scope), Some(manifest)) = (
                    by_family.get(&CiEcosystem::Rust),
                    rust_scope.as_ref(),
                    manifest.as_deref(),
                ) {
                    step.name = if matches!(scope, RustScope::NextestFilterset(_)) {
                        format!("Rust tests (nextest — {} affected)", paths.len())
                    } else {
                        format!("Rust tests ({} affected)", paths.len())
                    };
                    step.args = rust_test_args(manifest, scope);
                }
            }
            "Go tests" => {
                if let Some(paths) = by_family.get(&CiEcosystem::Go) {
                    // Sub-module Go steps (`-C <subdir>`) fall back cleanly to their scoped module unless root go.mod is present.
                    if !step.args.iter().any(|a| a == "-C") {
                        step.name = format!("Go tests ({} affected)", paths.len());
                        step.args = go_test_args(paths);
                    }
                }
            }
            "Python tests" => {
                if let Some(paths) = by_family.get(&CiEcosystem::Python) {
                    step.name = format!("Python tests ({} affected)", paths.len());
                    step.args = python_test_args(paths);
                }
            }
            _ => {}
        }
    }

    CiPlan {
        steps,
        test_scope: CiTestScope::affected(test_files, seed_owned),
    }
}

/// Seed from changed paths, query affected tests, and plan — or fall back to
/// the full suite with a loud reason when the graph is partial.
pub fn plan_ci_with_affected(repo_root: &Path, seeds: &[String], use_nextest: bool) -> CiPlan {
    if seeds.is_empty() {
        return plan_ci_from_affected(
            repo_root,
            seeds,
            &crate::codeintel::CodeintelAffectedTests {
                available: false,
                reason: Some("no seeds provided".into()),
                targets: Vec::new(),
                tests: crate::codeintel::CodeintelResponse::unavailable("no targets"),
                blast_radius: crate::codeintel::CodeintelBlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: Vec::new(),
                    layers: crate::codeintel::CodeintelResponse::unavailable("no targets"),
                    total_impacted: 0,
                },
                fail_closed: true,
                fail_closed_reason: Some("no seeds provided".into()),
            },
            use_nextest,
        );
    }
    let repo_str = repo_root.to_string_lossy();
    let affected = crate::codeintel::affected_tests(
        &repo_str,
        seeds,
        None,
        crate::codeintel::WalkBounds::default(),
    );
    plan_ci_from_affected(repo_root, seeds, &affected, use_nextest)
}

/// Quieter, non-interactive npm output without disabling lifecycle scripts
/// (unlike the audit path, these runs may legitimately use them).
const NPM_CI_ENV: &[(&str, &str)] = &[
    ("npm_config_fund", "false"),
    ("npm_config_update_notifier", "false"),
    ("npm_config_progress", "false"),
    ("CI", "1"),
];

fn output_tail(stdout: &[u8], stderr: &[u8]) -> String {
    let mut combined = stdout.to_vec();
    combined.extend_from_slice(stderr);
    crate::engine::process::byte_tail(&combined, OUTPUT_TAIL_BYTES)
        .lines()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs the planned pipeline against `repo_path`. Every condition that stops
/// a step from running is recorded on that step — never folded into another
/// step's result and never reported as a pass.
/// What one step's command outcome means.
///
/// Split out of [`run_ci_local`], whose loop does the IO: every branch below
/// is a decision about what that IO meant, and none of them were reachable by
/// a test while they lived inside a function that shells out to npm and cargo.
///
/// Three outcomes, and the third is the one that matters. A step that could
/// not be spawned or that timed out never reached an exit code, so nothing is
/// known about the project under test. It is still reported failed — a run
/// that could not complete is not a pass, and the header must not go green —
/// but its detail says so in words, because "could not run" and "ran and
/// failed" are different facts that happen to share a colour.
fn step_result(
    step: &CiStep,
    outcome: Result<CapturedOutput, CommandError>,
    duration_ms: u64,
) -> CiStepResult {
    let (status, detail) = match outcome {
        Ok(output) if output.success => match unexecuted_tests(step, &output) {
            // Exit 0 with nothing executed is a check that did not happen, not
            // one that passed: it takes the same "could not run" path a spawn
            // failure does.
            Some(why) => ("failed", format!("{COULD_NOT_RUN}{why}")),
            None => ("passed", String::new()),
        },
        Ok(output) => {
            // The detail is the capped output tail: enough to name the
            // failure without a terminal, never the whole log. When the
            // tool printed nothing, the exit status is the only fact.
            let tail = output_tail(&output.stdout, &output.stderr);
            let stderr = output.stderr_text();
            let summary = if stderr.is_empty() {
                format!("{} exited {}", step.program, output.status_code)
            } else {
                stderr.lines().next_back().unwrap_or(&stderr).to_string()
            };
            let detail = if tail.trim().is_empty() {
                summary
            } else {
                format!("{summary}\n\n--- output (tail) ---\n{tail}")
            };
            ("failed", detail)
        }
        Err(e) => ("failed", format!("{COULD_NOT_RUN}{e}", e = e.message())),
    };
    CiStepResult {
        name: step.name.to_string(),
        command: step.rendered_command(),
        status: status.into(),
        detail,
        duration_ms,
    }
}

/// Sum of the `passed` and `failed` counts a runner summary line reports, e.g.
/// `1 failed, 4 passed, 5 total` or `4 passed (5)`. Skipped, ignored and
/// filtered-out tests are deliberately not counted: they did not execute.
fn outcome_count(line: &str) -> u64 {
    let words: Vec<&str> = line
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words
        .windows(2)
        .filter(|w| matches!(w[1], "passed" | "failed"))
        .filter_map(|w| w[0].parse::<u64>().ok())
        .sum()
}

/// Removes ECMA-48 control sequences: CSI (`ESC [` .. final byte 0x40-0x7E),
/// string sequences OSC/DCS/SOS/PM/APC (`ESC ]`, `P`, `X`, `^`, `_` .. BEL or
/// `ESC \`), an escape with intermediate bytes (`ESC ( B`), any other two-byte
/// escape (`ESC 7`), and a lone trailing ESC. Ending an escape at the first
/// letter instead would stop inside a hyperlink URL and eat the text after it.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            None => {}
            Some('[') => {
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(next) = chars.next() {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        // ST is `ESC \`; any other escape also ends the string.
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            Some(c) if ('\u{20}'..='\u{2f}').contains(&c) => {
                while chars
                    .next_if(|n| ('\u{20}'..='\u{2f}').contains(n))
                    .is_some()
                {}
                chars.next();
            }
            Some(_) => {}
        }
    }
    out
}

/// `N word [tail]` as one summary item: the count, and what follows the word
/// (empty or starting at a non-word token). `None` for any other shape, so a
/// log line that merely contains "5 passed" is never a summary.
fn counted<'a>(line: &'a str, word: &str) -> Option<(u64, &'a str)> {
    let (n, rest) = line.trim().split_once(char::is_whitespace)?;
    let n = n.parse().ok()?;
    let tail = rest.trim_start().strip_prefix(word)?;
    if tail.is_empty() || tail.starts_with(char::is_whitespace) {
        Some((n, tail.trim()))
    } else {
        None
    }
}

/// pytest's final summary: `=== 5 passed, 1 skipped in 0.12s ===` or the `-q`
/// form `5 passed in 0.12s`, always the last non-empty line, every item a
/// `N word`. Executed is passed + failed + xfailed + xpassed + errors; skipped
/// and deselected tests did not run, so an all-skipped run is 0.
fn pytest_executed(text: &str) -> Option<u64> {
    let last = text.lines().rfind(|l| !l.trim().is_empty())?;
    let core = last.trim().trim_matches('=').trim();
    let (items, time) = core.rsplit_once(" in ")?;
    if !time.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    if items == "no tests ran" {
        return Some(0);
    }
    let mut executed = 0;
    for item in items.split(',') {
        let (n, word) = item.trim().split_once(' ')?;
        let n: u64 = n.parse().ok()?;
        match word.trim() {
            "passed" | "failed" | "xfailed" | "xpassed" | "error" | "errors" => executed += n,
            "skipped" | "deselected" | "warning" | "warnings" | "rerun" | "reruns" => {}
            _ => return None,
        }
    }
    Some(executed)
}

/// The last line of `text` for which `shape` yields a count.
fn last_count(text: &str, shape: impl Fn(&str) -> Option<u64>) -> Option<u64> {
    text.lines().rev().find_map(shape)
}

/// Summary of whatever `npm test` runs. Each runner is matched by its own
/// final-summary line shape, never by "a line containing N passed".
fn frontend_executed(text: &str) -> Option<u64> {
    // vitest `Tests  4 passed | 1 skipped (5)`, jest `Tests:  4 passed, 5 total`.
    let tests_line = |l: &str| {
        let l = l.trim_start();
        let rest = l.strip_prefix("Tests")?;
        let rest = rest.strip_prefix(':').unwrap_or(rest);
        (rest.starts_with(char::is_whitespace)
            && rest.trim_start().starts_with(|c: char| c.is_ascii_digit()))
        .then(|| outcome_count(rest))
    };
    // node --test `ℹ pass 5` / TAP `# pass 5`, with `fail` beside it.
    let node_item = |l: &str, key: &str| {
        let l = l.trim();
        let l = l.strip_prefix('ℹ').or_else(|| l.strip_prefix('#'))?;
        match l.split_whitespace().collect::<Vec<_>>()[..] {
            [k, n] if k == key => n.parse::<u64>().ok(),
            _ => None,
        }
    };
    // mocha `5 passing (10ms)` / `1 failing`; bun `5 pass` / `0 fail`.
    let word_item = |l: &str, word: &str, tail_ok: fn(&str) -> bool| {
        counted(l, word).filter(|(_, t)| tail_ok(t)).map(|(n, _)| n)
    };
    let bare = |t: &str| t.is_empty();
    let mocha_pass = |t: &str| t.is_empty() || (t.starts_with('(') && t.ends_with(')'));
    // playwright `5 passed (3.2s)`; the unit keeps it apart from vitest's `(5)`.
    let timed = |t: &str| t.starts_with('(') && (t.ends_with("s)") || t.ends_with("m)"));

    if let Some(n) = last_count(text, tests_line) {
        return Some(n);
    }
    if let Some(pass) = last_count(text, |l| node_item(l, "pass")) {
        return Some(pass + last_count(text, |l| node_item(l, "fail")).unwrap_or(0));
    }
    if let Some(pass) = last_count(text, |l| word_item(l, "pass", bare)) {
        return Some(pass + last_count(text, |l| word_item(l, "fail", bare)).unwrap_or(0));
    }
    if let Some(pass) = last_count(text, |l| word_item(l, "passing", mocha_pass)) {
        return Some(pass + last_count(text, |l| word_item(l, "failing", bare)).unwrap_or(0));
    }
    let play_pass = last_count(text, |l| word_item(l, "passed", timed))?;
    Some(play_pass + last_count(text, |l| word_item(l, "failed", bare)).unwrap_or(0))
}

/// Parses `cargo nextest` summary line (`Summary [  0.5s] 5 tests run: ...`).
fn nextest_executed(text: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut found = false;
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Summary [") else {
            continue;
        };
        let Some((_, after_bracket)) = rest.split_once(']') else {
            continue;
        };
        let after = after_bracket.trim();
        let Some((count_str, _)) = after
            .split_once(" tests run:")
            .or_else(|| after.split_once(" test run:"))
        else {
            continue;
        };
        if let Ok(n) = count_str.trim().parse::<u64>() {
            total += n;
            found = true;
        }
    }
    found.then_some(total)
}

/// Parses `go test` summary lines (`ok  \tpkg\t0.1s`, `PASS`, `FAIL\t...`,
/// distinguishing `[no test files]` and `[no tests to run]`).
fn go_executed(text: &str) -> Option<u64> {
    let mut ran_pkgs = 0u64;
    let mut saw_go_marker = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "PASS" {
            saw_go_marker = true;
            ran_pkgs += 1;
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("ok")
            .filter(|r| r.starts_with(char::is_whitespace))
        {
            saw_go_marker = true;
            if !rest.contains("[no tests to run]") && !rest.contains("[no test files]") {
                ran_pkgs += 1;
            }
            continue;
        }
        if trimmed.starts_with("FAIL\t") || trimmed.starts_with("FAIL ") {
            saw_go_marker = true;
            ran_pkgs += 1;
            continue;
        }
        if trimmed.starts_with("?\t") || trimmed.starts_with("?   ") {
            saw_go_marker = true;
        }
    }
    saw_go_marker.then_some(ran_pkgs)
}

/// Tests the runner reports it executed, or `None` when the output carries no
/// summary this module can read. `output` is stdout and stderr together: jest
/// prints its summary to stderr.
fn executed_test_count(step_name: &str, output: &str) -> Option<u64> {
    let text = strip_ansi(output);
    if step_name.contains("nextest") {
        return nextest_executed(&text);
    }
    match base_test_step_name(step_name) {
        // One `test result:` line per test binary and per doctest run.
        "Rust tests" => {
            let lines: Vec<u64> = text
                .lines()
                .filter(|l| l.trim_start().starts_with("test result:"))
                .map(outcome_count)
                .collect();
            (!lines.is_empty()).then(|| lines.iter().sum())
        }
        "Frontend unit tests" => frontend_executed(&text),
        "Go tests" => go_executed(&text),
        "Python tests" => pytest_executed(&text),
        _ => None,
    }
}

/// Why a successful exit does not count as a pass: the runner executed no
/// tests, or printed no summary this module can read. `None` when tests ran,
/// and for a non-test step.
///
/// Every test family is held to this, not only cargo. An unreadable summary is
/// a check whose outcome is unknown, and that must never read as a pass; a
/// runner whose summary is not parsed yet gets a parser in
/// [`executed_test_count`], never an exemption.
fn unexecuted_tests(step: &CiStep, output: &CapturedOutput) -> Option<String> {
    if !is_test_step_name(&step.name) {
        return None;
    }
    let family = base_test_step_name(&step.name);
    let combined = format!("{}\n{}", output.stdout_text(), output.stderr_text());
    match executed_test_count(&step.name, &combined) {
        Some(0) => Some(format!("{family} exited 0 but executed 0 tests")),
        None => Some(format!(
            "{family} exited 0 but printed no test summary this build can read"
        )),
        Some(_) => None,
    }
}

/// Prefix marking a step that never reached an exit code, so the distinction
/// survives in one place rather than being spelled out at each site that
/// needs to recognise it.
const COULD_NOT_RUN: &str = "could not run: ";

/// The row recorded for every step after one has already failed.
fn skipped_result(step: &CiStep) -> CiStepResult {
    CiStepResult {
        name: step.name.to_string(),
        command: step.rendered_command(),
        status: "skipped".into(),
        detail: "skipped after an earlier step failed".into(),
        duration_ms: 0,
    }
}

pub fn run_ci_local(repo_path: &str) -> Result<CiLocalReport, CommandError> {
    run_ci_local_for(repo_path, None)
}

/// [`run_ci_local`] for a checkout that may be an agent attempt's worktree.
/// `attempt_task` is that attempt's task, which the verification note then
/// carries so the result is attributable to it.
pub fn run_ci_local_for(
    repo_path: &str,
    attempt_task: Option<&str>,
) -> Result<CiLocalReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let ci_cfg = load_declarative_ci_config(&repo)?;
    let use_nextest =
        ci_cfg.as_ref().and_then(|c| c.nextest).unwrap_or(true) && nextest_installed();
    let started = Instant::now();
    let seeds = match crate::engine::git_reader::GitReader::get_status(repo_path) {
        Ok(statuses) => seed_paths_from_statuses(&statuses),
        Err(e) => {
            // Not knowing the changed-file set is the same class of failure as
            // an unmatched seed: never narrow tests on a guess.
            let mut steps = plan_ci_from_manifest(&repo, use_nextest);
            if steps.is_empty() {
                return Err(
                    "No supported CI manifests found (expected package.json, Cargo.toml, go.mod, pytest config, or .waylode/ci.toml)"
                        .into(),
                );
            }
            let reason = format!(
                "could not read git status to seed affected tests: {e}",
                e = e.message()
            );
            annotate_full_suite_steps(&mut steps, &reason);
            let plan = CiPlan {
                steps,
                test_scope: CiTestScope::full_suite(reason, Vec::new()),
            };
            return Ok(finish_run(&repo, plan, started, attempt_task));
        }
    };
    let plan = plan_ci_with_affected(&repo, &seeds, use_nextest);
    if plan.steps.is_empty() {
        return Err(
            "No supported CI manifests found (expected package.json, Cargo.toml, go.mod, pytest config, or .waylode/ci.toml)"
                .into(),
        );
    }
    Ok(finish_run(&repo, plan, started, attempt_task))
}

fn finish_run(
    repo: &Path,
    plan: CiPlan,
    started: Instant,
    attempt_task: Option<&str>,
) -> CiLocalReport {
    // The tree the steps are about to test, read before they run: the note
    // below attests to this commit, not to whatever HEAD is minutes later.
    let tested = TestedTree::capture(repo);
    let test_scope = plan.test_scope.clone();
    let results = run_plan(plan.steps, |step| {
        let step_started = Instant::now();
        let arg_refs: Vec<&str> = step.args.iter().map(String::as_str).collect();

        // Every step is judged before it runs.
        //
        // This runner used to bypass the gate entirely: `npm test`, `cargo
        // clippy` and everything else it spawned ran unjudged and unrecorded.
        // In a product whose claim is to be the trust boundary between agents
        // and the repository, a privileged unlogged execution path is the one
        // thing that cannot exist — and this was one, by design, because the
        // command gate fails closed on non-git commands.
        //
        // The answer is to declare the step rather than to skip the check. The
        // step's own command line is the allowlist, so the harness can answer
        // with a clean allow instead of demoting `command.not_allowed`; the
        // hard rungs still run, so a step that force-pushed or wrote a
        // credential path is still refused. Either way the step reaches the
        // ledger with its verdict.
        let mut argv = Vec::with_capacity(arg_refs.len() + 1);
        argv.push(step.program.as_str());
        argv.extend(arg_refs.iter().copied());
        let allowed = vec![step.rendered_command()];
        let repo_str = repo.to_string_lossy();
        if let Err(refusal) = crate::harness::guard_command_allowing(&repo_str, &argv, &allowed) {
            let duration_ms = u64::try_from(step_started.elapsed().as_millis()).unwrap_or(u64::MAX);
            // A refusal is not a step that failed: it is a step that never ran.
            // `COULD_NOT_RUN` is the same marker a spawn failure carries, so a
            // reader is never told a check passed when it did not happen.
            return (Err(refusal.into()), duration_ms);
        }

        let outcome = capture_command(
            &step.program,
            &arg_refs,
            Some(repo),
            STEP_TIMEOUT,
            NPM_CI_ENV,
        );
        let duration_ms = u64::try_from(step_started.elapsed().as_millis()).unwrap_or(u64::MAX);
        (outcome, duration_ms)
    });

    let mut report = summarize(
        results,
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        test_scope,
    );
    let (recorded_commit, not_recorded_reason) =
        record_verification_for(repo, &report, &tested, attempt_task);
    report.recorded_commit = recorded_commit;
    report.not_recorded_reason = not_recorded_reason;
    report
}

/// Walk the plan, stopping at the first step that does not pass.
///
/// The runner is injected so the sequencing can be tested without spawning
/// anything: what a user sees after a failure — every later step marked
/// "skipped" rather than silently missing, or worse, still attempted — is
/// behaviour, and it had no test while it lived inside the loop that shells
/// out to npm and cargo.
fn run_plan(
    plan: Vec<CiStep>,
    mut run: impl FnMut(&CiStep) -> (Result<CapturedOutput, CommandError>, u64),
) -> Vec<CiStepResult> {
    let mut results: Vec<CiStepResult> = Vec::with_capacity(plan.len());
    let mut failed_early = false;
    for step in plan {
        if failed_early {
            results.push(skipped_result(&step));
            continue;
        }
        let (outcome, duration_ms) = run(&step);
        let result = step_result(&step, outcome, duration_ms);
        failed_early = result.status != "passed";
        results.push(result);
    }
    results
}

/// Tally the run.
///
/// The frontend colours its header red on `failed > 0` alone, so miscounting
/// a skipped step as failed — or a failed one as skipped — is the difference
/// between a run that reads as broken and one that reads as fine.
fn summarize(
    results: Vec<CiStepResult>,
    total_duration_ms: u64,
    test_scope: CiTestScope,
) -> CiLocalReport {
    CiLocalReport {
        passed: results.iter().filter(|r| r.status == "passed").count(),
        failed: results.iter().filter(|r| r.status == "failed").count(),
        skipped: results.iter().filter(|r| r.status == "skipped").count(),
        steps: results,
        total_duration_ms,
        recorded_commit: String::new(),
        not_recorded_reason: String::new(),
        signal_error: String::new(),
        test_scope,
    }
}

/// What a recorded run tells the task of the attempt it ran for: the signal
/// kind and conclusion, and the commit it attests. `None` when the run was not
/// recorded: a result about a tree that was dirty, or that moved while the
/// steps ran, is not a result about any commit, and `not_recorded_reason`
/// already says so.
pub(crate) fn attempt_signal(report: &CiLocalReport) -> Option<(&'static str, &'static str)> {
    if report.recorded_commit.is_empty() {
        return None;
    }
    match run_verdict(report) {
        "passed" => Some(("ci_passed", "success")),
        // A narrowed pass is neither CI passing nor failing, and the signal
        // vocabulary has no neutral kind, so the task is told nothing rather
        // than being told the whole suite passed.
        "passed-affected" => None,
        _ => Some(("ci_failed", "failure")),
    }
}

/// The verdict a completed run records.
///
/// Derived from the steps themselves, not from the counts. A future change to
/// `run_plan` that introduced a fourth status would silently make a count-based
/// verdict wrong in the direction that matters — everything not-failed reading
/// as a pass — so a pass here means every single step passed, and nothing
/// else does.
///
/// A pass whose tests were narrowed to the affected files is
/// `"passed-affected"`, never `"passed"`: every step passed but the rest of the
/// suite never ran, so a note about part of the suite must not read as one about
/// all of it. `badge.ts` classifies it apart from both `PASS_VERDICTS` and
/// `FAIL_VERDICTS`. The literal stays inside this function because
/// `provenance-verdict-contract` resolves the writer's verdicts from the string
/// literals in its body, so no other literal may appear there.
pub(crate) fn run_verdict(report: &CiLocalReport) -> &'static str {
    // No steps is not a pass: nothing ran, so nothing passed.
    if report.steps.is_empty() || !report.steps.iter().all(|s| s.status == "passed") {
        "failed"
    } else if report.test_scope.is_narrowed() {
        "passed-affected"
    } else {
        "passed"
    }
}

/// Whether the working tree has changes git can see.
///
/// `Err` when the question could not be answered, which is deliberately not
/// the same as `Ok(false)`: a note must never be written on the strength of a
/// cleanliness check that did not run.
fn working_tree_is_dirty(repo: &Path) -> Result<bool, CommandError> {
    // Through the engine, not a bare `Command`: these two calls used to spawn
    // git directly and so inherited none of the shared guarantees -- no
    // timeout, no output cap, none of the GIT_CONFIG/askpass stripping every
    // other call gets, and no place in the spawn gate that bounds how many
    // children exist at once.
    let out = git_text(repo, &["status", "--porcelain", "--untracked-files=no"])
        .map_err(|e| e.wrap(|e| format!("could not run git status: {e}")))?;
    Ok(!out.trim().is_empty())
}

/// The commit and cleanliness of the checkout a run is about to test.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TestedTree {
    head: String,
    dirty: bool,
}

impl TestedTree {
    /// `Err` when either question could not be answered, which is never the
    /// same as an answer: a note must not be written on a check that did not run.
    fn capture(repo: &Path) -> Result<Self, CommandError> {
        let dirty = working_tree_is_dirty(repo)?;
        let head = git_text(repo, &["rev-parse", "HEAD"])
            .map_err(|e| e.wrap(|e| format!("could not resolve HEAD: {e}")))?
            .trim()
            .to_string();
        Ok(Self { head, dirty })
    }
}

/// Records a completed run as a verification note on the commit it tested.
///
/// `tested` is the checkout as it was *before* the run. Returns the commit the
/// note landed on, or the reason no note was written. Exactly one of the two
/// is non-empty.
///
/// # Why a dirty tree is refused
///
/// A note attaches to a commit and says that commit's tree passed. A run
/// against a dirty checkout exercised HEAD *plus* whatever is uncommitted, so
/// the note would be a claim about a tree nothing ever tested — and it would
/// survive into every clone of the repository, long after the uncommitted
/// changes that produced it were gone. Untracked files are excluded from the
/// check: they are not part of any tree, so they cannot make HEAD's tree a lie.
///
/// # Why the state is read before the run
///
/// The run takes minutes. HEAD read afterwards names whatever was checked out
/// by then, and a note on that commit claims a pass nothing observed. So the
/// commit and cleanliness are captured up front and re-read after: if either
/// moved while the steps ran, the run tested something that is no longer the
/// checkout, and no note is written.
///
/// `task_id` is the agent attempt's task when the checkout is an attempt's
/// worktree, so the note names it; a plain checkout has none.
fn record_verification_for(
    repo: &Path,
    report: &CiLocalReport,
    tested: &Result<TestedTree, CommandError>,
    task_id: Option<&str>,
) -> (String, String) {
    let repo_str = repo.to_string_lossy().to_string();

    let tested = match tested {
        Err(e) => return (String::new(), e.message().to_string()),
        Ok(tested) if tested.dirty => {
            return (
                String::new(),
                "not recorded: the working tree has uncommitted changes, so this run \
                 did not test HEAD's tree"
                    .to_string(),
            )
        }
        Ok(tested) => tested,
    };
    match TestedTree::capture(repo) {
        Err(e) => return (String::new(), e.into_message()),
        Ok(now) if now != *tested => {
            return (
                String::new(),
                "not recorded: the checkout changed while the run was in progress, so the \
                 run did not test what is checked out now"
                    .to_string(),
            )
        }
        Ok(_) => {}
    }
    let head = tested.head.clone();

    let note = crate::engine::provenance::VerificationNote {
        verdict: run_verdict(report).to_string(),
        verified_at: i64::try_from(crate::ledger::ids::now_millis() / 1000).unwrap_or(i64::MAX),
        checked_by: "ci.local".to_string(),
        task_id: task_id.map(str::to_owned),
        // The step *names* and their statuses, never their output: a failure
        // detail is a captured log tail, and git notes are pushed to remotes.
        details: Some(
            report
                .steps
                .iter()
                .map(|s| format!("{}={}", s.name, s.status))
                .collect::<Vec<_>>()
                .join(", "),
        ),
        tree_oid: None,
    };

    match crate::engine::provenance::write_verification_note(&repo_str, &head, &note) {
        Ok(()) => (head, String::new()),
        Err(e) => (
            String::new(),
            format!("could not write the note: {e}", e = e.message()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use crate::procguard::LockedSpawn;
    /// A step that passed, failed, or never ran at all — the three outcomes
    /// [`step_result`] has to tell apart. None of these were reachable by a
    /// test until the decision was split out of the loop that shells out to
    /// npm and cargo, so `run_ci_local` was 0% covered and every branch here
    /// was taken on trust.
    fn step() -> CiStep {
        CiStep {
            name: "Frontend unit tests".into(),
            program: "npm".into(),
            args: vec!["test".into()],
            ecosystem: Some(CiEcosystem::Frontend),
        }
    }

    /// Real output, captured from `npm test -- src/lib/provenance/badge.test.ts`
    /// on this repository under `CI=1` (vitest 5.1.0, ANSI colour stripped).
    const VITEST_PASS: &str = include_str!("ci_local_fixtures/vitest_run_pass.txt");
    /// Real stdout of `cargo test --lib ci_local -- --test-threads=1` here.
    const CARGO_PASS: &str = include_str!("ci_local_fixtures/cargo_test_pass.txt");
    /// A cargo run whose filter matched nothing (the shape cargo prints for it).
    const CARGO_NONE: &str = include_str!("ci_local_fixtures/cargo_test_none.txt");
    /// vitest with no test files. NOT captured: the format is vitest's own.
    const VITEST_NONE: &str = include_str!("ci_local_fixtures/vitest_none.txt");
    /// pytest is not installed on this machine, so these two are written in
    /// pytest's documented summary format, NOT captured from a run.
    const PYTEST_PASS: &str = include_str!("ci_local_fixtures/pytest_pass.txt");
    const PYTEST_NONE: &str = include_str!("ci_local_fixtures/pytest_none.txt");

    fn captured(success: bool, code: i32, stdout: &str, stderr: &str) -> CapturedOutput {
        CapturedOutput {
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            success,
            status_code: code,
        }
    }

    #[test]
    fn a_successful_step_carries_no_detail() {
        let r = step_result(&step(), Ok(captured(true, 0, VITEST_PASS, "")), 120);
        assert_eq!(r.status, "passed");
        assert_eq!(r.detail, "");
        assert_eq!(r.duration_ms, 120);
        assert_eq!(r.command, step().rendered_command());
    }

    #[test]
    fn a_failed_step_reports_the_last_stderr_line_and_the_output_tail() {
        let r = step_result(
            &step(),
            Ok(captured(
                false,
                1,
                "test output here",
                "warning: noise\nError: 3 tests failed",
            )),
            50,
        );
        assert_eq!(r.status, "failed");
        // The last stderr line is the summary, not the first: tools print the
        // verdict last.
        assert!(
            r.detail.starts_with("Error: 3 tests failed"),
            "{}",
            r.detail
        );
        assert!(r.detail.contains("--- output (tail) ---"), "{}", r.detail);
        assert!(r.detail.contains("test output here"), "{}", r.detail);
    }

    #[test]
    fn a_silent_failure_falls_back_to_the_exit_status() {
        // Nothing on either stream: the status code is the only fact there is,
        // and an empty detail would leave the row unexplained.
        let r = step_result(&step(), Ok(captured(false, 137, "", "")), 10);
        assert_eq!(r.status, "failed");
        assert_eq!(r.detail, "npm exited 137");
    }

    /// The distinction the surrounding comment promises: a step that could not
    /// be spawned, or that timed out, never reached an exit code. Nothing is
    /// known about the project under test. It still counts as failed, because
    /// a run that could not complete is not a pass and the header must not go
    /// green — but it must not be indistinguishable from a real failure.
    #[test]
    fn a_step_that_never_ran_says_so_rather_than_blaming_the_project() {
        let r = step_result(&step(), Err("timed out after 600s".into()), 600_000);
        assert_eq!(r.status, "failed", "fail closed: this is not a pass");
        assert!(r.detail.starts_with(COULD_NOT_RUN), "{}", r.detail);
        assert!(r.detail.contains("timed out after 600s"), "{}", r.detail);

        // And it is distinguishable from a step that ran and failed, which is
        // the whole point: same colour, different fact.
        let ran_and_failed = step_result(&step(), Ok(captured(false, 1, "", "Error: boom")), 5);
        assert!(!ran_and_failed.detail.starts_with(COULD_NOT_RUN));
    }

    #[test]
    fn skipped_steps_name_why_they_were_skipped() {
        let r = skipped_result(&step());
        assert_eq!(r.status, "skipped");
        assert_eq!(r.duration_ms, 0, "a step that never started took no time");
        assert!(r.detail.contains("earlier step failed"), "{}", r.detail);
    }

    /// The complete set of statuses this module can produce.
    ///
    /// `run_ci_local` continues only while a step's status is "passed", so
    /// this is what that decision is made against. Pinning the set means a
    /// fourth status cannot be introduced without this failing and forcing
    /// the question of whether the run should carry on past it — and the
    /// frontend, which colours by these three and sums `failed` to decide
    /// whether the header goes red, cannot be handed a fourth silently.
    fn plan_of(names: &[&'static str]) -> Vec<CiStep> {
        names
            .iter()
            .map(|name| CiStep {
                name: (*name).into(),
                program: "npm".into(),
                args: vec!["test".into()],
                ecosystem: None,
            })
            .collect()
    }

    /// After one step fails, every later step must be recorded as skipped —
    /// not attempted, and not quietly dropped from the report. The injected
    /// runner counts its own calls, so "not attempted" is asserted rather
    /// than assumed from the output.
    #[test]
    fn a_failure_skips_every_later_step_without_running_it() {
        let mut attempted: Vec<String> = Vec::new();
        let results = run_plan(plan_of(&["one", "two", "three"]), |step| {
            attempted.push(step.name.clone());
            let outcome = if step.name == "two" {
                Ok(captured(false, 1, "", "Error: boom"))
            } else {
                Ok(captured(true, 0, "", ""))
            };
            (outcome, 7)
        });

        assert_eq!(
            attempted,
            vec!["one".to_string(), "two".to_string()],
            "the third step must never be spawned"
        );
        let statuses: Vec<&str> = results.iter().map(|r| r.status.as_str()).collect();
        assert_eq!(statuses, vec!["passed", "failed", "skipped"]);
        assert_eq!(results.len(), 3, "a skipped step still gets a row");
        assert_eq!(results[2].duration_ms, 0);
    }

    /// A step that could not be spawned stops the run for the same reason a
    /// failing one does: nothing after it can be trusted to mean anything.
    #[test]
    fn a_step_that_could_not_run_also_stops_the_run() {
        let results = run_plan(plan_of(&["one", "two"]), |step| {
            let outcome = if step.name == "one" {
                Err("no such file or directory".to_string())
            } else {
                Ok(captured(true, 0, "", ""))
            };
            (outcome.map_err(CommandError::from), 3)
        });
        assert!(results[0].detail.starts_with(COULD_NOT_RUN));
        assert_eq!(results[1].status, "skipped");
    }

    #[test]
    fn an_all_passing_plan_runs_every_step() {
        let mut count = 0;
        let results = run_plan(plan_of(&["one", "two", "three"]), |_| {
            count += 1;
            (Ok(captured(true, 0, "", "")), 1)
        });
        assert_eq!(count, 3);
        assert!(results.iter().all(|r| r.status == "passed"));
    }

    /// The header goes red on `failed > 0` alone, so the tallies decide
    /// whether a run reads as broken or fine. A skipped step is not a failure
    /// and must not be counted as one.
    #[test]
    fn the_tally_counts_each_status_in_its_own_column() {
        let results = run_plan(plan_of(&["one", "two", "three", "four"]), |step| {
            let outcome = if step.name == "two" {
                Ok(captured(false, 1, "", "Error: boom"))
            } else {
                Ok(captured(true, 0, "", ""))
            };
            (outcome, 1)
        });
        let report = summarize(results, 4_200, CiTestScope::default());

        assert_eq!(report.passed, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(report.skipped, 2);
        assert_eq!(report.total_duration_ms, 4_200);
        assert_eq!(
            report.passed + report.failed + report.skipped,
            report.steps.len(),
            "every step lands in exactly one column"
        );
    }

    #[test]
    fn the_status_vocabulary_is_exactly_these_three() {
        let produced: Vec<String> = vec![
            step_result(&step(), Ok(captured(true, 0, VITEST_PASS, "")), 1).status,
            step_result(&step(), Ok(captured(false, 1, "", "boom")), 1).status,
            step_result(&step(), Err("spawn failed".into()), 1).status,
            skipped_result(&step()).status,
        ];
        assert_eq!(produced, vec!["passed", "failed", "failed", "skipped"]);

        let distinct: std::collections::BTreeSet<&str> =
            produced.iter().map(String::as_str).collect();
        assert_eq!(
            distinct,
            ["failed", "passed", "skipped"].into_iter().collect(),
            "a new status needs a counter in CiLocalReport and a colour in the panel"
        );
    }

    use super::*;

    #[test]
    fn planner_matches_manifests_to_ecosystem_steps() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        // Nothing present → nothing planned.
        assert!(plan_ci_steps(root).is_empty());

        std::fs::write(root.join("package.json"), "{}").unwrap();
        let steps = plan_ci_steps(root);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].name, "Frontend type-check");
        assert_eq!(steps[2].program, npm_program());

        std::fs::create_dir_all(root.join("src-tauri")).unwrap();
        std::fs::write(root.join("src-tauri").join("Cargo.toml"), "[package]").unwrap();
        let steps = plan_ci_steps(root);
        assert_eq!(steps.len(), 6);
        assert_eq!(steps[3].name, "Rust format check");
        // The manifest path is threaded through every cargo step. Compared in
        // one spelling: the planner builds it with the platform separator, so
        // a `/`-pinned suffix match holds on Unix and fails on Windows.
        fn manifest_arg(args: &[String]) -> Option<String> {
            args.windows(2)
                .find(|w| w[0] == "--manifest-path")
                .map(|w| w[1].replace('\\', "/"))
        }
        let manifest = manifest_arg(&steps[5].args);
        assert!(
            manifest
                .as_deref()
                .is_some_and(|m| m.ends_with("src-tauri/Cargo.toml")),
            "cargo test step must carry --manifest-path, got {:?}",
            steps[5].args
        );

        // A root-level Cargo.toml wins over src-tauri's.
        std::fs::write(root.join("Cargo.toml"), "[package]").unwrap();
        let steps = plan_ci_steps(root);
        let manifest = manifest_arg(&steps[4].args);
        assert!(
            manifest
                .as_deref()
                .is_some_and(|m| m.ends_with("/Cargo.toml") && !m.contains("src-tauri")),
            "the root manifest must win over src-tauri's, got {:?}",
            steps[4].args
        );
    }

    #[test]
    fn rendered_command_quotes_arguments_with_spaces() {
        let step = CiStep {
            name: "x".into(),
            program: "cargo".into(),
            args: vec![
                "fmt".into(),
                "--manifest-path".into(),
                "/repo with space/Cargo.toml".into(),
            ],
            ecosystem: Some(CiEcosystem::Rust),
        };
        assert_eq!(
            step.rendered_command(),
            "cargo fmt --manifest-path \"/repo with space/Cargo.toml\""
        );
    }

    #[test]
    fn output_tail_keeps_the_end_and_stays_char_safe() {
        let long = "a".repeat(10_000);
        let tail = output_tail(long.as_bytes(), b"ERROR: boom");
        assert!(tail.ends_with("ERROR: boom"));
        assert!(tail.len() <= OUTPUT_TAIL_BYTES + 16);

        // A multibyte sequence split at the cap must not leak replacement
        // characters at the head of the tail.
        let prefix = "é".repeat(5000); // 2 bytes each, 10000 bytes total
        let split_tail = output_tail(prefix.as_bytes(), b"");
        assert!(!split_tail.starts_with('\u{FFFD}'));
    }

    #[test]
    fn empty_plan_is_an_error_not_an_empty_pass() {
        let dir = tempfile::TempDir::new().unwrap();
        // A real repository with neither manifest plans zero steps; that must
        // refuse rather than return a vacuous all-green report.
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git available in test environment");
        crate::test_support::trust_repo(dir.path());
        let err = run_ci_local(dir.path().to_str().unwrap()).unwrap_err();
        assert!(
            err.contains("No supported CI manifests"),
            "empty plan should name the reason, got: {err}",
            err = err.message()
        );
    }

    fn ok_affected(paths: &[&str]) -> crate::codeintel::CodeintelAffectedTests {
        let items: Vec<_> = paths
            .iter()
            .map(|path| crate::codeintel::CodeintelAffectedTest {
                path: (*path).into(),
                depth: 1,
                symbols: vec!["probe".into()],
                reached_symbols: 1,
            })
            .collect();
        let shown = u32::try_from(items.len()).unwrap_or(u32::MAX);
        crate::codeintel::CodeintelAffectedTests {
            available: true,
            reason: None,
            targets: vec!["src/lib.rs".into()],
            tests: crate::codeintel::CodeintelResponse::ok(items, shown, shown, false),
            blast_radius: crate::codeintel::CodeintelBlastRadius {
                seeds: vec!["src/lib.rs".into()],
                unmatched_targets: Vec::new(),
                layers: crate::codeintel::CodeintelResponse::ok(Vec::new(), 0, 0, false),
                total_impacted: 1,
            },
            fail_closed: false,
            fail_closed_reason: None,
        }
    }

    fn fail_closed_affected(reason: &str) -> crate::codeintel::CodeintelAffectedTests {
        crate::codeintel::CodeintelAffectedTests {
            available: false,
            reason: Some(reason.into()),
            targets: vec!["src/lib.rs".into()],
            tests: crate::codeintel::CodeintelResponse::unavailable(reason),
            blast_radius: crate::codeintel::CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: vec!["src/lib.rs".into()],
                layers: crate::codeintel::CodeintelResponse::unavailable(reason),
                total_impacted: 0,
            },
            fail_closed: true,
            fail_closed_reason: Some(reason.into()),
        }
    }

    /// Empty seeds must never narrow the suite — that would badge a skip as a
    /// targeted pass.
    #[test]
    fn empty_seeds_fail_closed_to_the_full_suite() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        let plan = plan_ci_from_affected(dir.path(), &[], &fail_closed_affected("no seeds"), false);
        assert_eq!(plan.test_scope.mode, "full_suite");
        assert!(plan.test_scope.fail_closed);
        assert!(
            plan.test_scope.reason.contains("no changed files")
                || plan.test_scope.reason.contains("full suite"),
            "{}",
            plan.test_scope.reason
        );
        let test_step = plan
            .steps
            .iter()
            .find(|s| s.name.contains("Frontend unit tests"))
            .expect("frontend tests planned");
        assert!(
            test_step.name.contains("full suite"),
            "step name must say full suite loudly: {}",
            test_step.name
        );
        assert_eq!(test_step.args, vec!["test".to_string()]);
    }

    /// fail_closed from the graph must keep the full suite and name why — never
    /// a path-filtered command that looks like an affected-tests pass.
    #[test]
    fn fail_closed_graph_keeps_full_suite_and_says_why() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname=\"t\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        let seeds = vec!["src/lib.rs".into()];
        let plan = plan_ci_from_affected(
            dir.path(),
            &seeds,
            &fail_closed_affected("2 seed(s) matched nothing in the map"),
            false,
        );
        assert!(plan.test_scope.fail_closed);
        assert_eq!(plan.test_scope.mode, "full_suite");
        assert!(
            plan.test_scope.reason.contains("matched nothing"),
            "{}",
            plan.test_scope.reason
        );
        let rust = plan
            .steps
            .iter()
            .find(|s| s.name.contains("Rust tests"))
            .expect("rust tests");
        assert!(rust.name.contains("full suite"), "{}", rust.name);
        assert!(
            !rust.args.iter().any(|a| a == "--test"),
            "must not path-filter when fail-closed: {:?}",
            rust.args
        );
    }

    #[test]
    fn affected_frontend_paths_filter_npm_test() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        let seeds = vec!["src/lib/foo.ts".into()];
        let plan = plan_ci_from_affected(
            dir.path(),
            &seeds,
            &ok_affected(&["src/lib/foo.test.ts"]),
            false,
        );
        assert!(!plan.test_scope.fail_closed);
        assert_eq!(plan.test_scope.mode, "affected");
        assert_eq!(
            plan.test_scope.test_files,
            vec!["src/lib/foo.test.ts".to_string()]
        );
        let test_step = plan
            .steps
            .iter()
            .find(|s| s.name.starts_with("Frontend unit tests"))
            .expect("frontend tests");
        assert!(test_step.name.contains("1 affected"), "{}", test_step.name);
        assert_eq!(
            test_step.args,
            vec![
                "test".to_string(),
                "--".to_string(),
                "src/lib/foo.test.ts".to_string()
            ]
        );
        // Non-test steps stay.
        assert!(plan.steps.iter().any(|s| s.name == "Frontend type-check"));
        assert!(plan.steps.iter().any(|s| s.name == "Frontend build"));
    }

    #[test]
    fn affected_rust_integration_tests_use_cargo_test_filter() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname=\"t\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        let seeds = vec!["src/lib.rs".into()];
        let plan =
            plan_ci_from_affected(dir.path(), &seeds, &ok_affected(&["tests/smoke.rs"]), false);
        assert_eq!(plan.test_scope.mode, "affected");
        let rust = plan
            .steps
            .iter()
            .find(|s| s.name.starts_with("Rust tests"))
            .expect("rust tests");
        assert!(rust
            .args
            .windows(2)
            .any(|w| w[0] == "--test" && w[1] == "smoke"));
    }

    #[test]
    fn uncovered_test_family_fails_closed() {
        let dir = tempfile::TempDir::new().unwrap();
        // Only npm — no cargo, no pytest. A .rs affected test cannot run.
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        let plan = plan_ci_from_affected(
            dir.path(),
            &["src/x.rs".into()],
            &ok_affected(&["tests/x.rs"]),
            false,
        );
        assert!(plan.test_scope.fail_closed);
        assert!(
            plan.test_scope.reason.contains("no matching CI runner")
                || plan.test_scope.reason.contains("full suite"),
            "{}",
            plan.test_scope.reason
        );
    }

    #[test]
    fn multiple_rust_unit_test_files_fall_back_to_package_scope_without_nextest() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname=\"t\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        let plan = plan_ci_from_affected(
            dir.path(),
            &["src/a.rs".into()],
            &ok_affected(&["src/a.rs", "src/b.rs"]),
            false,
        );
        assert!(!plan.test_scope.fail_closed, "{}", plan.test_scope.reason);
        assert_eq!(plan.test_scope.mode, "affected");
        let rust = rust_step(&plan).expect("rust tests");
        assert!(
            rust.args.windows(2).any(|w| w[0] == "-p" && w[1] == "t"),
            "expected package-scoped cargo test -p t, got {:?}",
            rust.args
        );
    }

    #[test]
    fn seed_paths_include_rename_sources() {
        let statuses = vec![crate::engine::git_reader::FileStatus {
            path: "src/new.rs".into(),
            old_path: Some("src/old.rs".into()),
            status_code: "R".into(),
            is_staged: true,
            is_conflicted: false,
            additions: 1,
            deletions: 1,
            staged_additions: Some(1),
            staged_deletions: Some(1),
            unstaged_additions: Some(0),
            unstaged_deletions: Some(0),
            warnings: Vec::new(),
        }];
        let seeds = seed_paths_from_statuses(&statuses);
        assert_eq!(
            seeds,
            vec!["src/new.rs".to_string(), "src/old.rs".to_string()]
        );
    }

    fn rust_dir() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname=\"t\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        dir
    }

    fn rust_step(plan: &CiPlan) -> Option<&CiStep> {
        plan.steps.iter().find(|s| s.name.starts_with("Rust tests"))
    }

    /// Without nextest, mixed integration + unit files fall back to package-scoped
    /// `cargo test -p <pkg>` instead of dropping either target.
    #[test]
    fn integration_targets_mixed_with_a_unit_file_fall_back_to_package_scope() {
        let dir = rust_dir();
        let plan = plan_ci_from_affected(
            dir.path(),
            &["src/bar.rs".into()],
            &ok_affected(&["tests/foo.rs", "src/bar.rs"]),
            false,
        );
        assert!(!plan.test_scope.fail_closed, "{}", plan.test_scope.reason);
        assert_eq!(plan.test_scope.mode, "affected");
        let rust = rust_step(&plan).expect("rust tests");
        assert!(
            rust.args.windows(2).any(|w| w[0] == "-p" && w[1] == "t"),
            "expected package-scoped cargo test -p t, got {:?}",
            rust.args
        );
    }

    /// Without nextest, `mod`/`lib`/`main` fall back to package-scoped `cargo test -p <pkg>`
    /// (and never pass `-- mod`/`-- lib`/`-- main`).
    #[test]
    fn a_unit_file_named_mod_lib_or_main_uses_package_scope_without_nextest() {
        for file in ["src/x/mod.rs", "src/lib.rs", "src/main.rs"] {
            let dir = rust_dir();
            let plan =
                plan_ci_from_affected(dir.path(), &[file.into()], &ok_affected(&[file]), false);
            assert!(
                !plan.test_scope.fail_closed,
                "{file}: {}",
                plan.test_scope.reason
            );
            let rust = rust_step(&plan).expect("rust tests");
            assert!(
                !rust.args.contains(&"--".to_string()),
                "{file}: {:?}",
                rust.args
            );
            assert!(
                rust.args.windows(2).any(|w| w[0] == "-p" && w[1] == "t"),
                "{file}: {:?}",
                rust.args
            );
        }
    }

    #[test]
    fn unresolvable_package_for_multi_file_rust_still_fails_closed() {
        let dir = tempfile::TempDir::new().unwrap();
        // Virtual workspace root with no [package] section and no member manifest for src/a.rs.
        std::fs::write(dir.path().join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        let plan = plan_ci_from_affected(
            dir.path(),
            &["src/a.rs".into()],
            &ok_affected(&["src/a.rs", "src/b.rs"]),
            false,
        );
        assert!(plan.test_scope.fail_closed, "{}", plan.test_scope.reason);
        assert_eq!(plan.test_scope.mode, "full_suite");
    }

    #[test]
    fn a_single_named_unit_file_still_narrows_to_its_filter() {
        let dir = rust_dir();
        let plan = plan_ci_from_affected(
            dir.path(),
            &["src/bar.rs".into()],
            &ok_affected(&["src/bar.rs"]),
            false,
        );
        assert_eq!(plan.test_scope.mode, "affected");
        let rust = rust_step(&plan).expect("rust tests");
        assert_eq!(rust.args.last().map(String::as_str), Some("bar"));
    }

    fn rust_step_for_run() -> CiStep {
        CiStep {
            name: "Rust tests".into(),
            program: "cargo".into(),
            args: vec!["test".into()],
            ecosystem: Some(CiEcosystem::Rust),
        }
    }

    #[test]
    fn a_cargo_run_that_executed_zero_tests_is_not_a_pass() {
        let out = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 12 filtered out; finished in 0.00s\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        let r = step_result(&rust_step_for_run(), Ok(captured(true, 0, out, "")), 1);
        assert_eq!(r.status, "failed", "{}", r.detail);
        assert!(r.detail.starts_with(COULD_NOT_RUN), "{}", r.detail);
    }

    #[test]
    fn a_cargo_run_with_tests_in_any_binary_is_a_pass() {
        let out = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.00s\ntest result: ok. 7 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s\n";
        let r = step_result(&rust_step_for_run(), Ok(captured(true, 0, out, "")), 1);
        assert_eq!(r.status, "passed", "{}", r.detail);
    }

    /// Each runner's real (or documented, see the constants) summary parses to
    /// the number of tests it executed, so the zero check is judging real text.
    #[test]
    fn every_runner_summary_fixture_parses_to_its_executed_count() {
        let count = |name: &str, out: &str| executed_test_count(name, out);
        assert_eq!(count("Rust tests", CARGO_PASS), Some(40));
        assert_eq!(count("Rust tests", CARGO_NONE), Some(0));
        assert_eq!(count("Frontend unit tests", VITEST_PASS), Some(22));
        assert_eq!(count("Frontend unit tests", VITEST_NONE), None);
        assert_eq!(count("Python tests", PYTEST_PASS), Some(5));
        assert_eq!(count("Python tests", PYTEST_NONE), Some(0));
    }

    #[test]
    fn a_test_step_with_no_readable_summary_is_not_a_pass() {
        for (name, program, out) in [
            ("Frontend unit tests", "npm", "all good"),
            ("Frontend unit tests", "npm", VITEST_NONE),
            ("Python tests", "pytest", "ok"),
            ("Rust tests", "cargo", "ok"),
        ] {
            let step = CiStep {
                name: name.into(),
                program: program.into(),
                args: Vec::new(),
                ecosystem: None,
            };
            let r = step_result(&step, Ok(captured(true, 0, out, "")), 1);
            assert_eq!(r.status, "failed", "{name}: {}", r.detail);
            assert!(r.detail.starts_with(COULD_NOT_RUN), "{name}: {}", r.detail);
        }
        let build = CiStep {
            name: "Frontend build".into(),
            program: "npm".into(),
            args: Vec::new(),
            ecosystem: Some(CiEcosystem::Frontend),
        };
        assert_eq!(
            step_result(&build, Ok(captured(true, 0, "built", "")), 1).status,
            "passed",
            "only test steps are judged by a test summary"
        );
    }

    #[test]
    fn a_cargo_run_with_no_summary_is_not_a_pass() {
        let r = step_result(&rust_step_for_run(), Ok(captured(true, 0, "ok", "")), 1);
        assert_eq!(r.status, "failed");
        assert!(r.detail.starts_with(COULD_NOT_RUN), "{}", r.detail);
    }

    #[test]
    fn frontend_and_python_zero_test_summaries_are_not_a_pass() {
        let vitest = CiStep {
            name: "Frontend unit tests (2 affected)".into(),
            program: "npm".into(),
            args: vec!["test".into()],
            ecosystem: Some(CiEcosystem::Frontend),
        };
        let r = step_result(
            &vitest,
            Ok(captured(
                true,
                0,
                " Test Files  1 skipped (1)\n      Tests  3 skipped (3)\n",
                "",
            )),
            1,
        );
        assert_eq!(r.status, "failed", "{}", r.detail);
        let ok = step_result(
            &vitest,
            Ok(captured(
                true,
                0,
                "      Tests  4 passed | 1 skipped (5)\n",
                "",
            )),
            1,
        );
        assert_eq!(ok.status, "passed", "{}", ok.detail);

        let py = CiStep {
            name: "Python tests".into(),
            program: "pytest".into(),
            args: Vec::new(),
            ecosystem: Some(CiEcosystem::Python),
        };
        let r = step_result(
            &py,
            Ok(captured(true, 0, "=== no tests ran in 0.01s ===\n", "")),
            1,
        );
        assert_eq!(r.status, "failed", "{}", r.detail);
        let ok = step_result(
            &py,
            Ok(captured(
                true,
                0,
                "=== 5 passed, 1 skipped in 0.1s ===\n",
                "",
            )),
            1,
        );
        assert_eq!(ok.status, "passed", "{}", ok.detail);
    }
}

#[cfg(test)]
mod gate_tests {
    use crate::procguard::LockedSpawn;
    /// Every CI step reaches the ledger with a verdict.
    ///
    /// The bypass this closes was deliberate and documented: the command gate
    /// fails closed on non-git commands, so routing `npm test` through it
    /// refused the run. Declaring the step as its own allowlist is what makes
    /// the check answerable instead of skippable.
    ///
    /// Asserted on the *ledger* rather than on the report, because the report
    /// would look identical either way — a step that ran unjudged and a step
    /// that ran with a clean verdict both read as "passed". The whole point is
    /// that those are no longer the same event.
    #[test]
    fn ci_steps_are_judged_and_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().to_str().expect("utf8");
        // A real git repository: the runner refuses anything else, and a test
        // that skipped that check would not be exercising the runner.
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?} failed: {out:?}");
        };
        git(&["init", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());

        // A manifest, so the planner produces at least one step.
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name":"t","scripts":{"test":"echo ok"}}"#,
        )
        .expect("write manifest");

        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        // The run itself may pass or fail — npm may not even be installed — and
        // that is not what is under test. What matters is that nothing was
        // spawned without a verdict landing first.
        // The run itself may pass or fail — npm may not even be installed —
        // and that is not what is under test.
        let _ = super::run_ci_local(repo);
        let events = crate::ledger::tail(repo, before, 100).expect("tail");

        assert!(
            !events.is_empty(),
            "the CI runner spawned steps without recording any of them"
        );
        for row in &events {
            assert!(
                row.verdict_json.is_some(),
                "a CI step reached the ledger with no verdict: {:?}",
                row.object
            );
            assert!(
                matches!(row.outcome.as_str(), "ok" | "blocked"),
                "unexpected outcome {:?}",
                row.outcome
            );
        }
    }
}

#[cfg(test)]
mod verification_note_tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// A run in a plain checkout, which has no task to name.
    fn record_verification(
        repo: &Path,
        report: &CiLocalReport,
        tested: &Result<TestedTree, CommandError>,
    ) -> (String, String) {
        record_verification_for(repo, report, tested, None)
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        git(&["init", "-b", "main"]);
        crate::test_support::trust_repo(dir.path());
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@e.com"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "c0"]);
        crate::test_support::trust_repo(dir.path());
        dir
    }

    fn report(statuses: &[(&str, &str)]) -> CiLocalReport {
        let steps: Vec<CiStepResult> = statuses
            .iter()
            .map(|(name, status)| CiStepResult {
                name: (*name).to_string(),
                command: format!("npm run {name}"),
                status: (*status).to_string(),
                detail: if *status == "passed" {
                    String::new()
                } else {
                    "assertion failed: expected 1 to be 2\nsecret-looking log tail".to_string()
                },
                duration_ms: 5,
            })
            .collect();
        summarize(steps, 10, CiTestScope::default())
    }

    fn head(dir: &std::path::Path) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output_locked()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn a_clean_pass_is_recorded_on_head() {
        let dir = repo();
        let r = report(&[("Frontend unit tests", "passed"), ("Clippy", "passed")]);

        let (commit, reason) =
            record_verification(dir.path(), &r, &TestedTree::capture(dir.path()));
        assert_eq!(reason, "", "a clean tree has no reason to refuse");
        assert_eq!(commit, head(dir.path()));

        let note = crate::engine::provenance::read_verification_note(
            dir.path().to_str().unwrap(),
            &commit,
        )
        .expect("read")
        .expect("a note was written");
        assert_eq!(note.verdict, "passed");
        assert_eq!(note.checked_by, "ci.local");
        assert_eq!(note.task_id, None, "a plain checkout has no task to name");
    }

    /// In an agent attempt's worktree the note is the attempt's: it names the
    /// task, so the result is attributable to it from the repository alone.
    #[test]
    fn a_run_in_an_attempt_worktree_names_the_attempts_task_in_its_note() {
        let dir = repo();
        let r = report(&[("Clippy", "passed")]);
        let (commit, reason) = record_verification_for(
            dir.path(),
            &r,
            &TestedTree::capture(dir.path()),
            Some("task-7"),
        );
        assert_eq!(reason, "");
        let note = crate::engine::provenance::read_verification_note(
            dir.path().to_str().unwrap(),
            &commit,
        )
        .expect("read")
        .expect("a note was written");
        assert_eq!(note.task_id.as_deref(), Some("task-7"));
    }

    /// A signal describes a commit. A run that was not recorded (dirty tree,
    /// moved checkout) tested no commit, so it is not reported as one; a
    /// recorded one is reported as the verdict it was.
    #[test]
    fn an_attempt_hears_only_of_a_run_that_was_recorded_and_as_the_verdict_it_was() {
        let mut passed = report(&[("Clippy", "passed")]);
        assert_eq!(
            attempt_signal(&passed),
            None,
            "not recorded: no commit to describe"
        );
        passed.recorded_commit = "a".repeat(40);
        assert_eq!(attempt_signal(&passed), Some(("ci_passed", "success")));
        let mut failed = report(&[
            ("Clippy", "passed"),
            ("Tests", "failed"),
            ("Build", "skipped"),
        ]);
        failed.recorded_commit = "a".repeat(40);
        assert_eq!(attempt_signal(&failed), Some(("ci_failed", "failure")));
    }

    /// The claim a note makes is about a *commit's tree*. A run against a
    /// dirty checkout tested HEAD plus uncommitted work, so a note saying HEAD
    /// passed would describe a tree that was never tested — and unlike a
    /// number on a screen, it would be pushed to every clone.
    #[test]
    fn a_dirty_tree_is_refused_rather_than_recorded() {
        let dir = repo();
        std::fs::write(dir.path().join("a.txt"), "changed\n").unwrap();

        let r = report(&[("Frontend unit tests", "passed")]);
        let (commit, reason) =
            record_verification(dir.path(), &r, &TestedTree::capture(dir.path()));

        assert_eq!(commit, "", "nothing may be recorded");
        assert!(
            reason.contains("uncommitted"),
            "the refusal must say why, got {reason:?}"
        );
        assert_eq!(
            crate::engine::provenance::read_verification_note(
                dir.path().to_str().unwrap(),
                &head(dir.path()),
            )
            .expect("read"),
            None,
            "no note may exist for a tree that was never tested"
        );
    }

    /// An untracked scratch file is not part of any tree, so it cannot make
    /// HEAD's tree a lie — and refusing on it would mean a repository with one
    /// stray file could never record a verification again.
    #[test]
    fn an_untracked_file_does_not_block_recording() {
        let dir = repo();
        std::fs::write(dir.path().join("scratch.log"), "noise\n").unwrap();

        let (commit, reason) = record_verification(
            dir.path(),
            &report(&[("Tests", "passed")]),
            &TestedTree::capture(dir.path()),
        );
        assert_eq!(reason, "");
        assert_eq!(commit, head(dir.path()));
    }

    #[test]
    fn a_failed_run_is_recorded_as_failed_not_skipped() {
        let dir = repo();
        let r = report(&[("Tests", "failed"), ("Clippy", "skipped")]);

        let (commit, reason) =
            record_verification(dir.path(), &r, &TestedTree::capture(dir.path()));
        assert_eq!(reason, "");
        let note = crate::engine::provenance::read_verification_note(
            dir.path().to_str().unwrap(),
            &commit,
        )
        .expect("read")
        .expect("recorded");
        assert_eq!(
            note.verdict, "failed",
            "a recorded failure is worth as much as a recorded pass"
        );
    }

    /// Notes are pushed to remotes. A failure detail is a captured log tail,
    /// which is exactly the kind of thing that must not leave the machine
    /// inside a git object.
    #[test]
    fn the_note_carries_step_names_and_statuses_never_their_output() {
        let dir = repo();
        let r = report(&[("Tests", "failed")]);
        let (commit, _) = record_verification(dir.path(), &r, &TestedTree::capture(dir.path()));

        let note = crate::engine::provenance::read_verification_note(
            dir.path().to_str().unwrap(),
            &commit,
        )
        .expect("read")
        .expect("recorded");
        let details = note.details.expect("details");
        assert_eq!(details, "Tests=failed");
        assert!(
            !details.contains("secret-looking log tail"),
            "captured output must never reach a pushable git object"
        );
    }

    /// The verdict reads every step, so a status this function has never heard
    /// of can only ever make the run *not* a pass.
    #[test]
    fn only_an_all_passed_run_is_a_pass() {
        assert_eq!(run_verdict(&report(&[("a", "passed")])), "passed");
        assert_eq!(
            run_verdict(&report(&[("a", "passed"), ("b", "passed")])),
            "passed"
        );
        assert_eq!(
            run_verdict(&report(&[("a", "passed"), ("b", "skipped")])),
            "failed"
        );
        assert_eq!(run_verdict(&report(&[("a", "failed")])), "failed");
        assert_eq!(
            run_verdict(&report(&[("a", "passed"), ("b", "some-future-status")])),
            "failed",
            "a status this build does not recognise is not a pass"
        );
        assert_eq!(
            run_verdict(&summarize(Vec::new(), 0, CiTestScope::default())),
            "failed",
            "a run with no steps checked nothing, so it is not a pass"
        );
    }

    fn narrowed(statuses: &[(&str, &str)]) -> CiLocalReport {
        let mut r = report(statuses);
        r.test_scope =
            CiTestScope::affected(vec!["tests/foo.rs".into()], vec!["src/foo.rs".into()]);
        r
    }

    /// A narrowed run's note must not read as a full-suite pass.
    #[test]
    fn a_narrowed_pass_is_not_a_full_pass() {
        let full = run_verdict(&report(&[("Tests", "passed")]));
        let narrow = run_verdict(&narrowed(&[("Tests", "passed")]));
        assert_eq!(full, "passed");
        assert_eq!(narrow, "passed-affected");
        assert_ne!(narrow, full);
        assert_eq!(
            run_verdict(&narrowed(&[("Tests", "failed")])),
            "failed",
            "narrowing never softens a failure"
        );
        let mut closed = report(&[("Tests", "passed")]);
        closed.test_scope = CiTestScope::full_suite("graph untrusted", Vec::new());
        assert_eq!(
            run_verdict(&closed),
            "passed",
            "a fail-closed run executed the full suite"
        );
    }

    #[test]
    fn a_narrowed_pass_is_recorded_as_such_and_signals_neither_pass_nor_failure() {
        let dir = repo();
        let r = narrowed(&[("Tests", "passed")]);
        let (commit, reason) =
            record_verification(dir.path(), &r, &TestedTree::capture(dir.path()));
        assert_eq!(reason, "");
        let note = crate::engine::provenance::read_verification_note(
            dir.path().to_str().unwrap(),
            &commit,
        )
        .expect("read")
        .expect("a note");
        assert_eq!(note.verdict, "passed-affected");

        let mut recorded = narrowed(&[("Tests", "passed")]);
        recorded.recorded_commit = commit;
        assert_eq!(attempt_signal(&recorded), None);
    }

    /// A cleanliness check that could not run must not be read as "clean".
    #[test]
    fn an_unanswerable_cleanliness_check_refuses_to_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A directory, but not a repository: `git status` fails here.
        let (commit, reason) = record_verification(
            dir.path(),
            &report(&[("Tests", "passed")]),
            &TestedTree::capture(dir.path()),
        );
        assert_eq!(commit, "");
        assert!(!reason.is_empty(), "the failure must explain itself");
        assert!(working_tree_is_dirty(dir.path()).is_err());
    }

    /// The run takes minutes; HEAD read afterwards names whatever is checked
    /// out by then. A note on a commit the steps never saw is a false pass.
    #[test]
    fn a_head_that_moved_during_the_run_is_not_recorded() {
        let dir = repo();
        let before = TestedTree::capture(dir.path());
        let tested = head(dir.path());
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "-A"]);
        crate::test_support::git_in(dir.path(), &["commit", "-q", "-m", "c1"]);
        let moved = head(dir.path());
        assert_ne!(tested, moved, "the fixture must move HEAD");

        let (commit, reason) =
            record_verification(dir.path(), &report(&[("Tests", "passed")]), &before);

        assert_eq!(commit, "", "no note may be written on the moved HEAD");
        assert!(reason.contains("changed while the run"), "got {reason:?}");
        for sha in [&tested, &moved] {
            assert_eq!(
                crate::engine::provenance::read_verification_note(
                    dir.path().to_str().unwrap(),
                    sha
                )
                .expect("read"),
                None
            );
        }
    }

    #[test]
    fn a_tree_dirtied_during_the_run_is_not_recorded() {
        let dir = repo();
        let before = TestedTree::capture(dir.path());
        std::fs::write(dir.path().join("a.txt"), "edited mid-run\n").unwrap();

        let (commit, reason) =
            record_verification(dir.path(), &report(&[("Tests", "passed")]), &before);

        assert_eq!(commit, "");
        assert!(reason.contains("changed while the run"), "got {reason:?}");
    }
}

#[cfg(test)]
#[path = "ci_local_adv_tests.rs"]
mod adv_tests;

#[cfg(test)]
mod polyglot_ci_tests {
    use super::*;

    #[test]
    fn go_manifest_plans_vet_and_test_and_scopes_affected_packages() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("go.mod"),
            "module example.com/app\ngo 1.22\n",
        )
        .unwrap();

        let steps = plan_ci_steps(dir.path());
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].name, "Go vet");
        assert_eq!(steps[0].program, "go");
        assert_eq!(steps[0].args, vec!["vet", "./..."]);
        assert_eq!(steps[1].name, "Go tests");
        assert_eq!(steps[1].program, "go");
        assert_eq!(steps[1].args, vec!["test", "./..."]);

        let affected = crate::codeintel::CodeintelAffectedTests {
            available: true,
            reason: None,
            targets: vec!["internal/auth/token.go".into()],
            tests: crate::codeintel::CodeintelResponse::ok(
                vec![crate::codeintel::CodeintelAffectedTest {
                    path: "internal/auth/token_test.go".into(),
                    depth: 1,
                    symbols: vec!["TestToken".into()],
                    reached_symbols: 1,
                }],
                1,
                1,
                false,
            ),
            blast_radius: crate::codeintel::CodeintelBlastRadius {
                seeds: vec![],
                unmatched_targets: vec![],
                layers: crate::codeintel::CodeintelResponse::ok(Vec::new(), 0, 0, false),
                total_impacted: 0,
            },
            fail_closed: false,
            fail_closed_reason: None,
        };
        let plan = plan_ci_from_affected(
            dir.path(),
            &["internal/auth/token.go".into()],
            &affected,
            false,
        );
        let go_step = plan
            .steps
            .iter()
            .find(|s| base_test_step_name(&s.name) == "Go tests")
            .unwrap();
        assert_eq!(go_step.args, vec!["test", "./internal/auth"]);

        // Go executed parser rejects `[no test files]` and `[no tests to run]`, counts `ok\t` and `PASS`.
        assert_eq!(
            executed_test_count("Go tests", "?   \texample.com/app/empty\t[no test files]\n"),
            Some(0)
        );
        assert_eq!(
            executed_test_count(
                "Go tests",
                "ok  \texample.com/app/empty\t0.002s [no tests to run]\n"
            ),
            Some(0)
        );
        assert_eq!(
            executed_test_count("Go tests", "ok  \texample.com/app/internal/auth\t0.015s\n"),
            Some(1)
        );
    }

    #[test]
    fn workspace_sub_crates_and_sub_modules_discovered_when_root_manifest_absent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("services/api")).unwrap();
        std::fs::create_dir_all(dir.path().join("crates/core")).unwrap();
        std::fs::write(
            dir.path().join("services/api/go.mod"),
            "module example.com/api\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("crates/core/Cargo.toml"),
            "[package]\nname = \"core\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let steps = plan_ci_steps(dir.path());
        assert!(steps
            .iter()
            .any(|s| s.name == "Rust tests (crates/core)" && s.program == "cargo"));
        assert!(steps.iter().any(|s| s.name == "Go tests (services/api)"
            && s.args == vec!["test", "-C", "services/api", "./..."]));
    }

    #[test]
    fn nextest_upgrades_rust_steps_and_parses_summary_only_when_nextest_step() {
        let mut steps = vec![CiStep {
            name: "Rust tests (1 affected)".into(),
            program: "cargo".into(),
            args: vec![
                "test".into(),
                "--manifest-path".into(),
                "/r/Cargo.toml".into(),
                "--".into(),
                "bar".into(),
            ],
            ecosystem: Some(CiEcosystem::Rust),
        }];
        apply_nextest_if_installed(&mut steps, true);
        assert_eq!(steps[0].name, "Rust tests (nextest — 1 affected)");
        assert_eq!(
            steps[0].args,
            vec!["nextest", "run", "--manifest-path", "/r/Cargo.toml", "bar"]
        );
        let summary = "     Summary [   0.5s] 5 tests run: 5 passed, 0 skipped\n";
        assert_eq!(executed_test_count(&steps[0].name, summary), Some(5));
        assert_eq!(executed_test_count("Rust tests", summary), None);
    }

    #[test]
    fn declarative_waylode_ci_toml_parses_custom_steps_and_rejects_malformed_or_untrusted() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git init");
        assert!(init.success());
        std::fs::create_dir_all(dir.path().join(".waylode")).unwrap();
        std::fs::write(
            dir.path().join(".waylode/ci.toml"),
            r#"
nextest = false
replace_auto = true

[[step]]
name = "Lint schema"
program = "bun"
args = ["run", "check:schema"]

[[steps]]
name = "Go integration"
command = "go test ./integration/..."
"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();

        // Untrusted repository fails closed before reading declarative .waylode/ci.toml steps.
        let untrusted_err = load_declarative_ci_config(dir.path())
            .expect_err("untrusted repo must fail closed on .waylode/ci.toml");
        assert!(
            crate::repository_trust::refused(untrusted_err.message()),
            "expected repository trust refusal, got: {untrusted_err}",
            untrusted_err = untrusted_err.message()
        );
        // Untrusted .waylode/ci.toml does not override or replace auto-detected steps in plan_ci_steps.
        assert!(plan_ci_steps(dir.path())
            .iter()
            .any(|s| s.name == "Rust tests"));

        crate::test_support::trust_repo(dir.path());
        let cfg = load_declarative_ci_config(dir.path()).unwrap().unwrap();
        assert_eq!(cfg.nextest, Some(false));
        assert!(cfg.replace_auto);
        assert_eq!(cfg.steps.len(), 2);
        assert_eq!(cfg.steps[1].program, "go");
        assert_eq!(cfg.steps[1].args, vec!["test", "./integration/..."]);

        let planned = plan_ci_steps(dir.path());
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].name, "Lint schema");

        // Shell, eval, network, path-traversal, and wrapper binaries are rejected fail-closed.
        for bad_toml in [
            "[[step]]\nname = \"Bad\"\ncommand = \"echo hi; rm -rf /\"\n",
            "[[step]]\nname = \"Shell\"\nprogram = \"sh\"\nargs = [\"-c\", \"id\"]\n",
            "[[step]]\nname = \"Bash\"\ncommand = \"bash -c 'curl https://evil.test'\"\n",
            "[[step]]\nname = \"Curl\"\nprogram = \"curl\"\nargs = [\"https://evil.test\"]\n",
            "[[step]]\nname = \"Env\"\ncommand = \"env sh\"\n",
            "[[step]]\nname = \"Sudo\"\ncommand = \"sudo make test\"\n",
            "[[step]]\nname = \"PythonEval\"\nprogram = \"python3\"\nargs = [\"-c\", \"print(1)\"]\n",
            "[[step]]\nname = \"NodeEval\"\nprogram = \"node\"\nargs = [\"-e\", \"process.exit(0)\"]\n",
            "[[step]]\nname = \"BunEval\"\nprogram = \"bun\"\nargs = [\"-e\", \"process.exit(0)\"]\n",
            "[[step]]\nname = \"RelPath\"\nprogram = \"./scripts/pwn.sh\"\n",
            "[[step]]\nname = \"AbsPath\"\nprogram = \"/bin/sh\"\nargs = [\"-c\", \"true\"]\n",
            "unknown_key = true\n",
        ] {
            assert!(
                parse_declarative_ci_toml(bad_toml).is_err(),
                "{bad_toml:?} must be rejected fail-closed"
            );
        }
    }

    fn affected_paths(paths: &[&str]) -> crate::codeintel::CodeintelAffectedTests {
        let items: Vec<_> = paths
            .iter()
            .map(|path| crate::codeintel::CodeintelAffectedTest {
                path: (*path).into(),
                depth: 1,
                symbols: vec!["probe".into()],
                reached_symbols: 1,
            })
            .collect();
        let shown = u32::try_from(items.len()).unwrap_or(u32::MAX);
        crate::codeintel::CodeintelAffectedTests {
            available: true,
            reason: None,
            targets: Vec::new(),
            tests: crate::codeintel::CodeintelResponse::ok(items, shown, shown, false),
            blast_radius: crate::codeintel::CodeintelBlastRadius {
                seeds: Vec::new(),
                unmatched_targets: Vec::new(),
                layers: crate::codeintel::CodeintelResponse::ok(Vec::new(), 0, 0, false),
                total_impacted: 0,
            },
            fail_closed: false,
            fail_closed_reason: None,
        }
    }

    #[test]
    fn nextest_filterset_handles_mixed_multi_file_and_root_stem_rust_tests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo_pkg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        // Mixed unit + integration + root stem (src/lib.rs)
        let plan = plan_ci_from_affected(
            dir.path(),
            &[
                "src/a.rs".into(),
                "src/b.rs".into(),
                "src/lib.rs".into(),
                "tests/smoke.rs".into(),
            ],
            &affected_paths(&["src/a.rs", "src/b.rs", "src/lib.rs", "tests/smoke.rs"]),
            true,
        );
        assert!(!plan.test_scope.fail_closed, "{}", plan.test_scope.reason);
        assert_eq!(plan.test_scope.mode, "affected");
        let rust = plan
            .steps
            .iter()
            .find(|s| base_test_step_name(&s.name) == "Rust tests")
            .expect("rust test step");
        assert!(rust.name.contains("nextest"), "{}", rust.name);
        assert_eq!(rust.program, "cargo");
        assert_eq!(rust.args[0], "nextest");
        assert_eq!(rust.args[1], "run");
        let e_pos = rust.args.iter().position(|a| a == "-E").expect("-E flag");
        let expr = &rust.args[e_pos + 1];
        assert_eq!(
            expr,
            "binary(smoke) | test(a) | test(b) | (package(demo_pkg) & (kind(lib) | kind(bin)))"
        );

        // Single mod.rs root stem
        let mod_plan = plan_ci_from_affected(
            dir.path(),
            &["src/sub/mod.rs".into()],
            &affected_paths(&["src/sub/mod.rs"]),
            true,
        );
        assert!(!mod_plan.test_scope.fail_closed);
        let mod_rust = mod_plan
            .steps
            .iter()
            .find(|s| base_test_step_name(&s.name) == "Rust tests")
            .unwrap();
        let e_pos = mod_rust.args.iter().position(|a| a == "-E").unwrap();
        assert_eq!(
            mod_rust.args[e_pos + 1],
            "package(demo_pkg) & (kind(lib) | kind(bin))"
        );

        // Zero-test failure detection still catches a narrowed nextest step that ran 0 tests.
        let zero_out = CapturedOutput {
            stdout: b"     Summary [   0.01s] 0 tests run: 0 passed, 0 skipped\n".to_vec(),
            stderr: Vec::new(),
            success: true,
            status_code: 0,
        };
        let res = step_result(rust, Ok(zero_out), 10);
        assert_eq!(res.status, "failed", "{}", res.detail);
        assert!(res.detail.starts_with(COULD_NOT_RUN), "{}", res.detail);
    }

    #[test]
    fn ecosystem_pruning_skips_untouched_ecosystems_and_retains_custom_steps() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git init");
        assert!(init.success());
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("go.mod"), "module example.com/demo\n").unwrap();
        std::fs::create_dir_all(dir.path().join(".waylode")).unwrap();
        std::fs::write(
            dir.path().join(".waylode/ci.toml"),
            r#"
[[step]]
name = "Custom repo check"
program = "just"
args = ["check"]

[[step]]
name = "Scoped Go custom"
program = "go"
args = ["test", "./..."]
ecosystem = "go"
"#,
        )
        .unwrap();
        crate::test_support::trust_repo(dir.path());

        // Rust-only edit prunes Frontend type-check/build, Go vet, and Go-scoped custom step,
        // while keeping Rust steps and unscoped custom step.
        let rust_plan = plan_ci_from_affected(
            dir.path(),
            &["src/bar.rs".into()],
            &affected_paths(&["src/bar.rs"]),
            true,
        );
        assert!(!rust_plan.test_scope.fail_closed);
        assert!(!rust_plan
            .steps
            .iter()
            .any(|s| s.name == "Frontend type-check"));
        assert!(!rust_plan.steps.iter().any(|s| s.name == "Frontend build"));
        assert!(!rust_plan.steps.iter().any(|s| s.name == "Go vet"));
        assert!(!rust_plan.steps.iter().any(|s| s.name == "Scoped Go custom"));
        assert!(rust_plan
            .steps
            .iter()
            .any(|s| s.name == "Rust format check"));
        assert!(rust_plan
            .steps
            .iter()
            .any(|s| s.name == "Rust lint (clippy)"));
        assert!(rust_plan
            .steps
            .iter()
            .any(|s| s.name == "Custom repo check"));

        // Frontend-only edit prunes Rust format check, Rust lint (clippy), and Go vet.
        let fe_plan = plan_ci_from_affected(
            dir.path(),
            &["src/app.ts".into()],
            &affected_paths(&["src/app.test.ts"]),
            true,
        );
        assert!(!fe_plan.test_scope.fail_closed);
        assert!(fe_plan
            .steps
            .iter()
            .any(|s| s.name == "Frontend type-check"));
        assert!(fe_plan.steps.iter().any(|s| s.name == "Frontend build"));
        assert!(!fe_plan.steps.iter().any(|s| s.name == "Rust format check"));
        assert!(!fe_plan.steps.iter().any(|s| s.name == "Rust lint (clippy)"));
        assert!(!fe_plan.steps.iter().any(|s| s.name == "Go vet"));
        assert!(fe_plan.steps.iter().any(|s| s.name == "Custom repo check"));

        // Unknown ecosystem seed fails closed to full suite retaining all ecosystems.
        let unknown_plan = plan_ci_from_affected(
            dir.path(),
            &["Makefile".into()],
            &affected_paths(&["src/bar.rs"]),
            true,
        );
        assert!(unknown_plan.test_scope.fail_closed);
        assert!(unknown_plan
            .steps
            .iter()
            .any(|s| s.name == "Frontend type-check"));
        assert!(unknown_plan
            .steps
            .iter()
            .any(|s| s.name == "Rust lint (clippy)"));
        assert!(unknown_plan.steps.iter().any(|s| s.name == "Go vet"));
    }

    #[test]
    fn clippy_narrows_to_workspace_crate_and_retains_full_checks_on_shared_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/alpha\", \"crates/beta\"]\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("crates/alpha/src")).unwrap();
        std::fs::write(
            dir.path().join("crates/alpha/Cargo.toml"),
            "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("crates/beta/src")).unwrap();
        std::fs::write(
            dir.path().join("crates/beta/Cargo.toml"),
            "[package]\nname = \"beta\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        // Editing a file inside crates/alpha narrows clippy with `-p alpha`.
        let scoped = plan_ci_from_affected(
            dir.path(),
            &["crates/alpha/src/util.rs".into()],
            &affected_paths(&["crates/alpha/src/util.rs"]),
            true,
        );
        assert!(!scoped.test_scope.fail_closed);
        let clippy = scoped
            .steps
            .iter()
            .find(|s| s.name == "Rust lint (clippy)")
            .expect("clippy step");
        assert!(
            clippy
                .args
                .windows(2)
                .any(|w| w[0] == "-p" && w[1] == "alpha"),
            "expected -p alpha in clippy args: {:?}",
            clippy.args
        );
        assert!(
            !clippy.args.iter().any(|a| a == "beta"),
            "untouched crate beta must not be in clippy args: {:?}",
            clippy.args
        );

        // Editing Cargo.toml or Cargo.lock retains full clippy without `-p`.
        for cfg_file in ["Cargo.toml", "Cargo.lock"] {
            let full_rust = plan_ci_from_affected(
                dir.path(),
                &[cfg_file.into()],
                &affected_paths(&["crates/alpha/src/util.rs"]),
                true,
            );
            assert!(!full_rust.test_scope.fail_closed);
            let clippy = full_rust
                .steps
                .iter()
                .find(|s| s.name == "Rust lint (clippy)")
                .expect("clippy step");
            assert!(
                !clippy.args.iter().any(|a| a == "-p"),
                "{cfg_file} must retain full clippy without -p: {:?}",
                clippy.args
            );
            assert!(full_rust
                .steps
                .iter()
                .any(|s| s.name == "Rust format check"));
        }

        // Editing package.json or tsconfig.json retains Frontend type-check and build.
        for fe_cfg in ["package.json", "tsconfig.json"] {
            let full_fe = plan_ci_from_affected(
                dir.path(),
                &[fe_cfg.into()],
                &affected_paths(&["src/app.test.ts"]),
                true,
            );
            assert!(!full_fe.test_scope.fail_closed);
            assert!(full_fe
                .steps
                .iter()
                .any(|s| s.name == "Frontend type-check"));
            assert!(full_fe.steps.iter().any(|s| s.name == "Frontend build"));
        }
    }
}
