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

use crate::engine::git_cli::{git_text, resolve_git_dir, validate_repo};
use crate::engine::git_writer::{repo_mutation_lock, validate_clone_url, validate_ref_name};
use crate::ipc_error::CommandError;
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
    /// Configured URL, absent when the entry is not in `.gitmodules`.
    pub url: Option<String>,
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

/// Parses `git config -f .gitmodules --list -z` into path/url keyed by name.
fn parse_gitmodules(raw: &str) -> BTreeMap<String, (Option<String>, Option<String>)> {
    let mut by_name: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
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
            "path" => entry.0 = Some(value.to_string()),
            "url" => entry.1 = Some(value.to_string()),
            _ => {}
        }
    }
    by_name
}

/// Joins the two sources into the reported list.
fn assemble(status_raw: &str, gitmodules_raw: &str) -> SubmoduleList {
    let configured = parse_gitmodules(gitmodules_raw);
    // Index by path: it is the only field both sources share.
    let by_path: BTreeMap<&str, (&String, Option<&String>)> = configured
        .iter()
        .filter_map(|(name, (path, url))| path.as_deref().map(|p| (p, (name, url.as_ref()))))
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
            url: matched.and_then(|(_, u)| u.cloned()),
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
    /// Add a new submodule from `url` at relative `path`, optionally tracking `branch`.
    Add {
        url: String,
        path: String,
        #[serde(default)]
        branch: Option<String>,
    },
    /// Clone and check out submodules that are not yet initialized, or pull
    /// remote updates when `remote` is true.
    /// `path: None` covers every submodule.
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
    /// Completely remove a submodule: non-forced `deinit` (when initialized),
    /// `git rm -- <path>`, and `<git_dir>/modules/<name>` cleanup.
    Remove { path: String },
}

impl SubmoduleChange {
    pub fn argv(&self) -> Vec<&str> {
        match self {
            SubmoduleChange::Add { url, path, branch } => {
                let mut argv = vec!["git", "submodule", "add"];
                if let Some(branch) = branch {
                    argv.push("-b");
                    argv.push(branch);
                }
                argv.push("--");
                argv.push(url);
                argv.push(path);
                argv
            }
            SubmoduleChange::Update {
                path,
                recursive,
                remote,
            } => {
                let mut argv = if *remote {
                    vec!["git", "submodule", "update", "--remote"]
                } else {
                    vec!["git", "submodule", "update", "--init"]
                };
                if *recursive {
                    argv.push("--recursive");
                }
                if let Some(path) = path {
                    // `--` ends option parsing so a path can never be read as
                    // a flag, matching the reader side's pathspec discipline.
                    argv.push("--");
                    argv.push(path);
                }
                argv
            }
            SubmoduleChange::Sync { path, recursive } => {
                let mut argv = vec!["git", "submodule", "sync"];
                if *recursive {
                    argv.push("--recursive");
                }
                if let Some(path) = path {
                    argv.push("--");
                    argv.push(path);
                }
                argv
            }
            SubmoduleChange::Deinit { path, force } => {
                let mut argv = vec!["git", "submodule", "deinit"];
                if *force {
                    argv.push("--force");
                }
                argv.push("--");
                argv.push(path);
                argv
            }
            SubmoduleChange::Remove { path } => vec!["git", "rm", "--", path],
        }
    }

    /// True when the change clones or fetches from the network.
    fn is_network(&self) -> bool {
        matches!(
            self,
            SubmoduleChange::Add { .. } | SubmoduleChange::Update { .. }
        )
    }

