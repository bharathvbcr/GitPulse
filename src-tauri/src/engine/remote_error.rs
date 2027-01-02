// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Says in plain words why a clone, fetch, pull or push failed.
//!
//! Git and OpenSSH report the reason in their own terms ("could not read
//! Username for …: terminal prompts disabled", "Host key verification
//! failed."), and the first line of it is often not the useful one. The
//! sentence written here goes in front of their text, which is kept, with any
//! credential in it redacted.
//!
//! This only chooses words. It gives the error no
//! [`IpcErrorKind`], because part of a remote's stderr is written
//! by the server and by the repository's own pre-push hook, and text like that
//! must never decide what the app offers to do (see [`crate::ipc_error`]).

use crate::ipc_error::{CommandError, IpcErrorKind};

const HOST_KEY_CHANGED: &str = "The remote's SSH host key is not the one this computer has on record. Do not go on until you know why it changed: check the new fingerprint with whoever runs the host.";
const HOST_KEY_UNKNOWN: &str = "This computer does not trust the remote's SSH host key yet. Connect to the host once with ssh in a terminal, check its fingerprint, then try again.";
const HOST_KEY_ALGORITHM: &str = "SSH and the remote share no host key algorithm, so the connection was refused before any key was checked. This is a configuration mismatch, not an unknown key: an old OpenSSH on one side, or a HostKeyAlgorithms setting in ~/.ssh/config.";
const AUTH_FAILED: &str = "The remote refused your credentials. Check that your SSH key is loaded in the agent, or that your credential helper holds a current token with access to this repository, then try again.";
const UNREACHABLE: &str =
    "The remote could not be reached. Check your network or VPN connection, then try again.";
const REJECTED: &str = "The remote has commits this branch does not include, so the push was rejected. Pull or fetch them first, then push again.";

/// `error` with its reason in plain words first. An error its producer already
/// typed (a trust refusal, a deferral, a cancel), and one that matches nothing
/// here, keeps its text apart from the redaction.
pub(crate) fn explain(error: CommandError) -> CommandError {
    if error
        .origin()
        .is_some_and(|k| k != IpcErrorKind::Unclassified)
    {
        return error;
    }
    error.wrap(|raw| {
        let shown = crate::ledger::redact::text(raw);
        match reason(raw) {
            Some(why) => format!("{why}\n\n{shown}"),
            None => shown,
        }
    })
}

/// The reason in git's or ssh's own closing lines. Each phrase is matched at
/// the start of a line, where git and ssh print it, so a server banner
/// (`remote: …`) or a hook's test log that mentions one in passing is not read.
fn reason(stderr: &str) -> Option<&'static str> {
    let lines: Vec<String> = stderr
        .lines()
        .map(|line| line.trim().to_ascii_lowercase())
        .collect();
    let any = |test: fn(&str) -> bool| lines.iter().any(|line| test(line));
    if any(|l| l.starts_with('@') && l.contains("remote host identification has changed")) {
        Some(HOST_KEY_CHANGED)
    } else if any(|l| {
        l.starts_with("unable to negotiate with ") && l.contains(": no matching host key type")
    }) {
        Some(HOST_KEY_ALGORITHM)
    } else if any(|l| l.starts_with("host key verification failed")) {
        Some(HOST_KEY_UNKNOWN)
    } else if any(is_auth_failure) {
        Some(AUTH_FAILED)
    } else if any(is_unreachable) {
        Some(UNREACHABLE)
    } else if any(is_rejected_ref) && any(|l| l.starts_with("error: failed to push some refs")) {
        Some(REJECTED)
    } else {
        None
    }
}

/// git's `fatal: unable to access '<url>': <curl's reason>`, past the URL.
fn http_failure(line: &str) -> Option<&str> {
    line.strip_prefix("fatal: unable to access '")?
        .split_once("': ")
        .map(|(_, why)| why)
}

fn is_auth_failure(line: &str) -> bool {
    // `user@host: Permission denied (publickey).`, ssh's own shape: one word
    // before the colon, so a path in a hook's output does not match.
    let ssh = line
        .split_once(": permission denied (")
        .is_some_and(|(who, how)| {
            who.contains('@') && !who.contains(char::is_whitespace) && how.ends_with(").")
        });
    let gave_up = line.starts_with("received disconnect from ")
        && line.ends_with(": too many authentication failures");
    ssh || gave_up
        || line.starts_with("fatal: authentication failed for ")
        || line.starts_with("fatal: could not read username for ")
        || line.starts_with("fatal: could not read password for ")
        || http_failure(line).is_some_and(|why| {
            why.ends_with("returned error: 401") || why.ends_with("returned error: 403")
        })
}

