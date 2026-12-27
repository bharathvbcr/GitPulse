// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Proactive Console context discovery and read-only Manvi policy preview.
//!
//! Reads repository manifests (strictly capped at 64 KiB), runs bounded Git
//! probes for live repository status, checks code-map readiness, and previews
//! Manvi policy verdicts for typed Git commands without writing any ledger row.

use super::{is_git_program, judged_argv, validate_argv_bounds};
use crate::engine::git_cli::{git_text_capped_shared, sandbox_join_canonical, validate_repo};
use crate::engine::repo_op::{self, OperationKind};
use crate::engine::worktree::{list_worktrees_scanned, ScanDepth};
use crate::fs_entry::open_regular_nofollow;
use crate::harness::{check_command_in_scope, render_command, Lane, PolicyVerdict};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

/// Strict byte cap when reading repository manifest files.
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Bounded output cap for `git status --porcelain=v2 --branch`.
const MAX_STATUS_BYTES: usize = 512 * 1024;
/// Bounded output cap for `git stash list`.
const MAX_STASH_BYTES: usize = 64 * 1024;
/// Maximum number of `package.json` scripts included in `ConsoleContext`.
const MAX_PACKAGE_SCRIPTS: usize = 24;
/// Maximum number of `Makefile` / `justfile` targets included per file.
const MAX_TASKFILE_TARGETS: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsoleContext {
    pub repo_path: String,
    pub stacks: Vec<String>,
    pub package_manager: Option<String>,
    pub git: ConsoleGitState,
    pub code_map: ConsoleCodeMapState,
    pub scripts: Vec<ConsoleScriptSuggestion>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ConsoleGitState {
    pub ok: bool,
    pub branch: Option<String>,
    pub detached: bool,
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
    pub ahead: Option<i64>,
    pub behind: Option<i64>,
    pub stash_count: usize,
    pub operation: Option<String>,
    pub worktree_count: usize,
    pub dirty_worktrees: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ConsoleCodeMapState {
    pub available: bool,
    pub ready: bool,
    pub fresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsoleScriptSuggestion {
    pub command: String,
    pub label: String,
    pub source: String,
    pub kind: String,
    pub long_running: bool,
}

/// Collects stack, script, live Git, and code-map context for `repo_path`.
///
/// Validates repository trust first; once admitted, individual manifest, Git,
/// and code-map probes degrade independently so one slow or missing probe
/// never fails the entire context snapshot.
pub fn collect_console_context(repo_path: &str) -> Result<ConsoleContext, CommandError> {
    let repo = validate_repo(repo_path)?;
    let canonical_str = repo.to_string_lossy().into_owned();

    let (stacks, package_manager, scripts) = detect_manifests(&repo);
    let git = collect_git_state(&repo, &canonical_str);
    let code_map = collect_code_map_state(&repo, &canonical_str);

    Ok(ConsoleContext {
        repo_path: canonical_str,
        stacks,
        package_manager,
        git,
        code_map,
        scripts,
    })
}

/// Evaluates the Manvi command policy for a candidate Console argv without
/// writing any ledger row. Returns `Ok(None)` for empty or non-git commands.
pub fn preview_terminal_policy(
    repo_path: &str,
    args: &[String],
) -> Result<Option<PolicyVerdict>, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_argv_bounds(args)?;
    if args.is_empty() || !is_git_program(&args[0]) {
        return Ok(None);
    }

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let judged = judged_argv(&arg_refs, true);
    let command = render_command(&judged);
    let repo_str = repo.to_string_lossy();
    let scoped = check_command_in_scope(Lane::Shared, &repo_str, &command);
    Ok(Some(scoped.verdict))
}

fn regular_file_in_repo(repo: &Path, rel: &str) -> bool {
    sandbox_join_canonical(repo, rel).is_ok_and(|canon| open_regular_nofollow(&canon).is_ok())
}

fn read_manifest_capped(repo: &Path, rel: &str) -> Option<String> {
    let canon = sandbox_join_canonical(repo, rel).ok()?;
    let (file, _) = open_regular_nofollow(&canon).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_MANIFEST_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn detect_manifests(repo: &Path) -> (Vec<String>, Option<String>, Vec<ConsoleScriptSuggestion>) {
    let mut stacks = Vec::new();
    let mut package_manager = None;
    let mut scripts = Vec::new();

    if regular_file_in_repo(repo, "package.json") {
        stacks.push("node".to_string());
        let (pm, pkg_scripts) = parse_package_json_manifest(repo);
        package_manager = Some(pm);
        scripts.extend(pkg_scripts);
    }

    let has_root_cargo = regular_file_in_repo(repo, "Cargo.toml");
    let has_tauri_cargo = regular_file_in_repo(repo, "src-tauri/Cargo.toml");
    if has_root_cargo || has_tauri_cargo {
        // Touch-read capped to enforce the 64 KiB manifest rule on unreadable/special entries.
        let root_ok = has_root_cargo && read_manifest_capped(repo, "Cargo.toml").is_some();
        let tauri_ok =
            has_tauri_cargo && read_manifest_capped(repo, "src-tauri/Cargo.toml").is_some();
        if root_ok || tauri_ok {
            stacks.push("rust".to_string());
            let use_tauri_manifest = tauri_ok && !root_ok;
            let suffix = if use_tauri_manifest {
                " --manifest-path src-tauri/Cargo.toml"
            } else {
                ""
            };
            let source = if use_tauri_manifest {
                "src-tauri/Cargo.toml"
            } else {
                "Cargo.toml"
            };
            scripts.push(ConsoleScriptSuggestion {
                command: format!("cargo check{suffix}"),
                label: "Cargo check".to_string(),
                source: source.to_string(),
                kind: "verify".to_string(),
                long_running: false,
            });
            scripts.push(ConsoleScriptSuggestion {
                command: format!("cargo test{suffix}"),
                label: "Cargo test".to_string(),
                source: source.to_string(),
                kind: "test".to_string(),
                long_running: false,
            });
            scripts.push(ConsoleScriptSuggestion {
                command: format!("cargo clippy --all-targets{suffix}"),
                label: "Cargo clippy".to_string(),
                source: source.to_string(),
                kind: "lint".to_string(),
                long_running: false,
            });
        }
    }

    if regular_file_in_repo(repo, "go.mod") && read_manifest_capped(repo, "go.mod").is_some() {
        stacks.push("go".to_string());
        scripts.push(ConsoleScriptSuggestion {
            command: "go test ./...".to_string(),
            label: "Go test".to_string(),
            source: "go.mod".to_string(),
            kind: "test".to_string(),
            long_running: false,
        });
        scripts.push(ConsoleScriptSuggestion {
            command: "go vet ./...".to_string(),
            label: "Go vet".to_string(),
            source: "go.mod".to_string(),
            kind: "verify".to_string(),
            long_running: false,
        });
        scripts.push(ConsoleScriptSuggestion {
            command: "go build ./...".to_string(),
            label: "Go build".to_string(),
            source: "go.mod".to_string(),
            kind: "build".to_string(),
            long_running: false,
        });
    }

    let pyproject_text = if regular_file_in_repo(repo, "pyproject.toml") {
        read_manifest_capped(repo, "pyproject.toml")
    } else {
        None
    };
    let has_pytest_ini = regular_file_in_repo(repo, "pytest.ini")
        && read_manifest_capped(repo, "pytest.ini").is_some();
    let has_requirements = regular_file_in_repo(repo, "requirements.txt")
        && read_manifest_capped(repo, "requirements.txt").is_some();

    if pyproject_text.is_some() || has_pytest_ini || has_requirements {
        stacks.push("python".to_string());
        let has_uv = regular_file_in_repo(repo, "uv.lock");
        let py_source = if pyproject_text.is_some() {
            "pyproject.toml"
        } else if has_pytest_ini {
            "pytest.ini"
        } else {
            "requirements.txt"
        };
        scripts.push(ConsoleScriptSuggestion {
            command: if has_uv {
                "uv run pytest".to_string()
            } else {
                "pytest".to_string()
            },
            label: "Pytest".to_string(),
            source: py_source.to_string(),
            kind: "test".to_string(),
            long_running: false,
        });
        if pyproject_text
            .as_deref()
            .is_some_and(|text| text.contains("[tool.ruff]"))
        {
            scripts.push(ConsoleScriptSuggestion {
                command: "ruff check .".to_string(),
                label: "Ruff check".to_string(),
                source: "pyproject.toml".to_string(),
                kind: "lint".to_string(),
                long_running: false,
            });
        }
    }

    if let Some(makefile_text) = read_manifest_capped(repo, "Makefile") {
        scripts.extend(parse_taskfile_targets(&makefile_text, "make", "Makefile"));
    }
    let justfile_rel = if regular_file_in_repo(repo, "justfile") {
        Some("justfile")
    } else if regular_file_in_repo(repo, "Justfile") {
        Some("Justfile")
    } else {
        None
    };
    if let Some(rel) = justfile_rel {
        if let Some(just_text) = read_manifest_capped(repo, rel) {
            scripts.extend(parse_taskfile_targets(&just_text, "just", rel));
        }
    }

    (stacks, package_manager, scripts)
}

fn parse_package_json_manifest(repo: &Path) -> (String, Vec<ConsoleScriptSuggestion>) {
    let Some(text) = read_manifest_capped(repo, "package.json") else {
        return (js_package_manager(repo, None).to_string(), Vec::new());
    };
    let parsed: serde_json::Value = match serde_json::from_str(text.trim_start_matches('\u{feff}'))
    {
        Ok(val) => val,
        Err(_) => return (js_package_manager(repo, None).to_string(), Vec::new()),
    };

    let pm = js_package_manager(repo, Some(&parsed)).to_string();

    let Some(scripts_obj) = parsed.get("scripts").and_then(|v| v.as_object()) else {
        return (pm, Vec::new());
    };

    let mut items: Vec<(u8, String, ConsoleScriptSuggestion)> = Vec::new();
    for name in scripts_obj.keys() {
        let trimmed = name.trim();
        if !is_safe_script_name(trimmed) {
            continue;
        }
        let (kind, long_running) = classify_script_kind(trimmed);
        let rank = script_kind_rank(kind);
        let command = if pm == "npm" && trimmed == "test" {
            "npm test".to_string()
        } else {
            format!("{pm} run {trimmed}")
        };
        items.push((
            rank,
            trimmed.to_string(),
            ConsoleScriptSuggestion {
                command,
                label: trimmed.to_string(),
                source: "package.json".to_string(),
                kind: kind.to_string(),
                long_running,
            },
        ));
    }

    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let scripts = items
        .into_iter()
        .take(MAX_PACKAGE_SCRIPTS)
        .map(|(_, _, suggestion)| suggestion)
        .collect();
    (pm, scripts)
}

/// The package manager a JavaScript checkout uses: the one `package.json`
/// declares, then the one its lockfile belongs to, then npm.
pub(crate) fn js_package_manager(
    repo: &Path,
    manifest: Option<&serde_json::Value>,
) -> &'static str {
    manifest
        .and_then(|pkg| pkg.get("packageManager"))
        .and_then(|v| v.as_str())
        .and_then(parse_package_manager_field)
        .or_else(|| detect_js_lockfile_pm(repo))
        .unwrap_or("npm")
}

fn parse_package_manager_field(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("bun@") || lower == "bun" {
        Some("bun")
    } else if lower.starts_with("pnpm@") || lower == "pnpm" {
        Some("pnpm")
    } else if lower.starts_with("yarn@") || lower == "yarn" {
        Some("yarn")
    } else if lower.starts_with("npm@") || lower == "npm" {
        Some("npm")
    } else {
        None
    }
}

fn detect_js_lockfile_pm(repo: &Path) -> Option<&'static str> {
    if regular_file_in_repo(repo, "bun.lock") || regular_file_in_repo(repo, "bun.lockb") {
        Some("bun")
    } else if regular_file_in_repo(repo, "pnpm-lock.yaml") {
        Some("pnpm")
    } else if regular_file_in_repo(repo, "yarn.lock") {
        Some("yarn")
    } else if regular_file_in_repo(repo, "package-lock.json") {
        Some("npm")
    } else {
        None
    }
}

fn is_safe_script_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(
                    c,
                    '\'' | '"'
                        | ';'
                        | '&'
                        | '|'
                        | '$'
                        | '`'
                        | '\\'
                        | '<'
                        | '>'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                )
        })
}

