//! Standalone headless Waylode CLI (`waylode connect`, `waylode skills`).
//!
//! Backed by the exact same `waylode_core::agent_connect` and
//! `waylode_core::host_registry` engine that the desktop `AgentConnectPanel`
//! calls through `cmd_agent_connect_plan` and `cmd_agent_connect_apply`.

use serde_json::json;
use std::path::PathBuf;
use waylode_core::agent_connect::{
    apply_for_this_app_with_options, plan_for_this_app_with_options, ConnectActionState,
    ConnectOptions,
};
use waylode_core::host_registry::{
    all_adapters, inspect_router_skill, install_router_skill, HostId, ROUTER_SKILL_NAME,
};
use waylode_core::mcp_discovery::McpProfile;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
waylode — Headless onboarding & skills CLI for Waylode MCP

USAGE:
    waylode <SUBCOMMAND> [OPTIONS]

SUBCOMMANDS:
    connect              Preview or apply Waylode MCP onboarding across detected hosts
      --plan             Preview the onboarding plan without writing (default)
      --apply            Apply the onboarding plan (links, MCP configs, router skill)
      --host <name>      Target host (repeatable): claude, codex, antigravity, cursor,
                         vscode, windsurf, zed, jetbrains, cline
      --profile <name>   Progressive MCP profile: core, worktree, review, full (default: core)
      --no-skills        Skip installing the waylode-router skill
      --json             Emit structured JSON output on stdout

    skills <ACTION>      Inspect or install the waylode-router skill safely (.waylode-managed)
      list               List supported hosts and router-skill paths
      status             Check router-skill installation status across hosts
      install            Install or update the router skill safely
      --host <name>      Target host (repeatable)
      --json             Emit structured JSON output on stdout

GLOBAL OPTIONS:
    -h, --help           Print help information
    -V, --version        Print version
";

fn resolve_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn main() {
    waylode_core::engine::process::run_process_as_background();
    waylode_core::engine::process::run_process_with_shared_spawn_budget();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    let Some((first, rest)) = args.split_first() else {
        print!("{USAGE}");
        return 0;
    };
    match first.as_str() {
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            0
        }
        "-V" | "--version" | "version" => {
            println!("waylode {VERSION}");
            0
        }
        "connect" => run_connect(rest),
        "skills" => run_skills(rest),
        other => {
            eprintln!("waylode: unknown subcommand '{other}' (see --help)");
            2
        }
    }
}

fn run_connect(args: &[String]) -> i32 {
    let mut do_apply = false;
    let mut json_out = false;
    let mut hosts: Vec<HostId> = Vec::new();
    let mut profile = Some(McpProfile::Core);
    let mut install_skills = true;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return 0;
            }
            "--plan" => do_apply = false,
            "--apply" => do_apply = true,
            "--json" => json_out = true,
            "--no-skills" => install_skills = false,
            "--host" => {
                let Some(raw) = args.get(i + 1) else {
                    eprintln!("waylode connect: --host requires a value");
                    return 2;
                };
                match HostId::parse(raw) {
                    Some(h) => hosts.push(h),
                    None => {
                        eprintln!("waylode connect: unknown host '{raw}'");
                        return 2;
                    }
                }
                i += 1;
            }
            "--profile" => {
                let Some(raw) = args.get(i + 1) else {
                    eprintln!("waylode connect: --profile requires a value");
                    return 2;
                };
                match McpProfile::parse(raw) {
                    Some(p) => profile = Some(p),
                    None => {
                        eprintln!("waylode connect: unknown profile '{raw}' (expected core, worktree, review, or full)");
                        return 2;
                    }
                }
                i += 1;
            }
            other => {
                eprintln!("waylode connect: unknown option '{other}' (see --help)");
                return 2;
            }
        }
        i += 1;
    }

    let options = ConnectOptions {
        hosts: if hosts.is_empty() { None } else { Some(hosts) },
        profile,
        install_skills,
    };

    if do_apply {
        let outcome = apply_for_this_app_with_options(&options);
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&outcome).unwrap_or_else(|_| "{}".into())
            );
        } else {
            for r in &outcome.results {
                let mark = if r.ok { "OK" } else { "FAIL" };
                println!("[{mark}] {} — {}", r.id, r.message);
            }
            if !outcome.plan.available && !outcome.plan.reason.is_empty() {
                eprintln!("{}", outcome.plan.reason);
            }
        }
        let any_failed = outcome.results.iter().any(|r| !r.ok);
        if !outcome.plan.available || any_failed {
            1
        } else {
            0
        }
    } else {
        let plan = plan_for_this_app_with_options(&options);
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).unwrap_or_else(|_| "{}".into())
            );
        } else {
            if !plan.available {
                println!("Unavailable: {}", plan.reason);
                return 1;
            }
            println!("MCP binary: {}", plan.mcp_path);
            if !plan.hook_path.is_empty() {
                println!("Hook binary: {}", plan.hook_path);
            }
            println!(
                "Detected hosts: {}",
                if plan.agents_found.is_empty() {
                    "(none)".to_string()
                } else {
                    plan.agents_found.join(", ")
                }
            );
            for action in &plan.actions {
                let tag = match action.state {
                    ConnectActionState::Todo => "TODO",
                    ConnectActionState::Done => "DONE",
                    ConnectActionState::Blocked => "BLOCKED",
                };
                println!("[{tag}] {} -> {}", action.title, action.target);
            }
        }
        if plan.available {
            0
        } else {
            1
        }
    }
}

