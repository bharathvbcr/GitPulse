//! Turn Kingfisher's envelope into the report the panel renders.
//!
//! Everything here is pure over its inputs — the Git listings arrive as a
//! [`GitView`] — so ordering, capping, grouping and classification are tested
//! without spawning anything. [`git_view`] is the one function that reads Git.

use super::parse::{
    Envelope, RawFinding, ScanCompleteness, SecondOpinion, SecretFinding, SecretLocation,
    SecretsReport, ENGINE_KINGFISHER,
};
use crate::ipc_error::CommandError;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};

/// Rows carried across IPC. Kingfisher's output is already bounded by the
/// stdout cap, but tens of thousands of rows would cost the webview far more
/// than the scan did; past this the panel says how many it is not showing.
pub const MAX_FINDINGS: usize = 2_000;

/// What Git says about the working tree, read once per scan.
#[derive(Debug, Default, Clone)]
pub(crate) struct GitView {
    /// `git ls-files --cached`, repo-relative.
    pub tracked: HashSet<String>,
    /// `git ls-files --others --ignored --exclude-standard --directory`:
    /// ignored files, and wholly ignored directories with a trailing `/`.
    pub ignored: HashSet<String>,
}

impl GitView {
    fn is_ignored(&self, rel: &str) -> bool {
        if self.ignored.contains(rel) {
            return true;
        }
        // `--directory` collapses a wholly ignored directory to one `dir/`
        // entry, so a file deep inside `target/` is ignored by an ancestor.
        rel.match_indices('/')
            .any(|(at, _)| self.ignored.contains(&rel[..=at]))
    }
}

/// Read the two listings [`GitView`] needs. Both go through the trusted Git
/// seam; either failing makes the whole view unavailable rather than half
/// right, because a missing ignore list would turn every ignored file into a
/// confident "untracked".
pub(crate) fn git_view(repo: &Path) -> Result<GitView, CommandError> {
    use crate::engine::git_cli::git;
    let tracked = git(repo, &["ls-files", "-z", "--cached"])?;
    let ignored = git(
        repo,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )?;
    Ok(GitView {
        tracked: nul_set(&tracked),
        ignored: nul_set(&ignored),
    })
}

