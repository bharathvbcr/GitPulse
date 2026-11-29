//! Inert admission: a repository whose own Git setup names no program to run.
//!
//! Git runs code a repository names: a hook in `.git/hooks`, a `core.fsmonitor`
//! or `core.hooksPath` or `alias` or `filter` or `credential.helper` in its
//! config, an `ext::` remote URL, a submodule's own configuration. A repository
//! with none of those cannot make Git run anything, so reading it needs no
//! decision from a person. This module answers that one question about the
//! repository's *own* files, with no Git process: Git is what is being kept from
//! running code, so it cannot be what decides.
//!
//! The test, all of it, every time (nothing is cached; a config that changes
//! between two admissions changes the next answer):
//!
//! * the common directory is a real directory owned by this user and not
//!   writable by everyone;
//! * `<common>/config` is a regular file (never a symlink) owned by this user,
//!   not world-writable, under [`MAX_CONFIG_BYTES`], parseable, with no `include`
//!   or `includeIf` and nothing outside [`allowed`];
//! * no `config.worktree` exists in the common directory or in any
//!   `<common>/worktrees/<name>/`. Any such file at all is not inert, which is
//!   simpler than reading it and fails closed;
//! * `<common>/hooks` is absent, or a real directory of regular files that all
//!   end in `.sample`;
//! * `<common>/modules` does not exist.
//!
//! Anything this cannot read, bound or understand is "not inert", never inert.
//!
//! # What inert admission is not
//!
//! It admits Git and Waylode's own read tools. It never unlocks a script run, an
//! install, an agent or a terminal: those need a person (`repository_trust`).
//!
//! # Security impact
//!
//! This widens who can run Git in a repository without asking, but only against
//! a configuration that names no program. A process of the same user could
//! already write the trust store, so this is not a boundary against it.

use std::fs;
use std::path::Path;

/// Largest config file this reads. A larger one is not inert: it is either
/// something other than a Git config or something this will not parse.
pub(crate) const MAX_CONFIG_BYTES: u64 = 128 * 1024;
/// How many `<common>/worktrees/*` entries are examined for a `config.worktree`.
/// More than this fails closed rather than answering about a sample.
const MAX_WORKTREE_ENTRIES: usize = 4096;
/// How many `<common>/hooks` entries are examined.
const MAX_HOOK_ENTRIES: usize = 512;

/// Why a repository is not inert. Only ever shown to a person, never matched on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotInert(pub(crate) String);

impl std::fmt::Display for NotInert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn no<T>(reason: impl Into<String>) -> Result<T, NotInert> {
    Err(NotInert(reason.into()))
}

/// Whether the repository whose common Git directory is `common` runs nothing
/// of its own, and if not, why not.
#[cfg(unix)]
pub(crate) fn assess(common: &Path) -> Result<(), NotInert> {
    use std::os::unix::fs::MetadataExt;
    let euid = unsafe_effective_uid();
    let owned_and_private = |meta: &fs::Metadata, what: &str| -> Result<(), NotInert> {
        if meta.uid() != euid {
            return no(format!("{what} is not owned by this user"));
        }
        if meta.mode() & 0o002 != 0 {
            return no(format!("{what} is writable by every user"));
        }
        Ok(())
    };

    let meta = match fs::symlink_metadata(common) {
        Ok(meta) if meta.is_dir() => meta,
        Ok(_) => return no("the Git directory is not a directory"),
        Err(error) => return no(format!("cannot inspect the Git directory: {error}")),
    };
    owned_and_private(&meta, "the Git directory")?;

    // `config.worktree` anywhere, then the registry of linked worktrees.
    if exists(&common.join("config.worktree"))? {
        return no("the repository has a config.worktree file");
    }
    match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => {
            for (seen, entry) in entries.enumerate() {
                if seen >= MAX_WORKTREE_ENTRIES {
                    return no("the repository has too many worktree entries to examine");
                }
                let entry = entry.map_err(|e| NotInert(format!("cannot list worktrees: {e}")))?;
                if exists(&entry.path().join("config.worktree"))? {
                    return no("a linked worktree has a config.worktree file");
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return no(format!("cannot list worktrees: {error}")),
    }

    if exists(&common.join("modules"))? {
        return no("the repository has submodules (a modules directory)");
    }

    hooks(common, &owned_and_private)?;

    // The config last: it is the one that needs reading.
    let path = common.join("config");
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => return no("config is a symlink"),
        Ok(meta) if !meta.is_file() => return no("config is not a regular file"),
        Ok(meta) => {
            owned_and_private(&meta, "config")?;
            if meta.len() > MAX_CONFIG_BYTES {
                return no(format!("config is larger than {MAX_CONFIG_BYTES} bytes"));
            }
        }
        // No config file configures nothing.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return no(format!("cannot inspect config: {error}")),
    }
    let text = super::bounded_text(&path, MAX_CONFIG_BYTES)
        .map_err(|e| NotInert(format!("cannot read config: {}", e.message())))?;
    assess_config(&text)
}

#[cfg(not(unix))]
pub(crate) fn assess(_common: &Path) -> Result<(), NotInert> {
    // Ownership and mode are what make a config this user's own, and this build
    // has no way to read them, so nothing here is inert.
    no("inert admission is not available on this platform")
}

#[cfg(unix)]
fn unsafe_effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// Whether `path` exists at all, a symlink (even a dangling one) included.
#[cfg(unix)]
fn exists(path: &Path) -> Result<bool, NotInert> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => no(format!("cannot inspect {}: {error}", path.display())),
    }
}

