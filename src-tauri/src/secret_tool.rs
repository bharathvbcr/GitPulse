// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Linux keyring (GNOME Keyring, KWallet) through `secret-tool`.
//!
//! The one owner of that command line, for forge and tracker tokens
//! (`github::forge::keychain`) and for the Claude API key ([`SecretToolItems`]).
//! A secret goes in on stdin: a process's arguments are readable by every other
//! process of this user.
//!
//! This is weaker than the macOS Keychain. The keyring gives an unlocked item
//! to any process of the same user without asking, a Native-level agent
//! included.

use crate::engine::process::{build_capture_command, run_bounded_capped, BoundedRun};
use crate::secitem::GenericPasswords;
use std::time::Duration;
use zeroize::Zeroize;

/// For a call that can't raise a prompt.
const QUICK_TIMEOUT: Duration = Duration::from_secs(5);
/// Long enough for a person to answer the keyring's own unlock prompt.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_CAP: usize = 8192;

/// Where `secret-tool` is, or `None` when it isn't installed.
pub(crate) fn find() -> Option<String> {
    crate::engine::process::find_external_tool("secret-tool")
}

/// Why a store or a clear did not happen.
pub(crate) enum Failure {
    /// `secret-tool` could not be run to its end.
    NotRun(String),
    /// It ran and the keyring said no, with its reason when it gave one.
    Refused(Option<String>),
}

fn run(
    tool: &str,
    verb: &[&str],
    attributes: &[(&str, &str)],
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<BoundedRun, String> {
    let mut args = verb.to_vec();
    for (name, value) in attributes {
        args.extend([*name, *value]);
    }
    let cmd = build_capture_command(tool, &args, None, &[], None, None);
    run_bounded_capped(cmd, "secret-tool", timeout, stdin, OUTPUT_CAP).map_err(|e| e.into_message())
}

/// `secret-tool lookup` with nothing decided about its answer. The caller owns
/// the output, which holds the secret.
pub(crate) fn lookup(
    tool: &str,
    attributes: &[(&str, &str)],
    timeout: Duration,
) -> Result<BoundedRun, String> {
    run(tool, &["lookup"], attributes, None, timeout)
}

/// Saves `secret`, replacing the item with the same attributes in one step.
pub(crate) fn store(
    tool: &str,
    label: &str,
    attributes: &[(&str, &str)],
    secret: &[u8],
) -> Result<(), Failure> {
    let out = run(
        tool,
        &["store", "--label", label],
        attributes,
        Some(secret),
        PROMPT_TIMEOUT,
    )
    .map_err(Failure::NotRun)?;
    if out.success {
        Ok(())
    } else {
        Err(Failure::Refused(first_line(&out.stderr)))
    }
}

/// Removes the items with these attributes. `clear` also fails, without a
/// word, when there was nothing to remove, which is not a failure here.
pub(crate) fn clear(tool: &str, attributes: &[(&str, &str)]) -> Result<(), Failure> {
    let out = run(tool, &["clear"], attributes, None, PROMPT_TIMEOUT).map_err(Failure::NotRun)?;
    match first_line(&out.stderr) {
        Some(why) if !out.success => Err(Failure::Refused(Some(why))),
        _ => Ok(()),
    }
}

/// The first line a tool wrote to stderr, short enough for a message.
fn first_line(stderr: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
}

/// The Claude API key's place in the keyring.
///
/// Its items carry `application=waylode` besides the service and the account.
/// Forge tokens do not, and must not start to: a lookup naming it would no
/// longer find the ones people have saved.
pub(crate) struct SecretToolItems {
    tool: String,
}

impl SecretToolItems {
    pub(crate) fn new(tool: String) -> Self {
        Self { tool }
    }
}

fn claude_attributes<'a>(service: &'a str, account: &'a str) -> [(&'a str, &'a str); 3] {
    [
        ("application", "waylode"),
        ("service", service),
        ("account", account),
    ]
}

