// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless `wl a2a` CLI: agent messages between two clones, carried by hand.
//!
//! A packet goes to standard output and is read from standard input unless a file is named, so
//! any channel the person already has moves it: `wl a2a export --to laptop | ssh laptop wl a2a
//! import --repo <path>`. Nothing here opens a connection.

use super::provenance::resolve_repo_path;
use crate::engine::agent_bus::remote::{
    self, ExportReport, HostIdentity, ImportReport, RemoteHostView, RemotePeer, MAX_PACKET_BYTES,
};
use crate::ipc_error::{CommandError, IpcErrorKind};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Some of the packet was not taken: the number the other subcommands use for an answer that is
/// only part of one.
const EXIT_INCOMPLETE: i32 = 3;

pub const A2A_USAGE: &str = "\
wl a2a — Carry agent messages between two clones of one repository

USAGE:
    wl a2a host [--label <name>] [--new-id] [--repo <path>] [--json]
    wl a2a export --to <host> [--out <file>] [--repo <path>] [--json]
    wl a2a import [--in <file>] [--repo <path>] [--json]
    wl a2a peers [--repo <path>] [--json]

SUBCOMMANDS:
    host      Show or name this clone; agents elsewhere write <callsign>@<name>
    export    Write a packet for one host: waiting messages, receipts and this host's live agents
    import    Read a packet from another host; reading one again delivers nothing twice
    peers     List the hosts and agents that imported packets named

OPTIONS:
    --label <name>   What other hosts call this one (lower-case letters, digits, '-')
    --new-id         Give this clone a new id, for one that was copied together with its .git
    --to <host>      The host's label or id
    --out <file>     Write the packet here (mode 0600) instead of to standard output
    --in <file>      Read the packet from here instead of from standard input
    --repo <path>    Repository path (defaults to current git checkout)
    --json           Emit machine-readable JSON. For export without --out it goes to standard
                     error, because standard output is the packet
    -h, --help       Print this help message

A FIRST EXCHANGE:
    wl a2a host --label desk
    ssh laptop wl a2a host --label laptop --repo <path there>
    wl a2a export --to laptop | ssh laptop wl a2a import --repo <path there>
    ssh laptop wl a2a export --to desk --repo <path there> | wl a2a import

Where 'wl' is not on PATH, here or on the other host, write its full path. In the Mac app that is
/Applications/Waylode.app/Contents/MacOS/wl.

The pipes above are for a POSIX shell. Windows PowerShell before 7.4 re-encodes what goes through
'|' and '>', so there write the packet with --out and read it with --in. For a file, prefer --out
to '>' in every shell: it writes the packet whole or not at all.

A packet is not signed or encrypted: move it over a channel only you can write to.

