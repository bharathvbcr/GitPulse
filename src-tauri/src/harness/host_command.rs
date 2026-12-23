// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Git commands Waylode builds itself, as a type.
//!
//! A gate closure used to be handed `&[&str]`, which says nothing about where
//! the words came from: a line Waylode composed and a line somebody typed look
//! the same. [`HostCommand`] is the first kind. Its fixed words are `&'static
//! str`, so they are literals in this program, and every other word goes in
//! through a constructor that names what it is and checks it. There is no way
//! in for a whole command line or for a caller's `Vec`.
//!
//! A word that fails its check does not fail the command. It leaves the command
//! not [vouched for](HostCommand::vouched), and the words are judged exactly as
//! a plain line is. The checks here decide what Waylode may say about a command,
//! never whether it may run.
//!
//! [`GateArgv`] is what a gate closure receives: the words, and the
//! [`HostCommand`] they came from when there is one. It reads as `[&str]`.

use std::ops::Deref;

/// Longest single value vouched for. Generous for a path or a commit message,
/// and well under the harness's own command-length limit.
const MAX_VALUE_BYTES: usize = 64 * 1024;

/// A git command Waylode composed. The words are private: see the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct HostCommand {
    argv: Vec<String>,
    vouched: bool,
}

impl HostCommand {
    /// Starts `git <words>`. The words are literals of this program.
    pub fn git<const N: usize>(words: [&'static str; N]) -> Self {
        let mut argv = Vec::with_capacity(N + 5);
        argv.push("git".to_string());
        argv.extend(words.map(String::from));
        Self {
            argv,
            vouched: true,
        }
    }

    /// A whole line of literals, program first, for a builder that chooses
    /// between fixed lines.
    pub fn literals(line: &[&'static str]) -> Self {
        Self {
            argv: line.iter().copied().map(String::from).collect(),
            vouched: line.first() == Some(&"git"),
        }
    }

    /// One more literal word.
    pub fn word(mut self, word: &'static str) -> Self {
        self.argv.push(word.to_string());
        self
    }

    /// `word` when `on`, so an optional flag stays in one chain.
    pub fn word_if(self, on: bool, word: &'static str) -> Self {
        if on {
            self.word(word)
        } else {
            self
        }
    }

    fn value(mut self, ok: bool, value: String) -> Self {
        self.vouched &= ok && value.len() <= MAX_VALUE_BYTES && !value.contains('\0');
        self.argv.push(value);
        self
    }

    /// A full object id.
    pub fn oid(self, oid: &str) -> Self {
        self.value(is_oid(oid), oid.to_string())
    }

    /// A ref: `HEAD`, a full `refs/…` name, or a short branch or remote name.
    pub fn reference(self, name: &str) -> Self {
        self.value(is_reference(name), name.to_string())
    }

    /// What a command starts from: an object id or a ref.
    pub fn revision(self, revision: &str) -> Self {
        self.value(
            is_oid(revision) || is_reference(revision),
            revision.to_string(),
        )
    }

    /// The commits of `tip` that are not in `base`: `<oid>..refs/heads/<branch>`.
    pub fn range(self, base: &str, tip: &str) -> Self {
        self.value(is_oid(base) && is_reference(tip), format!("{base}..{tip}"))
    }

    /// `stash@{N}`, or the object id of a stash commit.
    pub fn stash_entry(self, entry: &str) -> Self {
        let selector = entry
            .strip_prefix("stash@{")
            .and_then(|rest| rest.strip_suffix('}'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        self.value(selector || is_oid(entry), entry.to_string())
    }

    /// A path in an operand's place. One that starts with `-` would be read as
    /// an option, and one that starts with `:` as pathspec magic.
    pub fn path(self, path: &str) -> Self {
        self.value(
            !path.is_empty() && !path.starts_with('-') && !path.starts_with(':'),
            path.to_string(),
        )
    }

    /// A path after `--`, spelled `:(literal)path` so no character in it is a
    /// pattern.
    pub fn literal_path(self, path: &str) -> Self {
        self.value(!path.is_empty(), format!(":(literal){path}"))
    }

    /// Free text that is the value of the option before it (`-m`, `--reason`),
    /// so its first character cannot make it an option.
    pub fn text_for(self, option: &'static str, text: &str) -> Self {
        self.word(option).value(true, text.to_string())
    }

    /// A configuration value, checked by the caller that owns the key.
    pub fn setting(self, value: &str) -> Self {
        self.value(
            !value.starts_with('-') && !value.chars().any(char::is_control),
            value.to_string(),
        )
    }

    /// A literal and a checked path in one word: `--path=src/a.rs`.
    pub fn option_path(self, option: &'static str, path: &str) -> Self {
        self.value(!path.is_empty(), format!("{option}{path}"))
    }

    /// `remote.<name>.pushurl`: the one key whose middle is a remote's name.
    pub fn remote_pushurl_key(self, remote: &str) -> Self {
        self.value(is_reference(remote), format!("remote.{remote}.pushurl"))
    }

    /// Whether every word is a literal or passed its check.
    pub fn vouched(&self) -> bool {
        self.vouched
    }

    /// The words after `git`, for a closure that supplies the program.
    pub fn args(&self) -> GateArgv<'_> {
        GateArgv {
            words: self.argv[1..].iter().map(String::as_str).collect(),
            names_program: false,
            host: Some(self),
        }
    }

    /// The whole line, program first.
    pub fn line(&self) -> GateArgv<'_> {
        GateArgv {
            words: self.argv.iter().map(String::as_str).collect(),
            names_program: true,
            host: Some(self),
        }
    }
}

impl Deref for HostCommand {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.argv
    }
}

impl<T> PartialEq<Vec<T>> for HostCommand
where
    String: PartialEq<T>,
{
    fn eq(&self, other: &Vec<T>) -> bool {
        self.argv == *other
    }
}

impl<T, const N: usize> PartialEq<[T; N]> for HostCommand
where
    String: PartialEq<T>,
{
    fn eq(&self, other: &[T; N]) -> bool {
        self.argv == *other
    }
}

impl PartialEq<HostCommand> for Vec<String> {
    fn eq(&self, other: &HostCommand) -> bool {
        *self == other.argv
    }
}

/// The words a gate closure judges, and the [`HostCommand`] behind them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateArgv<'a> {
    words: Vec<&'a str>,
    names_program: bool,
    host: Option<&'a HostCommand>,
}