/// What a failed store or clear says. A message is a tool's own text, never
/// the secret, which only ever went in on stdin.
fn why(failure: Failure) -> String {
    match failure {
        Failure::NotRun(why) | Failure::Refused(Some(why)) => why,
        Failure::Refused(None) => "secret-tool gave no reason.".to_string(),
    }
}

/// An exit that stands for "no such item": silent, and by the program's own
/// choice rather than a signal.
fn found_nothing(out: &BoundedRun) -> bool {
    matches!(out.status_code, 0 | 1) && out.stdout.is_empty() && first_line(&out.stderr).is_none()
}

/// The reason to give for an answer that is neither an item nor "none". What
/// was printed on stdout may hold the secret, so it is never quoted.
fn unclear(out: &BoundedRun) -> String {
    first_line(&out.stderr)
        .unwrap_or_else(|| "secret-tool gave an answer Waylode doesn't recognise.".to_string())
}

/// Whether `secret-tool search` printed an item. It writes one as a line
/// holding only `[<path>]`, then its label, secret and dates.
fn names_an_item(stdout: &[u8]) -> bool {
    stdout
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|line| !line.is_empty())
        .is_some_and(|line| line.len() > 2 && line.starts_with(b"[") && line.ends_with(b"]"))
}

impl GenericPasswords for SecretToolItems {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        let mut out = lookup(
            &self.tool,
            &claude_attributes(service, account),
            PROMPT_TIMEOUT,
        )?;
        if out.success && !out.stdout.is_empty() && out.incomplete.is_none() {
            // Moved out, not copied: the caller wipes it.
            return Ok(Some(std::mem::take(&mut out.stdout)));
        }
        let answer = if found_nothing(&out) {
            Ok(None)
        } else {
            Err(unclear(&out))
        };
        out.stdout.zeroize();
        answer
    }

    /// Never passes `--unlock`, so asking raises no prompt; a locked item is
    /// still listed and counts. An answer that isn't recognised is an error,
    /// not "no key": the person might save over one.
    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        let mut out = run(
            &self.tool,
            &["search"],
            &claude_attributes(service, account),
            None,
            QUICK_TIMEOUT,
        )?;
        let answer = if out.success && names_an_item(&out.stdout) {
            Ok(true)
        } else if found_nothing(&out) {
            Ok(false)
        } else {
            Err(unclear(&out))
        };
        // For an unlocked item it prints the secret too.
        out.stdout.zeroize();
        answer
    }

    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        if self.exists(service, account)? {
            return Err("there is an item already".to_string());
        }
        self.replace(service, account, secret)
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        clear(&self.tool, &claude_attributes(service, account)).map_err(why)
    }

    /// One step, so a refused save leaves the earlier key in place.
    fn replace(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        store(
            &self.tool,
            "Waylode Claude API key",
            &claude_attributes(service, account),
            secret,
        )
        .map_err(why)
    }

    fn store_name(&self) -> &'static str {
        "keyring"
    }

    fn keeps_setup_tokens(&self) -> bool {
        false
    }
}

/// A `secret-tool` stand-in that keeps one item in `dir` and logs its
/// arguments, for tests here and of the key's other callers.
#[cfg(test)]
pub(crate) fn fake_keyring(dir: &std::path::Path) -> SecretToolItems {
    use std::os::unix::fs::PermissionsExt;
    let program = dir.join("secret-tool");
    std::fs::write(
        &program,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{dir}/argv'
[ -f '{dir}/fail' ] && {{ cat '{dir}/fail' >&2; exit 1; }}
case "$1" in
  store) cat > '{dir}/item' ;;
  lookup) [ -f '{dir}/item' ] || exit 1; cat '{dir}/item' ;;
  clear) [ -f '{dir}/item' ] || exit 1; rm '{dir}/item' ;;
  search)
    [ -f '{dir}/odd' ] && {{ cat '{dir}/odd'; exit 0; }}
    [ -f '{dir}/item' ] || exit 0
    printf '[/org/freedesktop/secrets/collection/login/7]\nlabel = Waylode Claude API key\n'
    [ -f '{dir}/locked' ] || printf 'secret = %s\n' "$(cat '{dir}/item')"
    printf 'attribute.account = manvi\n' >&2 ;;
  *) echo "unexpected $1" >&2; exit 2 ;;