    fn target_path(&self) -> Option<&str> {
        match self {
            SubmoduleChange::Update { path, .. } | SubmoduleChange::Sync { path, .. } => {
                path.as_deref()
            }
            SubmoduleChange::Add { path, .. }
            | SubmoduleChange::Deinit { path, .. }
            | SubmoduleChange::Remove { path } => Some(path.as_str()),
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

/// Removes `<git_dir>/modules/<name>` after verifying canonical containment
/// under `<git_dir>/modules` so a hostile or symlinked module name can never
/// delete outside the repository's module cache.
fn remove_cached_module_dir(repo: &Path, module_name: &str) -> Result<(), CommandError> {
    validate_submodule_path(module_name)?;
    let git_dir = resolve_git_dir(repo)?;
    let modules_root = git_dir.join("modules");
    if !modules_root.exists() {
        return Ok(());
    }
    let target = modules_root.join(module_name);
    if !target.exists() {
        return Ok(());
    }
    let canon_root = std::fs::canonicalize(&modules_root)
        .map_err(|e| format!("Could not resolve .git/modules: {e}"))?;
    let canon_target = std::fs::canonicalize(&target)
        .map_err(|e| format!("Could not resolve module cache for '{module_name}': {e}"))?;
    if canon_target == canon_root || !canon_target.starts_with(&canon_root) {
        return Err(format!(
            "Refusing to remove module directory outside .git/modules: '{module_name}'"
        )
        .into());
    }
    std::fs::remove_dir_all(&canon_target)
        .map_err(|e| format!("Could not remove cached module '{module_name}': {e}"))?;
    Ok(())
}

/// Applies a submodule change, judging the rendered argv under the repo lock.
pub fn apply_with<J, V>(
    repo_path: &str,
    change: &SubmoduleChange,
    judge: J,
) -> Result<(V, String), CommandError>
where
    J: FnOnce(&[&str]) -> Result<V, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    if let Some(path) = change.target_path() {
        validate_submodule_path(path)?;
    }
    if let SubmoduleChange::Add { url, branch, .. } = change {
        validate_clone_url(url)?;
        if let Some(branch) = branch {
            validate_ref_name(branch)?;
        }
    }

    let lock = repo_mutation_lock(&repo);
    let _guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    match change {
        SubmoduleChange::Add { path, .. } => {
            let known = list_in(&repo)?;
            if known.submodules.iter().any(|s| s.path == *path) {
                return Err(format!("Submodule already exists at '{path}'").into());
            }
            crate::engine::git_cli::require_git_for_clone(true)?;
            let argv = change.argv();
            let verdict = judge(&argv)?;
            let output = crate::engine::git_cli::git_text_network(repo.as_path(), &argv[1..])?;
            Ok((verdict, output))
        }
        SubmoduleChange::Remove { path } => {
            let known = list_in(&repo)?;
            let entry = known
                .submodules
                .iter()
                .find(|s| s.path == *path)
                .ok_or_else(|| CommandError::from(format!("No submodule at '{path}'")))?
                .clone();

            let argv = change.argv();
            let verdict = judge(&argv)?;

            // Non-forced deinit fails on dirty working trees so uncommitted
            // work inside the submodule is never silently discarded. Uninitialized
            // entries (including orphans absent from `.gitmodules`) have no
            // checkout to deinit and proceed directly to `git rm`.
            if entry.state != SubmoduleState::Uninitialized {
                git_text(repo.as_path(), &["submodule", "deinit", "--", path])?;
            }
            let output = git_text(repo.as_path(), &argv[1..])?;
            remove_cached_module_dir(&repo, &entry.name)?;
            Ok((verdict, output))
        }
        SubmoduleChange::Update { .. }
        | SubmoduleChange::Sync { .. }
        | SubmoduleChange::Deinit { .. } => {
            // A named path must actually be a submodule. Without this, a typo becomes
            // git's "pathspec did not match" — which reads as a missing file rather
            // than a missing submodule.
            if let Some(path) = change.target_path() {
                let known = list_in(&repo)?;
                if !known.submodules.iter().any(|s| s.path == path) {
                    return Err(format!("No submodule at '{path}'").into());
                }
            }

            if change.is_network() {
                crate::engine::git_cli::require_git_for_clone(true)?;
            }
            let argv = change.argv();
            let verdict = judge(&argv)?;
            let output = if change.is_network() {
                crate::engine::git_cli::git_text_network(repo.as_path(), &argv[1..])?
            } else {
                git_text(repo.as_path(), &argv[1..])?
            };
            Ok((verdict, output))
        }
    }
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
        assert_eq!(entry.0.as_deref(), Some("vendor/my.lib"));
        assert_eq!(entry.1.as_deref(), Some("https://example.test/l.git"));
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
    }

    #[test]
    fn add_remote_update_and_remove_build_expected_argv() {
        let add = SubmoduleChange::Add {
            url: "https://example.test/lib.git".into(),
            path: "vendor/lib".into(),
            branch: Some("main".into()),
        };
        assert_eq!(
            add.argv(),
            vec![
                "git",
                "submodule",
                "add",
                "-b",
                "main",
                "--",
                "https://example.test/lib.git",
                "vendor/lib"
            ]
        );

        let add_no_branch = SubmoduleChange::Add {
            url: "https://example.test/lib.git".into(),
            path: "vendor/lib".into(),
            branch: None,
        };
        assert_eq!(
            add_no_branch.argv(),
            vec![
                "git",
                "submodule",
                "add",
                "--",
                "https://example.test/lib.git",
                "vendor/lib"
            ]
        );

        let remote_update = SubmoduleChange::Update {
            path: Some("vendor/lib".into()),
            recursive: true,
            remote: true,
        };
        assert_eq!(
            remote_update.argv(),
            vec![
                "git",
                "submodule",
                "update",
                "--remote",
                "--recursive",
                "--",
                "vendor/lib"
            ]
        );

        let remove = SubmoduleChange::Remove {
            path: "vendor/lib".into(),
        };
        assert_eq!(remove.argv(), vec!["git", "rm", "--", "vendor/lib"]);
    }

    #[test]
    fn serde_defaults_remote_false_and_branch_none() {
        let parsed: SubmoduleChange =
            serde_json::from_str(r#"{"kind":"update","path":null,"recursive":true}"#).unwrap();
        assert_eq!(
            parsed,
            SubmoduleChange::Update {
                path: None,
                recursive: true,
                remote: false
            }
        );

        let parsed_add: SubmoduleChange = serde_json::from_str(
            r#"{"kind":"add","url":"https://example.test/l.git","path":"vendor/l"}"#,
        )
        .unwrap();
        assert_eq!(
            parsed_add,
            SubmoduleChange::Add {
                url: "https://example.test/l.git".into(),
                path: "vendor/l".into(),
                branch: None,
            }
        );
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
        assert!(SubmoduleChange::Add {
            url: "https://example.test/lib.git".into(),
            path: "vendor/lib".into(),
            branch: None,
        }
        .is_network());
        assert!(SubmoduleChange::Update {
            path: None,
            recursive: false,
            remote: false,
        }
        .is_network());
        assert!(SubmoduleChange::Update {
            path: None,
            recursive: true,
            remote: true,
        }
        .is_network());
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
        assert!(!SubmoduleChange::Remove { path: "x".into() }.is_network());
    }

    #[test]
    fn add_rejects_hostile_url_path_and_branch_before_git() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        let repo = dir.path().to_str().unwrap();

        let bad_url = apply_with(
            repo,
            &SubmoduleChange::Add {
                url: "ext::sh -c id".into(),
                path: "vendor/lib".into(),
                branch: None,
            },
            |_| Ok(()),
        );
        assert!(bad_url.is_err());

        let bad_path = apply_with(
            repo,
            &SubmoduleChange::Add {
                url: "https://example.test/lib.git".into(),
                path: "../escape".into(),
                branch: None,
            },
            |_| Ok(()),
        );
        assert!(bad_path.is_err());

        let bad_branch = apply_with(
            repo,
            &SubmoduleChange::Add {
                url: "https://example.test/lib.git".into(),
                path: "vendor/lib".into(),
                branch: Some("--exec=sh".into()),
            },
            |_| Ok(()),
        );
        assert!(bad_branch.is_err());
    }

    /// Minimal loopback dumb-HTTP server serving a bare repository so `apply_with`
    /// exercises real `git submodule add` and `git submodule update --remote`
    /// without weakening `protocol.file.allow`.
    struct BareHttpServer {
        url: String,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl BareHttpServer {
        fn start(root: std::path::PathBuf) -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            use std::sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            };

            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);

            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut buf = [0u8; 4096];
                            let Ok(n) = stream.read(&mut buf) else {
                                continue;
                            };
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path_part = req
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let path_only = path_part.split('?').next().unwrap_or(path_part);
                            let rel = path_only.trim_start_matches('/');
                            if rel.contains("..") {
                                let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                continue;
                            }
                            let file_path = root.join(rel);
                            match std::fs::read(&file_path) {
                                Ok(bytes) => {
                                    let header = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        bytes.len()
                                    );
                                    let _ = stream.write_all(header.as_bytes());
                                    let _ = stream.write_all(&bytes);
                                }
                                Err(_) => {
                                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                url: format!("http://127.0.0.1:{}/", addr.port()),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for BareHttpServer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn commit_file(dir: &Path, name: &str, contents: &str, msg: &str) {
        std::fs::write(dir.join(name), contents).unwrap();
        crate::test_support::git_in(dir, &["add", name]);
        crate::test_support::git_in(
            dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-q",
                "-m",
                msg,
            ],
        );
    }

    #[test]
    fn add_update_remote_and_remove_full_lifecycle_against_bare_fixture() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().join("upstream.git");
        let work = root.path().join("upstream-work");
        let main = root.path().join("superproject");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&main).unwrap();

