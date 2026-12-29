// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless `wl provenance` and `wl landed` CLI subcommands.
//!
//! Backs:
//! - `wl provenance <commit> [--base <ref>] [--repo <path>] [--json]`
//! - `wl provenance hydrate [--max-commits <n>] [--repo <path>] [--json]`
//! - `wl landed <commit> [--base <ref>] [--repo <path>] [--json]`

use crate::engine::provenance::{
    compute_freshness, hydrate_trailer_session_notes, landed, Landed, ProvenanceFreshness,
    TrailerHydrationReport,
};
use crate::ipc_error::IpcErrorKind;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Exit status of an answer that says part of itself could not be
/// established: the number `waylode-mcp` and `waylode-worktree` use for an
/// incomplete answer. 1 stays a failure, 2 a usage error or an untrusted
/// repository.
const EXIT_INCOMPLETE: i32 = 3;

pub const PROVENANCE_USAGE: &str = "\
wl provenance — Inspect commit verification freshness and agent attribution, or hydrate trailer notes

USAGE:
    wl provenance <commit> [--base <ref>] [--repo <path>] [--json]
    wl provenance hydrate [--max-commits <n>] [--repo <path>] [--json]

SUBCOMMANDS:
    hydrate    Materialize Waylode-Session commit trailers into local refs/notes/gitpulse/sessions

OPTIONS:
    --base <ref>         Base branch ref to measure freshness against (default: repository default branch)
    --max-commits <n>    Maximum number of trailer-bearing commits to scan during hydrate
    --repo <path>        Repository path (defaults to current git checkout)
    --json               Emit machine-readable JSON matching waylode_provenance
    -h, --help           Print this help message

EXIT STATUS:
    0  the commit's provenance was read (it may still be unverified: see `verified`)
    1  failure
    2  usage error, or the repository is not trusted
    3  part of it could not be established; the reason is printed
";

pub const LANDED_USAGE: &str = "\
wl landed — Check whether a commit's work has landed on the base branch (ff, merge, squash, rebase, or tree)

USAGE:
    wl landed <commit> [--base <ref>] [--repo <path>] [--json]

OPTIONS:
    --base <ref>         Base branch ref to check against (default: repository default branch)
    --repo <path>        Repository path (defaults to current git checkout)
    --json               Emit machine-readable JSON matching waylode_landed
    -h, --help           Print this help message

