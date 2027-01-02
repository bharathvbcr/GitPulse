// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
use crate::engine::git_writer::is_full_oid;
use crate::engine::process::{capture_project_step, CapturedOutput};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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
    pub(crate) fn is_narrowed(&self) -> bool {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiStep {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
}

/// Planned pipeline plus the test-scope decision HealthPanel / coverage can read
/// without re-deriving it from argv.
#[derive(Debug, Clone)]
pub struct CiPlan {
    pub steps: Vec<CiStep>,
    pub test_scope: CiTestScope,
}

/// Pre-resolved DevMap affected-test manifest computed from the source
/// repository before checking out a candidate commit into a clean scratch
/// worktree.
///
/// A clean scratch checkout has no dirty working-tree files for `git status`
/// to seed `affected_tests`, and does not carry its own DevMap store. Passing a
/// pre-resolved manifest lets `ci_local` run narrowed affected tests in scratch,
/// or fail closed directly to the full suite when the graph is unavailable or
/// branch policy requires a full suite.
#[derive(Debug, Clone)]
pub struct PreResolvedTestManifest {
    /// Changed file paths (relative to repo root) between base and candidate.
    pub seeds: Vec<String>,
    /// Pre-computed DevMap affected-tests result (or fail-closed marker).
    pub affected: crate::codeintel::CodeintelAffectedTests,
}

impl PreResolvedTestManifest {
    /// Builds a fail-closed manifest that instructs `ci_local` to run the full
    /// suite directly with `reason` recorded in [`CiTestScope`].
    pub fn full_suite(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            seeds: Vec::new(),
            affected: crate::codeintel::CodeintelAffectedTests {
                available: false,
                reason: Some(reason.clone()),
                targets: Vec::new(),
                tests: crate::codeintel::CodeintelResponse::unavailable(&reason),
                blast_radius: crate::codeintel::CodeintelBlastRadius {
                    seeds: Vec::new(),
                    unmatched_targets: Vec::new(),
                    layers: crate::codeintel::CodeintelResponse::unavailable(&reason),
                    total_impacted: 0,
                },
                fail_closed: true,
                fail_closed_reason: Some(reason),
            },
        }
    }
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

/// Optional `[land_queue]` section in `.waylode/ci.toml` controlling how
/// scratch verification treats narrowed (`"passed-affected"`) verdicts,
/// which target branches require scratch verification, and opt-in speculative
/// merge-train / lookahead settings for trusted repositories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarativeLandQueueConfig {
    pub scratch_verification_policy: Option<crate::engine::land_queue::ScratchVerificationPolicy>,
    pub target_branch_policies:
        std::collections::BTreeMap<String, crate::engine::land_queue::ScratchVerificationPolicy>,
    pub protected_branches: Vec<String>,
    pub speculative_train_enabled: Option<bool>,
    pub speculative_train_depth: Option<usize>,
    pub speculative_lookahead: Option<bool>,
    pub post_land_restack: Option<crate::engine::land_queue::PostLandRestackMode>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarativeCiConfig {
    pub nextest: Option<bool>,
    pub replace_auto: bool,
    pub steps: Vec<CiStep>,
    pub land_queue: Option<DeclarativeLandQueueConfig>,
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
    let step = match (raw.program, raw.args, raw.command) {
        (Some(program), args, None) => CiStep {
            name,
            program,
            args: args.unwrap_or_default(),
        },
        (None, None, Some(cmd)) => {
            let (program, args) = split_ci_command(&cmd)?;
            CiStep {
                name,
                program,
                args,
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
    // Only a file that is not there means "no configuration". One that is there
    // and cannot be opened (a dangling link, a folder that may not be entered)
    // may protect something.
    match std::fs::metadata(&path) {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) && std::fs::symlink_metadata(&path).is_err() =>
        {
            return Ok(None);
        }
        Err(e) => return Err(format!("Failed to read {}: {e}", path.display()).into()),
    }
    crate::repository_trust::require(repo_root)?;
    // Bounded and non-blocking: a pipe or an endless device under this name
    // must not hang whoever asks whether a branch is protected.
    use crate::fs_entry::BoundedRead;
    let raw = crate::fs_entry::read_bounded_regular(&path, MAX_CI_TOML_BYTES).map_err(|e| {
        let why = match e {
            BoundedRead::Io(e) => e.to_string(),
            BoundedRead::NotRegular => "it is not a regular file".into(),
            BoundedRead::TooLarge | BoundedRead::Grew => {
                format!("it is larger than {} KiB", MAX_CI_TOML_BYTES / 1024)
            }
        };
        format!("Failed to read {}: {why}", path.display())
    })?;
    let raw = String::from_utf8(raw)
        .map_err(|_| format!("Failed to read {}: it is not UTF-8 text", path.display()))?;
    parse_declarative_ci_toml(&raw).map(Some)
}

/// Far above any real configuration.
const MAX_CI_TOML_BYTES: usize = 1024 * 1024;

fn parse_toml_branch_key(raw: &str, line_no: usize) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "Empty branch name in [land_queue] on line {} of .waylode/ci.toml",
            line_no + 1
        )
        .into());
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let parsed = parse_toml_string(trimmed)?;
        if parsed.trim().is_empty() {
            return Err(format!(
                "Empty branch name in [land_queue] on line {} of .waylode/ci.toml",
                line_no + 1
            )
            .into());
        }
        return Ok(parsed);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!(
            "Invalid branch key `{trimmed}` on line {} of .waylode/ci.toml (quote branch names containing spaces)",
            line_no + 1
        )
        .into());
    }
    Ok(trimmed.to_string())
}

fn parse_policy_value(
    raw: &str,
    line_no: usize,
) -> Result<crate::engine::land_queue::ScratchVerificationPolicy, CommandError> {
    let parsed = parse_toml_string(raw)?;
    crate::engine::land_queue::ScratchVerificationPolicy::parse_toml_str(&parsed).map_err(|_| {
        format!(
            "Invalid scratch_verification_policy `{parsed}` on line {} of .waylode/ci.toml (expected one of: accept_narrowed, promote_to_full_suite, require_full_suite)",
            line_no + 1
        )
        .into()
    })
}

/// Parses the file; every error names the line it is about.
fn parse_declarative_ci_toml(text: &str) -> Result<DeclarativeCiConfig, CommandError> {
    let mut line = 1;
    parse_declarative_ci_lines(text, &mut line).map_err(|e| {
        e.wrap(|words| {
            if words.contains(&format!("on line {line} of")) {
                words.to_string()
            } else {
                format!("{words} (line {line} of .waylode/ci.toml)")
            }
        })
    })
}