fn is_unreachable(line: &str) -> bool {
    const CURL: &[&str] = &[
        "could not resolve ",
        "couldn't connect ",
        "could not connect ",
        "failed to connect ",
        "connection timed out",
        "operation timed out",
    ];
    line.starts_with("ssh: could not resolve hostname ")
        || line.starts_with("ssh: connect to host ")
        || line.starts_with("fatal: unable to look up ")
        || line.starts_with("fatal: unable to connect to ")
        || http_failure(line).is_some_and(|why| CURL.iter().any(|start| why.starts_with(start)))
}

/// A ref refused for commits it would drop. A fetch prints the same line for a
/// local branch it could not move, so the caller asks for push's own line too.
fn is_rejected_ref(line: &str) -> bool {
    line.starts_with("! [rejected]")
        && ["(fetch first)", "(non-fast-forward)", "(stale info)"]
            .iter()
            .any(|why| line.ends_with(why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_and_ssh_failures_get_their_reason() {
        for (stderr, expected) in [
            (
                "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
                AUTH_FAILED,
            ),
            (
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
                AUTH_FAILED,
            ),
            (
                "remote: Permission to a/b.git denied to c.\nfatal: unable to access 'https://github.com/a/b.git/': The requested URL returned error: 403",
                AUTH_FAILED,
            ),
            (
                "Host key verification failed.\nfatal: Could not read from remote repository.",
                HOST_KEY_UNKNOWN,
            ),
            (
                "@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@@@@\nHost key verification failed.",
                HOST_KEY_CHANGED,
            ),
            (
                "Unable to negotiate with 10.0.0.1 port 22: no matching host key type found. Their offer: ssh-rsa\nfatal: Could not read from remote repository.",
                HOST_KEY_ALGORITHM,
            ),
            (
                "Received disconnect from 10.0.0.1 port 22:2: Too many authentication failures",
                AUTH_FAILED,
            ),
            (
                "ssh: Could not resolve hostname git.corp: Name or service not known\nfatal: Could not read from remote repository.",
                UNREACHABLE,
            ),
            (
                "ssh: connect to host git.corp port 22: Connection timed out",
                UNREACHABLE,
            ),
            (
                "fatal: unable to access 'https://h/a.git/': Could not resolve host: h",
                UNREACHABLE,
            ),
            (
                "To h:a.git\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to 'h:a.git'",
                REJECTED,
            ),
        ] {
            assert_eq!(reason(stderr), Some(expected), "{stderr}");
            let shown = explain(CommandError::plain(stderr));
            assert!(shown.message().starts_with(expected), "{shown:?}");
            assert!(shown.message().ends_with(stderr), "{shown:?}");
            assert_eq!(shown.kind(), IpcErrorKind::Unclassified);
        }
    }

    #[test]
    fn what_a_server_or_a_hook_prints_is_not_read_as_the_reason() {
        for stderr in [
            "remote: Host key verification failed.",
            "remote: fatal: Authentication failed for 'x'",
            "test net::retries ... ssh: connect to host h port 22: ok",
            "./run.sh: line 3: /opt/a: Permission denied (os error 13)",
            " ! [remote rejected] main -> main (pre-receive hook declined)",
            "fatal: unable to access 'https://h/could not resolve /': SSL certificate problem",
            "CONFLICT (content): Merge conflict in a.txt",
            "From h:a\n ! [rejected]        main -> main  (non-fast-forward)",
        ] {
            assert_eq!(reason(stderr), None, "{stderr}");
            assert_eq!(explain(CommandError::plain(stderr)).message(), stderr);
        }
    }

    #[test]
    fn a_typed_error_is_left_as_its_producer_wrote_it() {
        let typed = CommandError::typed(
            IpcErrorKind::RepositoryTrustRequired,
            "Host key verification failed.",
        );
        assert_eq!(explain(typed.clone()), typed);
    }

    #[test]
    fn a_credential_in_the_remote_url_is_not_shown() {
        let shown = explain(CommandError::plain(
            "fatal: Authentication failed for 'https://me:hunter2pass@git.corp/a.git/'",
        ));
        assert!(shown.message().starts_with(AUTH_FAILED), "{shown:?}");
        assert!(!shown.message().contains("hunter2pass"), "{shown:?}");
        assert!(shown.message().contains("git.corp/a.git"), "{shown:?}");
    }
}
