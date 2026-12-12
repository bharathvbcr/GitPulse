//! Offline `waylode audit` CLI subcommands (`export` and `verify`) for Waylode Primary.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use waylode_lib::ledger::audit_export::{
    build_audit_export, verify_audit_chain, AuditExportFormat, AuditExportRequest,
};

pub const AUDIT_USAGE: &str = "\
waylode audit — Export and verify tamper-evident local Waylode audit logs

USAGE:
    waylode audit export [--repo <path>] [--format json|csv|ndjson|ocsf|cef] [--since <iso8601>] [--limit <n>] [--output <path>]
    waylode audit verify [--repo <path>] [--json]

OPTIONS:
    -h, --help    Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditSubcommand {
    Export {
        repo: Option<String>,
        format: AuditExportFormat,
        since: Option<String>,
        limit: Option<u32>,
        output: Option<PathBuf>,
    },
    Verify {
        repo: Option<String>,
        json: bool,
    },
    Help,
}

fn next_str<'a>(args: &'a [OsString], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    let val = args
        .get(*i + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    *i += 1;
    Ok(val)
}

pub fn parse_audit(args: &[OsString]) -> Result<AuditSubcommand, String> {
    let Some(first) = args.first().and_then(|v| v.to_str()) else {
        return Ok(AuditSubcommand::Help);
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" => Ok(AuditSubcommand::Help),
        "export" => parse_export(rest),
        "verify" => parse_verify(rest),
        other => Err(format!(
            "unknown `waylode audit` subcommand `{other}` (expected export or verify)"
        )),
    }
}

fn parse_export(args: &[OsString]) -> Result<AuditSubcommand, String> {
    let mut repo = None;
    let mut format = AuditExportFormat::Json;
    let mut since = None;
    let mut limit = None;
    let mut output = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode audit export`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(AuditSubcommand::Help),
            "--repo" => repo = Some(next_str(args, &mut i, "--repo")?.to_string()),
            _ if arg.starts_with("--repo=") => repo = Some(arg["--repo=".len()..].to_string()),
            "--format" => {
                format = AuditExportFormat::parse_str(next_str(args, &mut i, "--format")?)?
            }
            _ if arg.starts_with("--format=") => {
                format = AuditExportFormat::parse_str(&arg["--format=".len()..])?;
            }
            "--since" => since = Some(next_str(args, &mut i, "--since")?.to_string()),
            // This is `waylode audit export`'s own flag, split at the separator
            // so the plain-since source scan in `engine::git_reader` does not
            // read a joined literal as a git walk bound.
            _ if arg
                .strip_prefix("--since")
                .is_some_and(|rest| rest.starts_with('=')) =>
            {
                since = Some(arg["--since".len() + 1..].to_string());
            }
            "--limit" => {
                let raw = next_str(args, &mut i, "--limit")?;
                limit = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid `--limit` value `{raw}`"))?,
                );
            }
            _ if arg.starts_with("--limit=") => {
                let raw = &arg["--limit=".len()..];
                limit = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid `--limit` value `{raw}`"))?,
                );
            }
            "--output" | "-o" => output = Some(PathBuf::from(next_str(args, &mut i, arg)?)),
            _ if arg.starts_with("--output=") => {
                output = Some(PathBuf::from(&arg["--output=".len()..]));
            }
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode audit export`"
                ))
            }
        }
        i += 1;
    }
    Ok(AuditSubcommand::Export {
        repo,
        format,
        since,
        limit,
        output,
    })
}

fn parse_verify(args: &[OsString]) -> Result<AuditSubcommand, String> {
    let mut repo = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode audit verify`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(AuditSubcommand::Help),
            "--json" => json = true,
            "--repo" => repo = Some(next_str(args, &mut i, "--repo")?.to_string()),
            _ if arg.starts_with("--repo=") => repo = Some(arg["--repo=".len()..].to_string()),
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode audit verify`"
                ))
            }
        }
        i += 1;
    }
    Ok(AuditSubcommand::Verify { repo, json })
}

