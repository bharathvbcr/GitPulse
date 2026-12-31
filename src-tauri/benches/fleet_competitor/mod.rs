// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native Rust local OSS competitor runner for `fleet_coordination`.
//!
//! Executes plain-Git and locally installed free/open-source plain-Git
//! multi-branch or worktree tools (`git-town`, `wt`, `gtr`) directly from the
//! Rust benchmark process so every arm is measured with identical
//! `RUSAGE_SELF + RUSAGE_CHILDREN` CPU accounting, `process_rss_kib()`, and
//! `dir_size_bytes()` telemetry — with zero Node.js wrapper overhead.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use waylode_lib::procguard::LockedSpawn;

use crate::common::{
    commit, cpu_count, cpu_delta_ms, cpu_snapshot, dir_size_bytes, host_snapshot, process_rss_kib,
    runner_class, Row,
};

pub const SUPPORTED_COMPETITOR_TOOLS: [&str; 3] = ["git-town", "wt", "gtr"];
pub const EXCLUDED_NON_GIT_VCS_TOOLS: [&str; 1] = ["jj"];

/// A locally probed OSS CLI tool.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DetectedTool {
    pub id: String,
    pub name: String,
    pub bin: String,
    pub license: String,
    pub plain_git_compatible: bool,
    pub version: Option<String>,
}

/// Supported local plain-Git competitor arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompetitorTool {
    PlainGit,
    GitTown,
    Wt,
    Gtr,
}

impl CompetitorTool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlainGit => "plain-git",
            Self::GitTown => "git-town",
            Self::Wt => "wt",
            Self::Gtr => "gtr",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::PlainGit => "plain_git",
            Self::GitTown => "git_town",
            Self::Wt => "wt",
            Self::Gtr => "gtr",
        }
    }
}

/// Resolved competitor tool selection for a fleet benchmark run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSelection {
    pub tool: CompetitorTool,
    pub requested: String,
    pub fallback: bool,
    pub missing_tools: Vec<String>,
    pub version: Option<String>,
}

/// Measured outcome of a single competitor landing round.
#[derive(Debug, Clone)]
pub struct CompetitorOutcome {
    pub tool: CompetitorTool,
    pub elapsed: Duration,
    pub setup_steps: u64,
    pub landed_branches: u64,
    pub lost_or_conflicting_work: u64,
    pub collisions_caught_before_landing: u64,
    /// `None` where the platform cannot measure it.
    pub cpu_ms: Option<f64>,
    pub rss_kib: Option<f64>,
    pub disk_bytes: u64,
}

/// Probes whether a free local OSS CLI binary is installed on `PATH`.
pub fn probe_local_tool(bin: &str) -> Option<String> {
    let out = Command::new(bin).arg("--version").output_locked().ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let raw = if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Some(
        raw.lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .unwrap_or("installed")
            .to_string(),
    )
}

/// Discovers free/open-source local multi-branch/worktree tools on `PATH`.
/// Non-Git VCS tools (`jj`) are recorded for visibility with
/// `plain_git_compatible: false` and excluded from execution.
pub fn discover_fleet_oss_tools() -> Vec<DetectedTool> {
    let candidates = [
        ("git", "Plain Git", "git", "GPL-2.0 (OSS)", true),
        ("jj", "Jujutsu (jj)", "jj", "Apache-2.0 (OSS)", false),
        ("git-town", "Git Town", "git-town", "MIT (OSS)", true),
        ("gtr", "git-worktree-runner (gtr)", "gtr", "MIT (OSS)", true),
        ("wt", "worktrunk (wt)", "wt", "MIT (OSS)", true),
    ];
    candidates
        .into_iter()
        .map(
            |(id, name, bin, license, plain_git_compatible)| DetectedTool {
                id: id.to_string(),
                name: name.to_string(),
                bin: bin.to_string(),
                license: license.to_string(),
                plain_git_compatible,
                version: probe_local_tool(bin),
            },
        )
        .collect()
}