esac
"#,
            dir = dir.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    SecretToolItems::new(program.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = concat!("not-a-real", "-secret");

    fn argv(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join("argv")).unwrap_or_default()
    }

    #[test]
    fn a_secret_is_kept_and_removed_and_never_reaches_the_arguments() {
        let dir = tempfile::TempDir::new().unwrap();
        let items = fake_keyring(dir.path());
        assert!(items.read("svc", "manvi").unwrap().is_none());
        assert_eq!(items.exists("svc", "manvi"), Ok(false));
        items.add("svc", "manvi", SECRET.as_bytes()).unwrap();
        assert_eq!(items.exists("svc", "manvi"), Ok(true));
        assert!(items.read("svc", "manvi").unwrap().as_deref() == Some(SECRET.as_bytes()));
        assert!(items.add("svc", "manvi", b"another").is_err());
        items.delete("svc", "manvi").unwrap();
        assert!(items.read("svc", "manvi").unwrap().is_none());
        // Removing what is not there is not a failure.
        items.delete("svc", "manvi").unwrap();

        let argv = argv(dir.path());
        assert!(!argv.contains(SECRET), "the secret was on argv");
        for line in argv.lines() {
            assert!(
                line.ends_with("application waylode service svc account manvi"),
                "{line}"
            );
        }
    }

    #[test]
    fn a_status_check_never_asks_to_unlock_and_counts_a_locked_item() {
        let dir = tempfile::TempDir::new().unwrap();
        let items = fake_keyring(dir.path());
        std::fs::write(dir.path().join("item"), SECRET).unwrap();
        std::fs::write(dir.path().join("locked"), "").unwrap();
        assert_eq!(items.exists("svc", "manvi"), Ok(true));
        let argv = argv(dir.path());
        assert!(argv.starts_with("search "), "{argv}");
        assert!(!argv.contains("--unlock"), "{argv}");
    }

    #[test]
    fn an_answer_nobody_recognises_is_an_error_and_not_an_absent_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let items = fake_keyring(dir.path());
        std::fs::write(dir.path().join("odd"), format!("secret = {SECRET}\n")).unwrap();
        let why = items.exists("svc", "manvi").unwrap_err();
        assert!(!why.contains(SECRET), "the message quoted the output");
        assert!(why.contains("doesn't recognise"));
    }

    #[test]
    fn a_keyring_that_reports_a_problem_is_an_error_everywhere() {
        let dir = tempfile::TempDir::new().unwrap();
        let items = fake_keyring(dir.path());
        std::fs::write(dir.path().join("fail"), "\nCannot autolaunch D-Bus\nmore").unwrap();
        let expected = "Cannot autolaunch D-Bus";
        assert!(items.read("svc", "manvi").is_err_and(|why| why == expected));
        assert!(items
            .exists("svc", "manvi")
            .is_err_and(|why| why == expected));
        assert!(items
            .add("svc", "manvi", b"value")
            .is_err_and(|why| why == expected));
        assert!(items
            .delete("svc", "manvi")
            .is_err_and(|why| why == expected));
    }

    #[test]
    fn only_a_bracketed_path_on_the_first_line_names_an_item() {
        for item in ["[/7]\nlabel = x\n", "\n[/org/x/7]\r\n", "[/7]"] {
            assert!(names_an_item(item.as_bytes()), "{item:?}");
        }
        for other in ["", "\n", "[]", "label = x\n[/7]\n", "[/7", "no items"] {
            assert!(!names_an_item(other.as_bytes()), "{other:?}");
        }
    }
}
