// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multi-repo workspace registry for open GitPulse tabs.
//!
//! Wraps [`devmap_query::workspace`] so open repository tabs are recorded in
//! that repository's `.devmap/workspace.json` (or `.devcouncil/…` when that is
//! the resolved state directory) under the same advisory lock upstream uses.
//! Cross-repo symbol search and import-link candidates then call
//! [`devmap_query::workspace_search`] / [`devmap_query::link_candidates`].

use crate::codeintel::DEFAULT_CODEINTEL_BUDGET;
use crate::engine::git_cli::validate_repo;
use crate::ipc_error::CommandError;
use devmap_query::workspace::{
    name_for, workspace_path, FederatedSearch, LinkCandidate, RepoUnavailable, Workspace,
    WorkspaceRepo, WORKSPACE_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// One registered repository as seen by the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceRepoEntry {
    pub name: String,
    pub root: String,
    pub db: String,
    /// Absolute path to the store the registry records.
    pub db_path: String,
}

/// Snapshot of the registry file rooted at `registry_root`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub version: u32,
    pub registry_root: String,
    pub registry_path: String,
    pub repos: Vec<WorkspaceRepoEntry>,
    /// Open-tab paths `sync_open_tabs` left out because repository trust
    /// refused them. Empty on [`list`]: a read does not re-decide who was
    /// skipped, and the registry file itself does not store that fact.
    /// Not a grant and not a finding — these paths were not examined.
    pub skipped_untrusted: Vec<String>,
    /// Open-tab paths `sync_open_tabs` left out because they could not be
    /// registered at all — gone from disk, or no longer a repository — each
    /// as `path: reason`. Empty on [`list`], for the same reason as
    /// [`Self::skipped_untrusted`].
    pub skipped_unavailable: Vec<String>,
}

/// Outcome of registering one repository.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceRegisterResult {
    pub name: String,
    pub root: String,
    pub replaced: bool,
    pub registry_path: String,
}

/// Outcome of removing a repository by name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceUnregisterResult {
    pub name: String,
    pub removed: bool,
    pub registry_path: String,
}

/// Federated hit labelled with the repository it came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFederatedHit {
    pub repo: String,
    pub symbol_name: String,
    pub file_path: String,
    pub kind: String,
    pub span_start_line: u32,
    pub span_end_line: u32,
    pub source_span: String,
    pub source_unavailable_reason: Option<String>,
    pub score: f32,
}

/// Cross-repo search answer. Carries unavailable repos rather than dropping them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceSearchResult {
    pub items: Vec<WorkspaceFederatedHit>,
    pub repos_queried: usize,
    pub unavailable: Vec<RepoUnavailable>,
    pub total: u32,
    pub shown: u32,
    pub hidden: u32,
    pub truncated: bool,
    /// True when `semantic` was requested — TF-IDF name ranking, not AI search.
    pub semantic: bool,
}

/// Cross-repo import candidates (declared module links, not name-matched calls).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceLinksResult {
    pub links: Vec<LinkCandidate>,
    /// What could not be read (a store, a `go.mod`, a directory), with why: an
    /// empty `links` is "no links" only when this is empty too.
    pub coverage_gaps: Vec<RepoUnavailable>,
    pub count: usize,
    pub repos_considered: usize,
}

fn resolve_registry_root(registry_root: &str) -> Result<PathBuf, CommandError> {
    validate_repo(registry_root)
}

fn resolve_member_root(repo_path: &str) -> Result<PathBuf, CommandError> {
    validate_repo(repo_path)
}

fn to_entry(repo: &WorkspaceRepo) -> WorkspaceRepoEntry {
    WorkspaceRepoEntry {
        name: repo.name.clone(),
        root: repo.root.to_string_lossy().into_owned(),
        db: repo.db.clone(),
        db_path: repo.db_path().to_string_lossy().into_owned(),
    }
}