/// Resolves `--competitor <git-town|gtr|wt|plain-git|auto>` against locally
/// discovered plain-Git OSS tools. Excludes non-Git VCS tools such as `jj`.
pub fn select_competitor_tool(
    requested: &str,
    tools: &[DetectedTool],
) -> Result<ToolSelection, String> {
    let norm = {
        let trimmed = requested.trim();
        if trimmed.is_empty() {
            "auto"
        } else {
            trimmed
        }
    };

    if EXCLUDED_NON_GIT_VCS_TOOLS.contains(&norm) {
        return Err(format!(
            "tool '{norm}' is a non-Git VCS and is excluded from plain-Git competitor runs; \
             use one of: git-town, gtr, wt, plain-git, auto"
        ));
    }

    let find = |id: &str| tools.iter().find(|t| t.id == id);
    let missing_tools: Vec<String> = SUPPORTED_COMPETITOR_TOOLS
        .iter()
        .filter(|&&id| find(id).and_then(|t| t.version.as_ref()).is_none())
        .map(|&id| id.to_string())
        .collect();

    if norm == "plain-git" {
        return Ok(ToolSelection {
            tool: CompetitorTool::PlainGit,
            requested: norm.to_string(),
            fallback: false,
            missing_tools,
            version: find("git").and_then(|t| t.version.clone()),
        });
    }

    if norm == "auto" {
        for &id in &SUPPORTED_COMPETITOR_TOOLS {
            if let Some(found) = find(id) {
                if found.plain_git_compatible && found.version.is_some() {
                    let tool = match id {
                        "git-town" => CompetitorTool::GitTown,
                        "wt" => CompetitorTool::Wt,
                        "gtr" => CompetitorTool::Gtr,
                        _ => unreachable!(),
                    };
                    return Ok(ToolSelection {
                        tool,
                        requested: norm.to_string(),
                        fallback: false,
                        missing_tools,
                        version: found.version.clone(),
                    });
                }
            }
        }
        return Ok(ToolSelection {
            tool: CompetitorTool::PlainGit,
            requested: norm.to_string(),
            fallback: true,
            missing_tools,
            version: find("git").and_then(|t| t.version.clone()),
        });
    }

    let tool = match norm {
        "git-town" => CompetitorTool::GitTown,
        "wt" => CompetitorTool::Wt,
        "gtr" => CompetitorTool::Gtr,
        _ => {
            return Err(format!(
                "unsupported competitor tool '{norm}'; expected one of: git-town, gtr, wt, plain-git, auto"
            ));
        }
    };

    let Some(entry) = find(norm) else {
        return Err(format!(
            "requested plain-Git OSS tool '{norm}' is not installed on PATH (missing: {norm})"
        ));
    };
    if entry.version.is_none() {
        return Err(format!(
            "requested plain-Git OSS tool '{norm}' is not installed on PATH (missing: {norm})"
        ));
    }

    Ok(ToolSelection {
        tool,
        requested: norm.to_string(),
        fallback: false,
        missing_tools,
        version: entry.version.clone(),
    })
}