fn run_skills(args: &[String]) -> i32 {
    let mut action = "status";
    let mut json_out = false;
    let mut hosts: Vec<HostId> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return 0;
            }
            "list" => action = "list",
            "status" => action = "status",
            "install" => action = "install",
            "--json" => json_out = true,
            "--host" => {
                let Some(raw) = args.get(i + 1) else {
                    eprintln!("waylode skills: --host requires a value");
                    return 2;
                };
                match HostId::parse(raw) {
                    Some(h) => hosts.push(h),
                    None => {
                        eprintln!("waylode skills: unknown host '{raw}'");
                        return 2;
                    }
                }
                i += 1;
            }
            other => {
                eprintln!("waylode skills: unknown option '{other}' (see --help)");
                return 2;
            }
        }
        i += 1;
    }

    let home = resolve_home();
    let targets: Vec<HostId> = if hosts.is_empty() {
        HostId::ALL.to_vec()
    } else {
        hosts
    };

    match action {
        "list" => {
            let items: Vec<_> = all_adapters()
                .iter()
                .filter(|a| targets.contains(&a.id))
                .map(|a| {
                    json!({
                        "host": a.key(),
                        "label": a.label,
                        "skill": ROUTER_SKILL_NAME,
                        "path": a.router_skill_dir(&home).join("SKILL.md"),
                    })
                })
                .collect();
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".into())
                );
            } else {
                for item in &items {
                    println!(
                        "{:<12} {} -> {}",
                        item["host"].as_str().unwrap_or(""),
                        item["label"].as_str().unwrap_or(""),
                        item["path"].as_str().unwrap_or("")
                    );
                }
            }
            0
        }
        "status" => {
            let statuses: Vec<_> = targets
                .iter()
                .map(|&h| inspect_router_skill(h, &home))
                .collect();
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&statuses).unwrap_or_else(|_| "[]".into())
                );
            } else {
                for s in &statuses {
                    println!("[{:?}] {} ({}) — {}", s.state, s.host, s.path, s.detail);
                }
            }
            0
        }
        "install" => {
            let mut results = Vec::new();
            let mut failed = false;
            for h in targets {
                match install_router_skill(h, &home) {
                    Ok(status) => results.push(json!({ "ok": true, "status": status })),
                    Err(err) => {
                        failed = true;
                        results.push(json!({ "ok": false, "host": h.as_str(), "error": err }));
                    }
                }
            }
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".into())
                );
            } else {
                for r in &results {
                    if r["ok"].as_bool() == Some(true) {
                        println!(
                            "[OK] {} -> {}",
                            r["status"]["host"].as_str().unwrap_or(""),
                            r["status"]["path"].as_str().unwrap_or("")
                        );
                    } else {
                        eprintln!(
                            "[FAIL] {} — {}",
                            r["host"].as_str().unwrap_or(""),
                            r["error"].as_str().unwrap_or("")
                        );
                    }
                }
            }
            if failed {
                1
            } else {
                0
            }
        }
        _ => 2,
    }
}