fn snapshot_of(
    root: &Path,
    workspace: &Workspace,
    skipped_untrusted: Vec<String>,
    skipped_unavailable: Vec<String>,
) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        version: workspace.version,
        registry_root: root.to_string_lossy().into_owned(),
        registry_path: workspace_path(root).to_string_lossy().into_owned(),
        repos: workspace.repos.iter().map(to_entry).collect(),
        skipped_untrusted,
        skipped_unavailable,
    }
}

fn map_search(result: FederatedSearch, semantic: bool) -> WorkspaceSearchResult {
    WorkspaceSearchResult {
        items: result
            .items
            .into_iter()
            .map(|entry| WorkspaceFederatedHit {
                repo: entry.repo,
                symbol_name: entry.hit.symbol_name,
                file_path: entry.hit.file_path,
                kind: entry.hit.kind,
                span_start_line: entry.hit.span.0,
                span_end_line: entry.hit.span.1,
                source_span: entry.hit.source_span,
                source_unavailable_reason: entry.hit.source_unavailable_reason,
                score: entry.hit.score,
            })
            .collect(),
        repos_queried: result.repos_queried,
        unavailable: result.unavailable,
        total: result.total,
        shown: result.shown,
        hidden: result.hidden,
        truncated: result.truncated,
        semantic,
    }
}

