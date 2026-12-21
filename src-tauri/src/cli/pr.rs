// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode pr apply` / `wl pr apply` CLI subcommand.
//!
//! Executes an approved, hash-pinned PR dry-run plan by enforcing repository
//! trust and delegating to [`crate::github::orchestrate::execute_plan`].
//! Standalone `sync`, `list`, `cluster`, and `plan` verbs are intentionally
//! omitted; clustering and dry-run planning live in `waylode_pr_triage` and
//! `waylode_pr_order`.

use crate::github::orchestrate::{
    execute_plan_with, GhRemotePrExecutor, PrExecuteRequest, PrExecuteResult, PrMergeMethod,
    RemotePrExecutor,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

pub const PR_USAGE: &str = "\
waylode pr - Guarded execution of hash-pinned pull request dry-run plans

USAGE:
    waylode pr apply --plan-hash <sha256> --approval-receipt <receipt> [options]

SUBCOMMANDS:
    apply     Execute an approved, hash-pinned PR dry-run plan via `gh`

OPTIONS:
    --repo <path>                Repository root (defaults to current working directory)
    --plan-hash <sha256>         SHA-256 plan_hash returned by `waylode_pr_order`
    --approval-receipt <token>   Explicit human/operator approval receipt (>= 4 chars)
    --approved-by <id>           Optional approver identifier
    --base <ref>                 Optional base branch override matching the dry-run plan
    --method <squash|merge|rebase>
                                 Merge strategy matching the dry-run plan (default: squash)
    --delete-branch              Delete non-locked head branches after merging
    --locked-branch <name>       Protect branch name from deletion (repeatable)
    --expect-head <pr>=<sha>     Pin expected head SHA for PR number (repeatable)
    --rate-limit-delay-ms <ms>   Delay between remote mutations in ms (default: 500)
    --json                       Emit machine-readable JSON output
    -h, --help                   Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrCommand {
    Apply {
        repo: Option<String>,
        plan_hash: String,
        approval_receipt: String,
        approved_by: Option<String>,
        base_ref: Option<String>,
        merge_method: PrMergeMethod,
        delete_branch: bool,
        locked_branches: Vec<String>,
        expected_head_shas: BTreeMap<u64, String>,
        rate_limit_delay_ms: Option<u64>,
        admin: bool,
        json: bool,
    },
    Help(&'static str),
}

pub fn parse(args: &[OsString]) -> Result<PrCommand, String> {
    let Some(sub_os) = args.first() else {
        return Ok(PrCommand::Help(PR_USAGE));
    };
    let sub = sub_os
        .to_str()
        .ok_or_else(|| "non-UTF-8 subcommand to `waylode pr`".to_string())?;
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => Ok(PrCommand::Help(PR_USAGE)),
        "apply" => parse_apply(rest),
        other => Err(format!(
            "unknown subcommand `{other}` for `waylode pr` (expected `apply`)"
        )),
    }
}

fn take_value(args: &[OsString], idx: &mut usize, flag: &str) -> Result<String, String> {
    let val = args
        .get(*idx + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    *idx += 1;
    Ok(val.to_string())
}

fn strip_eq_value<'a>(arg: &'a str, prefix: &str) -> Option<&'a str> {
    arg.strip_prefix(prefix)
}

fn parse_expected_head(raw: &str) -> Result<(u64, String), String> {
    let (num_str, sha) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid `--expect-head` value {raw:?}: expected `<pr>=<sha>`"))?;
    let num = num_str
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("invalid PR number in `--expect-head` {raw:?}"))?;
    let sha = sha.trim();
    if sha.is_empty() {
        return Err(format!("empty SHA in `--expect-head` {raw:?}"));
    }
    Ok((num, sha.to_string()))
}