#[cfg(unix)]
fn hooks(
    common: &Path,
    owned_and_private: &dyn Fn(&fs::Metadata, &str) -> Result<(), NotInert>,
) -> Result<(), NotInert> {
    let dir = common.join("hooks");
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => owned_and_private(&meta, "the hooks directory")?,
        Ok(_) => return no("hooks is not a plain directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return no(format!("cannot inspect hooks: {error}")),
    }
    let entries = fs::read_dir(&dir).map_err(|e| NotInert(format!("cannot list hooks: {e}")))?;
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_HOOK_ENTRIES {
            return no("the hooks directory has too many entries to examine");
        }
        let entry = entry.map_err(|e| NotInert(format!("cannot list hooks: {e}")))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| NotInert(format!("cannot inspect hook {name}: {e}")))?;
        if !meta.is_file() || meta.file_type().is_symlink() || !name.ends_with(".sample") {
            return no(format!("hooks/{name} is a hook, not a .sample file"));
        }
    }
    Ok(())
}

/// One `key = value` the config sets, as this module read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Setting {
    /// Lower-cased.
    pub(crate) section: String,
    pub(crate) subsection: Option<String>,
    /// Lower-cased.
    pub(crate) key: String,
    /// `None` for a bare `key`, which is the boolean true.
    pub(crate) value: Option<String>,
}

/// The config text of one repository, judged by [`allowed`]. Split from
/// [`assess`] so every adversarial spelling is testable without a filesystem.
/// Every occurrence of every key is judged, not the last one: Git sees them all.
pub(crate) fn assess_config(text: &str) -> Result<(), NotInert> {
    for setting in settings(text)? {
        allowed(
            &setting.section,
            setting.subsection.as_deref(),
            &setting.key,
            setting.value.as_deref(),
        )?;
    }
    Ok(())
}

