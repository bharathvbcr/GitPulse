// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//! * the common directory is a real directory owned by this user and writable
//!   by no one else (group write only for a group this user alone can be in,
//!   `fs_entry::writable_by_this_user_only`); so are `<common>/hooks`,
//!   `<common>/worktrees` and each entry in it;
//! * `<common>/config` is a regular file (never a symlink) owned by this user,
//!   under the same write rule, under [`MAX_CONFIG_BYTES`], parseable, with no
//!   `include` or `includeIf` and nothing outside [`allowed`] (a remote URL must
//!   be a shape Git speaks itself, and a branch's remote a plain name);
//! * no `config.worktree` with anything in it exists in the common directory or
//!   in any `<common>/worktrees/<name>/`, and one that is there is a plain
//!   private file. An empty one sets nothing: a contained session on Linux
//!   leaves one (`isolation::git_guard`);
//! * `<common>/hooks` is absent, or a real directory of regular files that all
//!   end in `.sample`;
//! * `<common>/objects/pack` is absent, or a real directory owned by this user
//!   containing no symlinks and no `.promisor` pack markers (a partial clone
//!   can initiate outbound network fetches on read-only Git commands);
//! * `<common>/modules` is absent, or a real, private and empty directory;
//! * the working tree has no `.gitmodules`, and its index holds no gitlink (an
//!   embedded repository or submodule) and is in a shape this can read
//!   ([`assess_repository`]). Git reads a nested repository's own configuration
//!   and runs what it names during an ordinary `status`, so the outer
//!   repository being plain proves nothing about it;
//! * the folder the checkout is in can be named to Git ([`ceiling`]), so that Git
//!   does not go on to a repository above the one judged here.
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

#[cfg(unix)]
use std::fs;
use std::path::Path;

#[cfg(unix)]
/// Largest config file this reads. A larger one is not inert: it is either
/// something other than a Git config or something this will not parse.
pub(crate) const MAX_CONFIG_BYTES: u64 = 128 * 1024;
#[cfg(unix)]
/// How many `<common>/worktrees/*` entries are examined for a `config.worktree`.
/// More than this fails closed rather than answering about a sample.
const MAX_WORKTREE_ENTRIES: usize = 4096;
#[cfg(unix)]
/// How many `<common>/hooks` entries are examined.
const MAX_HOOK_ENTRIES: usize = 512;
#[cfg(unix)]
/// How many `<common>/objects/pack` entries are examined for `.promisor`
/// markers. More than this fails closed rather than answering about a sample.
const MAX_PACK_ENTRIES: usize = 4096;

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
    assess_with(
        common,
        unsafe_effective_uid(),
        &crate::fs_entry::user_private_group,
    )
}

/// [`assess`] for the repository that `checkout` (with its own Git directory
/// `git_dir`) belongs to: the common directory's test, then the two things only
/// the working tree and its index can show, a submodule or an embedded
/// repository. Git reads such a nested repository's own configuration and runs
/// what it names (a clean filter, say) as part of an ordinary `status` or
/// `diff`, so the top-level `config` being plain says nothing about it.
///
/// Fails closed: an index that cannot be read, is too large, is split or sparse
/// (so a gitlink could be out of sight), or holds a gitlink at all, is not
/// inert. A repository whose submodules matter takes a person's approval.
#[cfg(unix)]
pub(crate) fn assess_repository(
    common: &Path,
    git_dir: &Path,
    checkout: &Path,
) -> Result<(), NotInert> {
    assess(common)?;
    embedded(common, git_dir, checkout)?;
    ceiling(checkout).map(|_| ())
}

/// The folder a Git started in `checkout` may not look for a repository in, nor above
/// it: the one `checkout` is in, for `GIT_CEILING_DIRECTORIES`. `checkout` has to be
/// canonical, because Git compares it with the folder it finds itself in. `None` for
/// the root of the disk, which has nothing above it.
///
/// That variable is a list separated by `:` with no way to write one in a path, so a
/// folder with a `:` is refused rather than left without a ceiling.
#[cfg(unix)]
pub(crate) fn ceiling(checkout: &Path) -> Result<Option<&Path>, NotInert> {
    let Some(above) = checkout.parent() else {
        return Ok(None);
    };
    if above.as_os_str().as_encoded_bytes().contains(&b':') {
        return no("the path of the folder it is in has a ':', which Git cannot be given");
    }
    Ok(Some(above))
}

