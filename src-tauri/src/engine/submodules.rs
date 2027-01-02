// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Submodules: what a repository embeds, and whether those embeds are usable.
//!
//! GitPulse previously knew submodules existed only as disk usage — the
//! storage auditor counts `.git/modules` — so a clone whose submodules were
//! never initialized presented as a repository full of empty directories with
//! no explanation and no way to fix it from the app.
//!
//! Two sources are combined, because neither is sufficient alone:
//!
//! * `.gitmodules`, read through `git config -z`, is authoritative for name,
//!   path and URL, and is NUL-separated so a path containing spaces survives.
//! * `git submodule status` is the only source for the *state* flag and the
//!   recorded commit, but its output is a single whitespace-delimited line
//!   whose path field is ambiguous against the trailing `(describe)` suffix.
//!
//! Matching them by path gives both halves without trusting either one's weak
//! spot. A submodule recorded in the index but missing from `.gitmodules` is
//! still reported — that mismatch is itself a defect the user needs to see.

use crate::engine::git_cli::{git_text, sandbox_join_write, validate_repo};
use crate::engine::git_writer::{
    repo_mutation_lock, validate_clone_url, validate_ref_name, validate_short_ref_name,
};
use crate::harness::{GateArgv, HostCommand};
use crate::ipc_error::CommandError;
use crate::ledger::redact::url_for_display;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Upper bound on submodules reported in one call. Large monorepos reach the
/// low hundreds; the bound exists so a corrupt `.gitmodules` cannot produce an
/// unbounded payload.
const MAX_SUBMODULES: usize = 500;

/// The state `git submodule status` reports through its leading flag column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmoduleState {
    /// Not initialized — the working directory is empty. Flag `-`.
    Uninitialized,
    /// Checked out at the commit the superproject records. Flag ` `.
    UpToDate,
    /// Checked out at a DIFFERENT commit than the superproject records.
    /// Flag `+`. Committing the superproject now would move the pointer.
    CommitDiffers,
    /// Merge conflicts inside the submodule. Flag `U`.
    Conflicted,
}

impl SubmoduleState {
    fn from_flag(flag: char) -> Option<Self> {
        match flag {
            '-' => Some(SubmoduleState::Uninitialized),
            ' ' => Some(SubmoduleState::UpToDate),
            '+' => Some(SubmoduleState::CommitDiffers),
            'U' => Some(SubmoduleState::Conflicted),
            _ => None,
        }
    }

    /// True when the submodule is not usable as checked out.
    pub fn needs_attention(self) -> bool {
        !matches!(self, SubmoduleState::UpToDate)
    }
}

/// One embedded repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmoduleInfo {
    /// The `[submodule "<name>"]` section name. Falls back to the path when
    /// the entry exists only in the index.
    pub name: String,
    /// Path within the superproject.
    pub path: String,
    /// Configured URL (display form with embedded credentials redacted),
    /// absent when the entry is not in `.gitmodules`.
    pub url: Option<String>,
    /// Configured tracked branch in `.gitmodules` (e.g. `main` or `.` for the
    /// superproject's current branch), when set.
    pub branch: Option<String>,
    /// The commit the superproject records, when status reported one.
    pub oid: Option<String>,
    /// `git describe` output status appends, e.g. `heads/main`.
    pub described: Option<String>,
    pub state: SubmoduleState,
    /// True when the entry appears in the index but not in `.gitmodules`, so
    /// no URL exists to initialize it from.
    pub orphaned: bool,
}

/// `cmd_list_submodules` payload. A bare `Vec<SubmoduleInfo>` could not say
/// when the listing cap dropped embeds, so a 501-submodule repo looked like
/// a complete 500-submodule one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmoduleList {
    pub submodules: Vec<SubmoduleInfo>,
    pub truncated: bool,
}

/// Parses one `git submodule status` line.
///
/// Shape: `<flag><oid> <path>` with an optional ` (<describe>)` suffix. The
/// path is taken as everything between the oid and that suffix rather than by
/// splitting on whitespace, because a submodule path may contain spaces and
/// splitting would truncate it to its first word — silently reporting a
/// different, non-existent submodule.
fn parse_status_line(
    line: &str,
) -> Option<(SubmoduleState, Option<String>, String, Option<String>)> {
    let mut chars = line.chars();
    let state = SubmoduleState::from_flag(chars.next()?)?;
    let rest = chars.as_str();
    let (oid, after_oid) = match rest.split_once(' ') {
        Some((oid, after)) => (oid, after),
        // A flag with no space after the oid is malformed; treating the whole
        // remainder as a path would invent an entry.
        None => return None,
    };
    let oid =
        (!oid.is_empty() && oid.chars().all(|c| c.is_ascii_hexdigit())).then(|| oid.to_string());

    let after_oid = after_oid.trim_end();
    // Strip a trailing parenthesised describe, if present.
    let (path, described) = match after_oid.strip_suffix(')').and_then(|head| {
        head.rfind(" (")
            .map(|at| (&head[..at], head[at + 2..].to_string()))
    }) {
        Some((path, described)) => (path, Some(described)),
        None => (after_oid, None),
    };
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    Some((state, oid, path.to_string(), described))
}

