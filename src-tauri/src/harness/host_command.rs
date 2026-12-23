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
use std::path::Path;

use crate::ipc_error::CommandError;

/// Longest single value vouched for. Generous for a path or a commit message,
/// and well under the harness's own command-length limit.
const MAX_VALUE_BYTES: usize = 64 * 1024;

/// A git command Waylode composed. The words are private: see the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct HostCommand {
    argv: Vec<String>,
    vouched: bool,
    /// The literal words after `git` and before the first value.
    opening: Vec<&'static str>,
    /// A word that makes git skip a check for unsaved or unmerged work, and
    /// nothing that says why it may.
    forces_unbacked: bool,
}

/// The literal words that make git discard, overwrite or delete what it would
/// otherwise keep.
const FORCING: &[&str] = &[
    "--force",
    "--force-with-lease",
    "--hard",
    "--delete",
    "--discard-changes",
    "-B",
    "-D",
    "-f",
    "-fd",
    "-fdx",
    "-ff",
];

impl HostCommand {
    /// Starts `git <words>`. The words are literals of this program.
    pub fn git<const N: usize>(words: [&'static str; N]) -> Self {
        let mut argv = Vec::with_capacity(N + 5);
        argv.push("git".to_string());
        let mut command = Self {
            argv,
            vouched: true,
            opening: Vec::with_capacity(N + 2),
            forces_unbacked: false,
        };
        for word in words {
            command = command.word(word);
        }
        command
    }

    /// A whole line of literals, program first, for a builder that chooses
    /// between fixed lines.
    pub fn literals(line: &[&'static str]) -> Self {
        let [program, words @ ..] = line else {
            return Self {
                argv: Vec::new(),
                vouched: false,
                opening: Vec::new(),
                forces_unbacked: false,
            };
        };
        let mut command = Self::git([]);
        command.argv[0] = (*program).to_string();
        command.vouched = *program == "git";
        for word in words {
            command = command.word(word);
        }
        command
    }

    /// `git worktree remove --force <path>`, for [`super::removal`] only: it
    /// holds the reason this one may be forced.
    pub(super) fn backed_removal(path: &str) -> Self {
        let mut command = Self::git(["worktree", "remove", "--force"]).path(path);
        command.forces_unbacked = false;
        command
    }

    /// One more literal word.
    pub fn word(mut self, word: &'static str) -> Self {
        // Every word so far is a literal, so this one still opens the command.
        if self.opening.len() + 1 == self.argv.len() {
            self.opening.push(word);
        }
        self.forces_unbacked |= FORCING.contains(&word);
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

    /// A ref the caller also held to a rule of its own: `ok` is the answer.
    pub(crate) fn checked_reference(self, name: &str, ok: bool) -> Self {
        self.value(ok && is_reference(name), name.to_string())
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

    /// A pathspec already spelled `:(literal)path`.
    pub fn pathspec(self, spec: &str) -> Self {
        let named = spec
            .strip_prefix(":(literal)")
            .is_some_and(|p| !p.is_empty());
        self.value(named, spec.to_string())
    }

    /// `<oid>^`: the first parent of a commit.
    pub fn first_parent_of(self, oid: &str) -> Self {
        self.value(is_oid(oid), format!("{oid}^"))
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

    /// The literal words after `git` and before the first value.
    pub(super) fn opening(&self) -> &[&'static str] {
        &self.opening
    }

    /// Whether git is told to skip a check for unsaved or unmerged work with
    /// nothing recorded that says why it may.
    pub(super) fn forces_unbacked(&self) -> bool {
        self.forces_unbacked
    }

    /// Every word, program first.
    pub(super) fn words(&self) -> Vec<&str> {
        self.argv.iter().map(String::as_str).collect()
    }

    /// The words after `git`, for a closure that supplies the program.
    pub fn args(&self) -> GateArgv<'_> {
        GateArgv {
            words: self.argv[1..].iter().map(String::as_str).collect(),
            names_program: false,
            host: Some(self),
            dir: None,
        }
    }

    /// The whole line, program first.
    pub fn line(&self) -> GateArgv<'_> {
        GateArgv {
            words: self.argv.iter().map(String::as_str).collect(),
            names_program: true,
            host: Some(self),
            dir: None,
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
    /// The checkout the words run in, when it is not the repository the gate
    /// was made for. Only [`GateArgv::judged_in`] sets it.
    dir: Option<&'a Path>,
}

/// An allowed command and the one checkout it was allowed in.
#[must_use]
pub(crate) struct Allowed<'a>(GateArgv<'a>, &'a Path);

impl Allowed<'_> {
    /// Starts the command, in the checkout it was judged for.
    pub(crate) fn run<T>(self, start: impl FnOnce(&Path, &[&str]) -> T) -> T {
        let started = start(self.1, &self.0);
        #[cfg(test)]
        std::mem::forget(self);
        started
    }
}

/// One that never ran is allowed no longer.
#[cfg(test)]
impl Drop for Allowed<'_> {
    fn drop(&mut self) {
        super::same_folder::withdrawn(&self.0, self.1);
    }
}

impl<'a> GateArgv<'a> {
    /// Words after `git` that are not a [`HostCommand`].
    pub fn plain_args(words: &[&'a str]) -> Self {
        Self {
            words: words.to_vec(),
            names_program: false,
            host: None,
            dir: None,
        }
    }

    /// A whole line, program first, that is not a [`HostCommand`].
    pub fn plain_line(words: &[&'a str]) -> Self {
        Self {
            words: words.to_vec(),
            names_program: true,
            host: None,
            dir: None,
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
            dir: self.dir,
        }
    }

    /// Asks `gate` about these words run in `dir`. What comes back can only
    /// start them there, so the folder judged is the folder used.
    pub(crate) fn judged_in(
        mut self,
        dir: &'a Path,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<Allowed<'a>, CommandError> {
        self.dir = Some(dir);
        gate(&self)?;
        Ok(Allowed(self, dir))
    }

    /// The checkout to judge these words under, for a gate made for `repo_path`.
    pub(crate) fn root<'r>(&'r self, repo_path: &'r str) -> Result<&'r str, String> {
        let Some(dir) = self.dir else {
            return Ok(repo_path);
        };
        dir.to_str().ok_or_else(|| {
            format!(
                "{} is not a UTF-8 path, so this command was not judged and did not run.",
                dir.display()
            )
        })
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
    fn the_opening_is_the_literals_before_the_first_value() {
        let add = HostCommand::git(["worktree", "add"])
            .word("-b")
            .reference("feat/x")
            .path("/tmp/x")
            .word("--");
        assert_eq!(add.opening(), ["worktree", "add", "-b"]);
        let line = HostCommand::literals(&["git", "stash", "create"]);
        assert_eq!(line.opening(), ["stash", "create"]);
        assert_eq!(line, HostCommand::git(["stash", "create"]));
        assert!(!HostCommand::literals(&["sh", "-c"]).vouched());
        assert!(!HostCommand::literals(&[]).vouched());
    }

    /// Forcing is a word Waylode wrote, wherever it stands; a value that looks
    /// like one is not.
    #[test]
    fn a_forcing_literal_is_noticed_and_a_value_is_not() {
        for word in FORCING {
            let command = HostCommand::git(["x"]).path("p").word(word);
            assert!(command.forces_unbacked(), "{word}");
        }
        let text = HostCommand::git(["commit-tree"]).text_for("-m", "--force");
        assert!(!text.forces_unbacked());
        assert!(!HostCommand::backed_removal("/tmp/x").forces_unbacked());
    }

    #[test]
    fn plain_words_are_never_a_host_command() {
        let args = GateArgv::plain_args(&["merge", "x"]);
        assert!(args.host().is_none());
        assert_eq!(args.full(), ["git", "merge", "x"]);
        assert_eq!(GateArgv::plain_line(&["sh", "-c", "x"]).full()[0], "sh");
    }
}