        crate::test_support::git_in(&bare, &["init", "--bare", "-q", "-b", "main"]);
        crate::test_support::git_in(&work, &["init", "-q", "-b", "main"]);
        commit_file(&work, "lib.txt", "v1\n", "v1");
        crate::test_support::git_in(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        crate::test_support::git_in(&work, &["push", "-q", "-u", "origin", "main"]);
        crate::test_support::git_in(&bare, &["update-server-info"]);

        crate::test_support::git_in(&main, &["init", "-q", "-b", "main"]);
        commit_file(&main, "root.txt", "root\n", "init");

        let server = BareHttpServer::start(bare.clone());
        let repo = main.to_str().unwrap();

        // 1. Add submodule
        let t_add = std::time::Instant::now();
        apply_with(
            repo,
            &SubmoduleChange::Add {
                url: server.url.clone(),
                path: "vendor/lib".into(),
                branch: Some("main".into()),
            },
            |_| Ok(()),
        )
        .expect("submodule add succeeds");
        let add_ms = t_add.elapsed().as_secs_f64() * 1000.0;

        let listed = list(repo).unwrap();
        assert_eq!(listed.submodules.len(), 1);
        assert_eq!(listed.submodules[0].path, "vendor/lib");
        assert_eq!(
            std::fs::read_to_string(main.join("vendor/lib/lib.txt")).unwrap(),
            "v1\n"
        );

        // Duplicate add at same path must be rejected before invoking git.
        let dup = apply_with(
            repo,
            &SubmoduleChange::Add {
                url: server.url.clone(),
                path: "vendor/lib".into(),
                branch: None,
            },
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(dup.message().contains("already exists"), "got: {dup:?}");

        // Commit the added submodule so the superproject is clean.
        crate::test_support::git_in(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-q",
                "-m",
                "add submodule",
            ],
        );

        // 2. Push a new commit upstream and pull it with Update { remote: true }
        commit_file(&work, "lib.txt", "v2\n", "v2");
        crate::test_support::git_in(&work, &["push", "-q", "origin", "main"]);
        crate::test_support::git_in(&bare, &["update-server-info"]);

        let t_update = std::time::Instant::now();
        apply_with(
            repo,
            &SubmoduleChange::Update {
                path: Some("vendor/lib".into()),
                recursive: true,
                remote: true,
            },
            |_| Ok(()),
        )
        .expect("remote update succeeds");
        let update_ms = t_update.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            std::fs::read_to_string(main.join("vendor/lib/lib.txt")).unwrap(),
            "v2\n"
        );
        // Commit the updated submodule pointer so the superproject is clean.
        crate::test_support::git_in(&main, &["add", "vendor/lib"]);
        crate::test_support::git_in(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-q",
                "-m",
                "bump submodule to v2",
            ],
        );

        // 3. Dirty submodule must fail Remove during non-forced deinit, preserving uncommitted work
        std::fs::write(main.join("vendor/lib/lib.txt"), "dirty-uncommitted\n").unwrap();
        let dirty_err = apply_with(
            repo,
            &SubmoduleChange::Remove {
                path: "vendor/lib".into(),
            },
            |_| Ok(()),
        );
        assert!(dirty_err.is_err(), "dirty submodule must block Remove");
        assert_eq!(
            std::fs::read_to_string(main.join("vendor/lib/lib.txt")).unwrap(),
            "dirty-uncommitted\n",
            "uncommitted work must not be discarded"
        );

        // Clean the submodule working tree, then Remove completely
        crate::test_support::git_in(&main.join("vendor/lib"), &["checkout", "--", "lib.txt"]);
        let t_remove = std::time::Instant::now();
        apply_with(
            repo,
            &SubmoduleChange::Remove {
                path: "vendor/lib".into(),
            },
            |_| Ok(()),
        )
        .expect("clean remove succeeds");
        let remove_ms = t_remove.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "SUBMODULE_TIMING add_ms={add_ms:.2} update_remote_ms={update_ms:.2} remove_ms={remove_ms:.2}"
        );

        assert!(list(repo).unwrap().submodules.is_empty());
        assert!(!main.join("vendor/lib").exists());
        assert!(!main.join(".git/modules/vendor/lib").exists());
    }

    #[test]
    fn remove_handles_orphaned_uninitialized_submodule_without_deinit() {
        let root = tempfile::tempdir().unwrap();
        let bare = root.path().join("upstream.git");
        let work = root.path().join("upstream-work");
        let main = root.path().join("superproject");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&main).unwrap();

        crate::test_support::git_in(&bare, &["init", "--bare", "-q", "-b", "main"]);
        crate::test_support::git_in(&work, &["init", "-q", "-b", "main"]);
        commit_file(&work, "lib.txt", "v1\n", "v1");
        crate::test_support::git_in(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        crate::test_support::git_in(&work, &["push", "-q", "-u", "origin", "main"]);
        crate::test_support::git_in(&bare, &["update-server-info"]);

        crate::test_support::git_in(&main, &["init", "-q", "-b", "main"]);
        commit_file(&main, "root.txt", "root\n", "init");

        let server = BareHttpServer::start(bare.clone());
        let repo = main.to_str().unwrap();

        apply_with(
            repo,
            &SubmoduleChange::Add {
                url: server.url.clone(),
                path: "vendor/ghost".into(),
                branch: None,
            },
            |_| Ok(()),
        )
        .unwrap();
        crate::test_support::git_in(
            &main,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-q",
                "-m",
                "add ghost",
            ],
        );

        // Deinit and delete .gitmodules to create an uninitialized orphaned entry.
        crate::test_support::git_in(&main, &["submodule", "deinit", "--", "vendor/ghost"]);
        std::fs::remove_file(main.join(".gitmodules")).unwrap();

        let listed = list(repo).unwrap();
        assert_eq!(listed.submodules.len(), 1);
        assert!(listed.submodules[0].orphaned);
        assert_eq!(listed.submodules[0].state, SubmoduleState::Uninitialized);

        apply_with(
            repo,
            &SubmoduleChange::Remove {
                path: "vendor/ghost".into(),
            },
            |_| Ok(()),
        )
        .expect("orphaned uninitialized submodule should be removable");

        assert!(list(repo).unwrap().submodules.is_empty());
        assert!(!main.join(".git/modules/vendor/ghost").exists());
    }

    #[test]
    fn cached_module_cleanup_refuses_escape_outside_git_modules() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q", "-b", "main"]);
        assert!(remove_cached_module_dir(dir.path(), "../objects").is_err());
        assert!(remove_cached_module_dir(dir.path(), "/tmp").is_err());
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