fn apply_git_identity(cmd: &mut Command) -> &mut Command {
    cmd.env("GIT_AUTHOR_NAME", "Fleet Bench")
        .env("GIT_AUTHOR_EMAIL", "fleet@example.com")
        .env("GIT_COMMITTER_NAME", "Fleet Bench")
        .env("GIT_COMMITTER_EMAIL", "fleet@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
}

fn git_run(cwd: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    apply_git_identity(&mut cmd);
    let out = cmd.output_locked().expect("spawn git");
    assert!(
        out.status.success(),
        "git {} failed in {}: {}",
        args.join(" "),
        cwd.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

struct ScratchClone {
    root: tempfile::TempDir,
    repo: PathBuf,
    xdg_config: PathBuf,
}

/// Prepares an isolated local scratch clone of `repo_dir` containing
/// `target_branch` and all `fleet/b*` branches without checked-out worktrees,
/// so external plain-Git branch/worktree tools (`git-town`, `wt`, `gtr`) can
/// operate freely without mutating `repo_dir`'s worktrees across rounds.
fn create_scratch_clone(repo_dir: &Path, target_branch: &str) -> ScratchClone {
    let root = tempfile::Builder::new()
        .prefix("fleet-comp-scratch-")
        .tempdir()
        .expect("create fleet competitor scratch dir");
    let repo = root.path().join("repo");
    let xdg_config = root.path().join("xdg-config");
    std::fs::create_dir_all(&xdg_config).expect("create xdg-config dir");

    let repo_src = repo_dir.to_str().expect("repo_dir utf-8");
    let repo_dst = repo.to_str().expect("scratch repo utf-8");
    git_run(root.path(), &["clone", "--local", "-q", repo_src, repo_dst]);
    let target_refspec = format!("refs/heads/{target_branch}:refs/heads/{target_branch}");
    git_run(
        &repo,
        &[
            "fetch",
            "-q",
            "origin",
            "refs/heads/fleet/*:refs/heads/fleet/*",
            &target_refspec,
        ],
    );
    git_run(&repo, &["remote", "remove", "origin"]);
    git_run(&repo, &["config", "user.name", "Fleet Bench"]);
    git_run(&repo, &["config", "user.email", "fleet@example.com"]);
    git_run(&repo, &["config", "commit.gpgsign", "false"]);
    git_run(&repo, &["config", "gc.auto", "0"]);
    git_run(&repo, &["checkout", "-q", target_branch]);

    ScratchClone {
        root,
        repo,
        xdg_config,
    }
}

fn sync_target_ref_back(repo_dir: &Path, scratch_repo: &Path, target_branch: &str) {
    let target_refspec = format!("refs/heads/{target_branch}:refs/heads/{target_branch}");
    let scratch_str = scratch_repo.to_str().expect("scratch repo utf-8");
    git_run(
        repo_dir,
        &["fetch", "-q", scratch_str, &target_refspec, "--force"],
    );
}

fn run_tool_cmd(bin: &str, args: &[&str], cwd: &Path, xdg_config: &Path) -> std::process::Output {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .env("XDG_CONFIG_HOME", xdg_config)
        .env("GIT_EDITOR", "true")
        .env("EDITOR", "true");
    apply_git_identity(&mut cmd);
    cmd.output_locked()
        .unwrap_or_else(|e| panic!("failed to spawn {bin} {}: {e}", args.join(" ")))
}

fn branch_names_for_scale(branches: usize) -> Vec<String> {
    (0..branches).map(|i| format!("fleet/b{i:03}")).collect()
}

/// Executes sequential cumulative plain-Git landing on `repo_dir` across
/// `branches` `fleet/b{i:03}` branches onto `refs/heads/<target_branch>`.
pub fn run_plain_git_landing(
    repo_dir: &Path,
    branches: usize,
    target_branch: &str,
) -> CompetitorOutcome {
    let target_ref = format!("refs/heads/{target_branch}");
    let mut current_tip = git_run(repo_dir, &["rev-parse", &target_ref])
        .trim()
        .to_string();
    let branch_names = branch_names_for_scale(branches);
    let tip_shas: Vec<String> = branch_names
        .iter()
        .map(|b| git_run(repo_dir, &["rev-parse", b]).trim().to_string())
        .collect();

    let cpu_before = cpu_snapshot();
    let started = Instant::now();

    let mut landed = 0u64;
    let mut conflicts = 0u64;
    for (branch, sha) in branch_names.iter().zip(&tip_shas) {
        let merge_out = Command::new("git")
            .args([
                "merge-tree",
                "--write-tree",
                "--no-messages",
                &current_tip,
                sha,
            ])
            .current_dir(repo_dir)
            .output_locked()
            .expect("spawn git merge-tree");
        if merge_out.status.success() {
            let stdout = String::from_utf8_lossy(&merge_out.stdout);
            let tree_oid = stdout
                .lines()
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .expect("tree oid from merge-tree");
            let msg = format!("merge {branch} into {target_branch}");
            let new_tip = git_run(
                repo_dir,
                &[
                    "commit-tree",
                    tree_oid,
                    "-p",
                    &current_tip,
                    "-p",
                    sha,
                    "-m",
                    &msg,
                ],
            )
            .trim()
            .to_string();
            git_run(
                repo_dir,
                &["update-ref", &target_ref, &new_tip, &current_tip],
            );
            current_tip = new_tip;
            landed += 1;
        } else {
            conflicts += 1;
        }
    }

    let elapsed = started.elapsed();
    let cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());
    let rss_kib = process_rss_kib();
    let disk_bytes = repo_dir.parent().map_or(0, dir_size_bytes);

    CompetitorOutcome {
        tool: CompetitorTool::PlainGit,
        elapsed,
        setup_steps: (branches as u64) * 2,
        landed_branches: landed,
        lost_or_conflicting_work: conflicts,
        collisions_caught_before_landing: 0,
        cpu_ms,
        rss_kib,
        disk_bytes,
    }
}

/// Executes real `git-town` (`git-town ship`) landing on an isolated scratch
/// clone of `repo_dir` across `branches` `fleet/b{i:03}` branches onto
/// `target_branch`.
pub fn run_git_town_landing(
    repo_dir: &Path,
    branches: usize,
    target_branch: &str,
) -> CompetitorOutcome {
    let branch_names = branch_names_for_scale(branches);
    let scratch = create_scratch_clone(repo_dir, target_branch);

    git_run(
        &scratch.repo,
        &["config", "git-town.main-branch", target_branch],
    );
    git_run(&scratch.repo, &["config", "git-town.offline", "true"]);
    git_run(
        &scratch.repo,
        &["config", "git-town.ship-strategy", "always-merge"],
    );
    git_run(
        &scratch.repo,
        &["config", "git-town.ship-delete-tracking-branch", "false"],
    );
    for branch in &branch_names {
        let key = format!("git-town-branch.{branch}.parent");
        git_run(&scratch.repo, &["config", &key, target_branch]);
    }

    let cpu_before = cpu_snapshot();
    let started = Instant::now();

    let mut landed = 0u64;
    let mut conflicts = 0u64;
    for branch in &branch_names {
        let res = run_tool_cmd(
            "git-town",
            &[
                "ship",
                branch,
                "--non-interactive",
                "--strategy",
                "always-merge",
            ],
            &scratch.repo,
            &scratch.xdg_config,
        );
        if res.status.success() {
            landed += 1;
        } else {
            conflicts += 1;
            let _ = run_tool_cmd(
                "git-town",
                &["status", "reset"],
                &scratch.repo,
                &scratch.xdg_config,
            );
            let _ = run_tool_cmd(
                "git",
                &["merge", "--abort"],
                &scratch.repo,
                &scratch.xdg_config,
            );
            let _ = run_tool_cmd(
                "git",
                &["reset", "--hard", "HEAD"],
                &scratch.repo,
                &scratch.xdg_config,
            );
            let _ = run_tool_cmd(
                "git",
                &["checkout", "-q", target_branch],
                &scratch.repo,
                &scratch.xdg_config,
            );
        }
    }

    let elapsed = started.elapsed();
    let cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());
    let rss_kib = process_rss_kib();
    let disk_bytes = repo_dir
        .parent()
        .map_or(0, dir_size_bytes)
        .saturating_add(dir_size_bytes(scratch.root.path()));

    sync_target_ref_back(repo_dir, &scratch.repo, target_branch);

    CompetitorOutcome {
        tool: CompetitorTool::GitTown,
        elapsed,
        setup_steps: (branches as u64) * 2 + 4,
        landed_branches: landed,
        lost_or_conflicting_work: conflicts,
        collisions_caught_before_landing: 0,
        cpu_ms,
        rss_kib,
        disk_bytes,
    }
}

/// Executes a plain-Git OSS worktree manager (`wt` or `gtr`) on an isolated
/// scratch clone of `repo_dir` across `branches` `fleet/b{i:03}` branches onto
/// `target_branch`.
pub fn run_worktree_manager_landing(
    repo_dir: &Path,
    branches: usize,
    target_branch: &str,
    tool: CompetitorTool,
) -> CompetitorOutcome {
    assert!(
        matches!(tool, CompetitorTool::Wt | CompetitorTool::Gtr),
        "expected wt or gtr"
    );
    let branch_names = branch_names_for_scale(branches);
    let scratch = create_scratch_clone(repo_dir, target_branch);

    // `wt merge` requires each source branch to be checked out in a worktree
    // (mirroring Waylode's and plain Git's pre-created worktree fleet).
    let wt_worktrees: Vec<PathBuf> = if tool == CompetitorTool::Wt {
        let wt_root = scratch.root.path().join("wt-worktrees");
        std::fs::create_dir_all(&wt_root).expect("create wt worktrees dir");
        branch_names
            .iter()
            .enumerate()
            .map(|(i, branch)| {
                let path = wt_root.join(format!("b{i:03}"));
                let path_str = path.to_str().expect("worktree path is UTF-8");
                git_run(&scratch.repo, &["worktree", "add", "-q", path_str, branch]);
                path
            })
            .collect()
    } else {
        Vec::new()
    };

    let cpu_before = cpu_snapshot();
    let started = Instant::now();

    let mut landed = 0u64;
    let mut conflicts = 0u64;
    let mut setup_steps = (branches as u64) * 2;

    if tool == CompetitorTool::Wt {
        let _ = run_tool_cmd("wt", &["list"], &scratch.repo, &scratch.xdg_config);
        setup_steps += 1;

        for (branch, wt_dir) in branch_names.iter().zip(wt_worktrees.iter()) {
            let merge_res = run_tool_cmd(
                "wt",
                &[
                    "merge",
                    target_branch,
                    "--branch",
                    branch,
                    "--no-hooks",
                    "--no-remove",
                    "--no-squash",
                ],
                &scratch.repo,
                &scratch.xdg_config,
            );
            if merge_res.status.success() {
                landed += 1;
            } else {
                conflicts += 1;
                let _ = run_tool_cmd("git", &["rebase", "--abort"], wt_dir, &scratch.xdg_config);
                let _ = run_tool_cmd(
                    "git",
                    &["merge", "--abort"],
                    &scratch.repo,
                    &scratch.xdg_config,
                );
                let _ = run_tool_cmd(
                    "git",
                    &["reset", "--hard", "HEAD"],
                    &scratch.repo,
                    &scratch.xdg_config,
                );
                let _ = run_tool_cmd(
                    "git",
                    &["checkout", "-q", target_branch],
                    &scratch.repo,
                    &scratch.xdg_config,
                );
            }
        }
    } else {
        let _ = run_tool_cmd("gtr", &["list"], &scratch.repo, &scratch.xdg_config);
        setup_steps += 1;

        for branch in &branch_names {
            let _ = run_tool_cmd(
                "gtr",
                &["run", branch, "git", "rev-parse", "HEAD"],
                &scratch.repo,
                &scratch.xdg_config,
            );
            let merge_res = run_tool_cmd(
                "git",
                &["merge", "--no-ff", "--no-edit", branch],
                &scratch.repo,
                &scratch.xdg_config,
            );
            if merge_res.status.success() {
                landed += 1;
            } else {
                conflicts += 1;
                let _ = run_tool_cmd(
                    "git",
                    &["merge", "--abort"],
                    &scratch.repo,
                    &scratch.xdg_config,
                );
                let _ = run_tool_cmd(
                    "git",
                    &["reset", "--hard", "HEAD"],
                    &scratch.repo,
                    &scratch.xdg_config,
                );
            }
        }
    }

    let elapsed = started.elapsed();
    let cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());
    let rss_kib = process_rss_kib();
    let disk_bytes = repo_dir
        .parent()
        .map_or(0, dir_size_bytes)
        .saturating_add(dir_size_bytes(scratch.root.path()));

    sync_target_ref_back(repo_dir, &scratch.repo, target_branch);

    CompetitorOutcome {
        tool,
        elapsed,
        setup_steps,
        landed_branches: landed,
        lost_or_conflicting_work: conflicts,
        collisions_caught_before_landing: 0,
        cpu_ms,
        rss_kib,
        disk_bytes,
    }
}

