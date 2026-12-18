//! Fail-closed input-digest hashing and incremental invalidation for test
//! targets.
//!
//! A test verdict is reusable across different tasks and worktree lanes **only**
//! when every input that can affect its outcome is hashed deterministically:
//!
//! * repository identity (`local:<git-dir>`)
//! * target identifier (package / crate / test suite name)
//! * toolchain fingerprint (e.g. `rustc --version`, `bun --version`)
//! * normalized command arguments
//! * Git subtree OIDs for every path in the target's transitive dependency cone
//!
//! If any input is missing, empty, or cannot be resolved to a valid Git OID,
//! [`compute_input_digest`] returns `Err` so the caller fails closed and runs
//! the test target fresh.

use super::cas::LocalCas;
use crate::workbench::verification_gate::is_full_commit_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

const DIGEST_DOMAIN: &str = "waylode-test-verdict/v1";

/// Deterministic inputs that uniquely identify a test target's execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TargetInputSpec {
    pub repo_identity: String,
    pub target_id: String,
    pub toolchain_fingerprint: String,
    pub command_args: Vec<String>,
    /// Map of normalized repository-relative path -> full Git tree/blob OID.
    pub subtree_oids: BTreeMap<String, String>,
    /// Optional deterministic environment variables that influence execution.
    #[serde(default)]
    pub env_fingerprint: BTreeMap<String, String>,
}

/// Computes the canonical SHA-256 input digest for `spec`.
///
/// Fails closed (`Err`) if any required field is empty, if `subtree_oids` is
/// empty, or if any OID is not a full lowercase 40- or 64-hex Git object id.
pub fn compute_input_digest(spec: &TargetInputSpec) -> Result<String, String> {
    if spec.repo_identity.trim().is_empty() {
        return Err("cannot hash test target: repository identity is empty".into());
    }
    if spec.target_id.trim().is_empty() {
        return Err("cannot hash test target: target identifier is empty".into());
    }
    if spec.toolchain_fingerprint.trim().is_empty() {
        return Err("cannot hash test target: toolchain fingerprint is empty".into());
    }
    if spec.subtree_oids.is_empty() {
        return Err(format!(
            "cannot hash test target {:?}: no Git subtree OIDs resolved",
            spec.target_id
        ));
    }
    for (path, oid) in &spec.subtree_oids {
        if path.trim().is_empty() || path.contains("..") {
            return Err(format!(
                "cannot hash test target {:?}: invalid subtree path {path:?}",
                spec.target_id
            ));
        }
        if !is_full_commit_id(oid) {
            return Err(format!(
                "cannot hash test target {:?}: subtree OID {oid:?} for {path:?} is not a full Git OID",
                spec.target_id
            ));
        }
    }
    for (k, v) in &spec.env_fingerprint {
        if k.trim().is_empty() || v.trim().is_empty() {
            return Err(format!(
                "cannot hash test target {:?}: non-deterministic empty env entry {k:?}",
                spec.target_id
            ));
        }
    }

    #[derive(Serialize)]
    struct CanonicalPayload<'a> {
        domain: &'static str,
        repo_identity: &'a str,
        target_id: &'a str,
        toolchain_fingerprint: &'a str,
        command_args: &'a [String],
        subtree_oids: &'a BTreeMap<String, String>,
        env_fingerprint: &'a BTreeMap<String, String>,
    }

    let payload = CanonicalPayload {
        domain: DIGEST_DOMAIN,
        repo_identity: spec.repo_identity.trim(),
        target_id: spec.target_id.trim(),
        toolchain_fingerprint: spec.toolchain_fingerprint.trim(),
        command_args: &spec.command_args,
        subtree_oids: &spec.subtree_oids,
        env_fingerprint: &spec.env_fingerprint,
    };
    let canonical = serde_json::to_vec(&payload)
        .map_err(|e| format!("failed to serialize canonical target digest payload: {e}"))?;
    Ok(LocalCas::hash_bytes(&canonical))
}

/// Resolves the Git tree or blob OID at `<commit>:<rel_path>` in `checkout`.
/// Fails closed if `commit` is not a full OID or if Git cannot resolve the
/// path.
pub fn resolve_subtree_oid(
    checkout: &Path,
    commit: &str,
    rel_path: &str,
) -> Result<String, String> {
    if !is_full_commit_id(commit) {
        return Err(format!("{commit:?} is not a full commit id"));
    }
    let trimmed = rel_path.trim().trim_matches('/');
    if trimmed.contains("..") {
        return Err(format!("invalid relative path {rel_path:?}"));
    }
    let spec = if trimmed.is_empty() || trimmed == "." {
        format!("{commit}^{{tree}}")
    } else {
        format!("{commit}:{trimmed}")
    };
    let out = crate::engine::git_cli::git_text(
        checkout,
        &["rev-parse", "--verify", "--end-of-options", &spec],
    )
    .map_err(|e| format!("could not resolve Git OID for {spec:?}: {}", e.message()))?;
    let oid = out.trim().to_owned();
    if !is_full_commit_id(&oid) {
        return Err(format!("resolved OID {oid:?} for {spec:?} is invalid"));
    }
    Ok(oid)
}