#[cfg(not(unix))]
pub(crate) fn assess_repository(
    common: &Path,
    _git_dir: &Path,
    _checkout: &Path,
) -> Result<(), NotInert> {
    assess(common)
}

#[cfg(unix)]
fn embedded(common: &Path, git_dir: &Path, checkout: &Path) -> Result<(), NotInert> {
    // No early return for `checkout == common`: a real bare repository has no
    // index (which `index_shape_supported` answers true for) and no
    // `.gitmodules`, while a directory laid out like one but holding an index
    // with a gitlink must not skip the check on the strength of its layout.
    if exists(&checkout.join(".gitmodules"))? {
        return no("the repository has a .gitmodules file (submodules)");
    }
    if !crate::storage::repo_tuning::index_file::index_shape_supported(git_dir, common) {
        return no(
            "the repository's index holds a submodule or embedded repository, or is in a shape \
             this cannot read",
        );
    }
    Ok(())
}

/// [`assess`] with the effective user and the group verdict stated, so every
/// refusal below is testable on a host whose users and groups cannot be
/// arranged (and as root, where ownership is not what a test means it to be).
#[cfg(unix)]
pub(crate) fn assess_with(
    common: &Path,
    euid: u32,
    group_holds_only_this_user: &dyn Fn(u32) -> bool,
) -> Result<(), NotInert> {
    use std::os::unix::fs::MetadataExt;
    let owned_and_private = |meta: &fs::Metadata, what: &str| -> Result<(), NotInert> {
        if meta.uid() != euid {
            return no(format!("{what} is not owned by this user"));
        }
        if meta.mode() & 0o002 != 0 {
            return no(format!("{what} is writable by every user"));
        }
        if !crate::fs_entry::writable_by_this_user_only_with(meta, group_holds_only_this_user) {
            return no(format!(
                "{what} is writable by a group other users can be in"
            ));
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
    let empty_settings = |dir: &Path| -> Result<bool, NotInert> {
        let path = dir.join("config.worktree");
        if !exists(&path)? {
            return Ok(true);
        }
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| NotInert(format!("cannot inspect {}: {e}", path.display())))?;
        owned_and_private(&meta, "config.worktree")?;
        Ok(meta.is_file() && meta.len() == 0)
    };
    if !empty_settings(common)? {
        return no("the repository has a config.worktree file");
    }
    let registry = common.join("worktrees");
    match fs::symlink_metadata(&registry) {
        Ok(meta) if meta.is_dir() => owned_and_private(&meta, "the worktrees directory")?,
        Ok(_) => return no("worktrees is not a plain directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return no(format!("cannot inspect worktrees: {error}")),
    }
    match fs::read_dir(&registry) {
        Ok(entries) => {
            for (seen, entry) in entries.enumerate() {
                if seen >= MAX_WORKTREE_ENTRIES {
                    return no("the repository has too many worktree entries to examine");
                }
                let entry = entry.map_err(|e| NotInert(format!("cannot list worktrees: {e}")))?;
                let entry_meta = fs::symlink_metadata(entry.path())
                    .map_err(|e| NotInert(format!("cannot inspect a worktree entry: {e}")))?;
                if !entry_meta.is_dir() {
                    return no("a worktree registry entry is not a plain directory");
                }
                owned_and_private(&entry_meta, "a worktree registry entry")?;
                if !empty_settings(&entry.path())? {
                    return no("a linked worktree has a config.worktree file");
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return no(format!("cannot list worktrees: {error}")),
    }

    let modules = common.join("modules");
    if exists(&modules)? {
        let meta = fs::symlink_metadata(&modules)
            .map_err(|e| NotInert(format!("cannot inspect modules: {e}")))?;
        owned_and_private(&meta, "the modules directory")?;
        let empty = meta.is_dir()
            && fs::read_dir(&modules)
                .map_err(|e| NotInert(format!("cannot list modules: {e}")))?
                .next()
                .is_none();
        if !empty {
            return no("the repository has submodules (a modules directory)");
        }
    }

    hooks(common, &owned_and_private)?;
    promisor_packs(common, &owned_and_private)?;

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

#[cfg(unix)]
fn promisor_packs(
    common: &Path,
    owned_and_private: &dyn Fn(&fs::Metadata, &str) -> Result<(), NotInert>,
) -> Result<(), NotInert> {
    promisor_packs_with_limit(common, owned_and_private, MAX_PACK_ENTRIES)
}

#[cfg(unix)]
fn promisor_packs_with_limit(
    common: &Path,
    owned_and_private: &dyn Fn(&fs::Metadata, &str) -> Result<(), NotInert>,
    max_entries: usize,
) -> Result<(), NotInert> {
    let objects = common.join("objects");
    match fs::symlink_metadata(&objects) {
        Ok(meta) if meta.is_dir() => owned_and_private(&meta, "the objects directory")?,
        Ok(_) => return no("objects is not a plain directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return no(format!("cannot inspect objects: {error}")),
    }
    let pack = objects.join("pack");
    match fs::symlink_metadata(&pack) {
        Ok(meta) if meta.is_dir() => owned_and_private(&meta, "the objects/pack directory")?,
        Ok(_) => return no("objects/pack is not a plain directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return no(format!("cannot inspect objects/pack: {error}")),
    }
    let entries =
        fs::read_dir(&pack).map_err(|e| NotInert(format!("cannot list objects/pack: {e}")))?;
    for (seen, entry) in entries.enumerate() {
        if seen >= max_entries {
            return no("the objects/pack directory has too many entries to examine");
        }
        let entry = entry.map_err(|e| NotInert(format!("cannot list objects/pack: {e}")))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| NotInert(format!("cannot inspect objects/pack/{name}: {e}")))?;
        if meta.file_type().is_symlink() {
            return no(format!("objects/pack/{name} is a symlink"));
        }
        if name.to_ascii_lowercase().ends_with(".promisor") {
            return no(format!(
                "objects/pack/{name} marks a promisor packfile (partial clone)"
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
/// Every setting in `text`, in file order, with no include followed (an
/// `include` section is refused outright: nothing here reads another file).
pub(crate) fn settings(text: &str) -> Result<Vec<Setting>, NotInert> {
    settings_of(text, false)
}

#[cfg(unix)]
/// [`settings`], with `includes` telling whether an `include` section is a setting like any
/// other. For a caller that reads the included files itself.
pub(crate) fn settings_of(text: &str, includes: bool) -> Result<Vec<Setting>, NotInert> {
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
        if !includes && matches!(name.as_str(), "include" | "includeif") {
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

/// What `core.bare` is for the repository whose `config` reads `text`, when the
/// text alone decides it; `None` whenever Git could answer differently from what
/// this read, so the caller asks Git instead of guessing.
///
/// Reads through [`settings`], so it inherits every refusal that has: an
/// `[include]` or `[includeIf]` section (another file could set the key), a
/// config that does not parse, a value it cannot read. `extensions.worktreeConfig`
/// is refused too, because `config.worktree` is read after this file and can set
/// `core.bare` again, and so is `core.worktree`, which changes what Git calls a
/// work tree and so what it answers for bare-ness. Every occurrence of the key is read and the last wins, as in
/// Git; a bare `bare` key is true. An absent key is `Some(false)`: a repository
/// whose config does not say it is bare is not.
#[cfg(unix)]
pub(crate) fn core_bare(text: &str) -> Option<bool> {
    let settings = settings(text).ok()?;
    let own = |setting: &&Setting, section: &str, key: &str| {
        setting.section == section && setting.subsection.is_none() && setting.key == key
    };
    if settings.iter().any(|setting| {
        own(&setting, "extensions", "worktreeconfig") || own(&setting, "core", "worktree")
    }) {
        return None;
    }
    let mut bare = false;
    for setting in settings.iter().filter(|s| own(s, "core", "bare")) {
        bare = match setting.value.as_deref() {
            None => true,
            Some(value) => git_bool(value)?,
        };
    }
    Some(bare)
}

/// A config boolean as Git reads one: `true`/`yes`/`on`, `false`/`no`/`off` and
/// the empty string, or an integer (zero is false). Anything else is `None`
/// rather than a guess, so the caller falls back to Git.
#[cfg(unix)]
fn git_bool(value: &str) -> Option<bool> {
    let value = value.trim();
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        other => other.parse::<i64>().ok().map(|n| n != 0),
    }
}

#[cfg(unix)]
/// One `key = value` line as the events delivered it.
struct Pending {
    key: String,
    separated: bool,
    /// The last value part ended in a backslash, so the value is not finished.
    continued: bool,
    raw: String,
}

#[cfg(unix)]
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

/// How a remote URL reads to Git.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UrlShape {
    /// A scheme Git speaks itself, an scp-like `host:path`, or a path.
    Plain,
    /// `<name>::<address>`: Git runs `git-remote-<name>` (`ext` and `fd` run
    /// whatever the address says).
    Helper,
    /// Anything else this will not guess at: an option-shaped value, control
    /// characters, a `scheme://` Git has no built-in handler for (so it, too,
    /// would be a helper program).
    Unknown,
}

/// The shape of a URL, as an allowlist rather than a list of known-bad schemes.
/// Not unix-only: `validate_clone_url` asks it on every platform.
pub(crate) fn url_shape(raw: &str) -> UrlShape {
    let v = raw.trim();
    if v.is_empty() || v.starts_with('-') || v.chars().any(char::is_control) {
        return UrlShape::Unknown;
    }
    let lower = v.to_ascii_lowercase();
    // Git's own test for a remote helper: a run of scheme characters, then `::`.
    let scheme_len = lower
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .unwrap_or(lower.len());
    if lower[scheme_len..].starts_with("::") {
        return UrlShape::Helper;
    }
    if let Some(at) = lower.find("://") {
        let scheme = &lower[..at];
        // `scheme://` with a name Git does not speak itself runs
        // `git-remote-<scheme>`.
        return if matches!(
            scheme,
            "https" | "http" | "ssh" | "git" | "file" | "ftp" | "ftps" | "git+ssh" | "ssh+git"
        ) {
            UrlShape::Plain
        } else {
            UrlShape::Unknown
        };
    }
    UrlShape::Plain
}

/// A remote's name as Git means a name: no scheme, no `::`, no option shape.
#[cfg(unix)]
pub(crate) fn plain_nick(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("::")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '@' | '+'))
}

#[cfg(unix)]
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
            Some(v) => match url_shape(v) {
                UrlShape::Plain => Ok(()),
                UrlShape::Helper => {
                    no(format!("{section}.{key} names a command-running transport"))
                }
                UrlShape::Unknown => no(format!(
                    "{section}.{key} has a URL shape this cannot vouch for"
                )),
            },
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
        ("waylode", None) if key == "provenancetrailers" => Ok(()),
        // Names no program, but on it sends notes with every push: a person
        // decides that for a repository that arrives with it on.
        ("waylode", None) if key == "provenancenotessync" => {
            match value.map(str::to_ascii_lowercase).as_deref() {
                Some("false" | "no" | "off" | "0") => Ok(()),
                _ => no("config turns on waylode.provenancenotessync, which sends notes"),
            }
        }
        ("remote", Some(nick)) if !plain_nick(nick) => no(format!(
            "remote.{nick}.{key}: the remote's name is not a plain name"
        )),
        ("remote", Some(_)) => match key.as_str() {
            "url" | "pushurl" => transport(value),
            "fetch" | "push" | "prune" | "prunetags" | "tagopt" | "mirror"
            | "skipdefaultupdate" | "skipfetchall" => Ok(()),
            _ => fail(),
        },
        // Git reads a branch's remote as a name or, failing that, as a URL, so
        // `ext::sh -c x` here runs a program as surely as `remote.*.url` does.
        ("branch", Some(_)) if matches!(key.as_str(), "remote" | "pushremote") => match value {
            Some(v) if plain_nick(v.trim()) => Ok(()),
            _ => no(format!("{section}.{key} is not a plain remote name")),
        },
        ("branch", Some(_))
            if matches!(
                key.as_str(),
                "merge"
                    | "rebase"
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

#[cfg(all(test, unix))]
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
    fn a_repository_that_arrives_with_notes_sync_on_is_not_inert() {
        for off in ["= false", "= off", "= 0"] {
            assess_config(&format!("[waylode]\n\tprovenanceNotesSync {off}\n"))
                .expect("off sends nothing");
        }
        assess_config("[waylode]\n\tprovenanceTrailers = true\n").expect("only a message line");
        for on in ["= true", "= yes", ""] {
            let reason = refused(&format!("[waylode]\n\tprovenanceNotesSync {on}\n"));
            assert!(reason.contains("provenancenotessync"), "{reason}");
        }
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
        std::fs::write(repo.common.join("config.worktree"), "\n").unwrap();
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

    /// What a contained session leaves on Linux, exactly, and nothing that only looks like it.
    #[test]
    fn what_a_contained_session_leaves_does_not_make_a_repository_ask() {
        let repo = repo();
        let linked = repo.common.join("worktrees").join("w");
        std::fs::create_dir_all(&linked).unwrap();
        for dir in [&repo.common, &linked] {
            std::fs::write(dir.join("config.worktree"), "").unwrap();
        }
        std::fs::write(repo.common.join("commondir"), ".\n").unwrap();
        std::fs::create_dir(repo.common.join("modules")).unwrap();
        assess(&repo.common).expect("nothing here names a program");
        let empty = repo.common.join("empty");
        std::fs::write(&empty, "").unwrap();
        for dir in [&repo.common, &linked] {
            let file = dir.join("config.worktree");
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&empty, &file).unwrap();
            assert!(assess(&repo.common).is_err(), "a link to an empty file");
            std::fs::remove_file(&file).unwrap();
            std::fs::write(&file, "").unwrap();
        }
        std::fs::write(repo.common.join("modules/.x"), "").unwrap();
        assert!(assess(&repo.common).is_err());
    }

    #[test]
    fn a_modules_directory_is_not_inert() {
        let repo = repo();
        std::fs::create_dir_all(repo.common.join("modules/sub")).unwrap();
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
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(mode & 0o7755)).unwrap();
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
            std::fs::Permissions::from_mode(dir_mode & 0o7755),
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
    fn me() -> u32 {
        unsafe_effective_uid()
    }

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn group_write_is_private_only_for_a_proven_private_group() {
        let repo = repo();
        let config = repo.common.join("config");
        chmod(&config, 0o664);
        assess_with(&repo.common, me(), &|_| true).expect("a group only this user is in");
        let why = assess_with(&repo.common, me(), &|_| false).unwrap_err().0;
        assert!(why.contains("config") && why.contains("group"), "{why}");
        chmod(&config, 0o644);

        for (path, what) in [
            (repo.common.clone(), "Git directory"),
            (repo.common.join("hooks"), "hooks"),
        ] {
            let before = std::fs::metadata(&path).unwrap().permissions().mode();
            chmod(&path, 0o775);
            let why = assess_with(&repo.common, me(), &|_| false).unwrap_err().0;
            assert!(why.contains(what) && why.contains("group"), "{why}");
            assess_with(&repo.common, me(), &|_| true).expect("private group is fine");
            chmod(&path, before & 0o7777);
        }
    }

    /// The live verdict, not an injected one: on a host that cannot prove a
    /// private group (macOS answers "shared" always) a 664 config is refused.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_group_writable_config_is_not_inert_where_groups_cannot_be_proved() {
        let repo = repo();
        chmod(&repo.common.join("config"), 0o664);
        assert!(assess(&repo.common).unwrap_err().0.contains("group"));
    }

    #[test]
    fn the_worktree_registry_and_its_entries_must_be_private() {
        let repo = repo();
        let registry = repo.common.join("worktrees");
        let entry = registry.join("w");
        std::fs::create_dir_all(&entry).unwrap();
        assess_with(&repo.common, me(), &|_| false).expect("a private registry");
        chmod(&entry, 0o775);
        let why = assess_with(&repo.common, me(), &|_| false).unwrap_err().0;
        assert!(why.contains("worktree registry entry"), "{why}");
        chmod(&entry, 0o755);
        chmod(&registry, 0o777);
        assert!(assess_with(&repo.common, me(), &|_| true)
            .unwrap_err()
            .0
            .contains("worktrees directory"));
        chmod(&registry, 0o755);
        std::fs::write(registry.join("file"), "").unwrap();
        assert!(assess_with(&repo.common, me(), &|_| false)
            .unwrap_err()
            .0
            .contains("not a plain directory"));
    }

    #[test]
    fn another_owner_is_not_inert_whatever_the_mode() {
        let repo = repo();
        let why = assess_with(&repo.common, me().wrapping_add(1), &|_| true)
            .unwrap_err()
            .0;
        assert!(why.contains("not owned by this user"), "{why}");
    }

    #[test]
    fn an_unreadable_or_missing_git_directory_is_not_inert() {
        let repo = repo();
        assert!(assess(&repo.common.join("nowhere")).is_err());
        if me() != 0 {
            let config = repo.common.join("config");
            chmod(&config, 0o000);
            let why = assess(&repo.common).unwrap_err().0;
            assert!(why.contains("cannot read config"), "{why}");
            chmod(&config, 0o644);
        }
    }

    #[test]
    fn a_remote_url_is_judged_by_an_allowlist_of_shapes() {
        for plain in [
            "https://example.com/a.git",
            "HTTP://example.com/a.git",
            "ssh://git@example.com/a.git",
            "git@example.com:a/b.git",
            "/srv/git/a.git",
            "../sibling",
            "file:///srv/a.git",
        ] {
            assert_eq!(url_shape(plain), UrlShape::Plain, "{plain}");
        }
        for helper in ["ext::sh -c x", "EXT::sh", "fd::3", "foo::bar", "svn+x::y"] {
            assert_eq!(url_shape(helper), UrlShape::Helper, "{helper}");
        }
        for odd in [
            "",
            "-oProxyCommand=sh",
            "--upload-pack=sh",
            "svn://example.com/x",
            "weird://host/x",
            "https://a/\u{1b}[31m",
            "https://a/\nb",
        ] {
            assert_eq!(url_shape(odd), UrlShape::Unknown, "{odd:?}");
        }
        assert!(refused("[remote \"o\"]\n\turl = weird://x/y\n").contains("URL shape"));
        assert!(refused("[remote \"o\"]\n\tpushurl = foo::bar\n").contains("transport"));
        assert!(refused("[submodule \"s\"]\n\turl = ext::sh\n").contains("transport"));
    }

    #[test]
    fn a_branch_remote_must_be_a_name_not_a_url() {
        assess_config("[branch \"main\"]\n\tremote = origin\n\tpushremote = up/stream\n")
            .expect("plain names");
        assess_config("[branch \"main\"]\n\tremote = .\n").expect("the current repository");
        for bad in ["ext::sh -c x", "https://example.com/a.git", "-x", "a b", ""] {
            for key in ["remote", "pushremote"] {
                let text = format!("[branch \"main\"]\n\t{key} = \"{bad}\"\n");
                assert!(
                    assess_config(&text).is_err(),
                    "branch.main.{key} = {bad:?} must not be inert"
                );
            }
        }
        // A bare key is the boolean true, not a name.
        assert!(assess_config("[branch \"main\"]\n\tremote\n").is_err());
    }

    #[test]
    fn a_remote_named_like_a_url_is_not_inert() {
        assert!(refused("[remote \"ext::sh -c x\"]\n\tfetch = +a:b\n").contains("plain name"));
        assert!(refused("[remote \"-x\"]\n\tfetch = +a:b\n").contains("plain name"));
    }

    #[test]
    fn promisor_remote_config_keys_are_not_inert() {
        for (text, expected) in [
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tpromisor = true\n",
                "remote.origin.promisor",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tPromisor = true\n",
                "remote.origin.promisor",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tpromisor\n",
                "remote.origin.promisor",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tpromisor = false\n",
                "remote.origin.promisor",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tpromisor = banana\n",
                "remote.origin.promisor",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tpartialclonefilter = blob:none\n",
                "remote.origin.partialclonefilter",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/a.git\n\tPartialCloneFilter = tree:0\n",
                "remote.origin.partialclonefilter",
            ),
        ] {
            let reason = refused(text);
            assert!(
                reason.contains(expected),
                "{text:?} should be refused naming {expected}, was: {reason}"
            );
        }
    }

    #[test]
    fn promisor_pack_markers_and_unsafe_pack_dirs_are_not_inert() {
        let repo = repo();
        let pack = repo.common.join("objects").join("pack");
        std::fs::create_dir_all(&pack).unwrap();

        // Regular non-promisor pack files remain inert.
        std::fs::write(pack.join("pack-test.pack"), b"").unwrap();
        std::fs::write(pack.join("pack-test.idx"), b"").unwrap();
        assess(&repo.common).expect("regular pack files are inert");

        // A `.promisor` marker makes the repository not inert.
        let marker = pack.join("pack-test.promisor");
        std::fs::write(&marker, b"").unwrap();
        let why = assess(&repo.common).unwrap_err().0;
        assert!(why.contains("promisor"), "{why}");
        std::fs::remove_file(&marker).unwrap();
        assess(&repo.common).expect("removing the .promisor marker restores inertness");

        // Case-insensitive `.PROMISOR` marker is also rejected.
        let upper = pack.join("pack-test.PROMISOR");
        std::fs::write(&upper, b"").unwrap();
        let why = assess(&repo.common).unwrap_err().0;
        assert!(why.contains("promisor"), "{why}");
        std::fs::remove_file(&upper).unwrap();

        // A symlink inside `objects/pack` is rejected.
        let link = pack.join("pack-link.pack");
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        let why = assess(&repo.common).unwrap_err().0;
        assert!(why.contains("symlink"), "{why}");
        std::fs::remove_file(&link).unwrap();

        // Bounded directory iteration fails closed when the limit is exceeded.
        let why = promisor_packs_with_limit(&repo.common, &|_, _| Ok(()), 1)
            .unwrap_err()
            .0;
        assert!(why.contains("too many entries"), "{why}");

        // Unreadable `objects/pack` fails closed.
        if me() != 0 {
            chmod(&pack, 0o000);
            let why = assess(&repo.common).unwrap_err().0;
            assert!(why.contains("cannot list objects/pack"), "{why}");
            chmod(&pack, 0o755);
        }

        // Missing `objects/pack` directory is allowed as absent.
        std::fs::remove_dir_all(&pack).unwrap();
        assess(&repo.common).expect("missing objects/pack is inert");

        // Symlinked `objects/pack` directory is rejected.
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &pack).unwrap();
        let why = assess(&repo.common).unwrap_err().0;
        assert!(why.contains("objects/pack"), "{why}");
    }
}

/// On a build that cannot read ownership and mode, nothing is inert: the test
/// exists so the Windows build says so in a test it runs, not only by compiling.
#[cfg(all(test, not(unix)))]
mod non_unix_tests {
    use super::*;

    #[test]
    fn nothing_is_inert_on_a_platform_that_cannot_read_ownership() {
        let reason = assess(Path::new("C:\\repository\\.git")).unwrap_err();
        assert!(reason.0.contains("not available on this platform"));
    }
}
