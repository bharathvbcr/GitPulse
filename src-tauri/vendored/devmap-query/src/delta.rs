//! Baseline generation delta engine for `dead`, `clones`, and `diagnostics`.
//!
//! Compares the current indexed generation (HEAD) against a persisted base
//! generation resolved from `--since <REV>` so PR regression gates report only
//! newly dead symbols and newly formed or expanded clone groups. Fails closed
//! with a structured `DeltaBasis::delta_incomplete` reason whenever `<since>`
//! cannot be resolved or has no persisted generation in the store.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use devmap_analyze::{CloneGroup, CloneKind, DeadClusterReport, DeadSymbolReport, DeltaStatus};
use devmap_extract::subprocess::{git, run_bounded, Bounds};
use devmap_store::Store;

use crate::model::{DeltaBasis, DeltaMode};

const GIT_DELTA_DEADLINE: Duration = Duration::from_secs(10);
const GIT_DIFF_STDOUT_CAP: usize = 8 * 1024 * 1024;

/// Resolve a Git revision (`<since>`) to its full commit SHA.
pub fn resolve_git_commit(repo_root: &Path, rev: &str) -> Result<String, String> {
    let target = format!("{rev}^{{commit}}");
    let mut cmd = git(repo_root, ["rev-parse", "--verify", "--quiet", &target])
        .map_err(|err| format!("failed to spawn git rev-parse for {rev:?}: {err}"))?;
    let captured = run_bounded(
        &mut cmd,
        Bounds {
            deadline: GIT_DELTA_DEADLINE,
            stdout_cap: 4096,
            stderr_cap: 4096,
        },
    )
    .map_err(|err| format!("git rev-parse {rev:?} failed: {err}"))?;
    if !captured.status.success() {
        let stderr = captured.stderr_trimmed();
        return Err(if stderr.is_empty() {
            format!("git revision {rev:?} could not be resolved to a commit")
        } else {
            format!("git revision {rev:?} could not be resolved: {stderr}")
        });
    }
    let sha = captured.stdout_lossy().trim().to_string();
    if !(7..=64).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("git returned an invalid commit SHA for {rev:?}"));
    }
    Ok(sha)
}

/// List repository-relative file paths changed between `base_sha` and
/// `head_sha` (or the working tree when `head_sha` is `None`).
pub fn git_changed_files(
    repo_root: &Path,
    base_sha: &str,
    head_sha: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut args = vec!["diff", "--name-only", "--diff-filter=ACMRTUXB", base_sha];
    if let Some(head) = head_sha {
        args.push(head);
    }
    let mut cmd = git(repo_root, args)
        .map_err(|err| format!("failed to spawn git diff against {base_sha}: {err}"))?;
    let captured = run_bounded(
        &mut cmd,
        Bounds {
            deadline: GIT_DELTA_DEADLINE,
            stdout_cap: GIT_DIFF_STDOUT_CAP,
            stderr_cap: 16 * 1024,
        },
    )
    .map_err(|err| format!("git diff against {base_sha} failed: {err}"))?;
    if !captured.status.success() {
        return Err(format!(
            "git diff against {base_sha} failed: {}",
            captured.stderr_trimmed()
        ));
    }
    let mut paths: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in captured.stdout_lossy().lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.replace('\\', "/");
        if seen.insert(normalized.clone()) {
            paths.push(normalized);
        }
    }
    Ok(paths)
}

/// Resolve the [`DeltaBasis`] for a `--since` query.
///
/// In [`DeltaMode::Delta`], fails closed by setting `delta_incomplete` whenever:
/// - `repo_root` is unavailable,
/// - `since` cannot be resolved via `git rev-parse`, or
/// - `store` holds no persisted generation matching the resolved `base_sha`.
pub fn resolve_delta_basis(
    store: &Store,
    repo_root: Option<&Path>,
    since: &str,
    mode: DeltaMode,
    head_generation_id: Option<u32>,
) -> anyhow::Result<DeltaBasis> {
    let Some(root) = repo_root else {
        return Ok(DeltaBasis {
            since: since.to_string(),
            mode,
            base_sha: None,
            base_generation_id: None,
            head_generation_id,
            delta_incomplete: Some(format!(
                "cannot resolve --since {since:?}: repository root is unknown; rebuild the index or omit --delta"
            )),
        });
    };

    let base_sha = match resolve_git_commit(root, since) {
        Ok(sha) => sha,
        Err(reason) => {
            return Ok(DeltaBasis {
                since: since.to_string(),
                mode,
                base_sha: None,
                base_generation_id: None,
                head_generation_id,
                delta_incomplete: Some(format!(
                    "{reason}; pass a valid git revision or run path-scoped mode without --delta"
                )),
            });
        }
    };

    let base_generation_id = store.generation_id_for_head_sha(&base_sha)?;
    let delta_incomplete = match (mode, base_generation_id) {
        (DeltaMode::Delta, None) => Some(format!(
            "no persisted generation found for base revision {since:?} ({base_sha}); \
             index that base revision with `devmap build` first, or omit `--delta` to run path-scoped touched mode"
        )),
        _ => None,
    };

    Ok(DeltaBasis {
        since: since.to_string(),
        mode,
        base_sha: Some(base_sha),
        base_generation_id,
        head_generation_id,
        delta_incomplete,
    })
}

