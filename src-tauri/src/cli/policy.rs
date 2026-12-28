// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode policy status` and `waylode policy check`: what an organization's
//! managed files decide on this machine, and whether a policy file is valid
//! before it is rolled out. `waylode policy console` serves the page to write one.
//! `waylode policy install` puts one in place. All are local, and only `install`
//! changes anything.

use crate::enterprise_policy::{
    check_policy,
    locks::{LockedSetting, LOCKABLE},
    parse_policy, read_policy_text, PolicyCheck,
};
use crate::enterprise_status::{current, EnterprisePolicyState, EnterprisePolicyStatus};
use serde::Serialize;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyCommand {
    Status { json: bool },
    Check { file: PathBuf, json: bool },
    Install { file: PathBuf },
    Console,
    Help,
}

const USAGE: &str = "\
waylode policy — Show and check the organization policy (policy.json)

USAGE:
    waylode policy status [--json]
    waylode policy check <file> [--json]
    waylode policy install <file>
    waylode policy console

SUBCOMMANDS:
    status           Show whether this machine is managed, what is locked, and every
                     policy entry that is not in force
    check <file>     Validate a policy file before installing it. File ownership is
                     not checked, since the file is not installed yet
    install <file>   Check a policy file and install it on this machine. Run it as an
                     administrator, or with sudo. One that would be rejected is
                     not installed, and a folder that others can change is refused
    console          Serve a page on this machine to write a policy file in a
                     browser. It changes nothing, and stops when unused

OPTIONS:
    --json           Emit machine-readable JSON
    -h, --help       Print this help message

EXIT STATUS:
    0  no policy or isolation floor, or all of it is in force (after `install`:
       of what was installed)
    1  the policy is rejected or ignored, part of it is not in force, or the
       isolation floor is ignored or cannot be verified, or nothing was installed
    2  wrong arguments

SETTINGS A POLICY CAN LOCK (locked_tool_config):
";

pub fn parse(args: &[OsString]) -> Result<PolicyCommand, String> {
    let mut json = false;
    let mut words: Vec<&OsString> = Vec::new();
    for arg in args {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(PolicyCommand::Help),
            Some("--json") => json = true,
            Some(other) if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `waylode policy`"));
            }
            _ => words.push(arg),
        }
    }
    match words.as_slice() {
        [] => Ok(PolicyCommand::Help),
        [sub] if *sub == "status" => Ok(PolicyCommand::Status { json }),
        [sub] if *sub == "console" && !json => Ok(PolicyCommand::Console),
        [sub] if *sub == "console" => {
            Err("`--json` does not apply to `waylode policy console`".into())
        }
        [sub] if *sub == "check" || *sub == "install" => Err(format!(
            "`waylode policy {}` requires a <file>",
            sub.to_string_lossy()
        )),
        [sub, _] if *sub == "install" && json => {
            Err("`--json` does not apply to `waylode policy install`".into())
        }
        [sub, file] if *sub == "install" => Ok(PolicyCommand::Install {
            file: PathBuf::from(file),
        }),
        [sub, file] if *sub == "check" => Ok(PolicyCommand::Check {
            file: PathBuf::from(file),
            json,
        }),
        [sub, ..]
            if ["status", "check", "install", "console"]
                .iter()
                .any(|s| *sub == *s) =>
        {
            Err(format!(
                "too many arguments for `waylode policy {}`",
                sub.to_string_lossy()
            ))
        }
        [sub, ..] => Err(format!(
            "unknown subcommand `{}` for `waylode policy`",
            sub.to_string_lossy()
        )),
    }
}

/// The same limit an installed policy is read under.
fn check_file(file: &Path) -> PolicyCheck {
    check_policy(
        read_policy_text(file)
            .and_then(|text| parse_policy(&text).map_err(|e| format!("'{}': {e}", file.display()))),
    )
}

fn push_list(out: &mut String, title: &str, lines: impl ExactSizeIterator<Item = String>) {
    if lines.len() == 0 {
        return;
    }
    let _ = writeln!(out, "{title}:");
    for line in lines {
        let _ = writeln!(out, "  - {line}");
    }
}

fn push_locks(out: &mut String, locks: &[LockedSetting]) {
    push_list(
        out,
        "Locked settings",
        locks
            .iter()
            .map(|l| format!("{} = {} ({})", l.path, l.value, l.label)),
    );
}

fn render_status(status: &EnterprisePolicyStatus) -> String {
    let mut out = String::new();
    let searched = status.searched_paths.join(", ");
    let path = status.path.as_deref().unwrap_or_default();
    let _ = match status.state {
        EnterprisePolicyState::Unmanaged => {
            writeln!(out, "Policy: none installed (looked in {searched})")
        }
        EnterprisePolicyState::Unsupported => {
            writeln!(out, "Policy: not supported on this platform")
        }
        EnterprisePolicyState::Managed => writeln!(out, "Policy: in force from {path}"),
        EnterprisePolicyState::Rejected => writeln!(
            out,
            "Policy: REJECTED ({path})\n  {}\n  Updates are blocked and lockable settings cannot be changed until it is fixed.\n  Safe defaults apply, and agents do not get the MCP tools that can be switched off.",
            status.reason.as_deref().unwrap_or("no reason given")
        ),
    };
    if status.updates_disabled {
        out.push_str("Updates: turned off\n");
    }
    if let Some(channel) = &status.pinned_channel {
        let _ = writeln!(out, "Update channel: pinned to {channel}");
    }
    if let Some(url) = &status.custom_update_base_url {
        let _ = writeln!(out, "Update address: {url}");
    }
    push_locks(&mut out, &status.locked_settings);
    push_list(&mut out, "NOT in force", status.problems.iter().cloned());

    let floor = &status.floor;
    if let Some(error) = &floor.error {
        let _ = writeln!(
            out,
            "Isolation floor: ERROR, new sessions are refused\n  {error}"
        );
    } else if let Some(posture) = &floor.min_posture {
        use crate::isolation::effective::FloorTrustLevel;
        let kind = if floor.trust_level == FloorTrustLevel::EnterpriseEnforced {
            "enforced"
        } else {
            "advisory, from the user's own directory"
        };
        let org = floor.org_id.as_deref().unwrap_or("unnamed organization");
        let _ = writeln!(out, "Isolation floor: at least {posture} ({kind}, {org})");
        push_list(
            &mut out,
            "Isolation settings tightened by the floor",
            floor.violations.iter().cloned(),
        );
    } else {
        out.push_str("Isolation floor: none\n");
    }
    out
}