fn classify_script_kind(name: &str) -> (&'static str, bool) {
    let lower = name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split([':', '-', '_', '.'])
        .filter(|t| !t.is_empty())
        .collect();
    let has_any = |candidates: &[&str]| tokens.iter().any(|t| candidates.contains(t));

    if has_any(&["dev", "start", "watch", "preview", "serve"]) {
        ("dev", true)
    } else if has_any(&["verify", "check", "typecheck", "ci"]) {
        ("verify", false)
    } else if has_any(&["test"]) {
        ("test", false)
    } else if has_any(&["lint", "format", "fmt"]) {
        ("lint", false)
    } else if has_any(&["build", "compile"]) {
        ("build", false)
    } else {
        ("script", false)
    }
}

fn script_kind_rank(kind: &str) -> u8 {
    match kind {
        "verify" => 0,
        "test" => 1,
        "lint" => 2,
        "build" => 3,
        "dev" => 4,
        _ => 5,
    }
}

fn parse_taskfile_targets(text: &str, runner: &str, source: &str) -> Vec<ConsoleScriptSuggestion> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(target) = parse_top_level_target(line) else {
            continue;
        };
        if !seen.insert(target.to_string()) {
            continue;
        }
        let (kind, long_running) = classify_script_kind(target);
        out.push(ConsoleScriptSuggestion {
            command: format!("{runner} {target}"),
            label: target.to_string(),
            source: source.to_string(),
            kind: kind.to_string(),
            long_running,
        });
        if out.len() >= MAX_TASKFILE_TARGETS {
            break;
        }
    }
    out
}