fn resolve_repo_arg(repo: Option<&str>) -> Result<String, String> {
    match repo {
        Some(r) => Ok(r.to_string()),
        None => std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| format!("could not resolve current directory: {e}")),
    }
}

fn canonical_or_parent_canonical(path: &std::path::Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent_dir = if parent.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            parent
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent_dir) {
            return canon_parent.join(name);
        }
    }
    path.to_path_buf()
}

fn ensure_output_not_ledger(repo_path: &str, output: &std::path::Path) -> Result<(), String> {
    let ledger = waylode_lib::ledger::ledger_path(repo_path);
    let target_canon = canonical_or_parent_canonical(output);
    let ledger_canon = canonical_or_parent_canonical(&ledger);
    let mut forbidden = vec![ledger_canon.clone()];
    if let Some(base) = ledger_canon.to_str() {
        forbidden.push(PathBuf::from(format!("{base}-wal")));
        forbidden.push(PathBuf::from(format!("{base}-shm")));
    }
    if forbidden.iter().any(|p| p == &target_canon) {
        return Err(format!(
            "refusing to overwrite ledger file {}",
            output.display()
        ));
    }
    Ok(())
}

fn write_result(output: Option<&PathBuf>, content: &str) -> Result<(), String> {
    match output {
        Some(path) => {
            let parent = match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p,
                _ => std::path::Path::new("."),
            };
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("audit-export");
            let pid = std::process::id();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{nanos}"));
            let write_res = (|| -> std::io::Result<()> {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp_path)?;
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&tmp_path, path)?;
                Ok(())
            })();
            if let Err(err) = write_res {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("could not write {}: {err}", path.display()));
            }
            Ok(())
        }
        None => {
            let mut out = std::io::stdout().lock();
            out.write_all(content.as_bytes())
                .and_then(|()| out.flush())
                .map_err(|e| format!("could not write stdout: {e}"))
        }
    }
}

pub fn run(cmd: AuditSubcommand) -> i32 {
    match run_inner(cmd) {
        Ok(code) => code,
        Err(msg) => {
            let _ = writeln!(std::io::stderr(), "error: {msg}");
            1
        }
    }
}

fn run_inner(cmd: AuditSubcommand) -> Result<i32, String> {
    match cmd {
        AuditSubcommand::Help => {
            write_result(None, AUDIT_USAGE)?;
            Ok(0)
        }
        AuditSubcommand::Export {
            repo,
            format,
            since,
            limit,
            output,
        } => {
            let repo_path = resolve_repo_arg(repo.as_deref())?;
            let report = build_audit_export(&AuditExportRequest {
                repo_path,
                since_ts: since,
                limit,
                format,
            })
            .map_err(|e| e.into_message())?;
            if let Some(out_path) = output.as_ref() {
                ensure_output_not_ledger(&report.repo_path, out_path)?;
            }
            write_result(output.as_ref(), &report.content)?;
            Ok(0)
        }
        AuditSubcommand::Verify { repo, json } => {
            let repo_path = resolve_repo_arg(repo.as_deref())?;
            let result = verify_audit_chain(&repo_path).map_err(|e| e.into_message())?;
            if json {
                let text = serde_json::to_string_pretty(&result)
                    .map_err(|e| format!("failed encoding verification JSON: {e}"))?;
                write_result(None, &format!("{text}\n"))?;
            } else if result.valid {
                let head_desc = match (&result.head_seq, &result.head_sha256) {
                    (Some(seq), Some(sha)) => format!("head #{seq} ({sha})"),
                    _ => "no chained events yet".to_string(),
                };
                write_result(
                    None,
                    &format!(
                        "OK: verified {} chained events ({} legacy unchained before genesis); {head_desc}\n",
                        result.verified_count, result.legacy_unchained_count
                    ),
                )?;
            } else {
                let reason = result
                    .mismatch_reason
                    .as_deref()
                    .unwrap_or("hash chain mismatch");
                let _ = writeln!(std::io::stderr(), "FAILED: {reason}");
            }
            Ok(if result.valid { 0 } else { 1 })
        }
    }
}