EXIT STATUS:
    0  answered, with yes or no: read `landed`, a \"no\" is 0 as well
    1  failure
    2  usage error, or the repository is not trusted
    3  unknown, or how it landed could not be established; the reason is printed
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvenanceCommand {
    Inspect {
        commit: String,
        base: Option<String>,
        repo: Option<String>,
        json: bool,
    },
    Hydrate {
        max_commits: Option<usize>,
        repo: Option<String>,
        json: bool,
    },
    Help(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandedCommand {
    Check {
        commit: String,
        base: Option<String>,
        repo: Option<String>,
        json: bool,
    },
    Help(&'static str),
}

/// Parses `wl provenance ...` arguments (excluding the leading `"provenance"` token).
pub fn parse_provenance(args: &[OsString]) -> Result<ProvenanceCommand, String> {
    if args.is_empty() {
        return Err(
            "`wl provenance` requires a <commit> argument or `hydrate` subcommand (run `wl provenance --help`)"
                .to_string(),
        );
    }

    if let Some("hydrate") = args.first().and_then(|a| a.to_str()) {
        return parse_provenance_hydrate(&args[1..]);
    }

    let mut commit: Option<String> = None;
    let mut base: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl provenance`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(ProvenanceCommand::Help(PROVENANCE_USAGE)),
            "--json" => json = true,
            "--base" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--base` requires a ref argument".to_string())?;
                if val.is_empty() {
                    return Err("`--base` requires a non-empty ref".to_string());
                }
                base = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--base=") => {
                let val = &arg["--base=".len()..];
                if val.is_empty() {
                    return Err("`--base=` requires a non-empty ref".to_string());
                }
                base = Some(val.to_string());
            }
            "--repo" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--repo` requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("`--repo` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--repo=") => {
                let val = &arg["--repo=".len()..];
                if val.is_empty() {
                    return Err("`--repo=` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `wl provenance`"));
            }
            other => {
                if commit.is_some() {
                    return Err("`wl provenance` accepts at most one <commit> argument".to_string());
                }
                commit = Some(other.to_string());
            }
        }
        i += 1;
    }

    let commit = commit
        .ok_or_else(|| "`wl provenance` requires a <commit> argument or `hydrate`".to_string())?;
    Ok(ProvenanceCommand::Inspect {
        commit,
        base,
        repo,
        json,
    })
}

fn parse_provenance_hydrate(args: &[OsString]) -> Result<ProvenanceCommand, String> {
    let mut max_commits: Option<usize> = None;
    let mut repo: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl provenance hydrate`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(ProvenanceCommand::Help(PROVENANCE_USAGE)),
            "--json" => json = true,
            "--max-commits" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--max-commits` requires a positive integer".to_string())?;
                max_commits = Some(parse_positive_usize(val, "--max-commits")?);
                i += 1;
            }
            _ if arg.starts_with("--max-commits=") => {
                let val = &arg["--max-commits=".len()..];
                max_commits = Some(parse_positive_usize(val, "--max-commits=")?);
            }
            "--repo" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--repo` requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("`--repo` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--repo=") => {
                let val = &arg["--repo=".len()..];
                if val.is_empty() {
                    return Err("`--repo=` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
            }
            other => {
                return Err(format!(
                    "unknown argument `{other}` for `wl provenance hydrate`"
                ));
            }
        }
        i += 1;
    }

    Ok(ProvenanceCommand::Hydrate {
        max_commits,
        repo,
        json,
    })
}

/// Parses `wl landed ...` arguments (excluding the leading `"landed"` token).
pub fn parse_landed(args: &[OsString]) -> Result<LandedCommand, String> {
    if args.is_empty() {
        return Err(
            "`wl landed` requires a <commit> argument (run `wl landed --help`)".to_string(),
        );
    }

    let mut commit: Option<String> = None;
    let mut base: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut json = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `wl landed`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(LandedCommand::Help(LANDED_USAGE)),
            "--json" => json = true,
            "--base" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--base` requires a ref argument".to_string())?;
                if val.is_empty() {
                    return Err("`--base` requires a non-empty ref".to_string());
                }
                base = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--base=") => {
                let val = &arg["--base=".len()..];
                if val.is_empty() {
                    return Err("`--base=` requires a non-empty ref".to_string());
                }
                base = Some(val.to_string());
            }
            "--repo" => {
                let val = args
                    .get(i + 1)
                    .and_then(|v| v.to_str())
                    .ok_or_else(|| "`--repo` requires a path argument".to_string())?;
                if val.is_empty() {
                    return Err("`--repo` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
                i += 1;
            }
            _ if arg.starts_with("--repo=") => {
                let val = &arg["--repo=".len()..];
                if val.is_empty() {
                    return Err("`--repo=` requires a non-empty path".to_string());
                }
                repo = Some(val.to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `wl landed`"));
            }
            other => {
                if commit.is_some() {
                    return Err("`wl landed` accepts at most one <commit> argument".to_string());
                }
                commit = Some(other.to_string());
            }
        }
        i += 1;
    }

    let commit = commit.ok_or_else(|| "`wl landed` requires a <commit> argument".to_string())?;
    Ok(LandedCommand::Check {
        commit,
        base,
        repo,
        json,
    })
}

fn parse_positive_usize(raw: &str, flag: &str) -> Result<usize, String> {
    let n = raw
        .parse::<usize>()
        .map_err(|_| format!("`{flag}` requires a positive integer, got `{raw}`"))?;
    if n == 0 {
        return Err(format!("`{flag}` must be at least 1"));
    }
    Ok(n)
}

pub(super) fn resolve_repo_path(repo_arg: Option<&str>) -> Result<String, String> {
    let candidate: PathBuf = match repo_arg {
        Some(raw) => {
            let p = Path::new(raw);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::env::current_dir()
                    .map_err(|e| format!("failed to read current directory: {e}"))?
                    .join(p)
            }
        }
        None => {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("failed to read current directory: {e}"))?;
            crate::engine::find_git_root(&cwd).ok_or_else(|| {
                "not inside a Git repository (pass `--repo <path>` to specify one)".to_string()
            })?
        }
    };

    let candidate_str = candidate.to_string_lossy().into_owned();
    let validated = crate::engine::git_cli::validate_repo_git_safe(&candidate_str)
        .map_err(crate::ipc_error::CommandError::into_message)?;
    Ok(validated.to_string_lossy().into_owned())
}

fn write_json(value: &impl serde::Serialize) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(rendered) => {
            let _ = writeln!(std::io::stdout().lock(), "{rendered}");
            0
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "wl: failed to serialize JSON: {err}"
            );
            1
        }
    }
}

/// `answered` unless the JSON could not be written.
fn write_json_exit(value: &impl serde::Serialize, answered: i32) -> i32 {
    match write_json(value) {
        0 => answered,
        failed => failed,
    }
}

/// 0 only when the notes, the distance and the place on the base were all read.
fn freshness_exit(f: &ProvenanceFreshness) -> i32 {
    if f.notes_readable && f.unmeasured_reason.is_empty() && f.base_relation_reason.is_empty() {
        0
    } else {
        EXIT_INCOMPLETE
    }
}

/// 0 only for a plain yes or no.
fn landed_exit(l: &Landed) -> i32 {
    if l.landed.is_some() && l.error.is_empty() {
        0
    } else {
        EXIT_INCOMPLETE
    }
}

fn write_freshness_human(f: &ProvenanceFreshness) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "commit: {}", f.commit_sha);
    let _ = writeln!(out, "notes_readable: {}", f.notes_readable);
    let _ = writeln!(out, "verified: {}", f.verified);
    if let Some(ref v) = f.verification {
        let _ = writeln!(
            out,
            "verification: {} (checked_by: {}, verified_at: {})",
            v.verdict, v.checked_by, v.verified_at
        );
    }
    if let Some(d) = f.distance {
        let _ = writeln!(out, "distance: {d}");
    }
    if let Some(c) = f.confidence {
        let _ = writeln!(out, "confidence: {:.0}%", c * 100.0);
    }
    if let Some(ref s) = f.session {
        let attr = s.attribution.as_deref().unwrap_or("recorded");
        let _ = writeln!(
            out,
            "session: {} ({}, {})",
            s.session_id, s.actor_kind, attr
        );
        if let Some(ref summary) = s.summary {
            let _ = writeln!(out, "summary: {summary}");
        }
        if let Some(ref path) = s.transcript_path {
            let _ = writeln!(out, "transcript_path: {path}");
        }
    } else if !f.session_basis.is_empty() {
        let _ = writeln!(out, "session_basis: {}", f.session_basis);
    }
    if let Some(on_base) = f.landed_on_base {
        let _ = writeln!(out, "landed_on_base: {on_base}");
    }
    if !f.unmeasured_reason.is_empty() {
        let _ = writeln!(out, "unmeasured_reason: {}", f.unmeasured_reason);
    }
    if !f.base_relation_reason.is_empty() && f.base_relation_reason != f.unmeasured_reason {
        let _ = writeln!(out, "base_relation_reason: {}", f.base_relation_reason);
    }
}

fn write_hydration_human(r: &TrailerHydrationReport) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "scanned: {}  hydrated: {}  skipped_existing: {}  truncated: {}",
        r.scanned, r.hydrated, r.skipped_existing, r.truncated
    );
}

fn write_landed_human(l: &Landed) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "commit: {}", l.commit);
    let landed_str = match l.landed {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    };
    let _ = writeln!(out, "landed: {landed_str}");
    if let Some(ref via) = l.via {
        let _ = writeln!(out, "via: {via:?}");
    }
    if let Some(ref mc) = l.merge_commit {
        let _ = writeln!(out, "merge_commit: {mc}");
    }
    if let Some(reverted) = l.reverted {
        let _ = writeln!(out, "reverted: {reverted}");
    }
    if let Some(ref reason) = l.reason {
        let _ = writeln!(out, "reason: {reason:?}");
    }
    if !l.error.is_empty() {
        let _ = writeln!(out, "error: {}", l.error);
    }
}

pub fn run_provenance(cmd: ProvenanceCommand) -> i32 {
    match cmd {
        ProvenanceCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        ProvenanceCommand::Inspect {
            commit,
            base,
            repo,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(err) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl provenance: {err}");
                    return 2;
                }
            };
            let freshness = compute_freshness(&repo_path, &commit, base.as_deref());
            let exit = freshness_exit(&freshness);
            if json {
                write_json_exit(&freshness, exit)
            } else {
                write_freshness_human(&freshness);
                exit
            }
        }
        ProvenanceCommand::Hydrate {
            max_commits,
            repo,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(err) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl provenance hydrate: {err}");
                    return 2;
                }
            };
            match hydrate_trailer_session_notes(&repo_path, max_commits) {
                Ok(report) => {
                    if json {
                        write_json(&report)
                    } else {
                        write_hydration_human(&report);
                        0
                    }
                }
                Err(err) => {
                    let code = match err.kind() {
                        IpcErrorKind::RepositoryTrustRequired => 2,
                        _ => 1,
                    };
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "wl provenance hydrate: {}",
                        err.into_message()
                    );
                    code
                }
            }
        }
    }
}

pub fn run_landed(cmd: LandedCommand) -> i32 {
    match cmd {
        LandedCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        LandedCommand::Check {
            commit,
            base,
            repo,
            json,
        } => {
            let repo_path = match resolve_repo_path(repo.as_deref()) {
                Ok(p) => p,
                Err(err) => {
                    let _ = writeln!(std::io::stderr().lock(), "wl landed: {err}");
                    return 2;
                }
            };
            let result = landed(&repo_path, &commit, base.as_deref());
            let exit = landed_exit(&result);
            if json {
                write_json_exit(&result, exit)
            } else {
                write_landed_human(&result);
                exit
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_provenance_inspect_flags() {
        assert_eq!(
            parse_provenance(&os(&[
                "HEAD", "--base", "main", "--repo", "/tmp/r", "--json"
            ])),
            Ok(ProvenanceCommand::Inspect {
                commit: "HEAD".into(),
                base: Some("main".into()),
                repo: Some("/tmp/r".into()),
                json: true,
            })
        );
        assert_eq!(
            parse_provenance(&os(&["--base=main", "--repo=/tmp/r", "abc1234"])),
            Ok(ProvenanceCommand::Inspect {
                commit: "abc1234".into(),
                base: Some("main".into()),
                repo: Some("/tmp/r".into()),
                json: false,
            })
        );
        assert!(parse_provenance(&os(&[])).is_err());
        assert!(parse_provenance(&os(&["--json"])).is_err());
        assert!(parse_provenance(&os(&["HEAD", "--bogus"])).is_err());
    }

    #[test]
    fn parses_provenance_hydrate_flags() {
        assert_eq!(
            parse_provenance(&os(&[
                "hydrate",
                "--max-commits",
                "100",
                "--repo",
                "/tmp/r",
                "--json"
            ])),
            Ok(ProvenanceCommand::Hydrate {
                max_commits: Some(100),
                repo: Some("/tmp/r".into()),
                json: true,
            })
        );
        assert_eq!(
            parse_provenance(&os(&["hydrate", "--max-commits=50"])),
            Ok(ProvenanceCommand::Hydrate {
                max_commits: Some(50),
                repo: None,
                json: false,
            })
        );
        assert!(parse_provenance(&os(&["hydrate", "--max-commits", "0"])).is_err());
        assert!(parse_provenance(&os(&["hydrate", "--max-commits", "abc"])).is_err());
        assert!(parse_provenance(&os(&["hydrate", "--bogus"])).is_err());
    }

    #[test]
    fn parses_landed_flags() {
        assert_eq!(
            parse_landed(&os(&[
                "abc1234", "--base", "main", "--repo", "/tmp/r", "--json"
            ])),
            Ok(LandedCommand::Check {
                commit: "abc1234".into(),
                base: Some("main".into()),
                repo: Some("/tmp/r".into()),
                json: true,
            })
        );
        assert!(parse_landed(&os(&[])).is_err());
        assert!(parse_landed(&os(&["--json"])).is_err());
        assert!(parse_landed(&os(&["abc", "def"])).is_err());
    }

    /// `wl landed X && ...` must not go on when the answer was "could not
    /// tell", in text or in JSON.
    #[test]
    fn an_answer_that_is_unknown_exits_three_and_a_plain_one_zero() {
        let repo = crate::test_support::git_repo();
        let git = |args: &[&str]| crate::test_support::git_in(repo.path(), args);
        git(&["commit", "--allow-empty", "-m", "one"]);
        git(&["checkout", "-q", "-b", "ahead"]);
        std::fs::write(repo.path().join("new.txt"), "x\n").unwrap();
        git(&["add", "new.txt"]);
        git(&["commit", "-m", "two"]);
        let repo_arg = Some(repo.path().to_string_lossy().into_owned());

        for json in [false, true] {
            let landed = |commit: &str, base: &str| {
                run_landed(LandedCommand::Check {
                    commit: commit.into(),
                    base: Some(base.into()),
                    repo: repo_arg.clone(),
                    json,
                })
            };
            let inspect = |commit: &str, base: &str| {
                run_provenance(ProvenanceCommand::Inspect {
                    commit: commit.into(),
                    base: Some(base.into()),
                    repo: repo_arg.clone(),
                    json,
                })
            };
            assert_eq!(landed("no-such-commit", "main"), 3, "json: {json}");
            assert_eq!(landed("main", "no-such-base"), 3, "json: {json}");
            assert_eq!(inspect("no-such-commit", "main"), 3, "json: {json}");
            assert_eq!(inspect("main", "no-such-base"), 3, "json: {json}");

            assert_eq!(landed("main", "main"), 0, "yes, json: {json}");
            assert_eq!(landed("ahead", "main"), 0, "no, json: {json}");
            assert_eq!(inspect("main", "main"), 0, "json: {json}");
            assert_eq!(inspect("ahead", "main"), 0, "json: {json}");
        }
    }
}