#[derive(Default)]
struct GitmodulesEntry {
    path: Option<String>,
    url: Option<String>,
    branch: Option<String>,
}

/// Parses `git config -f .gitmodules --list -z` into path/url/branch keyed by name.
fn parse_gitmodules(raw: &str) -> BTreeMap<String, GitmodulesEntry> {
    let mut by_name: BTreeMap<String, GitmodulesEntry> = BTreeMap::new();
    for record in raw.split('\0').filter(|r| !r.is_empty()) {
        let Some((key, value)) = record.split_once('\n') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("submodule.") else {
            continue;
        };
        // A submodule name routinely contains dots and slashes ("vendor/lib"),
        // so the field is the LAST segment and the name is everything before.
        let Some((name, field)) = rest.rsplit_once('.') else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let entry = by_name.entry(name.to_string()).or_default();
        match field.to_ascii_lowercase().as_str() {
            "path" => entry.path = Some(value.to_string()),
            "url" => entry.url = Some(value.to_string()),
            "branch" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    entry.branch = Some(trimmed.to_string());
                }
            }
            _ => {}
        }
    }
    by_name
}

/// Joins the two sources into the reported list.
fn assemble(status_raw: &str, gitmodules_raw: &str) -> SubmoduleList {
    let configured = parse_gitmodules(gitmodules_raw);
    // Index by path: it is the only field both sources share.
    let by_path: BTreeMap<&str, (&String, &GitmodulesEntry)> = configured
        .iter()
        .filter_map(|(name, entry)| entry.path.as_deref().map(|p| (p, (name, entry))))
        .collect();

    let mut out = Vec::new();
    let mut truncated = false;
    for line in status_raw.lines() {
        if line.is_empty() {
            continue;
        }
        if out.len() >= MAX_SUBMODULES {
            truncated = true;
            break;
        }
        let Some((state, oid, path, described)) = parse_status_line(line) else {
            continue;
        };
        let matched = by_path.get(path.as_str());
        out.push(SubmoduleInfo {
            name: matched
                .map(|(n, _)| (*n).clone())
                .unwrap_or_else(|| path.clone()),
            url: matched.and_then(|(_, e)| e.url.as_deref().map(|u| url_for_display(u).display)),
            branch: matched.and_then(|(_, e)| e.branch.clone()),
            // An entry the index knows and `.gitmodules` does not cannot be
            // initialized — there is no URL to clone from. Surfacing it is the
            // only way the user learns why `submodule update` will not help.
            orphaned: matched.is_none(),
            path,
            oid,
            described,
            state,
        });
    }
    SubmoduleList {
        submodules: out,
        truncated,
    }
}

/// Lists the superproject's submodules and their states.
pub fn list(repo_path: &str) -> Result<SubmoduleList, CommandError> {
    let repo = validate_repo(repo_path)?;
    list_in(&repo)
}

fn list_in(repo: &Path) -> Result<SubmoduleList, CommandError> {
    // `submodule status` succeeds with no output on a repository without
    // submodules, so a failure is a read that did not happen (a refused or
    // timed-out spawn, a broken `.gitmodules`) and is reported: it used to
    // read as "this repository has no submodules".
    let status = git_text(repo, &["submodule", "status"])
        .map_err(|e| e.wrap(|e| format!("Could not read the submodule status: {e}")))?;
    // A missing `.gitmodules` is absence, and only that: a file that is there
    // and unreadable or malformed fails the listing.
    let gitmodules = if repo.join(".gitmodules").exists() {
        git_text(repo, &["config", "-f", ".gitmodules", "--list", "-z"])
            .map_err(|e| e.wrap(|e| format!("Could not read .gitmodules: {e}")))?
    } else {
        String::new()
    };
    Ok(assemble(&status, &gitmodules))
}

/// What may be done to submodules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SubmoduleChange {
    /// Clone `url` into `path` and stage it with its `.gitmodules` entry. With
    /// `branch`, that is the branch checked out now and followed by a remote
    /// update; without one, both use the default branch of the remote.
    Add {
        url: String,
        path: String,
        #[serde(default)]
        branch: Option<String>,
    },
    /// Clone and check out submodules that are not yet initialized.
    /// `path: None` covers every submodule.
    ///
    /// With `remote`, fetch instead and check out the newest commit of the
    /// branch each one follows, which moves the pointer this repository records.
    Update {
        path: Option<String>,
        recursive: bool,
        #[serde(default)]
        remote: bool,
    },
    /// Rewrite each submodule's recorded URL from `.gitmodules` — the fix
    /// after an upstream moves.
    Sync {
        path: Option<String>,
        recursive: bool,
    },
    /// Remove a submodule's working tree and its config entry.
    Deinit { path: String, force: bool },
    /// Set or clear the tracked branch for a submodule in `.gitmodules`.
    /// `branch: None` resets to the default (`--default`); `Some(".")` tracks
    /// the superproject's current branch.
    SetBranch {
        path: String,
        branch: Option<String>,
    },
    /// Update a submodule's remote URL in `.gitmodules`, optionally running
    /// `git submodule sync --recursive -- <path>` afterwards under the same lock.
    SetUrl {
        path: String,
        url: String,
        #[serde(default)]
        sync: bool,
    },
}