/// Dispatches fleet landing to the selected plain-Git OSS competitor or plain Git.
pub fn run_competitor_landing(
    repo_dir: &Path,
    branches: usize,
    target_branch: &str,
    tool: CompetitorTool,
) -> CompetitorOutcome {
    match tool {
        CompetitorTool::PlainGit => run_plain_git_landing(repo_dir, branches, target_branch),
        CompetitorTool::GitTown => run_git_town_landing(repo_dir, branches, target_branch),
        CompetitorTool::Wt | CompetitorTool::Gtr => {
            run_worktree_manager_landing(repo_dir, branches, target_branch, tool)
        }
    }
}

/// Builds the standalone schema-1 `fleet_competitor` JSON report from the
/// interleaved Waylode and competitor rows.
#[allow(clippy::too_many_arguments)]
pub fn build_competitor_report_json(
    scales: &[usize],
    smoke: bool,
    wall_seconds: f64,
    selection: &ToolSelection,
    tools_detected: &[DetectedTool],
    waylode_rows: &[&Row],
    competitor_rows: &[&Row],
    host_start: Value,
) -> Value {
    let host_end = host_snapshot();
    let (commit_sha, dirty) = commit();
    let mut rows = BTreeMap::<String, Value>::new();
    for row in waylode_rows {
        rows.insert(row.name.clone(), row.to_json());
    }
    for row in competitor_rows {
        rows.insert(row.name.clone(), row.to_json());
    }

    let mut notes = vec![
        "Local zero-paid-account fleet comparator executed natively in Rust inside the interleaved fleet_coordination schedule.".to_string(),
    ];
    if selection.fallback {
        notes.push(format!(
            "No plain-Git OSS competitor binary ({}) was found on PATH; fell back to plain Git (missing: {}).",
            SUPPORTED_COMPETITOR_TOOLS.join(", "),
            selection.missing_tools.join(", ")
        ));
    }

    json!({
        "schema": 1,
        "bench": "fleet_competitor",
        "commit": commit_sha,
        "dirty": dirty,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu_count": cpu_count(),
        "runner_class": runner_class(),
        "smoke": smoke,
        "wall_seconds": wall_seconds,
        "methodology": {
            "scales": scales,
            "paid_accounts_required": 0,
            "requested_tool": selection.requested,
            "selected_tool": selection.tool.as_str(),
            "selected_tool_version": selection.version,
            "fallback_to_plain_git": selection.fallback,
            "missing_tools": selection.missing_tools,
            "excluded_non_git_vcs": EXCLUDED_NON_GIT_VCS_TOOLS,
            "tools_detected": tools_detected,
        },
        "host": {
            "start": host_start,
            "end": host_end,
        },
        "notes": notes,
        "rows": rows,
    })
}