/// `at` is the line being read or, for a `[[step]]` as a whole, its header.
fn parse_declarative_ci_lines(
    text: &str,
    at: &mut usize,
) -> Result<DeclarativeCiConfig, CommandError> {
    enum Section {
        TopLevel,
        Step(RawStepTable),
        LandQueue,
        LandQueueBranches,
    }

    let mut cfg = DeclarativeCiConfig::default();
    let mut section = Section::TopLevel;
    let mut header = 1;

    for (line_no, raw_line) in text.lines().enumerate() {
        let clean = strip_toml_comment(raw_line).trim();
        if clean.is_empty() {
            continue;
        }
        if clean.starts_with('[') {
            if let Section::Step(prev) = std::mem::replace(&mut section, Section::TopLevel) {
                *at = header;
                cfg.steps.push(finalize_step_table(prev)?);
            }
            header = line_no + 1;
            *at = header;
            match clean {
                "[[step]]" | "[[steps]]" => {
                    section = Section::Step(RawStepTable::default());
                }
                "[land_queue]" => {
                    cfg.land_queue
                        .get_or_insert_with(DeclarativeLandQueueConfig::default);
                    section = Section::LandQueue;
                }
                "[land_queue.target_branch_policies]" | "[land_queue.branches]" => {
                    cfg.land_queue
                        .get_or_insert_with(DeclarativeLandQueueConfig::default);
                    section = Section::LandQueueBranches;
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
        *at = line_no + 1;
        let Some((key, val)) = clean.split_once('=') else {
            return Err(format!(
                "Invalid assignment `{clean}` on line {} of .waylode/ci.toml",
                line_no + 1
            )
            .into());
        };
        let key = key.trim();
        let val = val.trim();
        match &mut section {
            Section::Step(step) => match key {
                "name" => step.name = Some(parse_toml_string(val)?),
                "program" => step.program = Some(parse_toml_string(val)?),
                "args" => step.args = Some(parse_toml_string_array(val)?),
                "command" => step.command = Some(parse_toml_string(val)?),
                _ => {
                    return Err(format!(
                        "Unknown step key `{key}` on line {} of .waylode/ci.toml",
                        line_no + 1
                    )
                    .into());
                }
            },
            Section::LandQueue => {
                let lq = cfg
                    .land_queue
                    .get_or_insert_with(DeclarativeLandQueueConfig::default);
                if key == "scratch_verification_policy" {
                    lq.scratch_verification_policy = Some(parse_policy_value(val, line_no)?);
                } else if key == "protected_branches" {
                    let branches = parse_toml_string_array(val)?;
                    for branch in branches {
                        let trimmed = branch.trim();
                        if trimmed.is_empty() {
                            return Err(format!(
                                "Empty branch name in [land_queue].protected_branches on line {} of .waylode/ci.toml",
                                line_no + 1
                            )
                            .into());
                        }
                        lq.protected_branches.push(trimmed.to_string());
                    }
                } else if key == "speculative_train_enabled" {
                    lq.speculative_train_enabled = Some(match val {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(format!(
                                "Expected boolean for [land_queue].speculative_train_enabled on line {} of .waylode/ci.toml",
                                line_no + 1
                            )
                            .into())
                        }
                    });
                } else if key == "speculative_train_depth" {
                    let depth = val.parse::<usize>().map_err(|_| {
                        CommandError::from(format!(
                            "Expected integer 1..={} for [land_queue].speculative_train_depth on line {} of .waylode/ci.toml, got `{val}`",
                            crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH,
                            line_no + 1
                        ))
                    })?;
                    if !(1..=crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH)
                        .contains(&depth)
                    {
                        return Err(format!(
                            "Invalid [land_queue].speculative_train_depth `{depth}` on line {} of .waylode/ci.toml (expected 1..={})",
                            line_no + 1,
                            crate::engine::land_queue::MAX_SPECULATIVE_TRAIN_DEPTH
                        )
                        .into());
                    }
                    lq.speculative_train_depth = Some(depth);
                } else if key == "speculative_lookahead" {
                    lq.speculative_lookahead = Some(match val {
                        "true" => true,
                        "false" => false,
                        _ => {
                            return Err(format!(
                                "Expected boolean for [land_queue].speculative_lookahead on line {} of .waylode/ci.toml",
                                line_no + 1
                            )
                            .into())
                        }
                    });
                } else if key == "post_land_restack" {
                    let raw = parse_toml_string(val)?;
                    lq.post_land_restack = Some(match raw.as_str() {
                        "off" => crate::engine::land_queue::PostLandRestackMode::Off,
                        "suggest" => crate::engine::land_queue::PostLandRestackMode::Suggest,
                        "auto" => crate::engine::land_queue::PostLandRestackMode::Auto,
                        other => {
                            return Err(format!(
                                "Invalid [land_queue].post_land_restack `{other}` on line {} of .waylode/ci.toml (expected \"off\", \"suggest\", or \"auto\")",
                                line_no + 1
                            )
                            .into())
                        }
                    });
                } else if let Some(branch_raw) = key
                    .strip_prefix("target_branch_policies.")
                    .or_else(|| key.strip_prefix("branches."))
                {
                    let branch = parse_toml_branch_key(branch_raw, line_no)?;
                    let policy = parse_policy_value(val, line_no)?;
                    lq.target_branch_policies.insert(branch, policy);
                } else {
                    return Err(format!(
                        "Unknown [land_queue] key `{key}` on line {} of .waylode/ci.toml",
                        line_no + 1
                    )
                    .into());
                }
            }
            Section::LandQueueBranches => {
                let lq = cfg
                    .land_queue
                    .get_or_insert_with(DeclarativeLandQueueConfig::default);
                let branch = parse_toml_branch_key(key, line_no)?;
                let policy = parse_policy_value(val, line_no)?;
                lq.target_branch_policies.insert(branch, policy);
            }
            Section::TopLevel => match key {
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
            },
        }
    }
    if let Section::Step(last) = section {
        *at = header;
        cfg.steps.push(finalize_step_table(last)?);
    }
    Ok(cfg)
}

fn nextest_installed() -> bool {
    crate::engine::process::find_external_tool("cargo-nextest").is_some()
}

/// Upgrades planned `cargo test` steps to `cargo nextest run` when `cargo-nextest`
/// is installed (and not disabled in `.waylode/ci.toml`).
///
/// Steps that are already planned as `cargo nextest run` (for example narrowed
/// `-E` filter steps emitted by `plan_ci_from_affected`) are left untouched.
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
        if step.name.contains("nextest") {
            continue;
        }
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
    let declarative = load_declarative_ci_config(repo_root).ok().flatten();
    if let Some(cfg) = &declarative {
        if cfg.replace_auto {
            return cfg.steps.clone();
        }
    }

    let mut steps = Vec::new();
    if repo_root.join("package.json").is_file() {
        steps.push(CiStep {
            name: "Frontend type-check".into(),
            program: npm_program().to_string(),
            args: vec!["run".into(), "check".into()],
        });
        steps.push(CiStep {
            name: "Frontend unit tests".into(),
            program: npm_program().to_string(),
            args: vec!["test".into()],
        });
        steps.push(CiStep {
            name: "Frontend build".into(),
            program: npm_program().to_string(),
            args: vec!["run".into(), "build".into()],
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
        });
        steps.push(CiStep {
            name: format!("Rust tests{suffix}"),
            program: "cargo".into(),
            args: vec!["test".into(), "--manifest-path".into(), manifest],
        });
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
        });
        steps.push(CiStep {
            name: format!("Go tests{suffix}"),
            program: "go".into(),
            args: test_args,
        });
    }
    if python_test_runner_available(repo_root) {
        steps.push(CiStep {
            name: "Python tests".into(),
            program: "pytest".into(),
            args: Vec::new(),
        });
    }
    if let Some(cfg) = declarative {
        steps.extend(cfg.steps);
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

const MAX_PACKAGE_JSON_BYTES: usize = 1024 * 1024;

/// The files changed since `base` that say what the check before landing runs: the declared steps, the package.json scripts that are steps
/// when none are declared, and the manifests whose presence makes a step. A
/// change under test must not choose its own checks. What runs inside a step
/// (a build script, a recipe, a test) is the change's own code and is not
/// covered.
///
/// With a `commit`, what it changes. Without one, what the checkout at `root`
/// holds now, committed or not, ignored settings included.
pub(crate) fn redefined_checks(
    root: &Path,
    base: &str,
    commit: Option<&str>,
) -> Result<Vec<String>, String> {
    let plain = CommandError::into_message;
    // Only a full commit id goes to Git from a record.
    if !is_full_oid(base) || commit.is_some_and(|commit| !is_full_oid(commit)) {
        return Err("the recorded commits are not full commit ids".to_string());
    }
    let mut diff = vec!["diff", "--no-renames", "--name-status", "-z", base];
    diff.extend(commit);
    let mut changes = git_text(root, &diff).map_err(plain)?;
    if commit.is_none() {
        // What git does not track yet, or ignores, is read by the check too.
        let untracked = git_text(
            root,
            &[
                "ls-files",
                "--others",
                "-z",
                "--",
                ".waylode",
                "Cargo.toml",
                "go.mod",
            ],
        )
        .map_err(plain)?;
        for path in untracked.split('\0').filter(|p| !p.is_empty()) {
            changes.push_str(&format!("A\0{path}\0"));
        }
    }
    let mut fields = changes.split('\0').filter(|f| !f.is_empty());
    let mut found = Vec::new();
    while let Some(status) = fields.next() {
        let path = fields
            .next()
            .ok_or("the list of changed files couldn't be read")?;
        let lower = path.to_lowercase();
        let name = lower.rsplit('/').next().unwrap_or_default();
        let manifest = matches!(
            name,
            "cargo.toml"
                | "go.mod"
                | "package.json"
                | "pytest.ini"
                | "conftest.py"
                | "pyproject.toml"
        );
        let redefines = lower == ".waylode"
            || lower == ".waylode/ci.toml"
            || (status == "D" && manifest)
            || (status == "A" && matches!(lower.as_str(), "cargo.toml" | "go.mod"))
            || (status != "A"
                && status != "D"
                && name == "package.json"
                && package_steps(root, Some(base), path) != package_steps(root, commit, path));
        if redefines {
            found.push(path.to_string());
        }
    }
    // A linked configuration changes with its target, which is not named above.
    let links =
        git_text(root, &["ls-tree", base, ".waylode", ".waylode/ci.toml"]).map_err(plain)?;
    if links.lines().any(|l| l.starts_with("120000")) {
        found.push(".waylode/ci.toml (a link)".to_string());
    }
    Ok(found)
}

/// The package.json scripts `ci_local` runs as steps, with the ones a package
/// manager runs around them, at `commit`, or in the checkout without one. One
/// that cannot be read equals nothing, so it counts as changed.
fn package_steps(
    root: &Path,
    commit: Option<&str>,
    path: &str,
) -> Result<Vec<Option<serde_json::Value>>, String> {
    let text = match commit {
        Some(commit) => git_text(root, &["show", &format!("{commit}:{path}")])
            .map_err(CommandError::into_message)?,
        None => crate::fs_entry::read_bounded_regular(&root.join(path), MAX_PACKAGE_JSON_BYTES)
            .ok()
            .and_then(|raw| String::from_utf8(raw).ok())
            .ok_or_else(|| format!("{path} couldn't be read"))?,
    };
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{commit:?}: {e}"))?;
    Ok(["check", "test", "build"]
        .iter()
        .flat_map(|step| {
            [
                format!("pre{step}"),
                step.to_string(),
                format!("post{step}"),
            ]
        })
        .map(|script| value.get("scripts").and_then(|s| s.get(&script)).cloned())
        .collect())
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

/// Ecosystem a test **file** path belongs to, for runner filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TestRunnerFamily {
    Frontend,
    Rust,
    Go,
    Python,
}

fn test_runner_family(path: &str) -> Option<TestRunnerFamily> {
    let lower = path.replace('\\', "/").to_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    if file.ends_with(".py") {
        Some(TestRunnerFamily::Python)
    } else if file.ends_with(".rs") {
        Some(TestRunnerFamily::Rust)
    } else if file.ends_with(".go") {
        Some(TestRunnerFamily::Go)
    } else if file.ends_with(".ts")
        || file.ends_with(".tsx")
        || file.ends_with(".js")
        || file.ends_with(".jsx")
        || file.ends_with(".mts")
        || file.ends_with(".cts")
        || file.ends_with(".svelte")
    {
        Some(TestRunnerFamily::Frontend)
    } else {
        None
    }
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
            step.name = format!("{} (full suite — {short})", base_test_step_name(&step.name));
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

fn is_valid_rust_ident(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_valid_rust_target_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Cargo integration-test target name for `tests/foo.rs` → `foo`. Cargo names an
/// auto-discovered target by its file stem verbatim, so `tests/my-test.rs` is
/// `--test my-test`; `my_test` would be "no test target named".
///
/// Malformed target names (whitespace, punctuation, DSL metacharacters) return
/// `None` so callers fail closed rather than injecting invalid filter syntax.
fn rust_integration_test_name(path: &str) -> Option<String> {
    let norm = path.replace('\\', "/");
    let file = norm.rsplit('/').next()?;
    let stem = file.strip_suffix(".rs")?;
    let parent = norm.rsplit_once('/')?.0;
    let in_tests_dir = parent == "tests" || parent.ends_with("/tests");
    if !in_tests_dir || !is_valid_rust_target_name(stem) {
        return None;
    }
    Some(stem.to_string())
}

/// Resolved unit-test target for a single Rust file under `src/`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RustUnitTarget {
    /// `src/lib.rs` (crate library root): maps to `--lib` / `kind(lib)`.
    FullLib,
    /// A module-path filter such as `bar` or `engine::`.
    ModuleFilter(String),
}

/// The unit-test target for a Rust file under `src/`, or why there is none.
///
/// Only a file under a `src/` directory holds unit tests; `tests/sub/x.rs`
/// (not a cargo target), `benches/`, `examples/` and `build.rs` do not, and a
/// substring filter built from their stems would run something unrelated.
///
/// - `src/<path>/mod.rs` resolves to its parent module path (e.g.
///   `src/engine/mod.rs` → `engine::`).
/// - `src/lib.rs` maps to [`RustUnitTarget::FullLib`].
/// - `src/main.rs`, `src/mod.rs`, and invalid identifiers fail closed.
fn rust_unit_filter(path: &str) -> Result<RustUnitTarget, String> {
    let norm = path.replace('\\', "/");
    let (parent, file) = norm.rsplit_once('/').unwrap_or(("", norm.as_str()));
    let Some(raw_stem) = file.strip_suffix(".rs") else {
        return Err(format!(
            "affected Rust file {path} is not a unit-test file under src/ or an integration target"
        ));
    };
    let dirs: Vec<&str> = parent.split('/').filter(|d| !d.is_empty()).collect();
    let src_idx = dirs.iter().rposition(|d| *d == "src");
    let in_src = src_idx.is_some()
        && !dirs
            .iter()
            .any(|d| matches!(*d, "tests" | "benches" | "examples"));
    let Some(src_idx) = src_idx.filter(|_| in_src) else {
        return Err(format!(
            "affected Rust file {path} is not a unit-test file under src/ or an integration target"
        ));
    };
    let rel_dirs = &dirs[src_idx + 1..];
    let stem = raw_stem.replace('-', "_");

    if stem == "lib" && rel_dirs.is_empty() {
        return Ok(RustUnitTarget::FullLib);
    }

    if stem == "mod" {
        if rel_dirs.is_empty() {
            return Err(format!(
                "affected Rust unit-test file {path} has no parent module under src/"
            ));
        }
        let mut segments = Vec::with_capacity(rel_dirs.len());
        for dir in rel_dirs {
            let seg = dir.replace('-', "_");
            if !is_valid_rust_ident(&seg) || NON_FILTER_STEMS.contains(&seg.as_str()) {
                return Err(format!(
                    "affected Rust unit-test file {path} has invalid module segment `{dir}`"
                ));
            }
            segments.push(seg);
        }
        return Ok(RustUnitTarget::ModuleFilter(format!(
            "{}::",
            segments.join("::")
        )));
    }

    if !is_valid_rust_ident(&stem) || NON_FILTER_STEMS.contains(&stem.as_str()) {
        return Err(format!(
            "affected Rust unit-test file {path} has no module name a cargo filter could match"
        ));
    }
    Ok(RustUnitTarget::ModuleFilter(stem))
}

fn frontend_test_args(paths: &[String]) -> Vec<String> {
    let mut args = vec!["test".into(), "--".into()];
    args.extend(paths.iter().cloned());
    args
}

/// Maximum number of per-module `cargo test --lib -- <module>` sub-steps emitted
/// on the non-nextest fallback path before widening unit filters to a single
/// `cargo test --lib` step to avoid excessive sequential Cargo invocations.
const MAX_SPLIT_CARGO_UNIT_STEPS: usize = 8;

/// Combined narrowed scope for a set of affected Rust test files.
///
/// Holds zero or more resolved unit-module filters, an optional `full_lib` flag
/// for `src/lib.rs`, and zero or more auto-discovered integration targets.
/// Any unresolvable Rust path (`main.rs`, `build.rs`, `benches/`, `examples/`,
/// invalid identifiers) causes [`rust_scope`] to return `Err` so the planner
/// fails closed to the full suite.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct RustScope {
    /// Resolved unit-module filters (e.g. `bar`, `engine::`), sorted and deduped.
    /// Empty when `full_lib` is true.
    unit_filters: Vec<String>,
    /// True when `src/lib.rs` is affected, requiring the full lib target.
    full_lib: bool,
    /// Integration test binary target names (e.g. `smoke`, `my-test`), sorted and deduped.
    integration_targets: Vec<String>,
}

/// Stems that are not standalone module names: `mod`, `lib`, and `main`.
/// `src/<path>/mod.rs` and `src/lib.rs` are handled explicitly in
/// [`rust_unit_filter`]; `src/main.rs`, `src/mod.rs`, and nested `lib.rs`
/// remain fail-closed.
const NON_FILTER_STEMS: &[&str] = &["mod", "lib", "main"];

fn rust_scope(paths: &[String]) -> Result<RustScope, String> {
    if paths.is_empty() {
        return Err("no affected Rust test files".to_string());
    }
    let mut scope = RustScope::default();
    for path in paths {
        if let Some(name) = rust_integration_test_name(path) {
            scope.integration_targets.push(name);
        } else {
            match rust_unit_filter(path)? {
                RustUnitTarget::FullLib => scope.full_lib = true,
                RustUnitTarget::ModuleFilter(filter) => scope.unit_filters.push(filter),
            }
        }
    }
    scope.integration_targets.sort();
    scope.integration_targets.dedup();
    if scope.full_lib {
        // Full lib target (`--lib` / `kind(lib)`) already subsumes every unit filter.
        scope.unit_filters.clear();
    } else {
        scope.unit_filters.sort();
        scope.unit_filters.dedup();
    }
    if !scope.full_lib && scope.unit_filters.is_empty() && scope.integration_targets.is_empty() {
        return Err("no resolvable affected Rust test targets".to_string());
    }
    Ok(scope)
}

/// Builds a validated `cargo nextest run -E <expr>` filterset expression
/// covering every unit filter, full-lib target, and integration binary in `scope`.
fn nextest_filter_expr(scope: &RustScope) -> String {
    let mut clauses = Vec::new();
    if scope.full_lib {
        clauses.push("kind(lib)".to_string());
    } else {
        for module in &scope.unit_filters {
            debug_assert!(module
                .trim_end_matches("::")
                .split("::")
                .all(is_valid_rust_ident));
            clauses.push(format!("kind(lib) & test({module})"));
        }
    }
    for target in &scope.integration_targets {
        debug_assert!(is_valid_rust_target_name(target));
        clauses.push(format!("kind(test) & binary({target})"));
    }
    if clauses.len() == 1 {
        clauses.remove(0)
    } else {
        clauses
            .into_iter()
            .map(|c| if c.contains('&') { format!("({c})") } else { c })
            .collect::<Vec<_>>()
            .join(" | ")
    }
}

fn rust_step_label(sub_label: Option<&str>, detail: &str) -> String {
    match sub_label {
        Some(sub) => format!("Rust tests ({sub} — {detail})"),
        None => format!("Rust tests ({detail})"),
    }
}

/// Builds narrowed Rust test step(s) for `scope`.
///
/// - When `use_nextest` is true, emits a single `cargo nextest run --manifest-path <manifest> -E <expr>` step.
/// - When `use_nextest` is false, emits split `cargo test` steps: one `--lib -- <module>`
///   step per unit filter (or a single `--lib` step when `full_lib` is true or unit
///   filters exceed [`MAX_SPLIT_CARGO_UNIT_STEPS`]), plus one `--test <name>...` step
///   when integration targets are present.
fn rust_test_steps(
    manifest: &str,
    scope: &RustScope,
    affected_count: usize,
    sub_label: Option<&str>,
    use_nextest: bool,
) -> Vec<CiStep> {
    if use_nextest {
        let expr = nextest_filter_expr(scope);
        return vec![CiStep {
            name: rust_step_label(sub_label, &format!("nextest — {affected_count} affected")),
            program: "cargo".into(),
            args: vec![
                "nextest".into(),
                "run".into(),
                "--manifest-path".into(),
                manifest.to_string(),
                "-E".into(),
                expr,
            ],
        }];
    }

    let mut steps = Vec::new();
    let collapse_to_full_lib =
        scope.full_lib || scope.unit_filters.len() > MAX_SPLIT_CARGO_UNIT_STEPS;

    if collapse_to_full_lib {
        steps.push(CiStep {
            name: rust_step_label(sub_label, "lib"),
            program: "cargo".into(),
            args: vec![
                "test".into(),
                "--manifest-path".into(),
                manifest.to_string(),
                "--lib".into(),
            ],
        });
    } else {
        for filter in &scope.unit_filters {
            steps.push(CiStep {
                name: rust_step_label(sub_label, &format!("unit: {filter}")),
                program: "cargo".into(),
                args: vec![
                    "test".into(),
                    "--manifest-path".into(),
                    manifest.to_string(),
                    "--lib".into(),
                    "--".into(),
                    filter.clone(),
                ],
            });
        }
    }

    if !scope.integration_targets.is_empty() {
        let mut args = vec![
            "test".into(),
            "--manifest-path".into(),
            manifest.to_string(),
        ];
        for name in &scope.integration_targets {
            args.push("--test".into());
            args.push(name.clone());
        }
        steps.push(CiStep {
            name: rust_step_label(
                sub_label,
                &format!("integration: {}", scope.integration_targets.join(", ")),
            ),
            program: "cargo".into(),
            args,
        });
    }

    steps
}

fn cargo_step_manifest(args: &[String]) -> Option<&str> {
    args.windows(2)
        .find(|w| w[0] == "--manifest-path")
        .map(|w| w[1].as_str())
}

fn rust_step_sub_label(step_name: &str) -> Option<&str> {
    step_name
        .strip_prefix("Rust tests (")
        .and_then(|rest| rest.strip_suffix(')'))
        .filter(|s| !s.is_empty())
}

fn python_test_args(paths: &[String]) -> Vec<String> {
    paths.to_vec()
}

fn go_step_subdir(args: &[String]) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == "-C")
        .map(|w| {
            w[1].replace('\\', "/")
                .trim_start_matches("./")
                .trim_matches('/')
                .to_string()
        })
        .filter(|s| !s.is_empty())
}