fn render_check(check: &PolicyCheck) -> String {
    let mut out = String::new();
    if let Some(error) = &check.error {
        let _ = writeln!(out, "INVALID: this policy would be rejected\n  {error}");
        return out;
    }
    out.push_str(if check.ok {
        "OK: every entry would be in force\n"
    } else {
        "INCOMPLETE: part of this policy would not be in force\n"
    });
    push_locks(&mut out, &check.locked_settings);
    push_list(&mut out, "NOT in force", check.problems.iter().cloned());
    out
}

fn help() -> String {
    let mut out = USAGE.to_owned();
    for lockable in LOCKABLE {
        let _ = writeln!(out, "    {:<38} {}", lockable.path, lockable.label);
    }
    out
}

fn emit<T: Serialize>(value: &T, json: bool, text: impl FnOnce(&T) -> String) {
    let rendered = if json {
        serde_json::to_string_pretty(value)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":\"{e}\"}}"))
            + "\n"
    } else {
        text(value)
    };
    // A reader that went away must not turn this into a panic.
    let _ = std::io::stdout().lock().write_all(rendered.as_bytes());
}

pub fn run(command: PolicyCommand) -> i32 {
    let ok = match command {
        PolicyCommand::Help => {
            let _ = std::io::stdout().lock().write_all(help().as_bytes());
            true
        }
        PolicyCommand::Console => {
            let served = crate::enterprise_console::serve_here(|address| {
                let _ = writeln!(
                    std::io::stdout().lock(),
                    "Open this address in a browser on this machine. It works once, for two minutes:\n\n  {address}\n\nPress Ctrl+C to stop."
                );
            });
            if let Err(error) = &served {
                eprintln!("{error}");
            }
            served.is_ok()
        }
        PolicyCommand::Status { json } => {
            let status = current();
            emit(&status, json, render_status);
            status.is_healthy()
        }
        PolicyCommand::Check { file, json } => {
            let check = check_file(&file);
            emit(&check, json, render_check);
            check.ok
        }
        PolicyCommand::Install { file } => match crate::enterprise_install::install(&file) {
            Ok(installed) => {
                let mut out = format!("Installed {}\n", installed.path.display());
                push_list(&mut out, "NOT in force", installed.problems.iter().cloned());
                let _ = std::io::stdout().lock().write_all(out.as_bytes());
                installed.problems.is_empty()
            }
            Err(error) => {
                eprintln!("{error}");
                false
            }
        },
    };
    i32::from(!ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<PolicyCommand, String> {
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn parses_subcommands_and_refuses_the_rest() {
        assert_eq!(
            parsed(&["status", "--json"]),
            Ok(PolicyCommand::Status { json: true })
        );
        assert_eq!(
            parsed(&["check", "p.json"]),
            Ok(PolicyCommand::Check {
                file: "p.json".into(),
                json: false
            })
        );
        assert_eq!(parsed(&["console"]), Ok(PolicyCommand::Console));
        assert_eq!(
            parsed(&["install", "p.json"]),
            Ok(PolicyCommand::Install {
                file: "p.json".into()
            })
        );
        assert_eq!(parsed(&[]), Ok(PolicyCommand::Help));
        for bad in [
            &["check"][..],
            &["status", "extra"],
            &["bogus"],
            &["console", "extra"],
            &["console", "--json"],
            &["status", "--yaml"],
            &["install"],
            &["install", "a", "b"],
            &["install", "p.json", "--json"],
        ] {
            assert!(parsed(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn check_tells_valid_partly_enforced_and_rejected_apart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("policy.json");
        let check = |text: &str| {
            std::fs::write(&file, text).unwrap();
            check_file(&file)
        };
        let good = check(r#"{"locked_tool_config":{"mcp":{"terminal":false}}}"#);
        assert!(good.ok);
        assert!(render_check(&good).contains("mcp.terminal = false"));

        let partial = check(r#"{"locked_tool_config":{"mcp":{"termnal":false}}}"#);
        assert!(!partial.ok && partial.error.is_none());
        assert!(render_check(&partial).contains("mcp.termnal"));

        let invalid = check(r#"{"schema_version":9}"#);
        assert!(!invalid.ok);
        assert!(render_check(&invalid).starts_with("INVALID"));

        std::fs::remove_file(&file).unwrap();
        assert!(check_file(&file).error.is_some());
    }

    #[test]
    fn help_lists_every_lockable_setting() {
        let help = help();
        for lockable in LOCKABLE {
            assert!(help.contains(lockable.path), "{}", lockable.path);
        }
    }
}