/// Filter HEAD dead-symbol rows against BASE dead-symbol rows, keeping only
/// symbols that were NOT dead in the base generation and stamping each with
/// [`DeltaStatus::New`].
pub fn diff_dead_rows(
    head_rows: Vec<DeadSymbolReport>,
    base_rows: &[DeadSymbolReport],
) -> Vec<DeadSymbolReport> {
    let base_keys: HashSet<(&str, &str)> = base_rows
        .iter()
        .map(|row| (row.file_path.as_str(), row.symbol_name.as_str()))
        .collect();
    head_rows
        .into_iter()
        .filter(|row| !base_keys.contains(&(row.file_path.as_str(), row.symbol_name.as_str())))
        .map(|mut row| {
            row.delta_status = Some(DeltaStatus::New);
            row
        })
        .collect()
}

/// Filter HEAD dead clusters against BASE dead clusters, keeping only clusters
/// whose sorted member set did not already exist in the base generation.
pub fn diff_dead_clusters(
    head_clusters: Vec<DeadClusterReport>,
    base_clusters: &[DeadClusterReport],
) -> Vec<DeadClusterReport> {
    let base_sets: HashSet<BTreeSet<&str>> = base_clusters
        .iter()
        .map(|cluster| cluster.members.iter().map(String::as_str).collect())
        .collect();
    head_clusters
        .into_iter()
        .filter(|cluster| {
            let key: BTreeSet<&str> = cluster.members.iter().map(String::as_str).collect();
            !base_sets.contains(&key)
        })
        .collect()
}

/// Filter HEAD path lists (such as `unreachable_files` or `unwired_candidates`)
/// against BASE path lists, keeping only paths not present in BASE.
pub fn diff_string_paths(head_paths: Vec<String>, base_paths: &[String]) -> Vec<String> {
    let base_set: HashSet<&str> = base_paths.iter().map(String::as_str).collect();
    head_paths
        .into_iter()
        .filter(|p| !base_set.contains(p.as_str()))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CloneGroupKey {
    kind: u8,
    is_block: bool,
    signature: u64,
}

impl CloneGroupKey {
    fn from_group(group: &CloneGroup) -> Self {
        let kind = match group.kind {
            CloneKind::Exact => 0,
            CloneKind::Structural => 1,
            CloneKind::Near => 2,
        };
        Self {
            kind,
            is_block: group.is_block,
            signature: group.signature,
        }
    }
}

/// Filter HEAD clone groups against BASE clone groups:
/// - Groups whose `(kind, is_block, signature)` did not exist in BASE are kept
///   with `delta_status: Some(DeltaStatus::New)`.
/// - Groups that existed in BASE are kept with
///   `delta_status: Some(DeltaStatus::Expanded)` iff their total member count
///   grew OR HEAD contains at least one member `(file_path, qualified_name,
///   block_kind)` absent in BASE.
/// - Unchanged or shrunk legacy clone groups are dropped.
pub fn diff_clone_groups(
    head_groups: Vec<CloneGroup>,
    base_groups: &[CloneGroup],
) -> Vec<CloneGroup> {
    type CloneMemberKey<'a> = (&'a str, &'a str, Option<&'a str>);
    let mut base_by_key: HashMap<CloneGroupKey, (usize, HashSet<CloneMemberKey<'_>>)> =
        HashMap::with_capacity(base_groups.len());
    for group in base_groups {
        let key = CloneGroupKey::from_group(group);
        let total_members = group.members.len() + group.members_omitted;
        let member_ids: HashSet<(&str, &str, Option<&str>)> = group
            .members
            .iter()
            .map(|m| {
                (
                    m.file_path.as_str(),
                    m.qualified_name.as_str(),
                    m.block_kind.as_deref(),
                )
            })
            .collect();
        base_by_key.insert(key, (total_members, member_ids));
    }

    let mut out = Vec::new();
    for mut group in head_groups {
        let key = CloneGroupKey::from_group(&group);
        match base_by_key.get(&key) {
            None => {
                group.delta_status = Some(DeltaStatus::New);
                out.push(group);
            }
            Some((base_total, base_members)) => {
                let head_total = group.members.len() + group.members_omitted;
                let has_new_member = group.members.iter().any(|m| {
                    !base_members.contains(&(
                        m.file_path.as_str(),
                        m.qualified_name.as_str(),
                        m.block_kind.as_deref(),
                    ))
                });
                if head_total > *base_total || has_new_member {
                    group.delta_status = Some(DeltaStatus::Expanded);
                    out.push(group);
                }
            }
        }
    }
    out
}