impl<'a> GateArgv<'a> {
    /// Words after `git` that are not a [`HostCommand`].
    pub fn plain_args(words: &[&'a str]) -> Self {
        Self {
            words: words.to_vec(),
            names_program: false,
            host: None,
        }
    }

    /// A whole line, program first, that is not a [`HostCommand`].
    pub fn plain_line(words: &[&'a str]) -> Self {
        Self {
            words: words.to_vec(),
            names_program: true,
            host: None,
        }
    }

    /// The whole line, program first, whichever way it was built.
    pub fn full(&self) -> Vec<&'a str> {
        if self.names_program {
            return self.words.clone();
        }
        std::iter::once("git")
            .chain(self.words.iter().copied())
            .collect()
    }

    /// The same command as a whole line, for a gate that is shown the program.
    pub fn as_line(&self) -> Self {
        Self {
            words: self.full(),
            names_program: true,
            host: self.host,
        }
    }

    /// The command Waylode composed, when every word of it is vouched for.
    pub fn host(&self) -> Option<&'a HostCommand> {
        self.host.filter(|command| command.vouched())
    }
}

impl<'a> Deref for GateArgv<'a> {
    type Target = [&'a str];

    fn deref(&self) -> &[&'a str] {
        &self.words
    }
}

fn is_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Git's own ref-name rules, as `engine::git_writer::validate_ref_name` holds
/// them, minus nothing: that function is asked.
fn is_reference(name: &str) -> bool {
    crate::engine::git_writer::validate_ref_name(name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OID: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_command_of_literals_and_checked_values_is_vouched_for() {
        let command = HostCommand::git(["update-ref"])
            .reference("refs/heads/main")
            .oid(OID)
            .oid(OID);
        assert!(command.vouched());
        assert_eq!(command, ["git", "update-ref", "refs/heads/main", OID, OID]);
        assert_eq!(command.args().to_vec(), command.line()[1..].to_vec());
        assert_eq!(command.args().full(), command.line().full());
        assert_eq!(command.args().as_line().to_vec(), command.line().to_vec());
        assert_eq!(command.line().as_line().to_vec(), command.line().to_vec());
        assert!(command.args().as_line().host().is_some());
        assert!(command.args().host().is_some());
    }

    /// Every value a caller supplies, spelled so git would read it as something
    /// else. None is vouched for, and none is dropped or altered: the gate still
    /// judges the words that would run.
    #[test]
    fn a_value_git_would_read_as_something_else_is_never_vouched_for() {
        let base = || HostCommand::git(["x"]);
        let hostile = [
            base().reference("--upload-pack=sh"),
            base().reference("-d"),
            base().reference("a..b"),
            base().reference("+main:main"),
            base().reference("ext::sh -c id"),
            base().reference(""),
            base().revision("--output=f"),
            base().revision("HEAD:.env"),
            base().oid("HEAD"),
            base().oid("--stdin"),
            base().oid(&OID[1..]),
            base().stash_entry("--index"),
            base().stash_entry("stash@{}"),
            base().stash_entry("stash@{1 hour ago}"),
            base().path("-f"),
            base().path(":(top)x"),
            base().path(":/x"),
            base().path(""),
            base().literal_path(""),
            base().setting("--edit"),
            base().setting("a\nb"),
            base().remote_pushurl_key("--edit"),
            base().text_for("-m", "nul\0byte"),
            base().path(&"p".repeat(MAX_VALUE_BYTES + 1)),
        ];
        for command in hostile {
            assert!(!command.vouched(), "vouched for {:?}", &command[1..]);
            assert!(command.line().host().is_none());
            assert_eq!(command.line().len(), command.len());
        }
    }

    #[test]
    fn free_text_may_start_with_a_dash_because_it_follows_its_option() {
        let command = HostCommand::git(["stash", "push"]).text_for("-m", "--not-an-option $(id)");
        assert!(command.vouched());
        assert_eq!(command[4], "--not-an-option $(id)");
    }

    #[test]
    fn a_literal_path_keeps_every_character_of_the_name() {
        let command = HostCommand::git(["rm", "--"]).literal_path("-f *.rs");
        assert!(command.vouched());
        assert_eq!(command[3], ":(literal)-f *.rs");
    }

    /// One bad word is enough, wherever it falls.
    #[test]
    fn a_good_word_after_a_bad_one_does_not_restore_the_vouching() {
        let command = HostCommand::git(["worktree", "add"])
            .path("--force")
            .revision("main");
        assert!(!command.vouched());
    }

    #[test]
    fn plain_words_are_never_a_host_command() {
        let args = GateArgv::plain_args(&["merge", "x"]);
        assert!(args.host().is_none());
        assert_eq!(args.full(), ["git", "merge", "x"]);
        assert_eq!(GateArgv::plain_line(&["sh", "-c", "x"]).full()[0], "sh");
    }
}
