// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode commit-graph [--repo <path>] [--limit <n>] [--json]` implementation.
//!
//! Executes the headless commit-graph history walk, lane solver, and binary
//! wire encoder directly via `crate::engine::git_reader` and `crate::graph` so
//! `scripts/bench-competitor-parity.mjs` can benchmark Waylode's commit-graph
//! pipeline directly beside `git log --topo-order` in both GUI and headless
//! builds.

use crate::engine::git_reader::GitReader;
use crate::graph::{
    encode_solved_graph_binary, GraphPayloadMeta, LaneSolver, MainlineHint, RefScope,
};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_LIMIT: usize = 2_000;

#[derive(Debug, Serialize)]
pub struct WaylodeCommitGraphReport {
    pub ok: bool,
    pub repo: Option<String>,
    pub limit: usize,
    pub rows: usize,
    pub has_more: bool,
    pub wire_bytes: usize,
    pub error: Option<String>,
}

fn absolutize(raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?
            .join(p)
    };
    abs.canonicalize()
        .map_err(|e| format!("cannot access {}: {e}", abs.display()))
}

fn resolve_repo(repo_arg: Option<&str>) -> Result<String, String> {
    let canon = match repo_arg {
        Some(raw) => {
            let abs = absolutize(raw)?;
            let s = abs.to_string_lossy().into_owned();
            crate::engine::git_cli::validate_repo_path(&s)?
        }
        None => {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("failed to read current directory: {e}"))?;
            let root = crate::engine::find_git_root(&cwd)
                .ok_or_else(|| format!("{} is not inside a git repository", cwd.display()))?;
            root.canonicalize()
                .map_err(|e| format!("cannot access {}: {e}", root.display()))?
        }
    };
    Ok(canon.to_string_lossy().into_owned())
}

fn run_graph_pipeline(repo_path: &str, limit: usize) -> Result<(usize, bool, usize), String> {
    let fetch_limit = limit.saturating_add(1);
    let mut commits = GitReader::read_commit_history_paged(
        repo_path,
        0,
        fetch_limit,
        None,
        None,
        RefScope::Named,
    )
    .map_err(|e| e.message().to_string())?;
    let has_more = commits.len() > limit;
    if has_more {
        commits.truncate(limit);
    }
    let solved = LaneSolver::new(12).solve_sparse_with_mainline(commits, &MainlineHint::default());
    let rows = solved.rows.len();
    let meta = GraphPayloadMeta {
        head_id: None,
        refs: Vec::new(),
        has_more,
        warnings: Vec::new(),
        notices: Vec::new(),
        mainline_id: None,
        mainline_name: None,
        graph_token: None,
        unchanged: false,
        window_unchanged: false,
        handle: None,
        total_rows: Some(rows),
        max_lane: None,
        start_row: None,
        boundary_active_lanes: Vec::new(),
        boundary_active_lane_colors: Vec::new(),
        crossing_edges: Vec::new(),
        commit_graph_state: None,
        provisional: false,
    };
    let wire_bytes = encode_solved_graph_binary(&solved, &meta).len();
    Ok((rows, has_more, wire_bytes))
}

pub fn run(repo_arg: Option<&str>, limit: usize, json: bool) -> i32 {
    let report = match resolve_repo(repo_arg) {
        Ok(repo_path) => match run_graph_pipeline(&repo_path, limit) {
            Ok((rows, has_more, wire_bytes)) => WaylodeCommitGraphReport {
                ok: true,
                repo: Some(repo_path),
                limit,
                rows,
                has_more,
                wire_bytes,
                error: None,
            },
            Err(err) => WaylodeCommitGraphReport {
                ok: false,
                repo: Some(repo_path),
                limit,
                rows: 0,
                has_more: false,
                wire_bytes: 0,
                error: Some(err),
            },
        },
        Err(err) => WaylodeCommitGraphReport {
            ok: false,
            repo: None,
            limit,
            rows: 0,
            has_more: false,
            wire_bytes: 0,
            error: Some(err),
        },
    };

    if json {
        let rendered = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":\"{e}\"}}"));
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{rendered}");
        let _ = out.flush();
    } else if report.ok {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "waylode commit-graph: {} rows ({} wire bytes, has_more={})",
            report.rows, report.wire_bytes, report.has_more
        );
        let _ = out.flush();
    } else if let Some(err) = &report.error {
        let _ = writeln!(std::io::stderr().lock(), "waylode commit-graph: {err}");
    }

    if report.ok {
        0
    } else {
        1
    }
}