/// One package/test target in a repository's dependency graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PackageNode {
    pub target_id: String,
    /// Repository-relative directory or file prefixes owned by this target.
    pub paths: Vec<String>,
    /// Direct upstream target IDs this target depends on.
    pub deps: Vec<String>,
}

/// Target dependency graph used for incremental test invalidation: editing a
/// file in package A invalidates A and its transitive reverse dependents while
/// preserving cached digests for unrelated targets.
#[derive(Debug, Clone, Default)]
pub struct PackageGraph {
    nodes: BTreeMap<String, PackageNode>,
}

impl PackageGraph {
    /// Builds a graph from a set of package/target nodes.
    #[must_use]
    pub fn new(nodes: impl IntoIterator<Item = PackageNode>) -> Self {
        let mut map = BTreeMap::new();
        for node in nodes {
            map.insert(node.target_id.clone(), node);
        }
        Self { nodes: map }
    }

    /// Returns all paths in `target_id`'s transitive dependency cone (its own
    /// paths plus all upstream dependencies' paths).
    pub fn dependency_paths(&self, target_id: &str) -> Result<BTreeSet<String>, String> {
        if !self.nodes.contains_key(target_id) {
            return Err(format!("unknown target {target_id:?} in package graph"));
        }
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        let mut paths = BTreeSet::new();
        queue.push_back(target_id.to_owned());
        while let Some(id) = queue.pop_front() {
            if !visited.insert(id.clone()) {
                continue;
            }
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| format!("missing upstream dependency {id:?} in package graph"))?;
            for p in &node.paths {
                let norm = normalize_rel_path(p);
                if !norm.is_empty() {
                    paths.insert(norm);
                }
            }
            for dep in &node.deps {
                queue.push_back(dep.clone());
            }
        }
        Ok(paths)
    }

    /// Returns the set of target IDs invalidated by modifying `changed_files`:
    /// every target owning a changed path plus all transitive reverse
    /// dependents.
    #[must_use]
    pub fn affected_targets(&self, changed_files: &[&str]) -> BTreeSet<String> {
        let mut directly_hit = BTreeSet::new();
        for raw_file in changed_files {
            let file = normalize_rel_path(raw_file);
            for (id, node) in &self.nodes {
                if node
                    .paths
                    .iter()
                    .any(|prefix| path_matches_prefix(&file, &normalize_rel_path(prefix)))
                {
                    directly_hit.insert(id.clone());
                }
            }
        }
        // Build reverse adjacency list: dep -> reverse dependents.
        let mut rev: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (id, node) in &self.nodes {
            for dep in &node.deps {
                rev.entry(dep.as_str()).or_default().push(id.as_str());
            }
        }
        let mut affected = BTreeSet::new();
        let mut queue: VecDeque<String> = directly_hit.into_iter().collect();
        while let Some(id) = queue.pop_front() {
            if !affected.insert(id.clone()) {
                continue;
            }
            if let Some(dependents) = rev.get(id.as_str()) {
                for &dep in dependents {
                    queue.push_back(dep.to_owned());
                }
            }
        }
        affected
    }

    /// Resolves the [`TargetInputSpec`] and canonical input digest for every
    /// target in the graph at `commit` in `checkout`. Fails closed if any
    /// target's subtree OIDs cannot be resolved from Git.
    pub fn compute_all_target_digests(
        &self,
        checkout: &Path,
        repo_identity: &str,
        commit: &str,
        toolchain_fingerprint: &str,
        command_args: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        let mut oid_cache: BTreeMap<String, String> = BTreeMap::new();
        let mut out = BTreeMap::new();
        for target_id in self.nodes.keys() {
            let paths = self.dependency_paths(target_id)?;
            let mut subtree_oids = BTreeMap::new();
            for rel in paths {
                let oid = if let Some(cached) = oid_cache.get(&rel) {
                    cached.clone()
                } else {
                    let resolved = resolve_subtree_oid(checkout, commit, &rel)?;
                    oid_cache.insert(rel.clone(), resolved.clone());
                    resolved
                };
                subtree_oids.insert(rel, oid);
            }
            let spec = TargetInputSpec {
                repo_identity: repo_identity.to_owned(),
                target_id: target_id.clone(),
                toolchain_fingerprint: toolchain_fingerprint.to_owned(),
                command_args: command_args.to_vec(),
                subtree_oids,
                env_fingerprint: BTreeMap::new(),
            };
            let digest = compute_input_digest(&spec)?;
            out.insert(target_id.clone(), digest);
        }
        Ok(out)
    }
}