impl SubmoduleChange {
    pub fn argv(&self) -> HostCommand {
        // `--` ends option parsing so a path can never be read as a flag,
        // matching the reader side's pathspec discipline.
        let at = |command: HostCommand, path: Option<&str>| match path {
            Some(path) => command.word("--").path(path),
            None => command,
        };
        match self {
            SubmoduleChange::Add { url, path, branch } => {
                let mut add = HostCommand::git(["submodule", "add"]);
                if let Some(branch) = branch {
                    add = add.word("-b").reference(branch);
                }
                add.word("--").setting(url).path(path)
            }
            SubmoduleChange::Update {
                path,
                recursive,
                remote,
            } => at(
                HostCommand::git(["submodule", "update"])
                    .word(if *remote { "--remote" } else { "--init" })
                    .word_if(*recursive, "--recursive"),
                path.as_deref(),
            ),
            SubmoduleChange::Sync { path, recursive } => at(
                HostCommand::git(["submodule", "sync"]).word_if(*recursive, "--recursive"),
                path.as_deref(),
            ),
            SubmoduleChange::Deinit { path, force } => at(
                HostCommand::git(["submodule", "deinit"]).word_if(*force, "--force"),
                Some(path),
            ),
            SubmoduleChange::SetBranch { path, branch } => match branch.as_deref() {
                // Git treats literal `"."` as "track the superproject's current branch".
                Some(".") => {
                    HostCommand::git(["submodule", "set-branch", "--branch", ".", "--"]).path(path)
                }
                Some(branch) => HostCommand::git(["submodule", "set-branch", "--branch"])
                    .reference(branch)
                    .word("--")
                    .path(path),
                None => HostCommand::git(["submodule", "set-branch", "--default", "--"]).path(path),
            },
            SubmoduleChange::SetUrl { path, url, .. } => {
                HostCommand::git(["submodule", "set-url", "--"])
                    .path(path)
                    .setting(url)
            }
        }
    }

    /// This change with any URL replaced by its display form so embedded
    /// credentials never reach the gate judge, verdict, or ledger.
    fn redacted(&self) -> SubmoduleChange {
        match self {
            SubmoduleChange::Add { url, path, branch } => SubmoduleChange::Add {
                url: url_for_display(url).display,
                path: path.clone(),
                branch: branch.clone(),
            },
            SubmoduleChange::SetUrl { path, url, sync } => SubmoduleChange::SetUrl {
                path: path.clone(),
                url: url_for_display(url).display,
                sync: *sync,
            },
            other => other.clone(),
        }
    }

    /// True when the change clones from the network.
    fn is_network(&self) -> bool {
        matches!(
            self,
            SubmoduleChange::Add { .. } | SubmoduleChange::Update { .. }
        )
    }

    fn target_path(&self) -> Option<&str> {
        match self {
            SubmoduleChange::Add { path, .. }
            | SubmoduleChange::Deinit { path, .. }
            | SubmoduleChange::SetBranch { path, .. }
            | SubmoduleChange::SetUrl { path, .. } => Some(path.as_str()),
            SubmoduleChange::Update { path, .. } | SubmoduleChange::Sync { path, .. } => {
                path.as_deref()
            }
        }
    }
}

/// Rejects a submodule path that must never reach argv.
///
/// The path is a pathspec inside the superproject, so it is held to the same
/// containment rules as any other file path this app passes to git: relative,
/// no traversal, no NUL, no leading dash.
/// Whether `path` is rooted in any spelling either platform understands.
///
/// `Path::is_absolute` answers a narrower, platform-dependent question, and
/// the difference was a fail-open hole: on Windows `/absolute/path` is NOT
/// absolute (it carries no drive), so a containment check built on it refused
/// that pathspec on Unix and passed it through to argv on Windows. A pathspec
/// that is rooted anywhere must be refused everywhere, so the leading
/// separator and the drive prefix are both tested directly.
fn is_rooted(path: &str) -> bool {
    if Path::new(path).is_absolute() {
        return true;
    }
    let bytes = path.as_bytes();
    if matches!(bytes.first(), Some(b'/' | b'\\')) {
        return true;
    }
    // `C:\x` and the drive-relative `C:x` alike.
    bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':')
}