/// Every setting in `text`, in file order, with no include followed (an
/// `include` section is refused outright: nothing here reads another file).
pub(crate) fn settings(text: &str) -> Result<Vec<Setting>, NotInert> {
    use gix::config::parse::{EventRef, Events};
    let events = Events::from_bytes(text.as_bytes(), None)
        .map_err(|e| NotInert(format!("config does not parse: {e}")))?;
    // Anything before the first section header may only be comments and blanks.
    for event in events.iter() {
        match event {
            EventRef::SectionHeader { .. } => break,
            EventRef::SectionValueName(_) | EventRef::Value(_) | EventRef::KeyValueSeparator => {
                return no("config has a setting outside any section");
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (count, section) in events.sections().enumerate() {
        if count >= 4096 {
            return no("config has too many sections to examine");
        }
        let EventRef::SectionHeader {
            name,
            separator: _,
            subsection_name,
        } = section.header()
        else {
            return no("config section header is malformed");
        };
        let name = String::from_utf8_lossy(name).to_ascii_lowercase();
        let subsection = subsection_name.map(|s| String::from_utf8_lossy(s).into_owned());
        if matches!(name.as_str(), "include" | "includeif") {
            return no(format!("config has an [{name}] section"));
        }
        let mut pending: Option<Pending> = None;
        let finish = |pending: Option<Pending>, out: &mut Vec<Setting>| -> Result<(), NotInert> {
            let Some(pending) = pending else {
                return Ok(());
            };
            let value = if pending.separated {
                match unquote(&pending.raw) {
                    Some(value) => Some(value),
                    None => {
                        return no(format!(
                            "{name}.{} has a value this cannot read safely",
                            pending.key
                        ))
                    }
                }
            } else {
                None
            };
            out.push(Setting {
                section: name.clone(),
                subsection: subsection.clone(),
                key: pending.key.to_ascii_lowercase(),
                value,
            });
            Ok(())
        };
        for event in section.body() {
            match event {
                EventRef::SectionValueName(key) => {
                    finish(pending.take(), &mut out)?;
                    pending = Some(Pending {
                        key: key.to_string(),
                        separated: false,
                        continued: false,
                        raw: String::new(),
                    });
                }
                EventRef::KeyValueSeparator => {
                    if let Some(p) = pending.as_mut() {
                        p.separated = true;
                    }
                }
                EventRef::Value(v) | EventRef::ValueDone(v) => {
                    if let Some(p) = pending.as_mut() {
                        p.raw.push_str(&v.to_string());
                        p.continued = false;
                    }
                }
                // A backslash at the end of a line: the value goes on, and the
                // line break that follows belongs to it, not to the setting.
                EventRef::ValueNotDone(v) => {
                    if let Some(p) = pending.as_mut() {
                        p.raw.push_str(&v.to_string());
                        p.continued = true;
                    }
                }
                EventRef::Newline(_) => {
                    if !pending.as_ref().is_some_and(|p| p.continued) {
                        finish(pending.take(), &mut out)?;
                    }
                }
                EventRef::Comment { .. }
                | EventRef::Whitespace(_)
                | EventRef::SectionHeader { .. } => {}
            }
        }
        if pending.as_ref().is_some_and(|p| p.continued) {
            return no("config ends in the middle of a continued value");
        }
        finish(pending.take(), &mut out)?;
    }
    Ok(out)
}

/// One `key = value` line as the events delivered it.
struct Pending {
    key: String,
    separated: bool,
    /// The last value part ended in a backslash, so the value is not finished.
    continued: bool,
    raw: String,
}

/// A config value as Git reads it: quotes grouping, the five escapes, and a
/// comment starting outside a quote ending the value. `None` for anything else
/// (an unknown escape, an unclosed quote), which makes the key not inert.
pub(crate) fn unquote(raw: &str) -> Option<String> {
    let mut out = String::new();
    // Where the value ends if nothing else follows: unquoted whitespace at the
    // end is not part of it, quoted whitespace is.
    let mut keep = 0;
    let mut quoted = false;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{8}'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    _ => return None,
                }
                keep = out.len();
            }
            '"' => {
                quoted = !quoted;
                keep = out.len();
            }
            '#' | ';' if !quoted => break,
            c if c.is_whitespace() && !quoted => {
                // Leading whitespace is dropped; the rest is kept until it is
                // known to be trailing.
                if !out.is_empty() {
                    out.push(c);
                }
            }
            c => {
                out.push(c);
                keep = out.len();
            }
        }
    }
    if quoted {
        return None;
    }
    out.truncate(keep);
    Some(out)
}

