//! `waylode collisions` CLI implementation.
//!
//! Evaluates local worktree collisions (`insights::collision_risk`,
//! `scan_parallel_agent_radar`) and cross-branch symbol claims stored in
//! `refs/notes/waylode-claims`, with optional `--publish`, `--push-notes`,
//! and `--prune-notes` operations.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use waylode_lib::engine::symbol_claims::{
    build_current_branch_claim, evaluate_collisions, fetch_claim_notes, prune_stale_claim_notes,
    publish_branch_claim, FailOnLevel, DEFAULT_PUSH_RETRIES, EXIT_INCOMPLETE,
};

#[derive(Debug, Clone)]
pub struct CollisionsOptions {
    pub repo: Option<String>,
    pub fail_on: String,
    pub remote: String,
    pub no_fetch: bool,
    pub publish: bool,
    pub push_notes: bool,
    pub prune_notes: bool,
    pub salt: Option<String>,
    pub json: bool,
}

fn resolve_repo_root(repo_arg: Option<&str>) -> Result<PathBuf, String> {
    let raw = match repo_arg {
        Some(p) => {
            let path = Path::new(p);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir()
                    .map_err(|e| format!("failed to read current directory: {e}"))?
                    .join(path)
            }
        }
        None => {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("failed to read current directory: {e}"))?;
            waylode_lib::engine::find_git_root(&cwd)
                .ok_or_else(|| "not inside a Git repository (pass --repo <path>)".to_string())?
        }
    };
    let abs = raw
        .canonicalize()
        .map_err(|e| format!("cannot access {}: {e}", raw.display()))?;
    let abs_str = abs.to_string_lossy().into_owned();
    waylode_lib::engine::git_cli::validate_repo_path(&abs_str)
}

pub fn run(opts: CollisionsOptions) -> i32 {
    let fail_on = match FailOnLevel::from_str(&opts.fail_on) {
        Ok(level) => level,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {err}");
            return 2;
        }
    };

    let repo = match resolve_repo_root(opts.repo.as_deref()) {
        Ok(r) => r,
        Err(err) => {
            if opts.json {
                let payload = serde_json::json!({ "ok": false, "error": err });
                let _ = writeln!(std::io::stdout().lock(), "{payload}");
            } else {
                let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {err}");
            }
            return 1;
        }
    };

    let salt = opts
        .salt
        .or_else(|| std::env::var("WAYLODE_CLAIM_SALT").ok())
        .unwrap_or_default();

    if opts.prune_notes {
        if !opts.no_fetch {
            if let Err(err) = fetch_claim_notes(&repo, &opts.remote) {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "waylode collisions: warning: could not fetch remote notes before pruning: {err}"
                );
            }
        }
        let res =
            prune_stale_claim_notes(&repo, &opts.remote, opts.push_notes, DEFAULT_PUSH_RETRIES);
        if opts.json {
            let rendered = serde_json::to_string_pretty(&res)
                .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
            let _ = writeln!(std::io::stdout().lock(), "{rendered}");
        } else {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(
                out,
                "Pruned {} stale claim note(s); kept {} active note(s) (pushed={}).",
                res.pruned_commits.len(),
                res.kept_commits,
                res.pushed
            );
            if let Some(ref err) = res.error {
                let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {err}");
            }
        }
        return if res.ok { 0 } else { 1 };
    }

    if opts.publish {
        let claim = match build_current_branch_claim(&repo, None, &salt) {
            Ok(c) => c,
            Err(err) => {
                let msg = err.into_message();
                if opts.json {
                    let payload = serde_json::json!({ "ok": false, "error": msg });
                    let _ = writeln!(std::io::stdout().lock(), "{payload}");
                } else {
                    let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {msg}");
                }
                return 1;
            }
        };
        let res = publish_branch_claim(
            &repo,
            &opts.remote,
            &claim,
            opts.push_notes,
            DEFAULT_PUSH_RETRIES,
        );
        if opts.json {
            let rendered = serde_json::to_string_pretty(&res)
                .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
            let _ = writeln!(std::io::stdout().lock(), "{rendered}");
        } else {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(
                out,
                "Published claim for {} ({}): {} file(s), {} symbol hash(es), pushed={} (retries={}).",
                res.branch,
                res.head_sha,
                res.changed_files_count,
                res.symbol_hashes_count,
                res.pushed,
                res.retries
            );
            if let Some(ref err) = res.error {
                let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {err}");
            }
        }
        return if res.ok { 0 } else { EXIT_INCOMPLETE };
    }

    let repo_str = repo.to_string_lossy().into_owned();
    match evaluate_collisions(&repo_str, fail_on, &opts.remote, !opts.no_fetch, &salt) {
        Ok((report, exit_code)) => {
            if opts.json {
                let rendered = serde_json::to_string_pretty(&report)
                    .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
                let _ = writeln!(std::io::stdout().lock(), "{rendered}");
            } else {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(
                    out,
                    "Waylode collisions ({} @ {}): fail_on={}, local_overlapping_files={}, remote_collisions={}, notes_checked={}",
                    report.current_branch,
                    report.head_sha,
                    report.fail_on.as_str(),
                    report.local_collision_risk.overlapping_files,
                    report.remote_collisions.len(),
                    report.notes_checked
                );
                for rc in &report.remote_collisions {
                    let _ = writeln!(
                        out,
                        "  peer {} ({}): {} overlapping file(s), {} overlapping symbol hash(es)",
                        rc.peer_branch,
                        rc.peer_head_sha,
                        rc.overlapping_files.len(),
                        rc.overlapping_symbol_hashes.len()
                    );
                }
                if report.incomplete_remote_sync {
                    if let Some(ref err) = report.remote_sync_error {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "waylode collisions: incomplete remote sync (offline fallback): {err}"
                        );
                    }
                }
            }
            exit_code
        }
        Err(err) => {
            let msg = err.into_message();
            if opts.json {
                let payload = serde_json::json!({ "ok": false, "error": msg });
                let _ = writeln!(std::io::stdout().lock(), "{payload}");
            } else {
                let _ = writeln!(std::io::stderr().lock(), "waylode collisions: {msg}");
            }
            1
        }
    }
}