fn validate_submodule_path(path: &str) -> Result<(), CommandError> {
    if path.is_empty() || path.contains('\0') || path.chars().any(char::is_control) {
        return Err("Invalid submodule path".into());
    }
    if path.starts_with('-') {
        return Err("Submodule path must not start with '-'".into());
    }
    if is_rooted(path) {
        return Err("Submodule path must be relative to the repository".into());
    }
    // Both separators: git submodule paths are `/`-separated, so a backslash
    // is never a legitimate component name here, and treating it as one let
    // `vendor\..\..\etc` past the traversal check on Unix.
    for component in path.split(['/', '\\']) {
        if component == ".." {
            return Err("Submodule path escapes the repository".into());
        }
    }
    Ok(())
}

/// Refuses what an [`SubmoduleChange::Add`] must not take from the person: a
/// transport that runs a program, a place outside the working tree, and a URL
/// with a password, which `.gitmodules` would carry into the next commit.
fn validate_add(
    repo: &Path,
    url: &str,
    path: &str,
    branch: Option<&str>,
) -> Result<(), CommandError> {
    validate_clone_url(url)?;
    if url_for_display(url).has_credentials {
        return Err(
            "This URL holds a password or token. It would be saved in .gitmodules, which is \
             committed. Use a URL without it, and a credential helper."
                .into(),
        );
    }
    if let Some(branch) = branch {
        validate_short_ref_name(branch)?;
    }
    sandbox_join_write(repo, path)?;
    Ok(())
}

/// Validates a submodule tracked branch name. Git accepts `"."` to track the
/// superproject's current branch; every other value must be a valid Git ref.
fn validate_tracked_branch(branch: &str) -> Result<(), CommandError> {
    if branch == "." {
        return Ok(());
    }
    validate_ref_name(branch)
}