/// The allowlist: whether `section.[subsection.]key = value` names no program.
/// `value` is `None` for a bare `key` (boolean true). Section and key compare
/// case-insensitively; a subsection is case-sensitive and, where one is
/// allowed, any name.
pub(crate) fn allowed(
    section: &str,
    subsection: Option<&str>,
    key: &str,
    value: Option<&str>,
) -> Result<(), NotInert> {
    let section = section.to_ascii_lowercase();
    let key = key.to_ascii_lowercase();
    let fail = || {
        let shown = match subsection {
            Some(sub) => format!("{section}.{sub}.{key}"),
            None => format!("{section}.{key}"),
        };
        no(format!(
            "config sets {shown}, which is not on the inert allowlist"
        ))
    };
    let transport = |value: Option<&str>| -> Result<(), NotInert> {
        match value {
            Some(v) => {
                let v = v.trim_start().to_ascii_lowercase();
                if v.starts_with("ext::") || v.starts_with("fd::") {
                    no(format!("{section}.{key} names a command-running transport"))
                } else {
                    Ok(())
                }
            }
            None => no(format!("{section}.{key} has no value")),
        }
    };
    match (section.as_str(), subsection) {
        ("core", None) => match key.as_str() {
            "repositoryformatversion"
            | "filemode"
            | "bare"
            | "logallrefupdates"
            | "ignorecase"
            | "precomposeunicode"
            | "symlinks"
            | "autocrlf"
            | "safecrlf"
            | "eol"
            | "untrackedcache"
            | "checkstat"
            | "trustctime"
            | "sparsecheckout"
            | "sparsecheckoutcone"
            | "commitgraph"
            | "multipackindex" => Ok(()),
            // Git's built-in daemon, never a path or a program: anything that is
            // not a plain boolean word is read by Git as the program to run.
            "fsmonitor" => match value.map(str::to_ascii_lowercase).as_deref() {
                None | Some("true" | "false" | "yes" | "no" | "on" | "off") => Ok(()),
                Some(_) => no("the fsmonitor setting names a program, not a boolean"),
            },
            _ => fail(),
        },
        ("user", None) if matches!(key.as_str(), "name" | "email") => Ok(()),
        ("extensions", None)
            if matches!(
                key.as_str(),
                "objectformat" | "worktreeconfig" | "refstorage" | "preciousobjects" | "noop"
            ) =>
        {
            Ok(())
        }
        ("pull", None) if matches!(key.as_str(), "rebase" | "ff") => Ok(()),
        ("push", None) if matches!(key.as_str(), "default" | "autosetupremote") => Ok(()),
        ("fetch", None) if key == "prune" => Ok(()),
        ("init", None) if key == "defaultbranch" => Ok(()),
        ("index", None) if key == "version" => Ok(()),
        ("gc", None) if key == "auto" => Ok(()),
        ("lfs", None) if key == "repositoryformatversion" => Ok(()),
        ("feature", None) if key == "manyfiles" => Ok(()),
        ("remote", Some(_)) => match key.as_str() {
            "url" | "pushurl" => transport(value),
            "fetch" | "push" | "prune" | "prunetags" | "tagopt" | "mirror" | "promisor"
            | "partialclonefilter" | "skipdefaultupdate" | "skipfetchall" => Ok(()),
            _ => fail(),
        },
        ("branch", Some(_))
            if matches!(
                key.as_str(),
                "remote"
                    | "merge"
                    | "rebase"
                    | "pushremote"
                    | "description"
                    | "vscode-merge-base"
                    | "gk-last-accessed"
                    | "github-pr-owner-number"
            ) =>
        {
            Ok(())
        }
        ("submodule", Some(_)) => match key.as_str() {
            "active" | "branch" => Ok(()),
            "url" => transport(value),
            _ => fail(),
        },
        ("lfs", Some(_)) if key == "access" => Ok(()),
        _ => fail(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::os::unix::fs::PermissionsExt;

    /// What `git init` writes, plus the keys the owner's repositories carry.
    const PLAIN: &str =
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\
        \tlogallrefupdates = true\n\tignorecase = true\n\tprecomposeunicode = true\n\
        [remote \"origin\"]\n\turl = https://example.com/a.git\n\
        \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
        [branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n\
        [user]\n\tname = T U\n\temail = t@example.com\n";

    fn refused(text: &str) -> String {
        match assess_config(text) {
            Ok(()) => panic!("expected {text:?} not to be inert"),
            Err(reason) => reason.0,
        }
    }

    #[test]
    fn a_plain_config_is_inert() {
        assess_config(PLAIN).expect("git init's own config is inert");
        assess_config("").expect("an empty config configures nothing");
        assess_config("# only a comment\n; and another\n").expect("comments configure nothing");
    }

    #[test]
    fn section_and_key_names_compare_case_insensitively() {
        assess_config(
            "[CORE]\n\tFileMode = true\n[Remote \"o\"]\n\tURL = https://x/y\n\tFetch = +a:b\n",
        )
        .expect("case does not change what a key is");
        // And the same spelling of a rejected key is rejected.
        assert!(refused("[CORE]\n\tHooksPath = hooks\n").contains("core.hookspath"));
        assert!(refused("[Alias]\n\tco = checkout\n").contains("alias.co"));
    }

    #[test]
    fn subsection_syntax_variants_are_read_as_git_reads_them() {
        assess_config("[remote \"o\"]\n\turl = https://x/y\n").expect("quoted subsection");
        // The deprecated `[section.subsection]` spelling: git accepts it and
        // lower-cases the subsection. It is the same remote.
        assess_config("[remote.o]\n\turl = https://x/y\n").expect("legacy dotted subsection");
        assert!(refused("[remote.o]\n\turl = ext::sh -c x\n").contains("transport"));
        // A section that never takes a subsection does not become allowed by
        // having one.
        assert!(refused("[core.x]\n\tfilemode = true\n").contains("core.x.filemode"));
        assert!(refused("[core \"x\"]\n\tfilemode = true\n").contains("core.x.filemode"));
        // And a section that needs one is not allowed without it.
        assert!(refused("[remote]\n\turl = https://x/y\n").contains("remote.url"));
    }

    #[test]
    fn every_class_of_program_naming_key_is_refused() {
        for (text, named) in [
            ("[core]\n\thooksPath = /tmp/h\n", "core.hookspath"),
            ("[core]\n\tfsmonitor = /tmp/hook\n", "fsmonitor"),
            ("[core]\n\tfsmonitor = 1\n", "fsmonitor"),
            ("[core]\n\tfsmonitor = hooks/watchman\n", "fsmonitor"),
            ("[core]\n\tsshCommand = sh\n", "core.sshcommand"),
            ("[core]\n\tpager = sh\n", "core.pager"),
            ("[core]\n\teditor = sh\n", "core.editor"),
            ("[alias]\n\tst = !sh -c x\n", "alias.st"),
            (
                "[filter \"lfs\"]\n\tclean = git-lfs clean\n",
                "filter.lfs.clean",
            ),
            ("[credential]\n\thelper = store\n", "credential.helper"),
            (
                "[credential \"https://x\"]\n\thelper = !x\n",
                "credential.https://x.helper",
            ),
            ("[diff]\n\texternal = sh\n", "diff.external"),
            ("[diff \"x\"]\n\ttextconv = sh\n", "diff.x.textconv"),
            ("[gpg]\n\tprogram = sh\n", "gpg.program"),
            (
                "[url \"ext::sh\"]\n\tinsteadOf = https://x\n",
                "url.ext::sh.insteadof",
            ),
            ("[include]\n\tpath = ../x\n", "include"),
            ("[includeIf \"gitdir:/\"]\n\tpath = ../x\n", "includeif"),
            ("[remote \"o\"]\n\turl = ext::sh -c x\n", "transport"),
            ("[remote \"o\"]\n\tpushurl = FD::3\n", "transport"),
            ("[remote \"o\"]\n\turl = \"ext::sh\"\n", "transport"),
            ("[remote \"o\"]\n\tuploadpack = sh\n", "remote.o.uploadpack"),
            ("[submodule \"s\"]\n\turl = ext::sh\n", "transport"),
            ("[submodule \"s\"]\n\tupdate = !sh\n", "submodule.s.update"),
            ("[sequence]\n\teditor = sh\n", "sequence.editor"),
            ("[core]\n\tworktree = /\n", "core.worktree"),
            (
                "[extensions]\n\tsomethingnew = 1\n",
                "extensions.somethingnew",
            ),
        ] {
            let reason = refused(text);
            assert!(
                reason.to_ascii_lowercase().contains(named),
                "{text:?} should be refused naming {named}, was: {reason}"
            );
        }
    }

    #[test]
    fn fsmonitor_is_inert_only_as_a_boolean() {
        for value in ["true", "false", "TRUE", "yes", "no", "on", "off"] {
            assess_config(&format!("[core]\n\tfsmonitor = {value}\n")).expect(value);
        }
        assess_config("[core]\n\tfsmonitor\n").expect("a bare key is the boolean true");
    }

    #[test]
    fn a_key_is_judged_at_every_occurrence_not_the_last() {
        // Git's last-wins would hide the first `hooksPath` from a lookup.
        let reason = refused("[core]\n\thooksPath = x\n[core]\n\thooksPath =\n");
        assert!(reason.contains("core.hookspath"));
        refused("[core]\n\tfilemode = true\n[alias]\n\ta = b\n[core]\n\tfilemode = false\n");
    }

    #[test]
    fn what_cannot_be_parsed_is_not_inert() {
        refused("[core\n\tfilemode = true\n");
        refused("filemode = true\n[core]\n");
        refused("[core]\n\tfilemode = \"true\n");
        refused("[core]\n\tfilemode = tr\\ue\n");
        refused("[core]\n\t= true\n");
        refused("[remote \"o\"]\n\turl\n");
    }

    #[test]
    fn a_comment_does_not_hide_a_value_and_does_not_become_one() {
        assess_config("[core]\n\tfilemode = true # git init wrote this\n")
            .expect("trailing comment");
        let reason = refused("[remote \"o\"]\n\turl = https://x # fine\n\tpushurl = ext::sh\n");
        assert!(reason.contains("transport"));
        // A `#` inside quotes is part of the value.
        assess_config("[user]\n\tname = \"a # b\"\n").expect("quoted hash");
    }

    /// Every setting this module reads, compared with what Git itself reads from
    /// the same file. Git is what the answer is about, so Git is the oracle: a
    /// differential here is a way for a program-naming key to pass.
    #[test]
    fn the_reader_agrees_with_git_on_adversarial_files() {
        let fixtures = [
            PLAIN,
            "[core]\n\tfilemode = true\n[alias]\n\tx = one \\\n\t two\n[user]\n\tname = z\n",
            "[remote \"o\"]\n\turl = \"ext::sh -c \\\"x\\\"\"\n",
            "[REMOTE \"O\"]\n\tURL = a\n[remote.o2]\n\turl = b\n",
            "[core]\n\tfsmonitor\n\thooksPath = \"a\\tb\" ; c\n",
            "[user]\n\tname = a \\\n b \\\n c\n\temail = e\n",
            "[core]\n\tfilemode = true\r\n\tbare = false\r\n[user]\r\n\tname = crlf\r\n",
            "[a]\n\tk = v # c\n\tk2 = \"v # c\"\n\tk3 =\n\tk4 = \" sp \"\n",
            "[x \"A B\"]\n\tK = 1\n[x \"a b\"]\n\tk = 2\n",
        ];
        for text in fixtures {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("config");
            std::fs::write(&file, text).unwrap();
            let out = std::process::Command::new("git")
                .args(["config", "--file"])
                .arg(&file)
                .args(["--list", "-z"])
                .current_dir(dir.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output_locked()
                .unwrap();
            assert!(
                out.status.success(),
                "git rejected {text:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let theirs: Vec<(String, Option<String>)> = out
                .stdout
                .split(|b| *b == 0)
                .filter(|record| !record.is_empty())
                .map(|record| {
                    let record = String::from_utf8_lossy(record).into_owned();
                    match record.split_once('\n') {
                        Some((key, value)) => (key.to_string(), Some(value.to_string())),
                        None => (record, None),
                    }
                })
                .collect();
            let ours: Vec<(String, Option<String>)> = settings(text)
                .unwrap_or_else(|e| panic!("could not read {text:?}: {e}"))
                .into_iter()
                .map(|s| {
                    let name = match &s.subsection {
                        Some(sub) => format!("{}.{sub}.{}", s.section, s.key),
                        None => format!("{}.{}", s.section, s.key),
                    };
                    (name, s.value)
                })
                .collect();
            assert_eq!(ours, theirs, "disagreement on {text:?}");
        }
    }

    struct Repo {
        _dir: tempfile::TempDir,
        common: std::path::PathBuf,
    }

    /// A plain `git init`: `test_support::git_in` would grant trust to it, and
    /// the point is that this one needs no grant.
    fn repo() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                crate::test_support::env::hermetic::pinned_git_config(),
            )
            .status_locked()
            .unwrap();
        assert!(status.success());
        let common = dir.path().canonicalize().unwrap().join(".git");
        Repo { _dir: dir, common }
    }

    fn append(repo: &Repo, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(repo.common.join("config"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    #[test]
    fn a_plain_git_init_is_inert() {
        let repo = repo();
        assess(&repo.common).expect("a fresh repository runs nothing of its own");
    }

    #[test]
    fn a_config_change_takes_effect_on_the_next_admission() {
        let repo = repo();
        assess(&repo.common).unwrap();
        append(&repo, "[core]\n\thooksPath = /tmp/h\n");
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("core.hookspath"));
        // And back: nothing is remembered, in either direction.
        let text = std::fs::read_to_string(repo.common.join("config")).unwrap();
        std::fs::write(
            repo.common.join("config"),
            text.replace("\thooksPath = /tmp/h\n", ""),
        )
        .unwrap();
        assess(&repo.common).expect("removing the key makes it inert again");
    }

    #[test]
    fn a_hook_that_is_not_a_sample_is_not_inert() {
        let repo = repo();
        let hooks = repo.common.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(hooks.join("pre-commit.sample"), "#!/bin/sh\n").unwrap();
        assess(&repo.common).expect("a sample is not run");
        std::fs::write(hooks.join("pre-commit"), "#!/bin/sh\n").unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("pre-commit"));
    }

    #[test]
    fn a_symlinked_hook_or_hooks_directory_is_not_inert() {
        let repo = repo();
        let hooks = repo.common.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::os::unix::fs::symlink("/bin/sh", hooks.join("evil.sample")).unwrap();
        assert!(
            assess(&repo.common).is_err(),
            "a .sample symlink can point anywhere"
        );
        std::fs::remove_dir_all(&hooks).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &hooks).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("hooks"));
    }

    #[test]
    fn a_subdirectory_inside_hooks_is_not_inert() {
        let repo = repo();
        let hooks = repo.common.join("hooks");
        std::fs::create_dir_all(hooks.join("x.sample")).unwrap();
        assert!(assess(&repo.common).is_err());
    }

    #[test]
    fn a_config_worktree_anywhere_is_not_inert() {
        let repo = repo();
        std::fs::write(repo.common.join("config.worktree"), "").unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("config.worktree"));
        std::fs::remove_file(repo.common.join("config.worktree")).unwrap();
        assess(&repo.common).unwrap();
        let linked = repo.common.join("worktrees").join("w");
        std::fs::create_dir_all(&linked).unwrap();
        assess(&repo.common).expect("a registry entry without a config.worktree is fine");
        std::fs::write(linked.join("config.worktree"), "[core]\n\thooksPath = /x\n").unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("linked worktree"));
    }

    #[test]
    fn a_modules_directory_is_not_inert() {
        let repo = repo();
        std::fs::create_dir_all(repo.common.join("modules")).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("modules"));
    }

    #[test]
    fn an_oversize_or_unparseable_config_is_not_inert() {
        let repo = repo();
        let big = format!(
            "[user]\n\tname = {}\n",
            "a".repeat(MAX_CONFIG_BYTES as usize)
        );
        std::fs::write(repo.common.join("config"), big).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("larger"));
        std::fs::write(repo.common.join("config"), "[core\n").unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("parse"));
        std::fs::write(repo.common.join("config"), [0xff, 0xfe, b'\n']).unwrap();
        assert!(
            assess(&repo.common).is_err(),
            "not UTF-8 is not something to guess at"
        );
    }

    #[test]
    fn a_world_writable_config_or_directory_is_not_inert() {
        let repo = repo();
        let config = repo.common.join("config");
        let mode = std::fs::metadata(&config).unwrap().permissions().mode();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("config is writable by every user"));
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(mode & 0o7775)).unwrap();
        assess(&repo.common).unwrap();
        let dir_mode = std::fs::metadata(&repo.common)
            .unwrap()
            .permissions()
            .mode();
        std::fs::set_permissions(&repo.common, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("Git directory"));
        std::fs::set_permissions(
            &repo.common,
            std::fs::Permissions::from_mode(dir_mode & 0o7775),
        )
        .unwrap();
    }

    #[test]
    fn a_symlinked_config_is_not_inert() {
        let repo = repo();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = elsewhere.path().join("config");
        std::fs::write(&real, PLAIN).unwrap();
        std::fs::remove_file(repo.common.join("config")).unwrap();
        std::os::unix::fs::symlink(&real, repo.common.join("config")).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("symlink"));
    }

    #[test]
    fn a_missing_config_configures_nothing() {
        let repo = repo();
        std::fs::remove_file(repo.common.join("config")).unwrap();
        assess(&repo.common).expect("no file, no keys");
    }
}