/// Unique labels for a set of roots, widening path suffixes on collision.
///
/// Mirrors the frontend `disambiguateLabels` rule so open tabs and the registry
/// agree on names. Labels are lowercased to match [`name_for`].
fn unique_labels(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut by_leaf: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for root in roots {
        let leaf = name_for(root);
        by_leaf.entry(leaf).or_default().push(root.clone());
    }

    let mut out: Vec<(String, PathBuf)> = Vec::with_capacity(roots.len());
    for (leaf, group) in by_leaf {
        if group.len() == 1 {
            out.push((leaf, group.into_iter().next().expect("len 1")));
            continue;
        }
        let mut pending = group;
        let mut claimed = HashSet::new();
        let mut depth = 2usize;
        while !pending.is_empty() {
            let mut buckets: HashMap<String, Vec<PathBuf>> = HashMap::new();
            for root in pending.drain(..) {
                let label = suffix_label(&root, depth);
                buckets.entry(label).or_default().push(root);
            }
            let mut next = Vec::new();
            for (label, members) in buckets {
                if members.len() == 1 && !claimed.contains(&label) {
                    claimed.insert(label.clone());
                    out.push((label, members.into_iter().next().expect("len 1")));
                } else {
                    next.extend(members);
                }
            }
            pending = next;
            depth = depth.saturating_add(1);
            if depth > 64 {
                // Pathological: fall back to full path strings. Labels are
                // lowercased, so two directories that differ only by case (two
                // repositories on a case-sensitive volume) would share one and
                // the second would replace the first; those keep their exact
                // spelling, which differs.
                let mut by_lowered: HashMap<String, Vec<PathBuf>> = HashMap::new();
                for root in pending {
                    by_lowered
                        .entry(root.to_string_lossy().to_lowercase())
                        .or_default()
                        .push(root);
                }
                for (lowered, roots) in by_lowered {
                    if roots.len() == 1 {
                        out.extend(roots.into_iter().map(|root| (lowered.clone(), root)));
                    } else {
                        out.extend(
                            roots
                                .into_iter()
                                .map(|root| (root.to_string_lossy().into_owned(), root)),
                        );
                    }
                }
                break;
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn suffix_label(root: &Path, depth: usize) -> String {
    let parts: Vec<_> = root
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return name_for(root);
    }
    let take = depth.min(parts.len());
    parts[parts.len() - take..].join("/")
}

/// Read the registry rooted at `registry_root` (empty when the file is absent).
pub fn list(registry_root: &str) -> Result<WorkspaceSnapshot, CommandError> {
    let root = resolve_registry_root(registry_root)?;
    let workspace = Workspace::load(&root).map_err(|e| e.to_string())?;
    Ok(snapshot_of(&root, &workspace, Vec::new(), Vec::new()))
}

/// Register one repository under the registry rooted at `registry_root`.
pub fn register(
    registry_root: &str,
    repo_path: &str,
    name: Option<&str>,
) -> Result<WorkspaceRegisterResult, CommandError> {
    let root = resolve_registry_root(registry_root)?;
    let member = resolve_member_root(repo_path)?;
    let label = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| name_for(&member));

    let (add_result, written) = Workspace::update(&root, |workspace| {
        workspace.add(label.clone(), member.clone())
    })
    .map_err(|e| e.to_string())?;
    let replaced = add_result.map_err(|e| e.to_string())?;

    Ok(WorkspaceRegisterResult {
        name: label,
        root: member.to_string_lossy().into_owned(),
        replaced,
        registry_path: written.to_string_lossy().into_owned(),
    })
}

/// Remove a repository by registry name.
pub fn unregister(
    registry_root: &str,
    name: &str,
) -> Result<WorkspaceUnregisterResult, CommandError> {
    let label = name.trim();
    if label.is_empty() {
        return Err("name must not be blank".into());
    }
    let root = resolve_registry_root(registry_root)?;
    let (removed, written) =
        Workspace::update(&root, |workspace| workspace.remove(label)).map_err(|e| e.to_string())?;
    Ok(WorkspaceUnregisterResult {
        name: label.to_string(),
        removed,
        registry_path: written.to_string_lossy().into_owned(),
    })
}

/// What makes two members one: the directory they are, by the identity the
/// trust store pins (`repository_trust::directory_key`), so
/// `/work/Repo` and `/work/repo` are two on a volume that tells them apart and
/// one on a volume that does not, whatever the spelling. A directory whose
/// identity cannot be read is told apart by its canonical path, exactly.
#[derive(PartialEq, Eq, Hash)]
enum MemberKey {
    Directory(crate::repository_trust::DirectoryKey),
    Path(PathBuf),
}

fn member_key(member: &Path) -> MemberKey {
    match crate::repository_trust::directory_key(member) {
        Ok(key) => MemberKey::Directory(key),
        Err(_) => MemberKey::Path(member.to_path_buf()),
    }
}

/// Replace the registry contents so they match the open-tab set exactly.
///
/// Uses the same file lock as upstream `Workspace::update`. Names are
/// disambiguated across colliding basenames.
///
/// A member [`crate::repository_trust::refused`] by trust is omitted and
/// named on [`WorkspaceSnapshot::skipped_untrusted`]. Registering a member
/// runs no Git, so leaving one out widens nothing.
///
/// A member that cannot be registered at all — a tab whose worktree was
/// deleted, a path that is no longer a repository — is omitted the same way
/// and named, with its reason, on [`WorkspaceSnapshot::skipped_unavailable`].
/// It used to fail the whole call, and because the frontend re-syncs on every
/// tab change, one removed worktree tab left every other open repository
/// without cross-repository search until that tab was closed. A path that
/// does not exist cannot be searched, so leaving it out loses nothing.
///
/// The registry host is not a member that can be skipped. The file is written
/// into that repository, so a refused host returns the trust error and writes
/// nothing.
pub fn sync_open_tabs(
    registry_root: &str,
    repo_paths: &[String],
) -> Result<WorkspaceSnapshot, CommandError> {
    let root = resolve_registry_root(registry_root)?;
    let mut members = Vec::with_capacity(repo_paths.len());
    let mut seen = HashSet::new();
    let mut skipped_untrusted = Vec::new();
    let mut skipped_unavailable = Vec::new();
    let mut skipped_keys = HashSet::new();
    for path in repo_paths {
        match resolve_member_root(path) {
            Ok(member) => {
                if seen.insert(member_key(&member)) {
                    members.push(member);
                }
            }
            Err(error) => {
                if !skipped_keys.insert(path.clone()) {
                    continue;
                }
                if crate::repository_trust::refused(error.message()) {
                    skipped_untrusted.push(path.clone());
                } else {
                    skipped_unavailable.push(format!("{path}: {error}", error = error.message()));
                }
            }
        }
    }
    // Always include the registry host itself so a search from an open tab
    // never omits the repository holding the file.
    if seen.insert(member_key(&root)) {
        members.push(root.clone());
    }

    let labelled = unique_labels(&members);
    let (sync_result, written) = Workspace::update(&root, |workspace| -> Result<(), String> {
        // Build the replacement set first so a failed add cannot leave a
        // half-cleared registry on disk — `update` always saves after mutate.
        let mut next = Workspace {
            version: WORKSPACE_VERSION,
            repos: Vec::new(),
        };
        for (name, member) in &labelled {
            next.add(name.clone(), member.clone())
                .map_err(|e| e.to_string())?;
        }
        *workspace = next;
        Ok(())
    })
    .map_err(|e| e.to_string())?;
    sync_result?;

    let workspace = Workspace::load(&root).map_err(|e| e.to_string())?;
    let mut snap = snapshot_of(&root, &workspace, skipped_untrusted, skipped_unavailable);
    snap.registry_path = written.to_string_lossy().into_owned();
    Ok(snap)
}

/// Cross-repo symbol search over the registered roots.
///
/// When `semantic` is true, each repository ranks by TF-IDF name similarity
/// (`search_semantic`) — not an AI / embedding search.
pub fn search(
    registry_root: &str,
    query: &str,
    token_budget: Option<u32>,
    semantic: bool,
) -> Result<WorkspaceSearchResult, CommandError> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("query must not be blank".into());
    }
    let root = resolve_registry_root(registry_root)?;
    let workspace = Workspace::load(&root).map_err(|e| e.to_string())?;
    let opened = devmap_query::OpenedWorkspace::from_registry(
        &workspace,
        devmap_query::Freshness::GenerationOnly,
    );
    let budget = token_budget.unwrap_or(DEFAULT_CODEINTEL_BUDGET);
    let result = devmap_query::workspace_search(&opened, trimmed, budget, semantic)
        .map_err(|e| e.to_string())?;
    Ok(map_search(result, semantic))
}