fn parse_apply(args: &[OsString]) -> Result<PrCommand, String> {
    let mut repo: Option<String> = None;
    let mut plan_hash = String::new();
    let mut approval_receipt = String::new();
    let mut approved_by: Option<String> = None;
    let mut base_ref: Option<String> = None;
    let mut merge_method = PrMergeMethod::Squash;
    let mut delete_branch = false;
    let mut locked_branches: Vec<String> = Vec::new();
    let mut expected_head_shas: BTreeMap<u64, String> = BTreeMap::new();
    let mut rate_limit_delay_ms: Option<u64> = None;
    let mut admin = false;
    let mut json = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode pr apply`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(PrCommand::Help(PR_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--delete-branch" {
            delete_branch = true;
        } else if arg == "--admin" {
            // Pass through so `execute_plan` fails closed with `AdminBypassForbidden`.
            admin = true;
        } else if arg == "--repo" {
            let val = take_value(args, &mut i, "--repo")?;
            if val.is_empty() {
                return Err("`--repo` requires a non-empty path".to_string());
            }
            repo = Some(val);
        } else if let Some(val) = strip_eq_value(arg, "--repo=") {
            if val.is_empty() {
                return Err("`--repo=` requires a non-empty path".to_string());
            }
            repo = Some(val.to_string());
        } else if arg == "--plan-hash" {
            plan_hash = take_value(args, &mut i, "--plan-hash")?;
        } else if let Some(val) = strip_eq_value(arg, "--plan-hash=") {
            plan_hash = val.to_string();
        } else if arg == "--approval-receipt" {
            approval_receipt = take_value(args, &mut i, "--approval-receipt")?;
        } else if let Some(val) = strip_eq_value(arg, "--approval-receipt=") {
            approval_receipt = val.to_string();
        } else if arg == "--approved-by" {
            approved_by = Some(take_value(args, &mut i, "--approved-by")?);
        } else if let Some(val) = strip_eq_value(arg, "--approved-by=") {
            approved_by = Some(val.to_string());
        } else if arg == "--base" || arg == "--base-ref" {
            base_ref = Some(take_value(args, &mut i, arg)?);
        } else if let Some(val) =
            strip_eq_value(arg, "--base=").or_else(|| strip_eq_value(arg, "--base-ref="))
        {
            base_ref = Some(val.to_string());
        } else if arg == "--method" || arg == "--merge-method" {
            let val = take_value(args, &mut i, arg)?;
            merge_method = PrMergeMethod::parse_str(&val)?;
        } else if let Some(val) =
            strip_eq_value(arg, "--method=").or_else(|| strip_eq_value(arg, "--merge-method="))
        {
            merge_method = PrMergeMethod::parse_str(val)?;
        } else if arg == "--locked-branch" {
            locked_branches.push(take_value(args, &mut i, "--locked-branch")?);
        } else if let Some(val) = strip_eq_value(arg, "--locked-branch=") {
            locked_branches.push(val.to_string());
        } else if arg == "--expect-head" {
            let val = take_value(args, &mut i, "--expect-head")?;
            let (num, sha) = parse_expected_head(&val)?;
            expected_head_shas.insert(num, sha);
        } else if let Some(val) = strip_eq_value(arg, "--expect-head=") {
            let (num, sha) = parse_expected_head(val)?;
            expected_head_shas.insert(num, sha);
        } else if arg == "--rate-limit-delay-ms" {
            let val = take_value(args, &mut i, "--rate-limit-delay-ms")?;
            let ms = val
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("invalid `--rate-limit-delay-ms` value {val:?}"))?;
            rate_limit_delay_ms = Some(ms);
        } else if let Some(val) = strip_eq_value(arg, "--rate-limit-delay-ms=") {
            let ms = val
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("invalid `--rate-limit-delay-ms=` value {val:?}"))?;
            rate_limit_delay_ms = Some(ms);
        } else {
            return Err(format!("unknown option `{arg}` for `waylode pr apply`"));
        }
        i += 1;
    }

    Ok(PrCommand::Apply {
        repo,
        plan_hash,
        approval_receipt,
        approved_by,
        base_ref,
        merge_method,
        delete_branch,
        locked_branches,
        expected_head_shas,
        rate_limit_delay_ms,
        admin,
        json,
    })
}

pub fn run(cmd: PrCommand) -> i32 {
    let mut executor = GhRemotePrExecutor;
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    run_with(cmd, &mut executor, &mut stdout, &mut stderr)
}

pub fn run_with<E: RemotePrExecutor>(
    cmd: PrCommand,
    executor: &mut E,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    match cmd {
        PrCommand::Help(text) => {
            let _ = stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush());
            0
        }
        PrCommand::Apply {
            repo,
            plan_hash,
            approval_receipt,
            approved_by,
            base_ref,
            merge_method,
            delete_branch,
            locked_branches,
            expected_head_shas,
            rate_limit_delay_ms,
            admin,
            json,
        } => {
            let repo_path = match repo {
                Some(path) => path,
                None => match std::env::current_dir() {
                    Ok(cwd) => cwd.to_string_lossy().into_owned(),
                    Err(err) => {
                        let _ = writeln!(stderr, "waylode pr apply: could not resolve cwd: {err}");
                        return 1;
                    }
                },
            };

            if let Err(err) = crate::repository_trust::require(Path::new(&repo_path)) {
                let msg = err.into_message();
                if json {
                    let payload = serde_json::json!({
                        "ok": false,
                        "error": msg,
                    });
                    let _ = writeln!(stdout, "{payload}");
                } else {
                    let _ = writeln!(stderr, "waylode pr apply: {msg}");
                }
                return 1;
            }

            let req = PrExecuteRequest {
                repo_path,
                plan_hash,
                approval_receipt,
                approved_by,
                base_ref,
                merge_method,
                delete_branch,
                locked_branches,
                expected_head_shas,
                rate_limit_delay_ms,
                admin,
            };

            match execute_plan_with(&req, executor) {
                Ok(result) => emit_result(&result, json, stdout, stderr),
                Err(err) => {
                    let msg = err.into_message();
                    if json {
                        let payload = serde_json::json!({
                            "ok": false,
                            "error": msg,
                        });
                        let _ = writeln!(stdout, "{payload}");
                    } else {
                        let _ = writeln!(stderr, "waylode pr apply: {msg}");
                    }
                    1
                }
            }
        }
    }
}

fn emit_result(
    result: &PrExecuteResult,
    json: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    if json {
        match serde_json::to_string_pretty(result) {
            Ok(serialized) => {
                let _ = writeln!(stdout, "{serialized}");
            }
            Err(err) => {
                let _ = writeln!(
                    stderr,
                    "waylode pr apply: failed to serialize result: {err}"
                );
                return 1;
            }
        }
    } else if result.ok {
        let _ = writeln!(
            stdout,
            "Applied PR plan {} (executed={}, skipped={})",
            result.plan_hash, result.executed_count, result.skipped_count
        );
    } else if let Some(ref refusal) = result.refusal {
        let _ = writeln!(
            stderr,
            "waylode pr apply refused ({:?}): {}",
            refusal.code, refusal.message
        );
    } else {
        let _ = writeln!(
            stderr,
            "waylode pr apply failed for plan {}",
            result.plan_hash
        );
    }

    if result.ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::orchestrate::{
        plan_dry_run, PrExecutionRefusal, PrPlanRequest, PrRefusalCode,
    };

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    struct MockExecutor {
        merges: Vec<(u64, String)>,
    }

    impl RemotePrExecutor for MockExecutor {
        fn merge_pr(
            &mut self,
            _repo: &Path,
            pr_number: u64,
            _method: PrMergeMethod,
            pinned_head_sha: &str,
            _delete_branch: bool,
        ) -> Result<String, PrExecutionRefusal> {
            self.merges.push((pr_number, pinned_head_sha.to_string()));
            Ok("merged".to_string())
        }

        fn close_duplicate_pr(
            &mut self,
            _repo: &Path,
            _pr_number: u64,
            _canonical_pr: u64,
            _patch_id: &str,
        ) -> Result<String, PrExecutionRefusal> {
            Ok("closed".to_string())
        }
    }

    #[test]
    fn parse_rejects_out_of_scope_pr_verbs() {
        for verb in ["sync", "list", "cluster", "plan"] {
            let err = parse(&os(&[verb])).expect_err("out-of-scope verb must be rejected");
            assert!(err.contains("expected `apply`"), "{verb}: {err}");
        }
    }

    #[test]
    fn wl_pr_apply_enforces_trust_and_fails_closed_on_missing_receipt_or_stale_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "a.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        crate::test_support::git_in(repo, &["checkout", "-b", "pr-1"]);
        std::fs::write(repo.join("b.txt"), "pr1\n").unwrap();
        crate::test_support::git_in(repo, &["add", "b.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "pr 1"]);
        let head_sha = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(repo, &["update-ref", "refs/waylode/pr/1/head", &head_sha]);
        crate::test_support::git_in(repo, &["checkout", "main"]);
        let repo_str = repo.to_str().unwrap();

        // 1. Untrusted repository must be refused by repository_trust::require.
        let mut exec = MockExecutor { merges: Vec::new() };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cmd = parse(&os(&[
            "apply",
            "--repo",
            repo_str,
            "--plan-hash",
            "deadbeef",
            "--approval-receipt",
            "approved-1234",
            "--json",
        ]))
        .expect("parse apply");
        let code = run_with(cmd, &mut exec, &mut out, &mut err);
        assert_eq!(code, 1);
        assert!(exec.merges.is_empty());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("REPOSITORY_TRUST_REQUIRED"), "{text}");

        // Trust the repo for subsequent fail-closed checks.
        crate::test_support::trust_repo(repo);

        // 2. Missing approval receipt fails closed with MissingApprovalReceipt.
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cmd = parse(&os(&[
            "apply",
            "--repo",
            repo_str,
            "--plan-hash",
            "deadbeef",
            "--json",
        ]))
        .expect("parse apply without receipt");
        let code = run_with(cmd, &mut exec, &mut out, &mut err);
        assert_eq!(code, 1);
        let res: PrExecuteResult = serde_json::from_slice(&out).expect("json result");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().map(|r| r.code),
            Some(PrRefusalCode::MissingApprovalReceipt)
        );
        assert!(exec.merges.is_empty());

        // 3. Stale/mismatched plan_hash fails closed with PlanHashMismatch.
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cmd = parse(&os(&[
            "apply",
            "--repo",
            repo_str,
            "--plan-hash",
            "0000000000000000",
            "--approval-receipt",
            "approved-1234",
            "--json",
        ]))
        .expect("parse apply with stale hash");
        let code = run_with(cmd, &mut exec, &mut out, &mut err);
        assert_eq!(code, 1);
        let res: PrExecuteResult = serde_json::from_slice(&out).expect("json result");
        assert!(!res.ok);
        assert_eq!(
            res.refusal.as_ref().map(|r| r.code),
            Some(PrRefusalCode::PlanHashMismatch)
        );
        assert!(exec.merges.is_empty());

        // 4. Valid plan_hash + approval_receipt executes via RemotePrExecutor.
        let plan = plan_dry_run(&PrPlanRequest {
            repo_path: repo_str.to_string(),
            base_ref: Some("main".to_string()),
            merge_method: PrMergeMethod::Squash,
            delete_branch: false,
            locked_branches: Vec::new(),
        })
        .expect("plan_dry_run");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cmd = parse(&os(&[
            "apply",
            "--repo",
            repo_str,
            "--plan-hash",
            &plan.plan_hash,
            "--approval-receipt",
            "approved-1234",
            "--rate-limit-delay-ms",
            "0",
            "--json",
        ]))
        .expect("parse valid apply");
        let code = run_with(cmd, &mut exec, &mut out, &mut err);
        assert_eq!(code, 0);
        let res: PrExecuteResult = serde_json::from_slice(&out).expect("json result");
        assert!(res.ok);
        assert_eq!(res.executed_count, 1);
        assert_eq!(exec.merges, vec![(1, head_sha)]);
    }
}