fn normalize_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_matches('/')
        .to_owned()
}

fn path_matches_prefix(file: &str, prefix: &str) -> bool {
    if prefix.is_empty() || prefix == "." {
        return true;
    }
    file == prefix
        || file
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static GIT_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Waylode Test")
            .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
            .env("GIT_COMMITTER_NAME", "Waylode Test")
            .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn compute_input_digest_fails_closed_on_missing_or_invalid_inputs() {
        let valid_oid = "a".repeat(40);
        let base = TargetInputSpec {
            repo_identity: "local:/tmp/repo/.git".into(),
            target_id: "pkg-a".into(),
            toolchain_fingerprint: "rustc 1.100.0".into(),
            command_args: vec!["cargo".into(), "test".into()],
            subtree_oids: BTreeMap::from([("packages/a".into(), valid_oid.clone())]),
            env_fingerprint: BTreeMap::new(),
        };
        let d1 = compute_input_digest(&base).expect("valid digest");
        assert_eq!(d1.len(), 64);

        // Empty toolchain fails closed.
        let mut missing_tc = base.clone();
        missing_tc.toolchain_fingerprint.clear();
        assert!(compute_input_digest(&missing_tc).is_err());

        // Empty subtree OIDs fails closed.
        let mut empty_oids = base.clone();
        empty_oids.subtree_oids.clear();
        assert!(compute_input_digest(&empty_oids).is_err());

        // Non-full OID fails closed.
        let mut short_oid = base.clone();
        short_oid
            .subtree_oids
            .insert("packages/a".into(), "abc123".into());
        assert!(compute_input_digest(&short_oid).is_err());

        // Changing command args changes digest.
        let mut diff_args = base.clone();
        diff_args.command_args.push("--release".into());
        assert_ne!(compute_input_digest(&diff_args).expect("diff args"), d1);
    }

    #[test]
    fn editing_one_package_invalidates_only_it_and_reverse_dependents() {
        let seq = GIT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let repo =
            std::env::temp_dir().join(format!("waylode-digest-graph-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join("packages/a")).unwrap();
        fs::create_dir_all(repo.join("packages/b")).unwrap();
        fs::create_dir_all(repo.join("packages/c")).unwrap();

        run_git(&repo, &["init"]);
        crate::test_support::trust_repo(&repo);
        run_git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("packages/a/lib.rs"), "pub fn a() -> u32 { 1 }\n").unwrap();
        fs::write(repo.join("packages/b/lib.rs"), "pub fn b() -> u32 { 2 }\n").unwrap();
        fs::write(repo.join("packages/c/lib.rs"), "pub fn c() -> u32 { 3 }\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "initial"]);
        let c1 = run_git(&repo, &["rev-parse", "HEAD"]);

        // Dependency graph: c depends on a; b is unrelated.
        let graph = PackageGraph::new([
            PackageNode {
                target_id: "pkg-a".into(),
                paths: vec!["packages/a".into()],
                deps: vec![],
            },
            PackageNode {
                target_id: "pkg-b".into(),
                paths: vec!["packages/b".into()],
                deps: vec![],
            },
            PackageNode {
                target_id: "pkg-c".into(),
                paths: vec!["packages/c".into()],
                deps: vec!["pkg-a".into()],
            },
        ]);

        let d1 = graph
            .compute_all_target_digests(
                &repo,
                "local:/tmp/repo/.git",
                &c1,
                "rustc 1.100.0",
                &["cargo".into(), "test".into()],
            )
            .expect("digests at c1");

        // Edit only packages/a/lib.rs.
        fs::write(repo.join("packages/a/lib.rs"), "pub fn a() -> u32 { 42 }\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "edit pkg-a"]);
        let c2 = run_git(&repo, &["rev-parse", "HEAD"]);

        let affected = graph.affected_targets(&["packages/a/lib.rs"]);
        assert!(affected.contains("pkg-a"));
        assert!(affected.contains("pkg-c"));
        assert!(!affected.contains("pkg-b"));

        let d2 = graph
            .compute_all_target_digests(
                &repo,
                "local:/tmp/repo/.git",
                &c2,
                "rustc 1.100.0",
                &["cargo".into(), "test".into()],
            )
            .expect("digests at c2");

        assert_ne!(d1["pkg-a"], d2["pkg-a"], "pkg-a digest must change");
        assert_ne!(
            d1["pkg-c"], d2["pkg-c"],
            "reverse dependent pkg-c digest must change"
        );
        assert_eq!(
            d1["pkg-b"], d2["pkg-b"],
            "unrelated pkg-b digest must remain cached"
        );

        let _ = fs::remove_dir_all(&repo);
    }
}