/// Formats a side-by-side Markdown fleet comparison report matching
/// `fleet_competitor_oss.md`.
pub fn render_fleet_markdown(report: &Value) -> String {
    let runner = report["runner_class"].as_str().unwrap_or("unknown");
    let os_name = report["os"].as_str().unwrap_or("unknown");
    let arch = report["arch"].as_str().unwrap_or("unknown");
    let cpus = report["cpu_count"].as_u64().unwrap_or(1);
    let selected_tool = report["methodology"]["selected_tool"]
        .as_str()
        .unwrap_or("plain-git");
    let fallback = report["methodology"]["fallback_to_plain_git"]
        .as_bool()
        .unwrap_or(false);
    let missing = report["methodology"]["missing_tools"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "none".to_string());
    let fallback_note = if fallback {
        format!(" (fallback to plain Git; missing plain-Git OSS tools: {missing})")
    } else {
        String::new()
    };

    let detected_str = report["methodology"]["tools_detected"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|t| {
                    let id = t["id"].as_str().unwrap_or("unknown");
                    let status = t["version"]
                        .as_str()
                        .unwrap_or("not installed / not measured");
                    let compat = if t["plain_git_compatible"].as_bool() == Some(false) {
                        "; excluded non-Git VCS"
                    } else {
                        ""
                    };
                    format!("`{id}` ({status}{compat})")
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();

    let mut lines = vec![
        "### Multi-Agent Fleet Competitor Benchmark (10 / 50 / 100 Branches)".to_string(),
        String::new(),
        format!("- **Host**: `{runner}` ({os_name}/{arch}, {cpus} CPUs)"),
        "- **Paid accounts required**: `0` (local free/OSS tools only)".to_string(),
        format!("- **Selected competitor tool**: `{selected_tool}`{fallback_note}"),
        format!("- **Detected local OSS tools**: {detected_str}"),
        String::new(),
        "| Row | n | min (ms) | p95 (ms) | noise floor (ms) | setup steps | landed | conflicts | pre-land collisions | cpu (ms) | rss (KiB) | disk (bytes) |".to_string(),
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |".to_string(),
    ];

    let fmt_ms = |v: Option<f64>| match v {
        Some(n) => format!("{:.2}", n / 1e6),
        None => "—".to_string(),
    };
    let fmt_num = |v: Option<f64>, decimals: usize| match v {
        Some(n) => format!("{n:.decimals$}"),
        None => "—".to_string(),
    };
    // `null` or absent: this run has no reading, which is not a reading of zero.
    let fmt_measured = |v: &Value, decimals: usize| match v {
        Value::Null => "not measured".to_string(),
        v => fmt_num(v.as_f64(), decimals),
    };
    let fmt_u64 = |v: Option<u64>| match v {
        Some(n) => n.to_string(),
        None => "—".to_string(),
    };

    if let Some(rows) = report["rows"].as_object() {
        for (name, row) in rows {
            let n = fmt_u64(row["n"].as_u64());
            let min_ms = fmt_ms(row["min_ns"].as_f64());
            let p95_ms = fmt_ms(row["p95_ns"].as_f64());
            let nf_ms = fmt_ms(row["metrics"]["noise_floor_ns"].as_f64());
            let setup_steps = fmt_u64(row["counters"]["setup_steps"].as_u64());
            let landed = fmt_u64(row["counters"]["landed_branches"].as_u64());
            let conflicts = fmt_u64(row["counters"]["lost_or_conflicting_work"].as_u64());
            let pre_land = fmt_u64(row["counters"]["collisions_caught_before_landing"].as_u64());
            let cpu_ms = fmt_measured(&row["metrics"]["cpu_ms"], 2);
            let rss_kib = fmt_measured(&row["metrics"]["rss_kib"], 0);
            let disk_bytes = fmt_num(row["metrics"]["disk_bytes"].as_f64(), 0);

            lines.push(format!(
                "| `{name}` | {n} | {min_ms} | {p95_ms} | {nf_ms} | {setup_steps} | {landed} | {conflicts} | {pre_land} | {cpu_ms} | {rss_kib} | {disk_bytes} |"
            ));
        }
    }

    lines.push(String::new());
    format!("{}\n", lines.join("\n"))
}

/// Writes `fleet_competitor_oss.json` and/or `fleet_competitor_oss.md` to disk.
pub fn write_competitor_reports(
    json_path: Option<&Path>,
    markdown_path: Option<&Path>,
    report: &Value,
) {
    if let Some(path) = json_path {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create competitor JSON output directory");
        }
        std::fs::write(
            path,
            serde_json::to_string_pretty(report).expect("competitor report serializes") + "\n",
        )
        .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
        println!("comp json: {}", path.display());
    }
    if let Some(path) = markdown_path {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create competitor Markdown output directory");
        }
        let md = render_fleet_markdown(report);
        std::fs::write(path, md)
            .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
        println!("comp md  : {}", path.display());
    }
}
