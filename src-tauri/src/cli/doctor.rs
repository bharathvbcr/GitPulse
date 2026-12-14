//! `waylode doctor [--fix] [--json]` CLI runner delegating to `waylode_lib::doctor`.

use std::io::Write;
use waylode_lib::doctor::build_doctor_report;

pub fn run(fix: bool, json: bool) -> i32 {
    let report = build_doctor_report(fix);
    if json {
        let rendered = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{rendered}");
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "Waylode Doctor ({})",
            if report.ok { "healthy" } else { "issues found" }
        );
        let _ = writeln!(out, "\nBinaries:");
        for b in &report.binaries {
            let status = if b.installed { "OK" } else { "MISSING" };
            let detail = b
                .path
                .as_deref()
                .or(b.reason.as_deref())
                .unwrap_or("unavailable");
            let ver = b
                .version
                .as_deref()
                .map(|v| format!(" [{v}]"))
                .unwrap_or_default();
            let _ = writeln!(out, "  [{status:<7}] {:<17} {detail}{ver}", b.id);
        }
        let _ = writeln!(out, "\nAgent CLIs (optional):");
        for a in &report.agent_clis {
            let status = if a.installed { "OK" } else { "MISSING" };
            let detail = a
                .path
                .as_deref()
                .or(a.reason.as_deref())
                .unwrap_or("unavailable");
            let ver = a
                .version
                .as_deref()
                .map(|v| format!(" [{v}]"))
                .unwrap_or_default();
            let _ = writeln!(out, "  [{status:<7}] {:<17} {detail}{ver}", a.id);
        }
        let _ = writeln!(
            out,
            "\nOS Sandbox: {} ({})",
            if report.sandbox.available {
                "OK"
            } else {
                "UNAVAILABLE"
            },
            report.sandbox.detail
        );
        let _ = writeln!(
            out,
            "\nStale MCP Processes: {}",
            report.stale_processes.len()
        );
        for s in &report.stale_processes {
            let _ = writeln!(
                out,
                "  PID {} ({}) — {}",
                s.pid,
                s.binary_id,
                if s.killed {
                    s.fix_detail.as_deref().unwrap_or("killed")
                } else {
                    "stale (run `waylode doctor --fix` to SIGTERM)"
                }
            );
        }
        if !report.mcp_duplicates.is_empty() {
            let _ = writeln!(out, "\nMCP Registration Checks:");
            for d in &report.mcp_duplicates {
                let _ = writeln!(
                    out,
                    "  [{}] {} ({}): {}",
                    d.status, d.host, d.config_path, d.detail
                );
            }
        }
        if !report.fixes_applied.is_empty() {
            let _ = writeln!(out, "\nFixes Applied:");
            for f in &report.fixes_applied {
                let _ = writeln!(out, "  - {f}");
            }
        }
    }
    if report.ok {
        0
    } else {
        1
    }
}