EXIT STATUS:
    0  done
    1  failure, or the packet was refused and nothing changed
    2  usage error, or the repository is not trusted
    3  the packet was read, but some of it was not taken; the reasons are printed
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A2aCommand {
    Host {
        label: Option<String>,
        new_id: bool,
        repo: Option<String>,
        json: bool,
    },
    Export {
        to: String,
        out: Option<PathBuf>,
        repo: Option<String>,
        json: bool,
    },
    Import {
        input: Option<PathBuf>,
        repo: Option<String>,
        json: bool,
    },
    Peers {
        repo: Option<String>,
        json: bool,
    },
    Help(&'static str),
}

/// The options of every subcommand; [`parse`] refuses the ones the named one does not take.
#[derive(Default)]
struct Options {
    label: Option<String>,
    to: Option<String>,
    out: Option<PathBuf>,
    input: Option<PathBuf>,
    repo: Option<String>,
    new_id: bool,
    json: bool,
}

/// Parses `wl a2a ...` arguments (excluding the leading `"a2a"` token).
pub fn parse(args: &[OsString]) -> Result<A2aCommand, String> {
    let Some(first) = args.first() else {
        return Err(
            "`wl a2a` requires a subcommand: host, export, import or peers (run `wl a2a --help`)"
                .to_string(),
        );
    };
    let sub = first
        .to_str()
        .ok_or_else(|| "non-UTF-8 argument to `wl a2a`".to_string())?;
    let takes: &[&str] = match sub {
        "-h" | "--help" => return Ok(A2aCommand::Help(A2A_USAGE)),
        "host" => &["--label", "--new-id"],
        "export" => &["--to", "--out"],
        "import" => &["--in"],
        "peers" => &[],
        other => {
            return Err(format!(
                "unknown subcommand `{other}` for `wl a2a` (host, export, import or peers)"
            ))
        }
    };

    let mut o = Options::default();
    let mut rest = args[1..].iter();
    while let Some(raw) = rest.next() {
        let arg = raw
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 argument to `wl a2a {sub}`"))?;
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (arg, None),
        };
        if matches!(flag, "-h" | "--help") {
            return Ok(A2aCommand::Help(A2A_USAGE));
        }
        if !matches!(flag, "--repo" | "--json") && !takes.contains(&flag) {
            return Err(format!("unknown argument `{arg}` for `wl a2a {sub}`"));
        }
        if matches!(flag, "--json" | "--new-id") {
            if inline.is_some() {
                return Err(format!("`{flag}` takes no value"));
            }
            match flag {
                "--json" => o.json = true,
                _ => o.new_id = true,
            }
            continue;
        }
        let value = match inline {
            Some(value) => value,
            None => rest
                .next()
                .and_then(|v| v.to_str())
                .ok_or_else(|| format!("`{flag}` requires a value"))?,
        };
        if value.is_empty() {
            return Err(format!("`{flag}` requires a non-empty value"));
        }
        match flag {
            "--label" => o.label = Some(value.to_string()),
            "--to" => o.to = Some(value.to_string()),
            "--out" => o.out = Some(PathBuf::from(value)),
            "--in" => o.input = Some(PathBuf::from(value)),
            _ => o.repo = Some(value.to_string()),
        }
    }

    let Options {
        label,
        to,
        out,
        input,
        repo,
        new_id,
        json,
    } = o;
    Ok(match sub {
        "host" => A2aCommand::Host {
            label,
            new_id,
            repo,
            json,
        },
        "export" => A2aCommand::Export {
            to: to.ok_or_else(|| {
                "`wl a2a export` requires `--to <host>`: the label or id of the host it is for"
                    .to_string()
            })?,
            out,
            repo,
            json,
        },
        "import" => A2aCommand::Import { input, repo, json },
        _ => A2aCommand::Peers { repo, json },
    })
}

/// Why a command stopped, with its exit status.
struct Failed {
    message: String,
    exit: i32,
}

impl From<CommandError> for Failed {
    fn from(error: CommandError) -> Self {
        let exit = match error.kind() {
            IpcErrorKind::RepositoryTrustRequired => 2,
            _ => 1,
        };
        Self {
            message: error.into_message(),
            exit,
        }
    }
}

impl From<String> for Failed {
    fn from(message: String) -> Self {
        Self { message, exit: 1 }
    }
}

/// The repository a command is about. Its remotes are asked and its agents' mailboxes written, so
/// it has to be one the person trusts, as for every other bus write.
fn trusted_repo(repo: Option<&str>) -> Result<String, Failed> {
    let path = resolve_repo_path(repo).map_err(|message| Failed { message, exit: 2 })?;
    crate::repository_trust::require(Path::new(&path))?;
    Ok(path)
}

pub fn run(cmd: A2aCommand) -> i32 {
    let (name, json) = match &cmd {
        A2aCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            return 0;
        }
        A2aCommand::Host { json, .. } => ("host", *json),
        A2aCommand::Export { json, .. } => ("export", *json),
        A2aCommand::Import { json, .. } => ("import", *json),
        A2aCommand::Peers { json, .. } => ("peers", *json),
    };
    let to_stderr = matches!(cmd, A2aCommand::Export { out: None, .. });
    match dispatch(cmd) {
        Ok(exit) => exit,
        Err(failed) => {
            if json {
                let answer = serde_json::json!({ "ok": false, "error": failed.message });
                let line = format!("{answer}\n");
                if to_stderr {
                    let _ = std::io::stderr().lock().write_all(line.as_bytes());
                } else {
                    let _ = std::io::stdout().lock().write_all(line.as_bytes());
                }
            } else {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "wl a2a {name}: {}",
                    failed.message
                );
            }
            failed.exit
        }
    }
}