fn parse_top_level_target(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let first = *bytes.first()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut idx = 1;
    while idx < bytes.len() {
        let b = bytes[idx];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            idx += 1;
        } else {
            break;
        }
    }
    if bytes.get(idx) != Some(&b':') {
        return None;
    }
    // Exclude Make/Just assignments like `FOO:=bar` or `FOO::=bar`.
    if matches!(bytes.get(idx + 1), Some(b'=')) {
        return None;
    }
    Some(&line[..idx])
}

fn collect_git_state(repo: &Path, repo_str: &str) -> ConsoleGitState {
    let mut state = ConsoleGitState::default();

    if let Ok((status_text, _)) = git_text_capped_shared(
        repo,
        &["status", "--porcelain=v2", "--branch"],
        MAX_STATUS_BYTES,
    ) {
        parse_porcelain_v2_status(&status_text, &mut state);
    }

    if let Ok((stash_text, _)) = git_text_capped_shared(repo, &["stash", "list"], MAX_STASH_BYTES) {
        state.stash_count = stash_text.lines().filter(|l| !l.trim().is_empty()).count();
    }

    if let Ok(Some(op)) = repo_op::detect_kind(repo) {
        state.operation = Some(
            match op {
                OperationKind::Merge | OperationKind::SquashMerge => "merge",
                OperationKind::Rebase | OperationKind::RebaseApply => "rebase",
                OperationKind::ApplyMailbox => "am",
                OperationKind::CherryPick => "cherry-pick",
                OperationKind::Revert => "revert",
                OperationKind::Bisect => "bisect",
            }
            .to_string(),
        );
    }

    if let Ok(worktrees) = list_worktrees_scanned(repo_str, ScanDepth::Dirty) {
        state.worktree_count = worktrees.len();
        state.dirty_worktrees = worktrees
            .iter()
            .filter(|wt| wt.dirty_files.unwrap_or(0) > 0)
            .count();
    }

    state
}