/// Declared cross-repo import links among registered repositories.
pub fn link_candidates(registry_root: &str) -> Result<WorkspaceLinksResult, CommandError> {
    let root = resolve_registry_root(registry_root)?;
    let workspace = Workspace::load(&root).map_err(|e| e.to_string())?;
    let opened = devmap_query::OpenedWorkspace::from_registry(
        &workspace,
        devmap_query::Freshness::GenerationOnly,
    );
    let found = devmap_query::link_candidates(&opened).map_err(|e| e.to_string())?;
    let count = found.links.len();
    Ok(WorkspaceLinksResult {
        links: found.links,
        coverage_gaps: found.coverage_gaps,
        count,
        repos_considered: workspace.repos.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use std::sync::{Mutex, OnceLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn git_env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("gitpulse-ws-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir scratch");
        dir
    }

    fn init_git_checkout(dir: &Path, trust: bool) {
        let _guard = git_env_lock().lock().expect("git env lock");
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                crate::test_support::env::hermetic::pinned_git_config(),
            )
            .status_locked()
            .expect("git init");
        assert!(status.success(), "git init failed in {}", dir.display());
        if trust {
            crate::test_support::trust_repo(dir);
        }
    }

    fn init_git_repo(dir: &Path) {
        init_git_checkout(dir, true);
    }

    #[test]
    fn missing_registry_lists_empty() {
        let dir = scratch("empty");
        init_git_repo(&dir);
        let snap = list(dir.to_str().unwrap()).expect("list");
        assert!(snap.repos.is_empty());
        assert_eq!(snap.version, WORKSPACE_VERSION);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn register_list_unregister_round_trip() {
        let host = scratch("host");
        let member = scratch("member");
        init_git_repo(&host);
        init_git_repo(&member);

        let added = register(
            host.to_str().unwrap(),
            member.to_str().unwrap(),
            Some("sibling"),
        )
        .expect("register");
        assert!(!added.replaced);
        assert_eq!(added.name, "sibling");

        let snap = list(host.to_str().unwrap()).expect("list");
        assert_eq!(snap.repos.len(), 1);
        assert_eq!(snap.repos[0].name, "sibling");
        assert!(Path::new(&snap.registry_path).is_file());

        let removed = unregister(host.to_str().unwrap(), "sibling").expect("unregister");
        assert!(removed.removed);
        assert!(list(host.to_str().unwrap()).unwrap().repos.is_empty());

        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&member);
    }

    #[test]
    fn sync_open_tabs_replaces_and_disambiguates() {
        let host = scratch("sync-host");
        let a = scratch("code").join("twin");
        let b = scratch("oss").join("twin");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        init_git_repo(&host);
        init_git_repo(&a);
        init_git_repo(&b);

        let snap = sync_open_tabs(
            host.to_str().unwrap(),
            &[
                a.to_string_lossy().into_owned(),
                b.to_string_lossy().into_owned(),
            ],
        )
        .expect("sync");

        // Host is always registered alongside the open set.
        assert_eq!(snap.repos.len(), 3);
        let names: HashSet<_> = snap.repos.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains("code/twin") || names.iter().any(|n| n.contains("twin")));
        assert_eq!(names.len(), 3, "names must stay unique: {names:?}");

        // Closing everything but the host clears the extras.
        let again = sync_open_tabs(host.to_str().unwrap(), &[]).expect("resync");
        assert_eq!(again.repos.len(), 1);
        assert_eq!(
            Path::new(&again.repos[0].root).canonicalize().unwrap(),
            host.canonicalize().unwrap()
        );

        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(a.parent().unwrap());
        let _ = fs::remove_dir_all(b.parent().unwrap());
    }

    #[test]
    fn sync_open_tabs_skips_an_untrusted_member_and_keeps_the_trusted_one() {
        let host = scratch("skip-host");
        let kept = scratch("skip-trusted");
        let untrusted = scratch("skip-untrusted");
        init_git_repo(&host);
        init_git_repo(&kept);
        init_git_checkout(&untrusted, false);

        let kept_path = kept.to_string_lossy().into_owned();
        let untrusted_path = untrusted.to_string_lossy().into_owned();
        let snap = sync_open_tabs(
            host.to_str().unwrap(),
            &[kept_path.clone(), untrusted_path.clone()],
        )
        .expect("an untrusted member must not abort the registry write");

        let roots: HashSet<_> = snap
            .repos
            .iter()
            .map(|entry| {
                Path::new(&entry.root)
                    .canonicalize()
                    .expect("registered root")
            })
            .collect();
        assert!(roots.contains(&host.canonicalize().unwrap()));
        assert!(roots.contains(&kept.canonicalize().unwrap()));
        assert!(
            !roots.contains(&untrusted.canonicalize().unwrap()),
            "an untrusted member must not be registered: {roots:?}"
        );
        assert_eq!(snap.skipped_untrusted, vec![untrusted_path]);

        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&kept);
        let _ = fs::remove_dir_all(&untrusted);
    }

    /// Regression: a tab whose worktree had been deleted failed the whole
    /// sync, and the frontend re-syncs on every tab change, so every other
    /// open repository lost cross-repository search ("has no registry") until
    /// that one tab was closed. An unregistrable member is now left out and
    /// named — and still never passed off as a trust refusal.
    #[test]
    fn sync_open_tabs_skips_a_member_that_is_gone_or_not_a_repository() {
        let host = scratch("miss-host");
        let kept = scratch("miss-trusted");
        let plain = scratch("miss-plain-dir");
        init_git_repo(&host);
        init_git_repo(&kept);
        fs::create_dir_all(&plain).unwrap();
        let missing = host.join("does-not-exist");
        let missing_path = missing.to_string_lossy().into_owned();
        let plain_path = plain.to_string_lossy().into_owned();

        let snap = sync_open_tabs(
            host.to_str().unwrap(),
            &[
                kept.to_string_lossy().into_owned(),
                missing_path.clone(),
                plain_path.clone(),
                // The same dead tab twice is still one entry.
                missing_path.clone(),
            ],
        )
        .expect("an unregistrable member must not abort the registry write");

        let roots: HashSet<_> = snap
            .repos
            .iter()
            .map(|entry| Path::new(&entry.root).canonicalize().expect("root"))
            .collect();
        assert_eq!(
            roots,
            HashSet::from([host.canonicalize().unwrap(), kept.canonicalize().unwrap()]),
        );
        assert!(workspace_path(&host).is_file(), "the registry is written");
        assert!(
            snap.skipped_untrusted.is_empty(),
            "a missing path is not a trust refusal: {:?}",
            snap.skipped_untrusted
        );
        assert_eq!(
            snap.skipped_unavailable.len(),
            2,
            "{:?}",
            snap.skipped_unavailable
        );
        assert!(snap.skipped_unavailable[0].starts_with(&format!("{missing_path}: ")));
        assert!(snap.skipped_unavailable[1].starts_with(&format!("{plain_path}: ")));
        // Each names a reason, not only the path.
        assert!(snap
            .skipped_unavailable
            .iter()
            .all(|entry| entry.len() > entry.find(": ").unwrap() + 2));

        // A later read does not re-decide who was skipped.
        let listed = list(host.to_str().unwrap()).expect("list");
        assert!(listed.skipped_unavailable.is_empty());

        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&kept);
        let _ = fs::remove_dir_all(&plain);
    }

    #[test]
    fn sync_open_tabs_still_fails_when_the_registry_host_is_missing() {
        let host = scratch("miss-host-itself");
        let kept = scratch("miss-host-member");
        init_git_repo(&kept);
        let gone = host.join("gone");
        let err = sync_open_tabs(
            gone.to_str().unwrap(),
            &[kept.to_string_lossy().into_owned()],
        )
        .expect_err("the file lives in the host, so a missing host writes nothing");
        assert!(
            !crate::repository_trust::refused(err.message()),
            "{err}",
            err = err.message()
        );
        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&kept);
    }

    #[test]
    fn sync_open_tabs_refuses_an_untrusted_host() {
        let host = scratch("untrusted-host");
        init_git_checkout(&host, false);
        let err =
            sync_open_tabs(host.to_str().unwrap(), &[]).expect_err("the registry host is required");
        assert!(
            crate::repository_trust::refused(err.message()),
            "a refused host is not a skipped member: {err}",
            err = err.message()
        );
        assert!(!workspace_path(&host).is_file());
        let _ = fs::remove_dir_all(&host);
    }

    #[test]
    fn search_blank_query_is_refused() {
        let host = scratch("search-blank");
        init_git_repo(&host);
        let err = search(host.to_str().unwrap(), "   ", None, false).unwrap_err();
        assert!(err.contains("blank"), "{err}", err = err.message());
        let _ = fs::remove_dir_all(&host);
    }

    #[test]
    fn search_empty_workspace_returns_zero_without_inventing_hits() {
        let host = scratch("search-empty");
        init_git_repo(&host);
        let _ = sync_open_tabs(host.to_str().unwrap(), &[]).expect("sync host");
        let found = search(host.to_str().unwrap(), "Anything", Some(500), false).expect("search");
        assert!(found.items.is_empty());
        assert_eq!(found.total, 0);
        // Host has no store yet — counted as unavailable, not as a silent zero.
        assert!(
            !found.unavailable.is_empty() || found.repos_queried == 0,
            "empty index must not look like a complete search that found nothing: {found:?}"
        );
        let _ = fs::remove_dir_all(&host);
    }

    #[test]
    fn unique_labels_widen_on_collision() {
        let labels = unique_labels(&[
            PathBuf::from("/Users/acme/code/gitpulse"),
            PathBuf::from("/Users/acme/oss/gitpulse"),
            PathBuf::from("/tmp/unique"),
        ]);
        let map: HashMap<_, _> = labels.into_iter().map(|(n, p)| (p, n)).collect();
        assert_eq!(
            map.get(Path::new("/Users/acme/code/gitpulse"))
                .map(String::as_str),
            Some("code/gitpulse")
        );
        assert_eq!(
            map.get(Path::new("/Users/acme/oss/gitpulse"))
                .map(String::as_str),
            Some("oss/gitpulse")
        );
        assert_eq!(
            map.get(Path::new("/tmp/unique")).map(String::as_str),
            Some("unique")
        );
    }

    #[test]
    fn register_refuses_non_git_directory() {
        let host = scratch("nogit-host");
        let other = scratch("nogit-member");
        init_git_repo(&host);
        // `other` is a plain directory, not a git repo.
        let err = register(host.to_str().unwrap(), other.to_str().unwrap(), None).unwrap_err();
        assert!(
            err.contains("Not a Git repository") || err.contains("Git"),
            "{err}",
            err = err.message()
        );
        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&other);
    }

    /// Two repositories whose paths differ only by case are two repositories
    /// on a volume that tells them apart (Linux, a case-sensitive APFS), and are
    /// both kept. The volume is probed, not assumed: where the second spelling
    /// is the first directory there is nothing to test.
    #[test]
    fn sync_open_tabs_keeps_repositories_that_differ_only_by_case() {
        let host = scratch("case-host");
        let parent = scratch("case-pair");
        let upper = parent.join("Repo");
        let lower = parent.join("repo");
        fs::create_dir_all(&upper).unwrap();
        if fs::create_dir(&lower).is_err() {
            // A pass here checks nothing; say so in the test output.
            eprintln!(
                "skipped: {} ignores case, so Repo and repo are one directory",
                parent.display()
            );
            let _ = fs::remove_dir_all(&host);
            let _ = fs::remove_dir_all(&parent);
            return;
        }
        init_git_repo(&host);
        init_git_repo(&upper);
        init_git_repo(&lower);

        let snap = sync_open_tabs(
            host.to_str().unwrap(),
            &[
                upper.to_string_lossy().into_owned(),
                lower.to_string_lossy().into_owned(),
            ],
        )
        .expect("sync");

        let roots: HashSet<_> = snap
            .repos
            .iter()
            .map(|entry| Path::new(&entry.root).canonicalize().unwrap())
            .collect();
        assert!(roots.contains(&upper.canonicalize().unwrap()), "{roots:?}");
        assert!(roots.contains(&lower.canonicalize().unwrap()), "{roots:?}");
        assert_eq!(snap.repos.len(), 3, "{:?}", snap.repos);

        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&parent);
    }

    /// Two spellings of one repository are one member: a path through `..`, and
    /// on a volume that ignores case the same name in another case.
    #[test]
    fn sync_open_tabs_collapses_two_spellings_of_one_repository() {
        let host = scratch("spell-host");
        let parent = scratch("spell-pair");
        let repo = parent.join("repo");
        fs::create_dir_all(&repo).unwrap();
        init_git_repo(&host);
        init_git_repo(&repo);
        let detour = parent.join("elsewhere").join("..").join("repo");
        let mut spellings = vec![
            repo.to_string_lossy().into_owned(),
            detour.to_string_lossy().into_owned(),
        ];
        let shouted = parent.join("REPO");
        if shouted.exists() {
            spellings.push(shouted.to_string_lossy().into_owned());
        }
        fs::create_dir_all(parent.join("elsewhere")).unwrap();

        let snap = sync_open_tabs(host.to_str().unwrap(), &spellings).expect("sync");

        assert_eq!(snap.repos.len(), 2, "host and one member: {:?}", snap.repos);

        let _ = fs::remove_dir_all(&host);
        let _ = fs::remove_dir_all(&parent);
    }
}