fn nul_set(bytes: &[u8]) -> HashSet<String> {
    bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// Kingfisher prints `<scan root>/<relative path>` using the root we passed.
/// Compared component-wise, so `/repo` never claims `/repo-other/x`.
fn relativize(root: &Path, printed: &str) -> Option<String> {
    let rel = Path::new(printed).strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            // `..` or a second root inside a "relative" remainder is not a
            // path under the scan root, whatever its prefix says.
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Location for a repo-relative path. Structural answers (`.git`, nested
/// repositories) come from the filesystem and need no listing; the rest
/// need `view`, and are `Unknown` without it.
fn locate(
    root: &Path,
    rel: &str,
    view: Option<&GitView>,
    nested: &mut HashMap<String, bool>,
) -> SecretLocation {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.contains(&".git") {
        return SecretLocation::GitMetadata;
    }
    // Any strict ancestor holding its own `.git` (directory for a nested
    // clone, file for a submodule or linked worktree) owns this path.
    let mut prefix = String::new();
    for part in &parts[..parts.len().saturating_sub(1)] {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        let is_repo = *nested
            .entry(prefix.clone())
            .or_insert_with(|| std::fs::symlink_metadata(root.join(&prefix).join(".git")).is_ok());
        if is_repo {
            return SecretLocation::NestedRepo;
        }
    }
    let Some(view) = view else {
        return SecretLocation::Unknown;
    };
    if view.tracked.contains(rel) {
        SecretLocation::Tracked
    } else if view.is_ignored(rel) {
        SecretLocation::Ignored
    } else {
        SecretLocation::Untracked
    }
}

/// Most actionable first: a credential in `.git/config` is read by every Git
/// command and pushed nowhere, a tracked one is (or will be) in history, an
/// unknown one might be either; ignored build output comes last.
pub(super) fn rank(location: SecretLocation) -> u8 {
    match location {
        SecretLocation::GitMetadata => 0,
        SecretLocation::Tracked => 1,
        SecretLocation::History => 2,
        SecretLocation::Unknown => 3,
        SecretLocation::Untracked => 4,
        SecretLocation::NestedRepo => 5,
        SecretLocation::Ignored => 6,
        SecretLocation::Outside => 7,
    }
}

fn confidence_rank(confidence: &str) -> u8 {
    match confidence {
        "high" => 0,
        "medium" => 1,
        "low" => 2,
        _ => 3,
    }
}

/// Directory names whose wholly ignored copies are build output, installed
/// dependencies or scratch space: not what a person wrote, and on a large
/// checkout most of its bytes. Kingfisher honours no `.gitignore`, so on the
/// GitPulse checkout a 50 GB `target/` and `tmp/` made scans miss their 300 s
/// deadline. Kingfisher skips `node_modules` on its own; it is named here so
/// the report says so.
pub(crate) const BULK_IGNORED_DIRS: [&str; 3] = crate::leak_scan::worktree::BULK_IGNORED_DIRS;

/// At most this many trees are left out. Past it the rest are scanned, which
/// costs time but never coverage.
pub(crate) const MAX_EXCLUSIONS: usize = 256;

/// What a glob reads as a pattern. `--exclude` takes a glob, so a tree whose
/// absolute path holds one of these could leave out something else; it is
/// scanned instead.
///
/// A backslash is one on Unix, where it escapes the next character. On Windows
/// it is the path separator every absolute path is full of; read as an escape
/// it could only make a pattern match less than the path (the escaped character
/// stands for itself), never more, so a tree is not given up for holding one.
fn is_glob_metacharacter(c: char) -> bool {
    matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '!') || (c == '\\' && !cfg!(windows))
}

/// The trees a scan of `root` leaves out, repo-relative and ending in `/`:
/// wholly ignored directories named in [`BULK_IGNORED_DIRS`] (a directory of
/// that name holding anything Git tracks is not wholly ignored, so it is
/// scanned), and the linked `worktrees` of this repository that sit inside
/// `root` — other checkouts of the same code, each scanned when it is the
/// repository open. A tree inside another excluded tree is not listed again.
///
/// `root` and `worktrees` are canonical. Without `view` no directory can be
/// shown to be ignored, so only worktrees are left out.
pub(crate) fn scan_exclusions(
    root: &Path,
    view: Option<&GitView>,
    worktrees: &[std::path::PathBuf],
) -> Vec<String> {
    let mut trees: Vec<String> = Vec::new();
    if let Some(view) = view {
        trees.extend(view.ignored.iter().filter_map(|entry| {
            let dir = entry.strip_suffix('/')?;
            let name = dir.rsplit('/').next()?;
            BULK_IGNORED_DIRS.contains(&name).then(|| entry.clone())
        }));
    }
    trees.extend(worktrees.iter().filter_map(|tree| {
        let rel = relativize(root, &tree.to_string_lossy())?;
        Some(format!("{rel}/"))
    }));
    trees.retain(|rel| {
        !root
            .join(rel.trim_end_matches('/'))
            .to_string_lossy()
            .contains(is_glob_metacharacter)
    });
    trees.sort();
    trees.dedup();
    // Sorted, so an ancestor comes before everything under it; both end in
    // `/`, so a prefix is a whole path segment.
    let mut kept: Vec<String> = Vec::new();
    for rel in trees {
        if !kept
            .iter()
            .any(|ancestor| rel.starts_with(ancestor.as_str()))
        {
            kept.push(rel);
        }
    }
    kept.truncate(MAX_EXCLUSIONS);
    kept
}

/// Facts about the run that the envelope does not carry.
pub(crate) struct RunFacts {
    pub scanned_at_ms: u64,
    pub duration_ms: u64,
    pub nested_repos_scanned: bool,
    pub max_file_size_mb: u32,
    /// What [`scan_exclusions`] left out of this run.
    pub excluded_paths: Vec<String>,
    /// True when this Kingfisher invocation ran with `--git-history full`.
    pub history_scanned: bool,
}

/// Assemble the IPC report. `view` is `Err` when the Git listings could not
/// be read; the scan's findings still stand, located as far as the
/// filesystem alone allows.
pub(crate) fn assemble(
    envelope: Envelope,
    root: &Path,
    view: Result<GitView, String>,
    facts: RunFacts,
) -> SecretsReport {
    let view = view.ok();
    let mut nested = HashMap::new();
    // Keyed by rule as well: the hash is 32 bits, and scoping it to one rule
    // keeps a collision between unrelated credentials from pairing them.
    let mut groups: HashMap<(String, String), u32> = HashMap::new();
    let total = envelope.findings.len();

    let mut rows: Vec<SecretFinding> = envelope
        .findings
        .into_iter()
        .map(|raw: RawFinding| {
            let (path, location) = if raw.commit_oid.is_some() {
                let rel = relativize(root, &raw.path)
                    .unwrap_or_else(|| raw.path.trim_start_matches("./").to_string());
                (rel, SecretLocation::History)
            } else {
                match relativize(root, &raw.path) {
                    Some(rel) => {
                        let location = locate(root, &rel, view.as_ref(), &mut nested);
                        (rel, location)
                    }
                    None => (raw.path, SecretLocation::Outside),
                }
            };
            // Ordinals follow first appearance in Kingfisher's own order, so
            // the same output always groups the same way.
            let secret_group = match raw.value_key {
                Some(key) => {
                    let next = groups.len() as u32 + 1;
                    *groups.entry((raw.rule_id.clone(), key)).or_insert(next)
                }
                None => 0,
            };
            SecretFinding {
                rule_id: raw.rule_id,
                rule_name: raw.rule_name,
                path,
                line: raw.line,
                confidence: raw.confidence,
                location,
                secret_group,
                commit_oid: raw.commit_oid,
            }
        })
        .collect();

    // Sort before capping so the cap drops the least actionable rows.
    rows.sort_by(|a, b| {
        rank(a.location)
            .cmp(&rank(b.location))
            .then_with(|| confidence_rank(&a.confidence).cmp(&confidence_rank(&b.confidence)))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.commit_oid.cmp(&b.commit_oid))
    });
    rows.truncate(MAX_FINDINGS);

    let (ok, error) = if envelope.failed {
        (
            false,
            Some("Kingfisher reported that the scan failed. Findings below are a floor.".into()),
        )
    } else {
        (true, None)
    };

    SecretsReport {
        ok,
        engine: ENGINE_KINGFISHER.to_string(),
        error,
        diagnostic: None,
        kingfisher_present: true,
        kingfisher_version: envelope.version,
        kingfisher_version_rejected: envelope.version_rejected,
        nested_repos_scanned: facts.nested_repos_scanned,
        excluded_paths: facts.excluded_paths,
        completeness: if envelope.failed {
            ScanCompleteness::Partial
        } else {
            envelope.completeness
        },
        findings: rows,
        findings_total: u32::try_from(total).unwrap_or(u32::MAX),
        findings_unreadable: envelope.unreadable,
        findings_truncated: envelope.omitted,
        git_status_known: view.is_some(),
        max_file_size_mb: facts.max_file_size_mb,
        scanned_at_ms: facts.scanned_at_ms,
        duration_ms: facts.duration_ms,
        skipped_total: 0,
        skipped: Vec::new(),
        second_opinion: SecondOpinion::NotRun,
        history_requested: facts.history_scanned,
        history_scanned: facts.history_scanned && ok,
        env_files_scanned: false,
    }
}