fn go_test_args_for_subdir(subdir: Option<&str>, rel_paths: &[String]) -> Vec<String> {
    let mut pkgs: Vec<String> = rel_paths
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
    if let Some(dir) = subdir {
        args.push("-C".into());
        args.push(dir.to_string());
    }
    args.extend(pkgs);
    args
}

/// Maps each affected Go test file to its owning planned Go test step (longest
/// matching `-C <subdir>/` prefix, or the root Go module when present).
///
/// Returns `Err(orphans)` if one or more affected Go files belong to no planned
/// Go module so the planner fails closed instead of silently dropping them.
fn assign_go_paths_to_modules(
    go_subdirs: &[Option<String>],
    paths: &[String],
) -> Result<std::collections::BTreeMap<Option<String>, Vec<String>>, Vec<String>> {
    let has_root = go_subdirs.iter().any(Option::is_none);
    let mut subdirs: Vec<&str> = go_subdirs.iter().filter_map(Option::as_deref).collect();
    // Match deepest sub-module prefix first so nested `go.mod` directories own their files.
    subdirs.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));

    let mut assigned: std::collections::BTreeMap<Option<String>, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut orphans = Vec::new();

    for path in paths {
        let norm = path.replace('\\', "/");
        let trimmed = norm.trim_start_matches("./");
        let matched_subdir = subdirs.iter().find_map(|dir| {
            trimmed
                .strip_prefix(dir)
                .and_then(|rest| rest.strip_prefix('/'))
                .map(|rel| ((*dir).to_string(), rel.to_string()))
        });
        if let Some((dir, rel)) = matched_subdir {
            assigned.entry(Some(dir)).or_default().push(rel);
        } else if has_root {
            assigned.entry(None).or_default().push(trimmed.to_string());
        } else {
            orphans.push(path.clone());
        }
    }

    if !orphans.is_empty() {
        return Err(orphans);
    }
    Ok(assigned)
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
    let mut steps = plan_ci_steps(repo_root);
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

    let mut by_family: std::collections::BTreeMap<TestRunnerFamily, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut uncovered = Vec::new();
    for path in &test_files {
        match test_runner_family(path) {
            Some(family) => by_family.entry(family).or_default().push(path.clone()),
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

    // Any unresolvable Rust path (`main.rs`, `build.rs`, `benches/`, `examples/`,
    // invalid identifiers) fails closed: narrowing it would drop a file or run zero tests.
    let rust_scope = match by_family
        .get(&TestRunnerFamily::Rust)
        .map(|p| rust_scope(p))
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
            TestRunnerFamily::Frontend => has_frontend,
            TestRunnerFamily::Rust => has_rust,
            TestRunnerFamily::Go => has_go,
            TestRunnerFamily::Python => has_python,
        };
        if !covered {
            let reason = match family {
                TestRunnerFamily::Frontend => {
                    "affected Frontend test file(s) but no matching CI runner is planned — running the full suite"
                }
                TestRunnerFamily::Rust => {
                    "affected Rust test file(s) but no matching CI runner is planned — running the full suite"
                }
                TestRunnerFamily::Go => {
                    "affected Go test file(s) but no matching CI runner is planned — running the full suite"
                }
                TestRunnerFamily::Python => {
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

    // Verify every affected Go file belongs to a planned Go module (root or `-C <subdir>`).
    let go_assignments = if let Some(go_paths) = by_family.get(&TestRunnerFamily::Go) {
        let go_subdirs: Vec<Option<String>> = steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Go tests")
            .map(|s| go_step_subdir(&s.args))
            .collect();
        match assign_go_paths_to_modules(&go_subdirs, go_paths) {
            Ok(map) => Some(map),
            Err(orphans) => {
                let reason = format!(
                    "affected Go test file(s) belong to no planned Go module: {} — running the full suite",
                    orphans.join(", ")
                );
                annotate_full_suite_steps(&mut steps, &reason);
                return CiPlan {
                    steps,
                    test_scope: CiTestScope::full_suite(reason, seed_owned),
                };
            }
        }
    } else {
        None
    };

    let primary_manifest = find_cargo_manifest(repo_root).map(|p| p.to_string_lossy().to_string());
    let mut narrowed_steps = Vec::with_capacity(steps.len());

    for mut step in steps {
        if !is_test_step_name(&step.name) {
            narrowed_steps.push(step);
            continue;
        }
        match base_test_step_name(&step.name) {
            "Frontend unit tests" => {
                if let Some(paths) = by_family.get(&TestRunnerFamily::Frontend) {
                    step.name = format!("Frontend unit tests ({} affected)", paths.len());
                    step.args = frontend_test_args(paths);
                    narrowed_steps.push(step);
                }
            }
            "Rust tests" => {
                if let (Some(paths), Some(scope)) =
                    (by_family.get(&TestRunnerFamily::Rust), rust_scope.as_ref())
                {
                    let step_manifest =
                        cargo_step_manifest(&step.args).or(primary_manifest.as_deref());
                    if let Some(manifest) = step_manifest {
                        let sub_label = rust_step_sub_label(&step.name);
                        narrowed_steps.extend(rust_test_steps(
                            manifest,
                            scope,
                            paths.len(),
                            sub_label,
                            use_nextest,
                        ));
                    } else {
                        narrowed_steps.push(step);
                    }
                }
            }
            "Go tests" => {
                if let Some(assignments) = go_assignments.as_ref() {
                    let subdir = go_step_subdir(&step.args);
                    if let Some(rel_paths) = assignments.get(&subdir) {
                        if !rel_paths.is_empty() {
                            step.name = match subdir.as_deref() {
                                Some(dir) => {
                                    format!("Go tests ({dir} — {} affected)", rel_paths.len())
                                }
                                None => format!("Go tests ({} affected)", rel_paths.len()),
                            };
                            step.args = go_test_args_for_subdir(subdir.as_deref(), rel_paths);
                            narrowed_steps.push(step);
                        }
                    }
                }
            }
            "Python tests" => {
                if let Some(paths) = by_family.get(&TestRunnerFamily::Python) {
                    step.name = format!("Python tests ({} affected)", paths.len());
                    step.args = python_test_args(paths);
                    narrowed_steps.push(step);
                }
            }
            _ => narrowed_steps.push(step),
        }
    }

    CiPlan {
        steps: narrowed_steps,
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

/// The end of a step's output. Redacted first: a secret that lies across the
/// cut is no longer recognised as one, and a campaign keeps this text.
fn output_tail(stdout: &[u8], stderr: &[u8]) -> String {
    let mut combined = stdout.to_vec();
    combined.extend_from_slice(stderr);
    let combined = crate::ledger::redact::full_text(&String::from_utf8_lossy(&combined));
    crate::engine::process::byte_tail(combined.as_bytes(), OUTPUT_TAIL_BYTES)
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
    run_ci_local_with_manifest(repo_path, attempt_task, None)
}

/// [`run_ci_local_for`] for a checkout whose own work starts at `base`: when it
/// also has uncommitted files, the tests are chosen from both.
pub fn run_ci_local_since(
    repo_path: &str,
    attempt_task: Option<&str>,
    base: &str,
) -> Result<CiLocalReport, CommandError> {
    run_ci_local_seeded(repo_path, attempt_task, None, Some(base))
}

/// Runs CI:local against `repo_path`, optionally using a pre-resolved DevMap
/// affected-test manifest (such as one computed before checking out a candidate
/// commit into a clean scratch worktree).
pub fn run_ci_local_with_manifest(
    repo_path: &str,
    attempt_task: Option<&str>,
    pre_resolved: Option<&PreResolvedTestManifest>,
) -> Result<CiLocalReport, CommandError> {
    run_ci_local_seeded(repo_path, attempt_task, pre_resolved, None)
}

/// The changed files that choose the affected tests: what is uncommitted and,
/// with a `base`, what was committed since it.
///
/// A checkout with nothing uncommitted gets no seeds even with a `base`, so it
/// runs the full suite. `Err` is why the set is not known; a part of it must
/// never pass for the whole.
fn changed_seeds(repo: &Path, repo_path: &str, base: Option<&str>) -> Result<Vec<String>, String> {
    let statuses = crate::engine::git_reader::GitReader::get_status(repo_path).map_err(|e| {
        format!(
            "could not read git status to seed affected tests: {e}",
            e = e.message()
        )
    })?;
    let mut seeds = seed_paths_from_statuses(&statuses);
    let Some(base) = base.filter(|_| !seeds.is_empty()) else {
        return Ok(seeds);
    };
    let committed = git_text(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            "--ignore-submodules=none",
            base,
            "HEAD",
            "--",
        ],
    )
    .map_err(|e| {
        format!(
            "couldn't read what was committed since {base} to seed affected tests: {e}",
            e = e.message()
        )
    })?;
    seeds.extend(
        committed
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned),
    );
    seeds.sort();
    seeds.dedup();
    Ok(seeds)
}

fn run_ci_local_seeded(
    repo_path: &str,
    attempt_task: Option<&str>,
    pre_resolved: Option<&PreResolvedTestManifest>,
    base: Option<&str>,
) -> Result<CiLocalReport, CommandError> {
    let repo = validate_repo(repo_path)?;
    let ci_cfg = load_declarative_ci_config(&repo)?;
    let use_nextest =
        ci_cfg.as_ref().and_then(|c| c.nextest).unwrap_or(true) && nextest_installed();
    let started = Instant::now();
    let mut plan = if let Some(manifest) = pre_resolved {
        if manifest.affected.fail_closed && manifest.seeds.is_empty() {
            let mut steps = plan_ci_steps(&repo);
            let reason = manifest
                .affected
                .fail_closed_reason
                .clone()
                .or_else(|| manifest.affected.reason.clone())
                .unwrap_or_else(|| "full suite required".into());
            annotate_full_suite_steps(&mut steps, &reason);
            CiPlan {
                steps,
                test_scope: CiTestScope::full_suite(reason, Vec::new()),
            }
        } else {
            plan_ci_from_affected(&repo, &manifest.seeds, &manifest.affected, use_nextest)
        }
    } else {
        let seeds = match changed_seeds(&repo, repo_path, base) {
            Ok(seeds) => seeds,
            Err(reason) => {
                // Not knowing the changed-file set is the same class of failure as
                // an unmatched seed: never narrow tests on a guess.
                let mut steps = plan_ci_steps(&repo);
                if steps.is_empty() {
                    return Err(
                        "No supported CI manifests found (expected package.json, Cargo.toml, go.mod, pytest config, or .waylode/ci.toml)"
                            .into(),
                    );
                }
                apply_nextest_if_installed(&mut steps, use_nextest);
                annotate_full_suite_steps(&mut steps, &reason);
                let plan = CiPlan {
                    steps,
                    test_scope: CiTestScope::full_suite(reason, Vec::new()),
                };
                return Ok(finish_run(&repo, plan, started, attempt_task));
            }
        };
        plan_ci_with_affected(&repo, &seeds, use_nextest)
    };
    if plan.steps.is_empty() {
        return Err(
            "No supported CI manifests found (expected package.json, Cargo.toml, go.mod, pytest config, or .waylode/ci.toml)"
                .into(),
        );
    }
    apply_nextest_if_installed(&mut plan.steps, use_nextest);
    Ok(finish_run(&repo, plan, started, attempt_task))
}

/// Computes a deterministic SHA-256 fingerprint covering the repository's
/// declarative `.waylode/ci.toml` configuration, toolchain selection
/// (`cargo-nextest`), resolved CI steps, and pre-resolved test manifest scope.
///
/// Any change to `.waylode/ci.toml`, planned CI commands, toolchain
/// availability, or affected-test narrowing changes this fingerprint and
/// invalidates stale pre-verify tree cache entries.
pub fn compute_runner_fingerprint(
    repo_root: &Path,
    pre_resolved: Option<&PreResolvedTestManifest>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-ci-runner-v1\0");

    let ci_cfg_res = load_declarative_ci_config(repo_root);
    let use_nextest = match &ci_cfg_res {
        Ok(Some(cfg)) => {
            hasher.update(b"ci_toml:some\0");
            hasher.update(match cfg.nextest {
                Some(true) => b"nextest:true\0".as_slice(),
                Some(false) => b"nextest:false\0".as_slice(),
                None => b"nextest:default\0".as_slice(),
            });
            hasher.update(if cfg.replace_auto {
                b"replace_auto:true\0".as_slice()
            } else {
                b"replace_auto:false\0".as_slice()
            });
            for step in &cfg.steps {
                hasher.update(b"cfg_step\0");
                hasher.update(step.name.as_bytes());
                hasher.update(b"\0");
                hasher.update(step.program.as_bytes());
                hasher.update(b"\0");
                for arg in &step.args {
                    hasher.update(arg.as_bytes());
                    hasher.update(b"\x1f");
                }
                hasher.update(b"\0");
            }
            if let Some(lq) = &cfg.land_queue {
                hasher.update(b"land_queue:some\0");
                if let Some(default_pol) = lq.scratch_verification_policy {
                    hasher.update(default_pol.as_str().as_bytes());
                }
                hasher.update(b"\0");
                for (branch, pol) in &lq.target_branch_policies {
                    hasher.update(branch.as_bytes());
                    hasher.update(b"=");
                    hasher.update(pol.as_str().as_bytes());
                    hasher.update(b"\0");
                }
            } else {
                hasher.update(b"land_queue:none\0");
            }
            cfg.nextest.unwrap_or(true) && nextest_installed()
        }
        Ok(None) => {
            hasher.update(b"ci_toml:none\0");
            nextest_installed()
        }
        Err(err) => {
            hasher.update(b"ci_toml:err\0");
            hasher.update(err.message().as_bytes());
            hasher.update(b"\0");
            false
        }
    };

    hasher.update(if use_nextest {
        b"use_nextest:true\0".as_slice()
    } else {
        b"use_nextest:false\0".as_slice()
    });

    match pre_resolved {
        Some(manifest)
            if !manifest.affected.fail_closed
                && !manifest.seeds.is_empty()
                && !manifest.affected.tests.items.is_empty() =>
        {
            let mut plan =
                plan_ci_from_affected(repo_root, &manifest.seeds, &manifest.affected, use_nextest);
            apply_nextest_if_installed(&mut plan.steps, use_nextest);
            hasher.update(b"scope:");
            hasher.update(plan.test_scope.mode.as_bytes());
            hasher.update(b"\0");

            let mut test_files: Vec<String> = manifest
                .affected
                .tests
                .items
                .iter()
                .map(|t| t.path.replace('\\', "/"))
                .collect();
            test_files.sort();
            test_files.dedup();
            for path in &test_files {
                hasher.update(b"test_file:");
                hasher.update(path.as_bytes());
                hasher.update(b"\0");
            }

            for step in &plan.steps {
                hasher.update(b"step\0");
                hasher.update(step.program.as_bytes());
                hasher.update(b"\0");
                for arg in &step.args {
                    hasher.update(arg.as_bytes());
                    hasher.update(b"\x1f");
                }
                hasher.update(b"\0");
            }
        }
        _ => {
            let mut steps = plan_ci_steps(repo_root);
            apply_nextest_if_installed(&mut steps, use_nextest);
            hasher.update(b"scope:full_suite\0");
            for step in &steps {
                hasher.update(b"step\0");
                hasher.update(step.name.as_bytes());
                hasher.update(b"\0");
                hasher.update(step.program.as_bytes());
                hasher.update(b"\0");
                for arg in &step.args {
                    hasher.update(arg.as_bytes());
                    hasher.update(b"\x1f");
                }
                hasher.update(b"\0");
            }
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Computes the environment variables passed to each `ci_local` verification
/// step in `repo`, merging `NPM_CI_ENV` with the shared package caches while
/// preserving any explicit overrides returned by `env_lookup`. A verification
/// run never goes through the compiler cache.
fn ci_step_env_with(
    repo: &Path,
    env_lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let mut pairs: Vec<(&'static str, String)> = NPM_CI_ENV
        .iter()
        .map(|&(k, v)| (k, v.to_string()))
        .collect();
    pairs.extend(crate::terminal::resolve_shared_build_cache_env_with(
        repo, env_lookup,
    ));
    pairs
}

fn ci_step_env(repo: &Path) -> Vec<(&'static str, String)> {
    ci_step_env_with(repo, |key| std::env::var(key).ok())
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
    let step_env = ci_step_env(repo);
    let step_env_refs: Vec<(&str, &str)> = step_env.iter().map(|(k, v)| (*k, v.as_str())).collect();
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

        let outcome =
            capture_project_step(&step.program, &arg_refs, repo, STEP_TIMEOUT, &step_env_refs);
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

/// The commit, tree OID, and cleanliness of the checkout a run is about to test.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TestedTree {
    head: String,
    tree_oid: String,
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
        let tree_oid = git_text(repo, &["rev-parse", "HEAD^{tree}"])
            .map_err(|e| e.wrap(|e| format!("could not resolve HEAD tree: {e}")))?
            .trim()
            .to_ascii_lowercase();
        Ok(Self {
            head,
            tree_oid,
            dirty,
        })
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
        tree_oid: Some(tested.tree_oid.clone()),
    };

    match crate::engine::provenance::write_verification_note(&repo_str, &head, &note) {
        Ok(()) => (head, String::new()),
        Err(e) => (
            String::new(),
            format!("could not write the note: {e}", e = e.message()),
        ),
    }
}

/// Test double: a complete code-map answer that selects exactly `paths`.
///
/// Kept below every production item: `provenance-verdict-contract` reads
/// this file only up to its first test-only item, so a test helper placed
/// above the note writer hides the writer from that check.
#[cfg(test)]
pub(crate) fn ok_affected(paths: &[&str]) -> crate::codeintel::CodeintelAffectedTests {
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

    /// A cut made first would leave the end of a token, which no pattern knows,
    /// or the body of a key without the line that says what it is.
    #[test]
    fn a_secret_across_the_cut_is_not_in_the_detail_of_a_failed_step() {
        let detail_of = |before: &str, after: usize| {
            let stdout = format!("{}\n{before}{}", "x".repeat(5000), "y".repeat(after));
            let r = step_result(&step(), Ok(captured(false, 1, &stdout, "")), 5);
            assert!(r.detail.ends_with("yyyy"), "the end of the output is kept");
            r.detail
        };
        let body = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
        let leaks = |detail: &str| (0..=body.len() - 12).any(|i| detail.contains(&body[i..i + 12]));
        let token = format!("ghp_{body} ");
        for kept in 0..=token.len() {
            let detail = detail_of(&token, OUTPUT_TAIL_BYTES - kept);
            assert!(!leaks(&detail), "{kept} bytes of it after the cut");
        }

        let key = format!(
            "{}\n{body}\n{}\n",
            concat!("-----BEGIN RSA PRIVATE", " KEY-----"),
            concat!("-----END RSA PRIVATE", " KEY-----")
        );
        for kept in 0..=key.len() {
            let detail = detail_of(&key, OUTPUT_TAIL_BYTES - kept);
            assert!(!leaks(&detail), "{kept} bytes of it after the cut");
        }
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
    fn multiple_rust_unit_test_files_narrow_with_nextest_and_split_cargo() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname=\"t\"\nversion=\"1.2.3\"\n",
        )
        .unwrap();
        let affected = ok_affected(&["src/a.rs", "src/b.rs"]);

        let nextest_plan = plan_ci_from_affected(dir.path(), &["src/a.rs".into()], &affected, true);
        assert!(!nextest_plan.test_scope.fail_closed);
        assert_eq!(nextest_plan.test_scope.mode, "affected");
        let nextest_steps: Vec<&CiStep> = nextest_plan
            .steps
            .iter()
            .filter(|s| s.name.starts_with("Rust tests"))
            .collect();
        assert_eq!(nextest_steps.len(), 1);
        assert!(nextest_steps[0].name.contains("nextest"));
        assert_eq!(
            nextest_steps[0].args.last().map(String::as_str),
            Some("(kind(lib) & test(a)) | (kind(lib) & test(b))")
        );

        let cargo_plan = plan_ci_from_affected(dir.path(), &["src/a.rs".into()], &affected, false);
        assert!(!cargo_plan.test_scope.fail_closed);
        assert_eq!(cargo_plan.test_scope.mode, "affected");
        let cargo_steps: Vec<&CiStep> = cargo_plan
            .steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Rust tests")
            .collect();
        assert_eq!(cargo_steps.len(), 2, "{cargo_steps:?}");
        assert_eq!(cargo_steps[0].name, "Rust tests (unit: a)");
        assert_eq!(cargo_steps[1].name, "Rust tests (unit: b)");
        assert!(cargo_steps[0]
            .args
            .ends_with(&["--lib".into(), "--".into(), "a".into()]));
        assert!(cargo_steps[1]
            .args
            .ends_with(&["--lib".into(), "--".into(), "b".into()]));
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

    #[test]
    fn integration_targets_mixed_with_a_unit_file_narrow_with_nextest_and_split_cargo() {
        let dir = rust_dir();
        let affected = ok_affected(&["tests/foo.rs", "src/bar.rs"]);

        let nextest_plan =
            plan_ci_from_affected(dir.path(), &["src/bar.rs".into()], &affected, true);
        assert!(!nextest_plan.test_scope.fail_closed);
        assert_eq!(nextest_plan.test_scope.mode, "affected");
        let rust = rust_step(&nextest_plan).expect("rust tests");
        assert!(rust.name.contains("nextest"));
        assert_eq!(
            rust.args.last().map(String::as_str),
            Some("(kind(lib) & test(bar)) | (kind(test) & binary(foo))")
        );

        let cargo_plan =
            plan_ci_from_affected(dir.path(), &["src/bar.rs".into()], &affected, false);
        assert!(!cargo_plan.test_scope.fail_closed);
        assert_eq!(cargo_plan.test_scope.mode, "affected");
        let rust_steps: Vec<&CiStep> = cargo_plan
            .steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Rust tests")
            .collect();
        assert_eq!(rust_steps.len(), 2, "{rust_steps:?}");
        assert_eq!(rust_steps[0].name, "Rust tests (unit: bar)");
        assert!(rust_steps[0]
            .args
            .ends_with(&["--lib".into(), "--".into(), "bar".into()]));
        assert_eq!(rust_steps[1].name, "Rust tests (integration: foo)");
        assert!(rust_steps[1]
            .args
            .ends_with(&["--test".into(), "foo".into()]));
    }

    /// `main.rs`, `src/mod.rs`, and `build.rs` still fail closed to the full suite.
    #[test]
    fn main_rs_and_root_mod_rs_still_fail_closed() {
        for file in ["src/main.rs", "src/mod.rs", "build.rs"] {
            let dir = rust_dir();
            let plan =
                plan_ci_from_affected(dir.path(), &[file.into()], &ok_affected(&[file]), false);
            assert!(
                plan.test_scope.fail_closed,
                "{file}: {}",
                plan.test_scope.reason
            );
            let rust = rust_step(&plan).expect("rust tests");
            assert!(
                !rust.args.contains(&"--".to_string()),
                "{file}: {:?}",
                rust.args
            );
        }
    }

    #[test]
    fn mod_rs_and_lib_rs_narrow_instead_of_failing_closed() {
        let dir = rust_dir();
        let mod_plan = plan_ci_from_affected(
            dir.path(),
            &["src/engine/mod.rs".into()],
            &ok_affected(&["src/engine/mod.rs"]),
            false,
        );
        assert!(!mod_plan.test_scope.fail_closed);
        let mod_step = rust_step(&mod_plan).expect("rust tests");
        assert_eq!(mod_step.name, "Rust tests (unit: engine::)");
        assert!(mod_step
            .args
            .ends_with(&["--lib".into(), "--".into(), "engine::".into()]));

        let lib_plan = plan_ci_from_affected(
            dir.path(),
            &["src/lib.rs".into()],
            &ok_affected(&["src/lib.rs", "src/bar.rs"]),
            false,
        );
        assert!(!lib_plan.test_scope.fail_closed);
        let lib_steps: Vec<&CiStep> = lib_plan
            .steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Rust tests")
            .collect();
        assert_eq!(lib_steps.len(), 1, "{lib_steps:?}");
        assert_eq!(lib_steps[0].name, "Rust tests (lib)");
        assert_eq!(lib_steps[0].args.last().map(String::as_str), Some("--lib"));
    }

    #[test]
    fn many_rust_unit_modules_collapse_to_single_lib_step() {
        let dir = rust_dir();
        let paths: Vec<String> = (0..=MAX_SPLIT_CARGO_UNIT_STEPS)
            .map(|i| format!("src/mod_{i}.rs"))
            .collect();
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let plan = plan_ci_from_affected(dir.path(), &paths, &ok_affected(&path_refs), false);
        assert!(!plan.test_scope.fail_closed);
        let rust_steps: Vec<&CiStep> = plan
            .steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Rust tests")
            .collect();
        assert_eq!(rust_steps.len(), 1, "{rust_steps:?}");
        assert_eq!(rust_steps[0].name, "Rust tests (lib)");
        assert_eq!(rust_steps[0].args.last().map(String::as_str), Some("--lib"));
    }

    #[test]
    fn nextest_upgrades_every_expanded_rust_step_and_parses_summaries() {
        let dir = rust_dir();
        let mut plan = plan_ci_from_affected(
            dir.path(),
            &[
                "src/a.rs".into(),
                "src/engine/mod.rs".into(),
                "tests/smoke.rs".into(),
            ],
            &ok_affected(&["src/a.rs", "src/engine/mod.rs", "tests/smoke.rs"]),
            false,
        );
        apply_nextest_if_installed(&mut plan.steps, true);
        let rust_steps: Vec<&CiStep> = plan
            .steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Rust tests")
            .collect();
        assert_eq!(rust_steps.len(), 3, "{rust_steps:?}");
        assert_eq!(rust_steps[0].name, "Rust tests (nextest — unit: a)");
        assert_eq!(
            &rust_steps[0].args[0..2],
            &["nextest".to_string(), "run".to_string()]
        );
        assert_eq!(rust_steps[0].args.last().map(String::as_str), Some("a"));
        assert!(!rust_steps[0].args.contains(&"--".to_string()));

        assert_eq!(rust_steps[1].name, "Rust tests (nextest — unit: engine::)");
        assert_eq!(
            rust_steps[1].args.last().map(String::as_str),
            Some("engine::")
        );

        assert_eq!(
            rust_steps[2].name,
            "Rust tests (nextest — integration: smoke)"
        );
        assert!(rust_steps[2]
            .args
            .ends_with(&["--test".into(), "smoke".into()]));

        let summary = "     Summary [   0.5s] 4 tests run: 4 passed, 0 skipped\n";
        for step in rust_steps {
            assert!(is_test_step_name(&step.name), "{}", step.name);
            assert_eq!(executed_test_count(&step.name, summary), Some(4));
        }
    }

    #[test]
    fn go_submodule_narrowing_strips_prefix_omits_unmatched_and_fails_closed_on_uncovered() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("services/api")).unwrap();
        std::fs::create_dir_all(dir.path().join("services/worker")).unwrap();
        std::fs::write(
            dir.path().join("services/api/go.mod"),
            "module example.com/api\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("services/worker/go.mod"),
            "module example.com/worker\n",
        )
        .unwrap();

        let plan = plan_ci_from_affected(
            dir.path(),
            &["services/api/internal/auth/token.go".into()],
            &ok_affected(&[
                "services/api/internal/auth/token_test.go",
                "services/api/main_test.go",
            ]),
            false,
        );
        assert!(!plan.test_scope.fail_closed, "{}", plan.test_scope.reason);
        let go_steps: Vec<&CiStep> = plan
            .steps
            .iter()
            .filter(|s| base_test_step_name(&s.name) == "Go tests")
            .collect();
        assert_eq!(
            go_steps.len(),
            1,
            "untouched worker module must be omitted: {go_steps:?}"
        );
        assert_eq!(go_steps[0].name, "Go tests (services/api — 2 affected)");
        assert_eq!(
            go_steps[0].args,
            vec!["test", "-C", "services/api", ".", "./internal/auth"]
        );

        // An affected Go file outside any planned Go module must fail closed.
        let uncovered = plan_ci_from_affected(
            dir.path(),
            &["other/pkg/x.go".into()],
            &ok_affected(&["other/pkg/x_test.go"]),
            false,
        );
        assert!(
            uncovered.test_scope.fail_closed,
            "uncovered Go module must fail closed: {}",
            uncovered.test_scope.reason
        );
        assert_eq!(uncovered.test_scope.mode, "full_suite");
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
            };
            let r = step_result(&step, Ok(captured(true, 0, out, "")), 1);
            assert_eq!(r.status, "failed", "{name}: {}", r.detail);
            assert!(r.detail.starts_with(COULD_NOT_RUN), "{name}: {}", r.detail);
        }
        let build = CiStep {
            name: "Frontend build".into(),
            program: "npm".into(),
            args: Vec::new(),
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

    #[test]
    fn record_verification_populates_tree_oid_and_runner_fingerprint_tracks_ci_config() {
        let dir = repo();
        let expected_tree =
            crate::engine::git_cli::git_text(dir.path(), &["rev-parse", "--verify", "HEAD^{tree}"])
                .expect("HEAD^{tree}")
                .trim()
                .to_string();

        let tested = TestedTree::capture(dir.path()).expect("capture tested tree");
        assert_eq!(tested.tree_oid, expected_tree);

        let r = report(&[("Clippy", "passed")]);
        let (commit, reason) = record_verification(dir.path(), &r, &Ok(tested));
        assert_eq!(reason, "");
        let note = crate::engine::provenance::read_verification_note(
            dir.path().to_str().unwrap(),
            &commit,
        )
        .expect("read")
        .expect("a note was written");
        assert_eq!(
            note.tree_oid.as_deref(),
            Some(expected_tree.as_str()),
            "VerificationNote.tree_oid must match HEAD^{{tree}}"
        );

        // The fingerprint the land queue keys its tree cache by.
        let fp_before = compute_runner_fingerprint(dir.path(), None);
        assert_eq!(fp_before.len(), 64);
        assert_eq!(fp_before, compute_runner_fingerprint(dir.path(), None));

        let waylode_dir = dir.path().join(".waylode");
        std::fs::create_dir_all(&waylode_dir).unwrap();
        std::fs::write(
            waylode_dir.join("ci.toml"),
            "nextest = false\n[[step]]\nname = \"Check\"\nprogram = \"cargo\"\nargs = [\"check\"]\n",
        )
        .unwrap();
        crate::test_support::trust_repo(dir.path());
        let fp_after = compute_runner_fingerprint(dir.path(), None);
        assert_ne!(
            fp_before, fp_after,
            "the runner fingerprint must change when .waylode/ci.toml changes"
        );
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

    /// A commit that renames `a.txt` and adds a file, then an uncommitted file.
    /// Returns the commit before them.
    fn commit_then_edit(dir: &Path) -> String {
        let base = head(dir);
        std::fs::rename(dir.join("a.txt"), dir.join("renamed.txt")).unwrap();
        std::fs::write(dir.join("committed.rs"), "pub fn a() {}\n").unwrap();
        for args in [&["add", "-A"][..], &["commit", "-m", "c1"][..]] {
            let mut cmd = std::process::Command::new("git");
            let out = crate::test_support::pin_git(&mut cmd)
                .args(args)
                .current_dir(dir)
                .output_locked()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {out:?}");
        }
        std::fs::write(dir.join("wip.rs"), "pub fn wip() {}\n").unwrap();
        base
    }

    /// Tests picked from the uncommitted file alone say nothing about the
    /// commits before it.
    #[test]
    fn a_base_adds_the_committed_files_to_the_uncommitted_ones() {
        let dir = repo();
        let path = dir.path().to_str().unwrap();
        let base = commit_then_edit(dir.path());
        assert_eq!(
            changed_seeds(dir.path(), path, Some(&base)).unwrap(),
            ["a.txt", "committed.rs", "renamed.txt", "wip.rs"]
        );
        assert_eq!(
            changed_seeds(dir.path(), path, None).unwrap(),
            ["wip.rs"],
            "without a base only git status is read, as before"
        );

        std::fs::remove_file(dir.path().join("wip.rs")).unwrap();
        assert!(
            changed_seeds(dir.path(), path, Some(&base))
                .unwrap()
                .is_empty(),
            "a clean checkout keeps the full suite"
        );
    }

    #[test]
    fn a_base_that_cannot_be_read_is_not_an_empty_diff() {
        let dir = repo();
        let path = dir.path().to_str().unwrap();
        commit_then_edit(dir.path());
        for base in ["", "0123456789012345678901234567890123456789"] {
            let why = changed_seeds(dir.path(), path, Some(base)).expect_err("no such commit");
            assert!(why.contains("committed since"), "{base:?}: {why}");
        }
    }

    #[test]
    fn a_run_since_a_base_is_scoped_by_both() {
        let dir = repo();
        std::fs::create_dir_all(dir.path().join(".waylode")).unwrap();
        std::fs::write(
            dir.path().join(".waylode/ci.toml"),
            "replace_auto = true\n\n[[step]]\nname = \"Toolchain\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        let base = commit_then_edit(dir.path());
        crate::test_support::trust_repo(dir.path());
        let path = dir.path().to_str().unwrap();

        let run =
            run_ci_local_since(path, None, &base).unwrap_or_else(|e| panic!("{}", e.message()));
        for file in ["committed.rs", "wip.rs"] {
            assert!(
                run.test_scope.seeds.iter().any(|seed| seed == file),
                "{file}: {:?}",
                run.test_scope
            );
        }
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

        // Already-planned `cargo nextest run` steps (e.g. `-E` filter steps) must stay untouched.
        let mut planned_nextest = vec![CiStep {
            name: "Rust tests (nextest — 2 affected)".into(),
            program: "cargo".into(),
            args: vec![
                "nextest".into(),
                "run".into(),
                "--manifest-path".into(),
                "/r/Cargo.toml".into(),
                "-E".into(),
                "(kind(lib) & test(a)) | (kind(lib) & test(b))".into(),
            ],
        }];
        let before = planned_nextest.clone();
        apply_nextest_if_installed(&mut planned_nextest, true);
        assert_eq!(planned_nextest, before);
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

    #[test]
    fn declarative_ci_toml_parses_land_queue_policy_and_rejects_invalid_values() {
        use crate::engine::land_queue::ScratchVerificationPolicy;

        let parsed = parse_declarative_ci_toml(
            r#"
nextest = true

[land_queue]
scratch_verification_policy = "accept_narrowed"
protected_branches = ["release/*", "qa"]
target_branch_policies.staging = "promote_to_full_suite"

[land_queue.target_branch_policies]
main = "require_full_suite"
"release/1.0" = "promote_to_full_suite"

[[step]]
name = "Check"
program = "cargo"
args = ["check"]
"#,
        )
        .expect("valid [land_queue] TOML must parse");

        let lq = parsed.land_queue.expect("[land_queue] section must exist");
        assert_eq!(
            lq.scratch_verification_policy,
            Some(ScratchVerificationPolicy::AcceptNarrowed)
        );
        assert_eq!(lq.protected_branches, vec!["release/*", "qa"]);
        assert_eq!(
            lq.target_branch_policies.get("main"),
            Some(&ScratchVerificationPolicy::RequireFullSuite)
        );
        assert_eq!(
            lq.target_branch_policies.get("release/1.0"),
            Some(&ScratchVerificationPolicy::PromoteToFullSuite)
        );
        assert_eq!(
            lq.target_branch_policies.get("staging"),
            Some(&ScratchVerificationPolicy::PromoteToFullSuite)
        );
        assert_eq!(parsed.steps.len(), 1);

        // Invalid policy names and unknown keys must return clear parse errors.
        for bad_toml in [
            "[land_queue]\nscratch_verification_policy = \"allow_all\"\n",
            "[land_queue]\nscratch_verification_policy = \"\"\n",
            "[land_queue]\nprotected_branches = [\"\"]\n",
            "[land_queue]\nunknown_opt = \"accept_narrowed\"\n",
            "[land_queue.target_branch_policies]\nmain = \"full_suite\"\n",
            "[land_queue.branches]\n\"\" = \"require_full_suite\"\n",
        ] {
            let err = parse_declarative_ci_toml(bad_toml)
                .expect_err(&format!("{bad_toml:?} must be rejected"));
            assert!(
                !err.message().is_empty(),
                "parse error message must not be empty for {bad_toml:?}"
            );
        }

        // Verify PreResolvedTestManifest::full_suite sets fail_closed and preserves reason.
        let manifest =
            PreResolvedTestManifest::full_suite("branch `main` policy requires full suite");
        assert!(manifest.seeds.is_empty());
        assert!(manifest.affected.fail_closed);
        assert_eq!(
            manifest.affected.fail_closed_reason.as_deref(),
            Some("branch `main` policy requires full suite")
        );
    }

    #[test]
    fn record_verification_for_writes_lowercase_tree_oid_for_clean_checkout() {
        let dir = crate::test_support::git_repo();
        std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "README.md"]);
        crate::test_support::git_in(dir.path(), &["commit", "-m", "initial"]);
        let expected_tree = git_text(dir.path(), &["rev-parse", "HEAD^{tree}"])
            .expect("rev-parse HEAD^{tree}")
            .trim()
            .to_ascii_lowercase();
        assert_eq!(
            expected_tree.len(),
            40,
            "expected 40-char SHA-1 tree OID, got {expected_tree:?}"
        );
        assert!(
            expected_tree
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "tree OID must be lowercase hex: {expected_tree:?}"
        );

        let report = CiLocalReport {
            steps: vec![CiStepResult {
                name: "Rust tests".into(),
                command: "cargo test".into(),
                status: "passed".into(),
                detail: String::new(),
                duration_ms: 1,
            }],
            passed: 1,
            failed: 0,
            skipped: 0,
            total_duration_ms: 1,
            recorded_commit: String::new(),
            not_recorded_reason: String::new(),
            signal_error: String::new(),
            test_scope: CiTestScope::default(),
        };
        let (commit, err) =
            record_verification_for(dir.path(), &report, &TestedTree::capture(dir.path()), None);
        assert!(err.is_empty(), "clean checkout must record note: {err}");
        assert!(!commit.is_empty());

        let note = crate::engine::provenance::read_verification_note(
            &dir.path().to_string_lossy(),
            &commit,
        )
        .expect("read verification note")
        .expect("verification note must exist");
        assert_eq!(
            note.tree_oid.as_deref(),
            Some(expected_tree.as_str()),
            "VerificationNote.tree_oid must match HEAD's 40-char lowercase tree OID"
        );
    }

    #[test]
    fn compute_runner_fingerprint_is_deterministic_and_invalidates_on_config_change() {
        let _serial = crate::test_support::env::env_serial();
        let dir = crate::test_support::git_repo();
        let repo = dir.path();

        let full_manifest_a = PreResolvedTestManifest::full_suite("reason a");
        let full_manifest_b = PreResolvedTestManifest::full_suite("reason b");
        let fp1 = compute_runner_fingerprint(repo, Some(&full_manifest_a));
        let fp2 = compute_runner_fingerprint(repo, Some(&full_manifest_b));
        assert_eq!(fp1.len(), 64, "expected 64-char SHA-256 hex fingerprint");
        assert_eq!(
            fp1, fp2,
            "identical repo and full-suite scope must yield identical fingerprint"
        );

        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "replace_auto = true\n\n[[step]]\nname = \"Check\"\nprogram = \"cargo\"\nargs = [\"check\"]\n",
        )
        .unwrap();
        crate::test_support::trust_repo(repo);

        let fp_with_toml = compute_runner_fingerprint(repo, Some(&full_manifest_a));
        assert_ne!(
            fp1, fp_with_toml,
            "adding declarative .waylode/ci.toml must change runner_fingerprint"
        );

        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "replace_auto = true\n\n[[step]]\nname = \"Test\"\nprogram = \"cargo\"\nargs = [\"test\"]\n",
        )
        .unwrap();
        let fp_modified = compute_runner_fingerprint(repo, Some(&full_manifest_a));
        assert_ne!(
            fp_with_toml, fp_modified,
            "modifying .waylode/ci.toml steps must change runner_fingerprint"
        );
    }

    #[test]
    fn declarative_land_queue_parses_speculative_settings_and_fails_closed_on_invalid_or_untrusted()
    {
        let valid = r#"
[land_queue]
speculative_train_enabled = true
speculative_train_depth = 3
speculative_lookahead = false
"#;
        let parsed = parse_declarative_ci_toml(valid).expect("valid speculative [land_queue]");
        let lq = parsed.land_queue.expect("land_queue section present");
        assert_eq!(lq.speculative_train_enabled, Some(true));
        assert_eq!(lq.speculative_train_depth, Some(3));
        assert_eq!(lq.speculative_lookahead, Some(false));

        let disabled = r#"
[land_queue]
speculative_train_enabled = false
speculative_train_depth = 1
"#;
        let parsed_disabled =
            parse_declarative_ci_toml(disabled).expect("disabled train config must parse");
        let lq_disabled = parsed_disabled
            .land_queue
            .expect("[land_queue] section present");
        assert_eq!(lq_disabled.speculative_train_enabled, Some(false));
        assert_eq!(lq_disabled.speculative_train_depth, Some(1));

        for bad in [
            "[land_queue]\nspeculative_train_enabled = \"yes\"\n",
            "[land_queue]\nspeculative_train_enabled = \"true\"\n",
            "[land_queue]\nspeculative_train_enabled = 1\n",
            "[land_queue]\nspeculative_train_depth = 0\n",
            "[land_queue]\nspeculative_train_depth = -2\n",
            "[land_queue]\nspeculative_train_depth = 99\n",
            "[land_queue]\nspeculative_train_depth = \"two\"\n",
            "[land_queue]\nspeculative_train_depth = 2.5\n",
            "[land_queue]\nspeculative_lookahead = 1\n",
        ] {
            assert!(
                parse_declarative_ci_toml(bad).is_err(),
                "expected invalid [land_queue] config to fail closed: {bad}"
            );
        }

        let _serial = crate::test_support::env::env_serial();
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        crate::repository_trust::revoke(repo.to_str().unwrap()).expect("revoke trust");
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(repo.join(".waylode/ci.toml"), valid).unwrap();

        assert!(
            load_declarative_ci_config(repo).is_err(),
            "untrusted repository must fail closed when loading .waylode/ci.toml"
        );

        crate::test_support::trust_repo(repo);
        let trusted = load_declarative_ci_config(repo)
            .expect("trusted repo loads .waylode/ci.toml")
            .expect("config present")
            .land_queue
            .expect("land_queue present");
        assert_eq!(trusted.speculative_train_enabled, Some(true));
        assert_eq!(trusted.speculative_train_depth, Some(3));
        assert_eq!(trusted.speculative_lookahead, Some(false));
    }

    #[test]
    fn compute_runner_fingerprint_is_unaffected_by_speculative_train_settings() {
        let _serial = crate::test_support::env::env_serial();
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        crate::test_support::trust_repo(repo);

        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nscratch_verification_policy = \"accept_narrowed\"\n",
        )
        .unwrap();
        let manifest = PreResolvedTestManifest::full_suite("stability check");
        let fp_without_train = compute_runner_fingerprint(repo, Some(&manifest));

        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nscratch_verification_policy = \"accept_narrowed\"\nspeculative_train_enabled = true\nspeculative_train_depth = 4\n",
        )
        .unwrap();
        let fp_with_train = compute_runner_fingerprint(repo, Some(&manifest));
        assert_eq!(
            fp_without_train, fp_with_train,
            "speculative train concurrency keys must not invalidate verification cache fingerprints"
        );
    }

    #[test]
    fn local_ci_never_builds_through_the_compiler_cache() {
        let serial = crate::test_support::env::env_serial();
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        crate::test_support::trust_repo(repo);

        // A wrapper is right there to be picked up.
        let bin_dir = tempfile::tempdir().unwrap();
        let fake_wrapper = bin_dir.path().join(if cfg!(windows) {
            "waylode-rustc.exe"
        } else {
            "waylode-rustc"
        });
        std::fs::write(&fake_wrapper, "#!/bin/sh\nexit 0\n").unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("WAYLODE_RUSTC_BIN", &fake_wrapper)
            .remove("GITPULSE_RUSTC_BIN")
            .remove("RUSTC_WRAPPER")
            .remove("CARGO_INCREMENTAL")
            .remove("WAYLODE_BUILD_CACHE_DIR")
            .remove("WAYLODE_WORKTREE_ROOT");

        let env_map: std::collections::HashMap<&str, String> =
            ci_step_env_with(repo, |_| None).into_iter().collect();
        assert_eq!(env_map.get("CI").map(String::as_str), Some("1"));
        assert_eq!(
            env_map.get("npm_config_fund").map(String::as_str),
            Some("false")
        );
        for name in [
            "RUSTC_WRAPPER",
            "CARGO_INCREMENTAL",
            "WAYLODE_BUILD_CACHE_DIR",
            "WAYLODE_WORKTREE_ROOT",
        ] {
            assert!(!env_map.contains_key(name), "{name} reached local CI");
        }
    }
}