fn parse_porcelain_v2_status(text: &str, state: &mut ConsoleGitState) {
    state.ok = true;
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            let trimmed = head.trim();
            if trimmed == "(detached)" {
                state.detached = true;
                state.branch = None;
            } else if !trimmed.is_empty() {
                state.detached = false;
                state.branch = Some(trimmed.to_string());
            }
            continue;
        }
        if let Some(ab) = line.strip_prefix("# branch.ab ") {
            for token in ab.split_whitespace() {
                if let Some(a) = token.strip_prefix('+') {
                    if let Ok(val) = a.parse::<i64>() {
                        state.ahead = Some(val);
                    }
                } else if let Some(b) = token.strip_prefix('-') {
                    if let Ok(val) = b.parse::<i64>() {
                        state.behind = Some(val);
                    }
                }
            }
            continue;
        }
        if line.starts_with("1 ") || line.starts_with("2 ") {
            if let Some(xy) = line.split_whitespace().nth(1) {
                let bytes = xy.as_bytes();
                if bytes.len() >= 2 {
                    if bytes[0] != b'.' && bytes[0] != b'?' {
                        state.staged += 1;
                    }
                    if bytes[1] != b'.' && bytes[1] != b'?' {
                        state.unstaged += 1;
                    }
                }
            }
        } else if line.starts_with("u ") {
            state.conflicted += 1;
        } else if line.starts_with("? ") {
            state.untracked += 1;
        }
    }
}