fn dispatch(cmd: A2aCommand) -> Result<i32, Failed> {
    match cmd {
        A2aCommand::Help(_) => Ok(0),
        A2aCommand::Host {
            label,
            new_id,
            repo,
            json,
        } => {
            let repo = trusted_repo(repo.as_deref())?;
            let host = remote::host_identity(&repo, label.as_deref(), new_id)?;
            print_answer(json, &host, |out| write_host(out, &host))?;
            Ok(0)
        }
        A2aCommand::Export {
            to,
            out,
            repo,
            json,
        } => {
            let repo = trusted_repo(repo.as_deref())?;
            export(&repo, &to, out.as_deref(), json)
        }
        A2aCommand::Import { input, repo, json } => {
            let repo = trusted_repo(repo.as_deref())?;
            let bytes = read_packet(input.as_deref())?;
            let report = remote::import_packet(&repo, &bytes)?;
            print_answer(json, &report, |out| write_import(out, &report))?;
            Ok(if report.complete() {
                0
            } else {
                EXIT_INCOMPLETE
            })
        }
        A2aCommand::Peers { repo, json } => {
            let repo = trusted_repo(repo.as_deref())?;
            let (hosts, peers) = remote::remote_registry(&repo)?;
            let answer = serde_json::json!({ "hosts": hosts, "peers": peers });
            print_answer(json, &answer, |out| write_peers(out, &hosts, &peers))?;
            Ok(0)
        }
    }
}

/// Writes the packet, then records that it went out. In that order: a packet that was never
/// written must not read as exported, and one that was and is not recorded is only sent again.
fn export(repo: &str, to: &str, out: Option<&Path>, json: bool) -> Result<i32, Failed> {
    use std::io::IsTerminal;
    if out.is_none() && std::io::stdout().is_terminal() {
        return Err(Failed {
            message: "the packet would go to this terminal; pipe it to `wl a2a import` on the other host, or name a file with --out".into(),
            exit: 2,
        });
    }
    let packet = remote::export_packet(repo, to)?;
    let written = match out {
        // Written whole or not at all, so after a failure no packet holds the messages.
        Some(path) => write_packet_file(path, &packet.bytes).inspect_err(|_| {
            let _ = remote::forget_export(repo, &packet);
        }),
        // Some of it may have gone out before a pipe broke, so its messages stay noted.
        None => {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(&packet.bytes)
                .and_then(|()| stdout.flush())
                .map_err(|e| format!("cannot write the packet: {e}"))
        }
    };
    written?;
    remote::mark_exported(repo, &packet)?;
    if out.is_some() {
        print_answer(json, &packet.report, |w| write_export(w, &packet.report))?;
    } else {
        let mut stderr = std::io::stderr().lock();
        let _ = if json {
            writeln!(stderr, "{}", serde_json::json!(packet.report))
        } else {
            write_export(&mut stderr, &packet.report)
        };
    }
    Ok(0)
}