/// Applies a submodule change, judging the rendered argv under the repo lock.
/// `judge` is asked about every line before the first one runs, and what it
/// answers for the change itself is returned; a caller that wants the strictest
/// answer keeps them as they come.
pub fn apply_with<J, V>(
    repo_path: &str,
    change: &SubmoduleChange,
    mut judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnMut(&GateArgv<'_>) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    if let Some(path) = change.target_path() {
        validate_submodule_path(path)?;
    }
    match change {
        SubmoduleChange::Add { url, path, branch } => {
            validate_add(&repo, url, path, branch.as_deref())?;
        }
        SubmoduleChange::SetBranch {
            branch: Some(branch),
            ..
        } => {
            validate_tracked_branch(branch)?;
        }
        SubmoduleChange::SetUrl { url, .. } => {
            validate_clone_url(url)?;
        }
        _ => {}
    }
    let lock = repo_mutation_lock(&repo);
    let _guard = lock.lock()?;

    // A named path must actually be a submodule. Without this, a typo becomes
    // git's "pathspec did not match" — which reads as a missing file rather
    // than a missing submodule. One to add must not be there yet, and an
    // orphaned entry missing from `.gitmodules` cannot have its branch or URL
    // edited in `.gitmodules`.
    if let Some(path) = change.target_path() {
        let known = list_in(&repo)?;
        let entry = known.submodules.iter().find(|s| s.path == path);
        match (change, entry) {
            (SubmoduleChange::Add { .. }, Some(_)) => {
                return Err(format!("There is already a submodule at '{path}'").into());
            }
            (SubmoduleChange::Add { .. }, None) => {}
            (_, None) => {
                return Err(format!("No submodule at '{path}'").into());
            }
            (SubmoduleChange::SetBranch { .. } | SubmoduleChange::SetUrl { .. }, Some(found))
                if found.orphaned =>
            {
                return Err(format!(
                    "Submodule '{path}' is missing from .gitmodules and cannot be updated"
                )
                .into());
            }
            _ => {}
        }
    }

    if change.is_network() {
        crate::engine::git_cli::require_git_for_clone(true)?;
    }
    let judged = change.redacted();
    let judged_argv = judged.argv();
    let verdict = judge(&judged_argv.line())?;
    let sync_argv = match change {
        SubmoduleChange::SetUrl {
            path, sync: true, ..
        } => {
            let sync = HostCommand::git(["submodule", "sync", "--recursive", "--"]).path(path);
            judge(&sync.line())?;
            Some(sync)
        }
        _ => None,
    };
    let argv = change.argv();
    let mut output = if change.is_network() {
        crate::engine::git_cli::git_text_network(repo.as_path(), &argv.args())
            .map_err(|e| e.wrap(|msg| crate::ledger::redact::text(msg).to_string()))?
    } else {
        git_text(repo.as_path(), &argv.args())
            .map_err(|e| e.wrap(|msg| crate::ledger::redact::text(msg).to_string()))?
    };
    if let Some(sync_argv) = sync_argv {
        let sync_output = git_text(repo.as_path(), &sync_argv.args())
            .map_err(|e| e.wrap(|msg| crate::ledger::redact::text(msg).to_string()))?;
        if !sync_output.is_empty() {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&sync_output);
        }
    }
    Ok((verdict, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_each_state_flag() {
        let cases = [
            (" abc123 vendor/lib (heads/main)", SubmoduleState::UpToDate),
            ("-abc123 vendor/lib", SubmoduleState::Uninitialized),
            (
                "+abc123 vendor/lib (heads/main)",
                SubmoduleState::CommitDiffers,
            ),
            ("Uabc123 vendor/lib", SubmoduleState::Conflicted),
        ];
        for (line, expected) in cases {
            let (state, _, path, _) = parse_status_line(line).expect(line);
            assert_eq!(state, expected, "line: {line}");
            assert_eq!(path, "vendor/lib");
        }
    }

    #[test]
    fn a_path_containing_spaces_survives_intact() {
        // Splitting on whitespace would truncate this to "vendor/my", naming a
        // submodule that does not exist.
        let (_, _, path, described) =
            parse_status_line(" abc123 vendor/my great lib (heads/main)").unwrap();
        assert_eq!(path, "vendor/my great lib");
        assert_eq!(described.as_deref(), Some("heads/main"));
    }

    #[test]
    fn an_uninitialized_entry_has_no_describe_suffix() {
        let (state, oid, path, described) = parse_status_line("-abc123 vendor/lib").unwrap();
        assert_eq!(state, SubmoduleState::Uninitialized);
        assert_eq!(oid.as_deref(), Some("abc123"));
        assert_eq!(path, "vendor/lib");
        assert_eq!(described, None);
    }

    #[test]
    fn malformed_lines_are_dropped_rather_than_invented() {
        for line in ["", "?abc123 vendor/lib", " ", "xnot-a-flag", " abc123"] {
            assert!(
                parse_status_line(line).is_none(),
                "line {line:?} must not produce an entry"
            );
        }
    }

    #[test]
    fn a_non_hex_oid_is_reported_as_absent_rather_than_as_data() {
        let (_, oid, path, _) = parse_status_line(" not-an-oid vendor/lib (heads/main)").unwrap();
        assert_eq!(oid, None);
        assert_eq!(path, "vendor/lib");
    }

    #[test]
    fn gitmodules_names_containing_dots_and_slashes_parse_whole() {
        let raw = "submodule.vendor/my.lib.path\nvendor/my.lib\0submodule.vendor/my.lib.url\nhttps://example.test/l.git\0";
        let parsed = parse_gitmodules(raw);
        let entry = parsed.get("vendor/my.lib").expect("name kept whole");
        assert_eq!(entry.path.as_deref(), Some("vendor/my.lib"));
        assert_eq!(entry.url.as_deref(), Some("https://example.test/l.git"));
        assert_eq!(entry.branch, None);
    }

    #[test]
    fn joins_status_with_configured_url_by_path() {
        let status = " abc123 vendor/lib (heads/main)\n";
        let gitmodules =
            "submodule.the-lib.path\nvendor/lib\0submodule.the-lib.url\nhttps://example.test/l.git\0";
        let out = assemble(status, gitmodules).submodules;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "the-lib", "the section name, not the path");
        assert_eq!(out[0].url.as_deref(), Some("https://example.test/l.git"));
        assert!(!out[0].orphaned);
        assert_eq!(out[0].state, SubmoduleState::UpToDate);
    }

    #[test]
    fn an_entry_missing_from_gitmodules_is_reported_as_orphaned() {
        // It cannot be initialized — there is no URL — and hiding it would
        // leave the user with an empty directory and no explanation.
        let out = assemble("-abc123 vendor/ghost\n", "").submodules;
        assert_eq!(out.len(), 1);
        assert!(out[0].orphaned);
        assert_eq!(out[0].url, None);
        assert_eq!(out[0].name, "vendor/ghost", "falls back to the path");
    }

    #[test]
    fn a_repository_with_no_submodules_lists_empty() {
        assert!(assemble("", "").submodules.is_empty());
        assert!(!assemble("", "").truncated);
    }

    #[test]
    fn the_listing_is_bounded_and_says_so() {
        let status: String = (0..MAX_SUBMODULES + 25)
            .map(|i| format!(" abc123 vendor/lib{i} (heads/main)\n"))
            .collect();
        let list = assemble(&status, "");
        assert_eq!(list.submodules.len(), MAX_SUBMODULES);
        assert!(
            list.truncated,
            "a cap that hid submodules must say so, not look like the whole tree"
        );
    }

    #[test]
    fn only_up_to_date_needs_no_attention() {
        assert!(!SubmoduleState::UpToDate.needs_attention());
        for state in [
            SubmoduleState::Uninitialized,
            SubmoduleState::CommitDiffers,
            SubmoduleState::Conflicted,
        ] {
            assert!(state.needs_attention(), "{state:?}");
        }
    }

    #[test]
    fn a_targeted_change_ends_option_parsing_before_the_path() {
        // Without `--`, a submodule path is indistinguishable from a flag.
        let change = SubmoduleChange::Update {
            path: Some("vendor/lib".into()),
            recursive: true,
            remote: false,
        };
        assert_eq!(
            change.argv(),
            vec![
                "git",
                "submodule",
                "update",
                "--init",
                "--recursive",
                "--",
                "vendor/lib"
            ]
        );

        let all = SubmoduleChange::Update {
            path: None,
            recursive: false,
            remote: false,
        };
        assert_eq!(all.argv(), vec!["git", "submodule", "update", "--init"]);

        let remote = SubmoduleChange::Update {
            path: Some("vendor/lib".into()),
            recursive: false,
            remote: true,
        };
        assert_eq!(
            remote.argv(),
            vec!["git", "submodule", "update", "--remote", "--", "vendor/lib"]
        );
    }

    const LIB_URL: &str = "https://example.test/lib.git";

    fn add(url: &str, path: &str, branch: Option<&str>) -> SubmoduleChange {
        SubmoduleChange::Add {
            url: url.into(),
            path: path.into(),
            branch: branch.map(str::to_string),
        }
    }

    #[test]
    fn an_add_ends_option_parsing_before_the_url() {
        let plain = add(LIB_URL, "vendor/lib", None).argv();
        assert_eq!(
            plain,
            vec!["git", "submodule", "add", "--", LIB_URL, "vendor/lib"]
        );
        let followed = add(LIB_URL, "vendor/lib", Some("main")).argv();
        assert_eq!(
            followed,
            vec![
                "git",
                "submodule",
                "add",
                "-b",
                "main",
                "--",
                LIB_URL,
                "vendor/lib"
            ]
        );
        assert!(plain.vouched() && followed.vouched());
    }

    #[test]
    fn a_change_without_the_new_fields_means_what_it_did() {
        let read = |text: &str| serde_json::from_str::<SubmoduleChange>(text).unwrap();
        assert_eq!(
            read(r#"{"kind":"update","path":null,"recursive":true}"#),
            SubmoduleChange::Update {
                path: None,
                recursive: true,
                remote: false,
            }
        );
        assert_eq!(
            read(r#"{"kind":"add","url":"https://example.test/lib.git","path":"vendor/lib"}"#),
            add(LIB_URL, "vendor/lib", None)
        );
    }

    fn refusal(repo: &Path, change: &SubmoduleChange) -> CommandError {
        apply_with(repo.to_str().unwrap(), change, |_| -> Result<(), _> {
            panic!("a refused change reached the gate")
        })
        .unwrap_err()
    }

    #[test]
    fn an_add_refuses_a_hostile_url_path_or_branch() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main"]);
        let judge = |url: &str, path: &str, branch| validate_add(repo, url, path, branch).is_ok();
        assert!(judge(LIB_URL, "vendor/my lib", Some("feat/x")));
        assert!(judge("git@example.test:o/lib.git", "lib", None));
        let with_password = concat!("https://someone:", "x", "@example.test/lib.git");
        let urls = ["ext::sh -c id", "--upload-pack=sh", "", with_password];
        for (at, url) in urls.into_iter().enumerate() {
            assert!(!judge(url, "vendor/lib", None), "URL {at}");
        }
        for path in ["../escape", "/abs", ".git/hooks/x", "a/.GIT", ".", ""] {
            assert!(!judge(LIB_URL, path, None), "{path:?}");
        }
        for branch in ["--exec=sh", "a..b", ""] {
            assert!(!judge(LIB_URL, "vendor/lib", Some(branch)), "{branch:?}");
        }
        let error = refusal(repo, &add("ext::sh -c id", "vendor/lib", None));
        assert!(error.message().contains("transport"), "{error:?}");
        let error = refusal(repo, &add(LIB_URL, "--force", None));
        assert!(error.message().contains("start with '-'"), "{error:?}");
    }

    #[cfg(unix)]
    #[test]
    fn an_add_does_not_follow_a_link_out_of_the_repository() {
        let (dir, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(validate_add(dir.path(), LIB_URL, "link/lib", None).is_err());
    }

    /// Git takes a repository that already stands at the path instead of
    /// cloning, so the line an add runs is tried for real without a network.
    #[test]
    fn an_added_submodule_is_listed_with_its_url_and_not_added_twice() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let lib = repo.join("vendor/lib");
        std::fs::create_dir_all(&lib).unwrap();
        for at in [repo, lib.as_path()] {
            crate::test_support::git_in(at, &["init", "-q", "-b", "main"]);
            crate::test_support::git_in(at, &["commit", "-q", "--allow-empty", "-m", "first"]);
        }
        let change = add(LIB_URL, "vendor/lib", Some("main"));
        crate::test_support::git_in(repo, &change.argv().args());

        let listed = list(repo.to_str().unwrap()).unwrap().submodules;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "vendor/lib");
        assert_eq!(listed[0].url.as_deref(), Some(LIB_URL));
        assert!(!listed[0].orphaned);
        let again = refusal(repo, &change);
        assert!(again.message().contains("already a submodule"), "{again:?}");
    }

    #[test]
    fn deinit_always_terminates_options_and_carries_force_before_the_path() {
        let change = SubmoduleChange::Deinit {
            path: "vendor/lib".into(),
            force: true,
        };
        assert_eq!(
            change.argv(),
            vec!["git", "submodule", "deinit", "--force", "--", "vendor/lib"]
        );
    }

    #[test]
    fn hostile_submodule_paths_never_reach_argv() {
        for path in [
            "--exec=sh",
            "../escape",
            "vendor/../../etc",
            "/absolute/path",
            // Rooted or traversing in spellings `Path::is_absolute` and a
            // `/`-only split each miss on one platform or the other.
            "\\absolute\\path",
            "C:\\absolute\\path",
            "C:relative",
            "vendor\\..\\..\\etc",
            "",
            "with\0nul",
        ] {
            assert!(
                validate_submodule_path(path).is_err(),
                "path {path:?} must be refused before argv"
            );
        }
        assert!(validate_submodule_path("vendor/my great lib").is_ok());
    }

    #[test]
    fn only_add_and_update_are_treated_as_network_work() {
        assert!(add(LIB_URL, "vendor/lib", None).is_network());
        for remote in [false, true] {
            assert!(SubmoduleChange::Update {
                path: None,
                recursive: false,
                remote,
            }
            .is_network());
        }
        assert!(!SubmoduleChange::Sync {
            path: None,
            recursive: false
        }
        .is_network());
        assert!(!SubmoduleChange::Deinit {
            path: "x".into(),
            force: false
        }
        .is_network());
        assert!(!SubmoduleChange::SetBranch {
            path: "x".into(),
            branch: Some("main".into()),
        }
        .is_network());
        assert!(!SubmoduleChange::SetUrl {
            path: "x".into(),
            url: LIB_URL.into(),
            sync: true,
        }
        .is_network());
    }

    #[test]
    fn set_branch_and_set_url_argv_are_vouched_and_terminate_options() {
        let named = SubmoduleChange::SetBranch {
            path: "vendor/lib".into(),
            branch: Some("release/v2".into()),
        }
        .argv();
        assert_eq!(
            named,
            vec![
                "git",
                "submodule",
                "set-branch",
                "--branch",
                "release/v2",
                "--",
                "vendor/lib"
            ]
        );
        assert!(named.vouched());

        let superproject = SubmoduleChange::SetBranch {
            path: "vendor/lib".into(),
            branch: Some(".".into()),
        }
        .argv();
        assert_eq!(
            superproject,
            vec![
                "git",
                "submodule",
                "set-branch",
                "--branch",
                ".",
                "--",
                "vendor/lib"
            ]
        );
        assert!(superproject.vouched());

        let default_branch = SubmoduleChange::SetBranch {
            path: "vendor/lib".into(),
            branch: None,
        }
        .argv();
        assert_eq!(
            default_branch,
            vec![
                "git",
                "submodule",
                "set-branch",
                "--default",
                "--",
                "vendor/lib"
            ]
        );
        assert!(default_branch.vouched());

        let set_url = SubmoduleChange::SetUrl {
            path: "vendor/lib".into(),
            url: LIB_URL.into(),
            sync: false,
        }
        .argv();
        assert_eq!(
            set_url,
            vec!["git", "submodule", "set-url", "--", "vendor/lib", LIB_URL]
        );
        assert!(set_url.vouched());
    }

    #[test]
    fn parse_gitmodules_reads_branch_and_assemble_redacts_url_credentials() {
        let with_cred = concat!("https://alice:", "s3cr3t", "@example.test/lib.git");
        let gitmodules = format!(
            "submodule.lib.path\nvendor/lib\0submodule.lib.url\n{with_cred}\0submodule.lib.branch\nmain\0"
        );
        let status = " abc123 vendor/lib (heads/main)\n";
        let out = assemble(status, &gitmodules).submodules;
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].branch.as_deref(), Some("main"));
        let display_url = out[0].url.as_deref().unwrap();
        assert!(
            !display_url.contains("s3cr3t"),
            "SubmoduleInfo.url must redact embedded credentials: {display_url}"
        );
        assert!(display_url.contains("example.test/lib.git"));
    }

    #[test]
    fn set_branch_and_set_url_refuse_invalid_inputs_before_spawning_git() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main"]);

        for bad_branch in ["", "--exec=sh", "a..b", "bad branch", "foo.lock"] {
            let err = refusal(
                repo,
                &SubmoduleChange::SetBranch {
                    path: "vendor/lib".into(),
                    branch: Some(bad_branch.into()),
                },
            );
            assert!(
                err.message().contains("ref"),
                "branch {bad_branch:?} should fail ref validation, got: {err:?}"
            );
        }

        for bad_url in ["", "--upload-pack=sh", "ext::sh -c id", "ftp2::bad"] {
            let err = refusal(
                repo,
                &SubmoduleChange::SetUrl {
                    path: "vendor/lib".into(),
                    url: bad_url.into(),
                    sync: false,
                },
            );
            assert!(
                !err.message().is_empty(),
                "url {bad_url:?} should be refused before gate"
            );
        }

        let bad_path = refusal(
            repo,
            &SubmoduleChange::SetUrl {
                path: "../escape".into(),
                url: LIB_URL.into(),
                sync: false,
            },
        );
        assert!(bad_path.message().contains("escapes"), "{bad_path:?}");
    }

    #[test]
    fn set_branch_and_set_url_update_gitmodules_redact_gate_and_reject_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let lib = repo.join("vendor/lib");
        std::fs::create_dir_all(&lib).unwrap();
        for at in [repo, lib.as_path()] {
            crate::test_support::git_in(at, &["init", "-q", "-b", "main"]);
            crate::test_support::git_in(at, &["commit", "-q", "--allow-empty", "-m", "first"]);
        }
        let add_change = add(LIB_URL, "vendor/lib", Some("main"));
        crate::test_support::git_in(repo, &add_change.argv().args());
        let repo_str = repo.to_str().unwrap();

        // 1. list() returns the configured branch.
        let initial = list(repo_str).unwrap().submodules;
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].branch.as_deref(), Some("main"));

        // 2. SetBranch to a named branch updates .gitmodules.
        apply_with(
            repo_str,
            &SubmoduleChange::SetBranch {
                path: "vendor/lib".into(),
                branch: Some("release/v1".into()),
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            list(repo_str).unwrap().submodules[0].branch.as_deref(),
            Some("release/v1")
        );

        // 3. SetBranch to "." tracks the superproject branch.
        apply_with(
            repo_str,
            &SubmoduleChange::SetBranch {
                path: "vendor/lib".into(),
                branch: Some(".".into()),
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            list(repo_str).unwrap().submodules[0].branch.as_deref(),
            Some(".")
        );

        // 4. SetBranch to None resets to default (removes branch key).
        apply_with(
            repo_str,
            &SubmoduleChange::SetBranch {
                path: "vendor/lib".into(),
                branch: None,
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(list(repo_str).unwrap().submodules[0].branch, None);

        // 5. SetUrl without sync updates .gitmodules.
        let new_url = "https://example.test/moved-lib.git";
        apply_with(
            repo_str,
            &SubmoduleChange::SetUrl {
                path: "vendor/lib".into(),
                url: new_url.into(),
                sync: false,
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            list(repo_str).unwrap().submodules[0].url.as_deref(),
            Some(new_url)
        );

        // 6. SetUrl with sync=true updates .gitmodules and syncs .git/config,
        //    and redacts embedded credentials before the gate judge.
        let cred_url = concat!(
            "https://alice:",
            "tok_secret_123",
            "@example.test/synced.git"
        );
        let mut judged = Vec::new();
        apply_with(
            repo_str,
            &SubmoduleChange::SetUrl {
                path: "vendor/lib".into(),
                url: cred_url.into(),
                sync: true,
            },
            |argv| {
                judged.push(argv.join(" "));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            judged,
            [
                "git submodule set-url -- vendor/lib https://alice@example.test/synced.git",
                "git submodule sync --recursive -- vendor/lib",
            ],
            "the gate is asked about both lines, without embedded credentials"
        );
        let listed_after_sync = list(repo_str).unwrap().submodules;
        let shown_url = listed_after_sync[0].url.as_deref().unwrap();
        assert!(!shown_url.contains("tok_secret_123"));
        assert!(shown_url.contains("example.test/synced.git"));
        let synced_config =
            git_text(repo, &["config", "--get", "submodule.vendor/lib.url"]).unwrap();
        assert!(synced_config.trim().contains("example.test/synced.git"));

        // 7. Orphaned submodule (missing from .gitmodules) is rejected cleanly.
        std::fs::remove_file(repo.join(".gitmodules")).unwrap();
        let orphan_branch_err = refusal(
            repo,
            &SubmoduleChange::SetBranch {
                path: "vendor/lib".into(),
                branch: Some("main".into()),
            },
        );
        assert!(
            orphan_branch_err.message().contains(".gitmodules"),
            "{orphan_branch_err:?}"
        );
        let orphan_url_err = refusal(
            repo,
            &SubmoduleChange::SetUrl {
                path: "vendor/lib".into(),
                url: new_url.into(),
                sync: false,
            },
        );
        assert!(
            orphan_url_err.message().contains(".gitmodules"),
            "{orphan_url_err:?}"
        );
    }

    /// A repository with no submodules lists none; a `.gitmodules` git cannot
    /// read, or a refused status read, is not "no submodules".
    #[test]
    fn a_broken_gitmodules_or_failed_status_is_an_error_not_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        let path = dir.path().to_str().unwrap();
        let none = list(path).expect("no submodules is an empty list");
        assert!(none.submodules.is_empty());

        let refused =
            crate::engine::process::with_forced_spawn_failure_of("submodule", || list(path));
        assert!(refused.is_err(), "a refused status read listed {refused:?}");

        std::fs::write(
            dir.path().join(".gitmodules"),
            "[submodule \"x\"\n\tpath = x\n",
        )
        .unwrap();
        let broken = list(path);
        assert!(broken.is_err(), "a malformed .gitmodules listed {broken:?}");
    }
}