fn collect_code_map_state(repo: &Path, repo_str: &str) -> ConsoleCodeMapState {
    let status = crate::codeintel::status(repo_str);
    let has_state_dir = repo.join(".devcouncil").is_dir() || repo.join(".devmap").is_dir();
    let available = status.available || has_state_dir;
    let ready = status.available && status.generation_id.is_some();
    let fresh = ready && status.is_fresh == Some(true);
    ConsoleCodeMapState {
        available,
        ready,
        fresh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::PolicyStatus;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        crate::test_support::pin_git(&mut cmd);
        let out = cmd
            .args([
                "-c",
                "user.name=Console Context Test",
                "-c",
                "user.email=console-test@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .output_locked()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_trusted_repo() -> (TempDir, String) {
        let dir = TempDir::new().expect("tempdir");
        git(dir.path(), &["init", "-b", "main"]);
        fs::write(dir.path().join("README.md"), "# demo\n").unwrap();
        git(dir.path(), &["add", "README.md"]);
        git(dir.path(), &["commit", "-m", "initial commit"]);
        crate::test_support::trust_repo(dir.path());
        let canon = dir.path().canonicalize().expect("canonicalize");
        (dir, canon.to_string_lossy().into_owned())
    }

    #[test]
    fn package_json_detects_pm_from_field_lockfiles_and_classifies_scripts() {
        let (dir, repo_str) = init_trusted_repo();
        fs::write(
            dir.path().join("package.json"),
            r#"{
  "name": "demo",
  "packageManager": "bun@1.4.2",
  "scripts": {
    "dev": "vite",
    "build": "vite build",
    "test": "vitest run",
    "typecheck": "tsc --noEmit",
    "lint": "eslint .",
    "format": "prettier --check .",
    "custom": "echo hi"
  }
}"#,
        )
        .unwrap();

        let ctx = collect_console_context(&repo_str).expect("collect context");
        assert_eq!(ctx.stacks, vec!["node"]);
        assert_eq!(ctx.package_manager.as_deref(), Some("bun"));
        assert_eq!(ctx.scripts[0].command, "bun run typecheck");
        assert_eq!(ctx.scripts[0].kind, "verify");
        assert_eq!(ctx.scripts[1].command, "bun run test");
        assert_eq!(ctx.scripts[1].kind, "test");

        let dev = ctx
            .scripts
            .iter()
            .find(|s| s.label == "dev")
            .expect("dev script");
        assert_eq!(dev.kind, "dev");
        assert!(dev.long_running);

        let lint = ctx
            .scripts
            .iter()
            .find(|s| s.label == "lint")
            .expect("lint script");
        assert_eq!(lint.kind, "lint");
        assert!(!lint.long_running);
    }

    #[test]
    fn package_json_lockfile_detection_and_npm_test_and_cap() {
        let (dir, repo_str) = init_trusted_repo();

        // pnpm via lockfile
        fs::write(dir.path().join("pnpm-lock.yaml"), "lockfileVersion: 9\n").unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"name":"p","scripts":{"test":"vitest"}}"#,
        )
        .unwrap();
        let ctx = collect_console_context(&repo_str).unwrap();
        assert_eq!(ctx.package_manager.as_deref(), Some("pnpm"));
        assert_eq!(ctx.scripts[0].command, "pnpm run test");
        fs::remove_file(dir.path().join("pnpm-lock.yaml")).unwrap();

        // yarn via lockfile
        fs::write(dir.path().join("yarn.lock"), "").unwrap();
        let ctx = collect_console_context(&repo_str).unwrap();
        assert_eq!(ctx.package_manager.as_deref(), Some("yarn"));
        fs::remove_file(dir.path().join("yarn.lock")).unwrap();

        // fallback npm + special `npm test` + 24-script cap
        let mut scripts_map = serde_json::Map::new();
        scripts_map.insert(
            "test".into(),
            serde_json::Value::String("node --test".into()),
        );
        for i in 0..30 {
            scripts_map.insert(
                format!("task-{i:02}"),
                serde_json::Value::String("echo ok".into()),
            );
        }
        let pkg = serde_json::json!({
            "name": "npm-fallback",
            "scripts": scripts_map
        });
        fs::write(
            dir.path().join("package.json"),
            serde_json::to_string(&pkg).unwrap(),
        )
        .unwrap();
        let ctx = collect_console_context(&repo_str).unwrap();
        assert_eq!(ctx.package_manager.as_deref(), Some("npm"));
        assert_eq!(ctx.scripts.len(), 24);
        assert_eq!(ctx.scripts[0].command, "npm test");
        assert_eq!(ctx.scripts[0].kind, "test");
    }

    #[test]
    fn detects_rust_root_vs_src_tauri_go_python_makefile_and_justfile() {
        // 1. src-tauri/Cargo.toml without root Cargo.toml
        let (dir, repo_str) = init_trusted_repo();
        fs::create_dir_all(dir.path().join("src-tauri")).unwrap();
        fs::write(
            dir.path().join("src-tauri/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let ctx = collect_console_context(&repo_str).unwrap();
        assert_eq!(ctx.stacks, vec!["rust"]);
        assert_eq!(
            ctx.scripts
                .iter()
                .map(|s| s.command.as_str())
                .collect::<Vec<_>>(),
            vec![
                "cargo check --manifest-path src-tauri/Cargo.toml",
                "cargo test --manifest-path src-tauri/Cargo.toml",
                "cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml",
            ]
        );

        // 2. Adding root Cargo.toml omits --manifest-path
        fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"src-tauri\"]\n",
        )
        .unwrap();
        // Also add go.mod, pyproject.toml + uv.lock + [tool.ruff], Makefile, justfile
        fs::write(
            dir.path().join("go.mod"),
            "module example.com/demo\ngo 1.24\n",
        )
        .unwrap();
        fs::write(dir.path().join("uv.lock"), "version = 1\n").unwrap();
        fs::write(
            dir.path().join("pyproject.toml"),
            "[project]\nname = \"demo\"\n[tool.ruff]\nline-length = 100\n",
        )
        .unwrap();
        let mut makefile = String::from(".PHONY: test build\nVAR := ignored\n");
        for i in 0..12 {
            makefile.push_str(&format!("target-{i:02}:\n\techo {i}\n"));
        }
        makefile.push_str("_private:\n\techo hidden\n");
        fs::write(dir.path().join("Makefile"), makefile).unwrap();
        fs::write(
            dir.path().join("justfile"),
            "alias t := test\ncheck:\n\tcargo check\ntest:\n\tcargo test\n",
        )
        .unwrap();

        let ctx = collect_console_context(&repo_str).unwrap();
        assert_eq!(ctx.stacks, vec!["rust", "go", "python"]);
        let cmds: Vec<&str> = ctx.scripts.iter().map(|s| s.command.as_str()).collect();
        assert!(cmds.contains(&"cargo check"));
        assert!(cmds.contains(&"cargo test"));
        assert!(cmds.contains(&"cargo clippy --all-targets"));
        assert!(cmds.contains(&"go test ./..."));
        assert!(cmds.contains(&"go vet ./..."));
        assert!(cmds.contains(&"go build ./..."));
        assert!(cmds.contains(&"uv run pytest"));
        assert!(cmds.contains(&"ruff check ."));
        assert!(!cmds.contains(&"make .PHONY"));
        assert!(!cmds.contains(&"make _private"));
        assert!(!cmds.contains(&"make VAR"));
        let make_count = cmds.iter().filter(|c| c.starts_with("make ")).count();
        assert_eq!(make_count, 10);
        assert!(cmds.contains(&"just check"));
        assert!(cmds.contains(&"just test"));
    }

    #[test]
    fn enforces_64kib_manifest_cap_and_python_without_uv() {
        let (dir, repo_str) = init_trusted_repo();
        // Oversized package.json (> 64 KiB) fails JSON parse cleanly without reading unboundedly.
        let huge = format!(
            "{{\"name\":\"huge\",\"pad\":\"{}\"}}",
            "x".repeat(70 * 1024)
        );
        fs::write(dir.path().join("package.json"), huge).unwrap();
        fs::write(dir.path().join("requirements.txt"), "pytest==8.0.0\n").unwrap();

        let ctx = collect_console_context(&repo_str).unwrap();
        assert_eq!(ctx.stacks, vec!["node", "python"]);
        assert!(ctx.scripts.iter().any(|s| s.command == "pytest"));
        assert!(!ctx.scripts.iter().any(|s| s.source == "package.json"));
    }

    #[test]
    fn collects_live_git_state_stashes_worktrees_detached_and_operations() {
        let (dir, repo_str) = init_trusted_repo();

        // Clean initial state
        let ctx = collect_console_context(&repo_str).unwrap();
        assert!(ctx.git.ok);
        assert_eq!(ctx.git.branch.as_deref(), Some("main"));
        assert!(!ctx.git.detached);
        assert_eq!(ctx.git.staged, 0);
        assert_eq!(ctx.git.unstaged, 0);
        assert_eq!(ctx.git.untracked, 0);
        assert_eq!(ctx.git.conflicted, 0);
        assert_eq!(ctx.git.stash_count, 0);
        assert_eq!(ctx.git.operation, None);
        assert_eq!(ctx.git.worktree_count, 1);
        assert_eq!(ctx.git.dirty_worktrees, 0);
        assert!(!ctx.code_map.available);
        assert!(!ctx.code_map.ready);
        assert!(!ctx.code_map.fresh);

        // Create staged, unstaged, untracked, and stash
        fs::write(dir.path().join("stashed.txt"), "stash me\n").unwrap();
        git(dir.path(), &["add", "stashed.txt"]);
        git(dir.path(), &["stash", "push", "-m", "wip"]);

        fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
        git(dir.path(), &["add", "staged.txt"]);
        fs::write(dir.path().join("README.md"), "# changed\n").unwrap();
        fs::write(dir.path().join("untracked.txt"), "new\n").unwrap();

        // Add a dirty linked worktree
        let wt_parent = TempDir::new().unwrap();
        let wt_path = wt_parent.path().join("wt-dirty");
        git(
            dir.path(),
            &[
                "worktree",
                "add",
                "-b",
                "feature",
                wt_path.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&wt_path);
        fs::write(wt_path.join("dirty.txt"), "dirty\n").unwrap();

        // Simulate in-progress merge marker and .devcouncil dir
        let head_oid = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_string();
        fs::write(dir.path().join(".git/MERGE_HEAD"), format!("{head_oid}\n")).unwrap();
        fs::create_dir_all(dir.path().join(".devcouncil")).unwrap();

        let ctx = collect_console_context(&repo_str).unwrap();
        assert!(ctx.git.ok);
        assert_eq!(ctx.git.staged, 1);
        assert_eq!(ctx.git.unstaged, 1);
        assert_eq!(ctx.git.untracked, 1);
        assert_eq!(ctx.git.stash_count, 1);
        assert_eq!(ctx.git.operation.as_deref(), Some("merge"));
        assert_eq!(ctx.git.worktree_count, 2);
        assert_eq!(ctx.git.dirty_worktrees, 2);
        assert!(ctx.code_map.available);
        assert!(!ctx.code_map.ready);
        assert!(!ctx.code_map.fresh);

        // Clean up MERGE_HEAD and test detached HEAD
        fs::remove_file(dir.path().join(".git/MERGE_HEAD")).unwrap();
        git(dir.path(), &["checkout", "--detach", "HEAD"]);
        let detached_ctx = collect_console_context(&repo_str).unwrap();
        assert!(detached_ctx.git.detached);
        assert_eq!(detached_ctx.git.branch, None);
    }

    #[test]
    fn parses_porcelain_v2_ahead_behind_and_conflicts() {
        let mut state = ConsoleGitState::default();
        parse_porcelain_v2_status(
            "# branch.oid abcdef\n\
             # branch.head main\n\
             # branch.upstream origin/main\n\
             # branch.ab +2 -5\n\
             1 M. N... 100644 100644 100644 a b src/staged.rs\n\
             1 .M N... 100644 100644 100644 a b src/unstaged.rs\n\
             1 MM N... 100644 100644 100644 a b src/both.rs\n\
             u UU N... 100644 100644 100644 100644 a b c src/conflict.rs\n\
             ? new.txt\n",
            &mut state,
        );
        assert!(state.ok);
        assert_eq!(state.branch.as_deref(), Some("main"));
        assert!(!state.detached);
        assert_eq!(state.ahead, Some(2));
        assert_eq!(state.behind, Some(5));
        assert_eq!(state.staged, 2);
        assert_eq!(state.unstaged, 2);
        assert_eq!(state.conflicted, 1);
        assert_eq!(state.untracked, 1);
    }

    #[test]
    fn preview_terminal_policy_returns_none_for_non_git_and_writes_no_ledger_rows() {
        let (dir, repo_str) = init_trusted_repo();

        // Empty args -> None
        assert!(preview_terminal_policy(&repo_str, &[])
            .expect("empty preview")
            .is_none());

        // Non-git command -> None
        let cargo_args = vec!["cargo".to_string(), "test".to_string()];
        assert!(preview_terminal_policy(&repo_str, &cargo_args)
            .expect("non-git preview")
            .is_none());

        // Control characters rejected by argv bounds
        let bad_args = vec!["git".to_string(), "status\n".to_string()];
        assert!(preview_terminal_policy(&repo_str, &bad_args).is_err());

        // Git command returns Some(verdict) and opens zero ledger write handles
        let writes_before = crate::ledger::tests_support::write_opens();
        let git_args = vec!["/usr/bin/GIT".to_string(), "status".to_string()];
        let verdict = preview_terminal_policy(&repo_str, &git_args)
            .expect("git preview")
            .expect("some verdict for git");
        let writes_after = crate::ledger::tests_support::write_opens();
        assert_eq!(
            writes_after, writes_before,
            "policy preview must never open the ledger for writing"
        );
        assert_eq!(verdict.target, "git status");
        assert!(matches!(
            verdict.status,
            PolicyStatus::Allowed
                | PolicyStatus::Demoted
                | PolicyStatus::Granted
                | PolicyStatus::Widened
                | PolicyStatus::Degraded
                | PolicyStatus::Warned
                | PolicyStatus::Blocked
                | PolicyStatus::Unchecked
        ));
        drop(dir);
    }
}