/// Writes `bytes` to `path` for this user alone. A link or a device is refused: the packet holds
/// agents' messages, and a link would put them where its target points.
fn write_packet_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => {
            return Err(format!(
                "{} is not a regular file; name another with --out",
                path.display()
            ))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot look at {}: {e}", path.display())),
    }
    let path = std::path::absolute(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !path.parent().is_some_and(Path::is_dir) {
        return Err(format!("the folder of {} does not exist", path.display()));
    }
    crate::engine::agent_bus::write_durable_atomic_0600(&path, bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The packet, read no further than one byte past the size every packet is held to.
fn read_packet(input: Option<&Path>) -> Result<Vec<u8>, Failed> {
    use std::io::IsTerminal;
    let cap = MAX_PACKET_BYTES as u64 + 1;
    let mut bytes = Vec::new();
    match input {
        Some(path) => {
            let failed = |e: std::io::Error| format!("cannot read {}: {e}", path.display());
            // Opening a pipe nobody writes to would wait for ever.
            if !std::fs::metadata(path).map_err(failed)?.is_file() {
                return Err(format!("{} is not a regular file", path.display()).into());
            }
            std::fs::File::open(path)
                .and_then(|file| file.take(cap).read_to_end(&mut bytes))
                .map_err(failed)?;
        }
        None => {
            let stdin = std::io::stdin();
            if stdin.is_terminal() {
                return Err(Failed {
                    message: "no packet on standard input; pipe `wl a2a export` into it, or name a file with --in".into(),
                    exit: 2,
                });
            }
            stdin
                .lock()
                .take(cap)
                .read_to_end(&mut bytes)
                .map_err(|e| format!("cannot read standard input: {e}"))?;
        }
    }
    Ok(bytes)
}

fn print_answer(
    json: bool,
    answer: &impl serde::Serialize,
    human: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
) -> Result<(), Failed> {
    let mut out = std::io::stdout().lock();
    if json {
        let text = serde_json::to_string_pretty(answer)
            .map_err(|e| format!("cannot serialize the answer: {e}"))?;
        let _ = writeln!(out, "{text}");
    } else {
        let _ = human(&mut out);
    }
    Ok(())
}

/// What another host wrote, safe to print: its control characters could move the cursor or fake a
/// line of this command's own.
fn shown(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

fn place(label: Option<&str>, id: &str) -> String {
    match label {
        Some(label) => format!("{} ({id})", shown(label)),
        None => id.to_string(),
    }
}

fn write_host(out: &mut dyn Write, host: &HostIdentity) -> std::io::Result<()> {
    writeln!(out, "host id: {}", host.host_id)?;
    match &host.label {
        Some(label) => writeln!(out, "label: {label}"),
        None => writeln!(
            out,
            "label: none (set one with `wl a2a host --label <name>`)"
        ),
    }
}

fn write_export(out: &mut dyn Write, r: &ExportReport) -> std::io::Result<()> {
    let to = match &r.to_host_id {
        Some(id) => place(r.to_label.as_deref(), id),
        None => r.to_label.clone().unwrap_or_default(),
    };
    writeln!(
        out,
        "packet for {to}: {} message(s), {} receipt(s), {} agent(s), {} bytes",
        r.messages, r.receipts, r.peers, r.bytes
    )?;
    if r.messages_left > 0 {
        writeln!(
            out,
            "{} more message(s) wait for the next packet",
            r.messages_left
        )?;
    }
    if r.peers_left > 0 {
        writeln!(
            out,
            "{} more agent(s) did not fit; the other host is told its list is partial",
            r.peers_left
        )?;
    }
    match &r.note {
        Some(note) => writeln!(out, "note: {note}"),
        None => Ok(()),
    }
}

fn write_import(out: &mut dyn Write, r: &ImportReport) -> std::io::Result<()> {
    let from = place(r.from_label.as_deref(), &r.from_host_id);
    writeln!(
        out,
        "packet from {from}: {} message(s), {} receipt(s) applied, {} agent(s)",
        r.messages.len(),
        r.receipts_applied,
        r.peers
    )?;
    if !r.peers_updated {
        writeln!(
            out,
            "a newer packet from that host was read before, so its agents were kept as they were"
        )?;
    }
    if r.peers_refused > 0 {
        writeln!(
            out,
            "{} agent(s) left out: their names cannot be used here",
            r.peers_refused
        )?;
    }
    if let Some(note) = &r.note {
        writeln!(out, "note: {note}")?;
    }
    for m in &r.messages {
        write!(out, "  {} {}", m.outcome, shown(&m.msg_id))?;
        if let Some(to) = &m.to_peer {
            write!(out, " to {}", shown(to))?;
        }
        if let Some(why) = &m.reason {
            write!(out, ": {}", shown(why))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn write_peers(
    out: &mut dyn Write,
    hosts: &[RemoteHostView],
    peers: &[RemotePeer],
) -> std::io::Result<()> {
    if hosts.is_empty() {
        return writeln!(out, "no packet from another host has been imported");
    }
    for host in hosts {
        writeln!(
            out,
            "{}{}: {} agent(s)",
            place(host.label.as_deref(), &host.host_id),
            if host.stale { " [stale]" } else { "" },
            host.peers
        )?;
        for p in peers.iter().filter(|p| p.host_id == host.host_id) {
            write!(out, "  {}  {}", shown(&p.address), shown(&p.provider))?;
            for (name, value) in [("role", &p.role), ("job", &p.job_id), ("branch", &p.branch)] {
                if let Some(value) = value {
                    write!(out, "  {name}={}", shown(value))?;
                }
            }
            writeln!(out)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<A2aCommand, String> {
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn every_subcommand_parses_its_own_options_in_both_spellings() {
        assert_eq!(
            parsed(&["host", "--label", "desk", "--new-id", "--json"]),
            Ok(A2aCommand::Host {
                label: Some("desk".into()),
                new_id: true,
                repo: None,
                json: true,
            })
        );
        assert_eq!(
            parsed(&["export", "--to=laptop", "--out=p.json", "--repo", "/r"]),
            Ok(A2aCommand::Export {
                to: "laptop".into(),
                out: Some("p.json".into()),
                repo: Some("/r".into()),
                json: false,
            })
        );
        assert_eq!(
            parsed(&["import", "--in", "p.json"]),
            Ok(A2aCommand::Import {
                input: Some("p.json".into()),
                repo: None,
                json: false,
            })
        );
        assert_eq!(
            parsed(&["peers", "--json"]),
            Ok(A2aCommand::Peers {
                repo: None,
                json: true,
            })
        );
        assert_eq!(parsed(&["export", "-h"]), Ok(A2aCommand::Help(A2A_USAGE)));
    }

    /// A packet for `laptop` is refused by a clone that has no label yet.
    #[test]
    fn the_first_exchange_names_both_hosts_before_a_packet_goes() {
        let at = |line: &str| A2A_USAGE.find(line).unwrap_or_else(|| panic!("{line}"));
        let packet = at("export --to laptop");
        assert!(at("host --label desk") < packet);
        assert!(at("host --label laptop") < packet);
    }

    #[test]
    fn the_help_says_when_to_write_a_file_instead_of_a_pipe() {
        assert!(A2A_USAGE.contains("PowerShell before 7.4"));
        assert!(A2A_USAGE.contains("write the packet with --out and read it with --in"));
    }

    #[test]
    fn a_wrong_command_line_is_refused_not_guessed() {
        for (args, says) in [
            (&[][..], "requires a subcommand"),
            (&["send"][..], "unknown subcommand"),
            (&["export"][..], "requires `--to"),
            (&["export", "--to"][..], "requires a value"),
            (&["export", "--to="][..], "non-empty"),
            (&["import", "--out", "x"][..], "unknown argument"),
            (&["import", "packet.json"][..], "unknown argument"),
            (&["host", "--json=yes"][..], "takes no value"),
        ] {
            let refused = parsed(args).expect_err("refused");
            assert!(refused.contains(says), "{args:?}: {refused}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_packet_file_is_private_and_never_written_through_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("p.json");
        std::fs::write(&file, "old").expect("old");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("mode");
        write_packet_file(&file, b"new").expect("write");
        assert_eq!(std::fs::read(&file).expect("read"), b"new");
        let mode = std::fs::metadata(&file).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&file, &link).expect("link");
        assert!(write_packet_file(&link, b"x").is_err());
        assert!(write_packet_file(&dir.path().join("no/p.json"), b"x").is_err());
        assert_eq!(std::fs::read(&file).expect("read"), b"new");
    }

    #[test]
    fn a_file_is_read_no_further_than_a_packet_may_be_long() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("p.json");
        std::fs::write(&file, vec![b'a'; MAX_PACKET_BYTES + 100]).expect("write");
        let read = read_packet(Some(&file)).unwrap_or_else(|f| panic!("{}", f.message));
        assert_eq!(read.len(), MAX_PACKET_BYTES + 1);
        assert!(read_packet(Some(dir.path())).is_err());
    }

    #[test]
    fn what_another_host_wrote_cannot_drive_the_terminal() {
        assert_eq!(shown("a\u{1b}[2J\nb"), "a\\u{1b}[2J\\nb");
    }
}
