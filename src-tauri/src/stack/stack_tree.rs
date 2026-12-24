// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Persisted parent relationship stored per branch in local git config
/// (`branch.<name>.waylodeParent` and `branch.<name>.waylodeBaseOid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackBranchMeta {
    pub parent_branch: String,
    pub base_oid: Option<String>,
    /// Saved while several branches were on its commit and this one was not known
    /// to be the branch. It says where that commit was cut, and nothing more.
    pub one_of_several: bool,
}

/// Parsed local stack config: parented branch metadata and all recorded base OIDs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedStackConfig {
    pub parents: HashMap<String, StackBranchMeta>,
    pub base_oids: HashMap<String, String>,
}

const WAYLODE_PARENT_VAR: &str = "waylodeparent";
const WAYLODE_BASE_OID_VAR: &str = "waylodebaseoid";

/// Extracts `branch -> StackBranchMeta` from a git config key/value map
/// (such as `config_snapshot`). Section/variable names are matched
/// case-insensitively because `git config --list` lowercases them while
/// preserving subsection case (`branch.<name>.waylodeParent`).
pub fn parse_stack_metadata_from_config(
    entries: &HashMap<String, String>,
) -> HashMap<String, StackBranchMeta> {
    parse_stack_metadata_with_bases(entries).parents
}

/// Extracts parented stack metadata and all base OIDs from a git config map.
pub fn parse_stack_metadata_with_bases(entries: &HashMap<String, String>) -> ParsedStackConfig {
    let mut parents_raw: HashMap<String, String> = HashMap::new();
    let mut base_oids: HashMap<String, String> = HashMap::new();
    for (key, value) in entries {
        let Some(rest) = key.strip_prefix("branch.") else {
            continue;
        };
        let Some((branch, var)) = rest.rsplit_once('.') else {
            continue;
        };
        if branch.is_empty() {
            continue;
        }
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        if var.eq_ignore_ascii_case(WAYLODE_PARENT_VAR) {
            parents_raw.insert(branch.to_string(), trimmed.to_string());
        } else if var.eq_ignore_ascii_case(WAYLODE_BASE_OID_VAR) {
            base_oids.insert(branch.to_string(), trimmed.to_string());
        }
    }
    let mut parents = HashMap::with_capacity(parents_raw.len());
    for (branch, parent_branch) in parents_raw {
        let base_oid = base_oids.get(&branch).cloned();
        parents.insert(
            branch,
            StackBranchMeta {
                parent_branch,
                base_oid,
                one_of_several: false,
            },
        );
    }
    ParsedStackConfig { parents, base_oids }
}

/// Parses NUL-delimited `git config --list -z` stdout bytes (last value wins)
/// into [`ParsedStackConfig`].
pub fn parse_stack_config_bytes(bytes: &[u8]) -> ParsedStackConfig {
    let text = String::from_utf8_lossy(bytes);
    let mut raw = HashMap::new();
    for entry in text.split('\0').filter(|entry| !entry.is_empty()) {
        match entry.split_once('\n') {
            Some((key, value)) => {
                raw.insert(key.to_string(), value.to_string());
            }
            None => {
                raw.insert(entry.to_string(), String::new());
            }
        }
    }
    parse_stack_metadata_with_bases(&raw)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackedBranchNode {
    pub branch_name: String,
    pub tip_commit_id: String,
    pub parent_branch_name: Option<String>,
    pub child_branch_names: Vec<String>,
    pub commit_count_ahead_of_parent: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchAncestryChain {
    pub current_branch: String,
    pub root_branch: String,           // Typically "main" or "master"
    pub breadcrumb_chain: Vec<String>, // e.g. ["main", "feat-auth", "feat-oauth-google"]
}

/// Everything the Stack page renders in one IPC round trip. The backend owns
/// ground truth here: `default_branch` is resolved from the primary remote's
/// HEAD inside `list_branches`, never from a frontend guess, and `breadcrumb`
/// is the ancestry trail of the checked-out branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StackHierarchyPayload {
    pub nodes: Vec<StackedBranchNode>,
    pub default_branch: String,
    pub breadcrumb: BranchAncestryChain,
    /// Branches left parentless because the first-parent repair pass ran out
    /// of budget (commit cap or deadline) or failed, not because they sit on
    /// no other tip: an unanswered question, never reported as an answer.
    /// `default` keeps payloads from before the field deserializable.
    #[serde(default)]
    pub unresolved_branches: usize,
    /// True when the repair pass was cut short, so `unresolved_branches` may
    /// hide branches whose real base the pass did not reach.
    #[serde(default)]
    pub walk_incomplete: bool,
}

pub struct StackTreeEngine;

/// First-parent walk ceiling: far beyond any real stacked-branch depth, and
/// turns a pathological history into bounded work instead of an unbounded one.
const MAX_FIRST_PARENT_WALK: usize = 100_000;

fn persisted_parent_is_valid<'a>(
    branch_name: &str,
    default_branch: &str,
    branch_tips: &HashMap<String, String>,
    persisted_meta: &'a HashMap<String, StackBranchMeta>,
) -> Option<&'a StackBranchMeta> {
    let meta = persisted_meta.get(branch_name)?;
    let parent = meta.parent_branch.as_str();
    if parent == branch_name || !branch_tips.contains_key(parent) {
        return None;
    }
    // Reject cycles in persisted parent edges so a corrupted config falls back
    // to git history instead of looping.
    let mut seen: HashSet<&str> = HashSet::new();
    seen.insert(branch_name);
    let mut cur = parent;
    while seen.insert(cur) {
        if cur == default_branch {
            return Some(meta);
        }
        let Some(next_meta) = persisted_meta.get(cur) else {
            return Some(meta);
        };
        let next = next_meta.parent_branch.as_str();
        if !branch_tips.contains_key(next) {
            return Some(meta);
        }
        cur = next;
    }
    None
}

/// Whether `branch` sits on `on`, directly or over others, going by `parents`.
fn sits_on(parents: &HashMap<&str, &str>, branch: &str, on: &str) -> bool {
    let mut at = branch;
    for _ in 0..=parents.len() {
        if at == on {
            return true;
        }
        match parents.get(at) {
            Some(parent) => at = parent,
            None => return false,
        }
    }
    // More steps than there are branches is a loop, and nothing goes onto one.
    true
}

fn first_parent<'a>(
    commit_parents: &'a HashMap<String, Vec<String>>,
    commit: &str,
) -> Option<&'a str> {
    commit_parents.get(commit)?.first().map(String::as_str)
}

/// How many first parents the tip of each of `branches` has, as far as
/// `commit_parents` goes. Two tips on one line of history are in the right order.
fn first_parent_depths<'a>(
    branches: &[&str],
    branch_tips: &'a HashMap<String, String>,
    commit_parents: &'a HashMap<String, Vec<String>>,
) -> HashMap<&'a str, usize> {
    let mut depths: HashMap<&str, usize> = HashMap::new();
    for branch in branches {
        let mut line = Vec::new();
        let mut at = Some(branch_tips[*branch].as_str());
        while let Some(commit) = at.filter(|commit| !depths.contains_key(commit)) {
            // Known from here on, so that a loop in the input ends too.
            depths.insert(commit, 0);
            line.push(commit);
            at = first_parent(commit_parents, commit);
        }
        let mut below = at.map(|commit| depths[commit]);
        for commit in line.into_iter().rev() {
            let depth = below.map_or(0, |depth| depth + 1);
            depths.insert(commit, depth);
            below = Some(depth);
        }
    }
    depths
}

fn ahead_count_to_parent(
    tip_id: &str,
    parent_tip: &str,
    base_oid: Option<&str>,
    commit_parents: &HashMap<String, Vec<String>>,
) -> usize {
    if tip_id == parent_tip || base_oid == Some(tip_id) {
        return 0;
    }
    let mut current: &str = tip_id;
    let mut count = 0usize;
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(current);
    for _ in 0..MAX_FIRST_PARENT_WALK {
        let Some(parents) = commit_parents.get(current) else {
            return 0;
        };
        let Some(first_parent) = parents.first() else {
            return 0;
        };
        if !visited.insert(first_parent.as_str()) {
            return 0;
        }
        count += 1;
        if first_parent == parent_tip || base_oid == Some(first_parent.as_str()) {
            return count;
        }
        current = first_parent.as_str();
    }
    0
}

impl StackTreeEngine {
    /// Computes stacked branch hierarchies based on merge base and branch heads.
    ///
    /// Branch-tip lookups along each first-parent walk go through a
    /// prebuilt `tip -> owning branch` index instead of scanning every branch
    /// tip at every step, turning the per-branch cost from O(depth × branches)
    /// into O(depth + tips). Ties resolve deterministically: the default
    /// branch wins, otherwise the lexicographically smallest name — where the
    /// old scan depended on HashMap iteration order.
    ///
    /// Following the parents from any branch always ends.
    pub fn build_stack_hierarchy(
        branch_tips: &HashMap<String, String>, // branch_name -> commit_id
        commit_parents: &HashMap<String, Vec<String>>, // commit_id -> parents
        default_branch: &str,
    ) -> Vec<StackedBranchNode> {
        Self::build_stack_hierarchy_with_metadata(
            branch_tips,
            commit_parents,
            default_branch,
            &HashMap::new(),
        )
    }

    /// Computes stacked branch hierarchies, preferring persisted parent edges
    /// (`branch.<name>.waylodeParent` / `waylodeBaseOid`) when present and valid
    /// (preventing parent amend/commit/rebase from orphaning child branches),
    /// and falling back to the first-parent walk when unset.
    pub fn build_stack_hierarchy_with_metadata(
        branch_tips: &HashMap<String, String>,
        commit_parents: &HashMap<String, Vec<String>>,
        default_branch: &str,
        persisted_meta: &HashMap<String, StackBranchMeta>,
    ) -> Vec<StackedBranchNode> {
        // A valid record is taken as it is. These never form a loop.
        let mut parents: HashMap<&str, &str> = HashMap::with_capacity(branch_tips.len());
        let mut ahead: HashMap<&str, usize> = HashMap::with_capacity(branch_tips.len());
        let mut unrecorded: Vec<&str> = Vec::new();
        for (name, tip) in branch_tips {
            if name == default_branch {
                continue;
            }
            match persisted_parent_is_valid(name, default_branch, branch_tips, persisted_meta) {
                Some(meta) => {
                    let parent = meta.parent_branch.as_str();
                    let base = meta.base_oid.as_deref();
                    let count =
                        ahead_count_to_parent(tip, &branch_tips[parent], base, commit_parents);
                    parents.insert(name, parent);
                    ahead.insert(name, count);
                }
                None => unrecorded.push(name),
            }
        }

        // The branches on each commit, so that a walk looks a commit up instead of
        // scanning every tip at every step. The first of them owns the commit: the
        // default branch, otherwise the lexicographically smallest name of those
        // that are not recorded on another one there.
        let mut on_commit: HashMap<&str, Vec<&str>> = HashMap::with_capacity(branch_tips.len());
        for (name, tip) in branch_tips {
            on_commit.entry(tip).or_default().push(name);
        }
        let mut place: HashMap<&str, usize> = HashMap::with_capacity(branch_tips.len());
        for (tip, names) in &mut on_commit {
            names.sort_by_key(|name| {
                let recorded_on = parents
                    .get(name)
                    .and_then(|parent| branch_tips.get(*parent));
                let sits_on_twin = recorded_on.is_some_and(|parent_tip| parent_tip == tip);
                (*name != default_branch, sits_on_twin, *name)
            });
            place.extend(names.iter().enumerate().map(|(at, name)| (*name, at)));
        }

        // The rest is inferred from the first-parent history: the first branch met on
        // the way down that does not itself sit on the one being placed. A record can
        // point upwards, so without that two branches could each sit on the other,
        // and with everything above them on nothing. From the top down, because then
        // it is the lower branch that passes over such a record: `feat` on `b` on a
        // backup recorded on `feat` becomes `feat` on `b`, and `b` on what is below.
        let depths = first_parent_depths(&unrecorded, branch_tips, commit_parents);
        unrecorded.sort_by_key(|name| {
            let tip = branch_tips[*name].as_str();
            let last_first = std::cmp::Reverse(place[name]);
            (std::cmp::Reverse(depths[tip]), tip, last_first)
        });
        for name in unrecorded {
            let mut commit = branch_tips[name].as_str();
            let mut visited: HashSet<&str> = HashSet::from([commit]);
            let mut count = 0usize;
            loop {
                // On its own commit only those before it: the first one owns that.
                let found = on_commit
                    .get(commit)
                    .into_iter()
                    .flatten()
                    .take_while(|other| **other != name)
                    .find(|other| !sits_on(&parents, other, name));
                if let Some(&parent) = found {
                    parents.insert(name, parent);
                    ahead.insert(name, count);
                    break;
                }
                // Exhausting the chain means no discoverable base: reporting none is
                // honest; grafting onto the default branch with the whole depth as
                // "ahead" invented hierarchy that does not exist in git.
                let Some(next) = first_parent(commit_parents, commit) else {
                    break;
                };
                if count == MAX_FIRST_PARENT_WALK || !visited.insert(next) {
                    break;
                }
                count += 1;
                commit = next;
            }
        }

        let mut names: Vec<&String> = branch_tips.keys().collect();
        names.sort();
        let mut nodes: Vec<StackedBranchNode> = names
            .into_iter()
            .map(|name| StackedBranchNode {
                branch_name: name.clone(),
                tip_commit_id: branch_tips[name].clone(),
                parent_branch_name: parents.get(name.as_str()).map(|p| (*p).to_string()),
                child_branch_names: Vec::new(),
                commit_count_ahead_of_parent: ahead.get(name.as_str()).copied().unwrap_or(0),
            })
            .collect();

        let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
        for node in &nodes {
            if let Some(ref parent) = node.parent_branch_name {
                children_map
                    .entry(parent.clone())
                    .or_default()
                    .push(node.branch_name.clone());
            }
        }
        for node in &mut nodes {
            if let Some(children) = children_map.remove(&node.branch_name) {
                node.child_branch_names = children;
            }
        }

        nodes
    }

    /// Computes breadcrumbs from default_branch down to current_branch.
    pub fn get_ancestry_breadcrumbs(
        nodes: &[StackedBranchNode],
        current_branch: &str,
    ) -> BranchAncestryChain {
        let mut chain = vec![current_branch.to_string()];
        let node_map: HashMap<&str, &StackedBranchNode> =
            nodes.iter().map(|n| (n.branch_name.as_str(), n)).collect();

        let mut visited = std::collections::HashSet::new();
        visited.insert(current_branch.to_string());

        let mut curr = current_branch;
        while let Some(node) = node_map.get(curr) {
            if let Some(ref parent) = node.parent_branch_name {
                if visited.contains(parent.as_str()) || chain.len() > 256 {
                    break;
                }
                visited.insert(parent.clone());
                chain.push(parent.clone());
                curr = parent;
            } else {
                break;
            }
        }

        chain.reverse();
        // The chain is never empty (it always starts with current_branch), so
        // an unknown branch roots at ITSELF — never at a phantom "main".
        let root = chain
            .first()
            .cloned()
            .unwrap_or_else(|| current_branch.to_string());

        BranchAncestryChain {
            current_branch: current_branch.to_string(),
            root_branch: root,
            breadcrumb_chain: chain,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backup recorded on its branch, with a name that sorts first. The branch used
    /// to be put on the backup and the backup on the branch, and neither on `main`.
    #[test]
    fn a_branch_never_sits_on_one_that_is_recorded_on_it() {
        let tips = [("main", "m"), ("bak", "b"), ("feat", "b")];
        let tips = tips.map(|(name, tip)| (name.to_string(), tip.to_string()));
        let parents = [("b", vec!["m".to_string()]), ("m", vec![])];
        let recorded = StackBranchMeta {
            parent_branch: "feat".to_string(),
            base_oid: Some("b".to_string()),
            one_of_several: false,
        };
        let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &HashMap::from(tips),
            &HashMap::from(parents.map(|(id, of)| (id.to_string(), of))),
            "main",
            &HashMap::from([("bak".to_string(), recorded)]),
        );
        let parent = |name: &str| {
            let node = nodes.iter().find(|node| node.branch_name == name);
            node.unwrap().parent_branch_name.as_deref()
        };
        assert_eq!(parent("feat"), Some("main"));
        assert_eq!(parent("bak"), Some("feat"));
    }

    /// `parents[i]` is the first parent of commit `i`; branches are on commits by
    /// number, and `recorded` are pairs of a branch and its recorded parent.
    fn tree(
        parents: &[Option<usize>],
        tips: &[(&str, usize)],
        recorded: &[(&str, &str)],
    ) -> HashMap<String, Option<String>> {
        let id = |commit: usize| format!("c{commit}");
        let mut history: HashMap<String, Vec<String>> = HashMap::new();
        for (at, on) in parents.iter().enumerate() {
            history.insert(id(at), on.iter().map(|on| id(*on)).collect());
        }
        let mut records: HashMap<String, StackBranchMeta> = HashMap::new();
        for (branch, parent) in recorded {
            let meta = StackBranchMeta {
                parent_branch: parent.to_string(),
                base_oid: None,
                one_of_several: false,
            };
            records.insert(branch.to_string(), meta);
        }
        let mut branches: HashMap<String, String> = HashMap::new();
        for (name, at) in tips {
            branches.insert(name.to_string(), id(*at));
        }
        let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &branches, &history, "main", &records,
        );
        let edge = |node: StackedBranchNode| (node.branch_name, node.parent_branch_name);
        nodes.into_iter().map(edge).collect()
    }

    /// A backup that is recorded on a branch further up used to pull everything in
    /// between into a loop: the first branch met on the way down was the backup.
    #[test]
    fn a_record_that_points_upwards_leaves_nothing_on_a_loop() {
        let line = [None, Some(0), Some(1), Some(2), Some(3)];
        let expect = |tips: &[(&str, usize)], recorded: &[(&str, &str)], want: &[(&str, &str)]| {
            let got = tree(&line, tips, recorded);
            for (branch, parent) in want {
                assert_eq!(got[*branch].as_deref(), Some(*parent), "{branch}: {got:?}");
            }
        };
        // `feat` got one more commit after its backup was made.
        expect(
            &[("main", 0), ("a", 1), ("bak", 2), ("feat", 3), ("child", 4)],
            &[("bak", "feat")],
            &[("bak", "feat"), ("feat", "a"), ("child", "feat")],
        );
        // A ring of three over three commits.
        expect(
            &[("main", 0), ("x1", 1), ("x2", 2), ("x3", 3)],
            &[("x1", "x3")],
            &[("x1", "x3"), ("x3", "x2"), ("x2", "main")],
        );
        // Recorded on a later branch of the same stack.
        expect(
            &[("main", 0), ("a", 1), ("bak", 2), ("b", 3), ("c", 4)],
            &[("bak", "c")],
            &[("bak", "c"), ("c", "b"), ("b", "a")],
        );
        // Another branch on the backup's commit is still a parent.
        expect(
            &[("main", 0), ("bak", 2), ("other", 2), ("feat", 3)],
            &[("bak", "feat")],
            &[("feat", "other"), ("other", "main")],
        );
    }

    /// Whatever is recorded: following the parents ends for every branch, and a
    /// branch with `main` in its history is placed.
    #[test]
    fn no_record_makes_a_loop() {
        let mut seed: u64 = 0x5eed;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        const NAMES: [&str; 7] = ["main", "a", "b", "c", "d", "e", "gone"];
        for case in 0..5_000 {
            let mut history = vec![None];
            for at in 1..1 + below(8) {
                let on = if below(3) == 0 { below(at) } else { at - 1 };
                history.push(Some(on));
            }
            let branches = 2 + below(5);
            let tips: Vec<(&str, usize)> = NAMES[..branches]
                .iter()
                .map(|name| (*name, below(history.len())))
                .collect();
            let mut recorded = Vec::new();
            for name in &NAMES[1..branches] {
                if below(2) == 0 {
                    recorded.push((*name, NAMES[below(NAMES.len())]));
                }
            }
            let got = tree(&history, &tips, &recorded);
            let shown = format!("{case}: {history:?} {tips:?} {recorded:?} {got:?}");
            for (branch, tip) in &tips {
                let mut at = *branch;
                for step in 0.. {
                    assert!(step <= branches, "{branch} is on a loop, {shown}");
                    let Some(parent) = got[at].as_deref() else {
                        break;
                    };
                    at = parent;
                }
                let mut line = std::iter::successors(Some(*tip), |at| history[*at]);
                if *branch != "main" && line.any(|commit| commit == tips[0].1) {
                    assert!(got[*branch].is_some(), "{branch} is on nothing, {shown}");
                }
            }
        }
    }

    /// Agent-farm shape: many long-lived stacked branches over one spine.
    /// The tip index must keep this linear-ish; the old all-tips scan per
    /// step made it O(branches x depth x branches).
    #[test]
    fn deep_wide_stack_hierarchies_resolve_correctly() {
        const BRANCHES: usize = 200;
        const DEPTH: usize = 50;

        let mut branch_tips = HashMap::new();
        branch_tips.insert("main".to_string(), "s0".to_string());
        let mut commit_parents: HashMap<String, Vec<String>> = HashMap::new();
        commit_parents.insert("s0".to_string(), vec![]);

        // Spine s0 <- s1 <- ... <- s_DEPTH
        for i in 1..=DEPTH {
            commit_parents.insert(format!("s{i}"), vec![format!("s{}", i - 1)]);
        }
        branch_tips.insert("trunk".to_string(), format!("s{DEPTH}"));

        // Each stacked branch grows ON TOP of trunk's tip (the realistic
        // stacked-branch shape), so its downward walk meets the trunk tip.
        for b in 0..BRANCHES {
            let mut prev = format!("s{DEPTH}");
            for d in 1..=3 {
                let id = format!("b{b}_d{d}");
                commit_parents.insert(id.clone(), vec![prev]);
                prev = id;
            }
            branch_tips.insert(format!("feat/{b}"), prev);
        }

        // feat/N's walk: b_d3 -> b_d2 -> b_d1 -> s{DEPTH} == trunk's tip,
        // so parent = trunk with exactly its own three commits ahead.
        let nodes = StackTreeEngine::build_stack_hierarchy(&branch_tips, &commit_parents, "main");
        assert_eq!(nodes.len(), BRANCHES + 2);
        for b in 0..BRANCHES {
            let node = nodes
                .iter()
                .find(|n| n.branch_name == format!("feat/{b}"))
                .unwrap();
            assert_eq!(node.parent_branch_name.as_deref(), Some("trunk"));
            assert_eq!(node.commit_count_ahead_of_parent, 3, "feat/{b} ahead-count");
        }
        // trunk's own first-parent walk lands on main's literal tip (s0),
        // so its base is discovered, not grafted: exactly DEPTH commits ahead.
        let trunk = nodes.iter().find(|n| n.branch_name == "trunk").unwrap();
        assert_eq!(trunk.parent_branch_name.as_deref(), Some("main"));
        assert_eq!(trunk.commit_count_ahead_of_parent, DEPTH);
    }

    #[test]
    fn test_stack_hierarchy_building() {
        let mut branch_tips = HashMap::new();
        branch_tips.insert("main".to_string(), "c0".to_string());
        branch_tips.insert("feat-auth".to_string(), "c1".to_string());
        branch_tips.insert("feat-oauth".to_string(), "c2".to_string());

        let mut commit_parents = HashMap::new();
        commit_parents.insert("c2".to_string(), vec!["c1".to_string()]);
        commit_parents.insert("c1".to_string(), vec!["c0".to_string()]);
        commit_parents.insert("c0".to_string(), vec![]);

        let nodes = StackTreeEngine::build_stack_hierarchy(&branch_tips, &commit_parents, "main");
        assert_eq!(nodes.len(), 3);

        let oauth = nodes
            .iter()
            .find(|n| n.branch_name == "feat-oauth")
            .unwrap();
        assert_eq!(oauth.parent_branch_name.as_deref(), Some("feat-auth"));
        let auth = nodes.iter().find(|n| n.branch_name == "feat-auth").unwrap();
        assert!(auth.child_branch_names.contains(&"feat-oauth".to_string()));

        let breadcrumbs = StackTreeEngine::get_ancestry_breadcrumbs(&nodes, "feat-oauth");
        assert_eq!(
            breadcrumbs.breadcrumb_chain,
            vec!["main", "feat-auth", "feat-oauth"]
        );
    }

    #[test]
    fn test_cyclic_parent_pointers_do_not_loop() {
        let cyclic = vec![
            StackedBranchNode {
                branch_name: "feat-a".into(),
                tip_commit_id: "c1".into(),
                parent_branch_name: Some("feat-b".into()),
                child_branch_names: vec!["feat-b".into()],
                commit_count_ahead_of_parent: 1,
            },
            StackedBranchNode {
                branch_name: "feat-b".into(),
                tip_commit_id: "c2".into(),
                parent_branch_name: Some("feat-a".into()),
                child_branch_names: vec!["feat-a".into()],
                commit_count_ahead_of_parent: 1,
            },
        ];
        let chain = StackTreeEngine::get_ancestry_breadcrumbs(&cyclic, "feat-a");
        assert!(chain.breadcrumb_chain.len() <= 3);
        assert!(chain.breadcrumb_chain.contains(&"feat-a".to_string()));
    }

    /// Regression (audit H1-stack): a branch whose first-parent chain never
    /// lands on another branch's literal tip must NOT be grafted onto the
    /// default branch with its full depth as an invented ahead-count.
    #[test]
    fn fork_off_mid_history_is_not_fabricated_onto_default_branch() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "m9".to_string());
        tips.insert("feat-x".to_string(), "f5".to_string());

        let mut parents = HashMap::new();
        // feat-x descends f5 -> f4 -> ... -> r0; no tip sits on that chain.
        parents.insert("f5".to_string(), vec!["f4".to_string()]);
        parents.insert("f4".to_string(), vec!["f3".to_string()]);
        parents.insert("f3".to_string(), vec!["r0".to_string()]);
        // main lives on a separate line entirely.
        parents.insert("m9".to_string(), vec!["m8".to_string()]);

        let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let x = nodes.iter().find(|n| n.branch_name == "feat-x").unwrap();
        assert_eq!(
            x.parent_branch_name, None,
            "no real base means no claimed base"
        );
        assert_eq!(x.commit_count_ahead_of_parent, 0);
        // And the default branch must not silently grow this orphan as a child.
        let m = nodes.iter().find(|n| n.branch_name == "main").unwrap();
        assert!(
            !m.child_branch_names.contains(&"feat-x".to_string()),
            "fabricated hierarchy leaked into child list"
        );
    }

    /// The walk must stay linear per branch even when another tip never
    /// appears: a long unbranched history cannot degrade into repeated
    /// whole-map scans.
    #[test]
    fn deep_unbranched_history_walks_bounded_and_reports_no_base() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "n50000".to_string());
        tips.insert("orphan".to_string(), "o1".to_string());

        let mut parents = HashMap::new();
        parents.insert("o1".to_string(), vec!["o0".to_string()]);
        for i in 1..=50_000usize {
            parents.insert(format!("n{i}"), vec![format!("n{}", i - 1)]);
        }

        let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let o = nodes.iter().find(|n| n.branch_name == "orphan").unwrap();
        assert_eq!(o.parent_branch_name, None);
        assert_eq!(o.commit_count_ahead_of_parent, 0);
    }

    /// Regression (audit twin-tip): two branches sitting on the SAME commit
    /// must discover each other. The walk only consulted tip_owner on
    // first-parent steps, never at the starting tip, so the twin walked PAST
    // its sibling and reported a grandparent base with an inflated count.
    #[test]
    fn twin_branches_on_one_commit_report_each_other_at_zero_ahead() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "c0".to_string());
        tips.insert("feat-a".to_string(), "c1".to_string());
        tips.insert("feat-b".to_string(), "c1".to_string());

        let mut parents = HashMap::new();
        parents.insert("c1".to_string(), vec!["c0".to_string()]);
        parents.insert("c0".to_string(), vec![]);

        let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let b = nodes.iter().find(|n| n.branch_name == "feat-b").unwrap();
        assert_eq!(
            b.parent_branch_name.as_deref(),
            Some("feat-a"),
            "the lexicographically-larger twin must stack on its sibling"
        );
        assert_eq!(b.commit_count_ahead_of_parent, 0);
    }

    /// The default branch wins a shared-tip tie even against a smaller name.
    #[test]
    fn default_branch_wins_a_shared_tip_tie() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "c0".to_string());
        tips.insert("aaa".to_string(), "c0".to_string());

        let mut parents = HashMap::new();
        parents.insert("c0".to_string(), vec![]);

        let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let aaa = nodes.iter().find(|n| n.branch_name == "aaa").unwrap();
        assert_eq!(
            aaa.parent_branch_name.as_deref(),
            Some("main"),
            "shared tip must resolve to the default branch as owner"
        );
        assert_eq!(aaa.commit_count_ahead_of_parent, 0);
    }

    /// A merge commit on the first-parent chain counts ONE step: ahead-count
    /// is first-parent edges walked, not total ancestry.
    #[test]
    fn merge_commit_on_chain_counts_a_single_first_parent_step() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "m0".to_string());
        tips.insert("feat".to_string(), "mg".to_string());

        let mut parents = HashMap::new();
        // feat tip is itself a merge of side-work; first parent is main's tip.
        parents.insert("mg".to_string(), vec!["m0".to_string(), "side".to_string()]);
        parents.insert("side".to_string(), vec!["m0".to_string()]);
        parents.insert("m0".to_string(), vec![]);

        let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let f = nodes.iter().find(|n| n.branch_name == "feat").unwrap();
        assert_eq!(f.parent_branch_name.as_deref(), Some("main"));
        assert_eq!(
            f.commit_count_ahead_of_parent, 1,
            "one first-parent edge from mg to m0"
        );
    }

    /// Octopus merges keep only the first parent for stacking purposes.
    #[test]
    fn octopus_merge_walks_only_the_first_parent() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "r0".to_string());
        tips.insert("feat".to_string(), "oct".to_string());

        let mut parents = HashMap::new();
        parents.insert(
            "oct".to_string(),
            vec!["mid".to_string(), "s1".to_string(), "s2".to_string()],
        );
        parents.insert("mid".to_string(), vec!["r0".to_string()]);
        parents.insert("s1".to_string(), vec![]);
        parents.insert("s2".to_string(), vec![]);
        parents.insert("r0".to_string(), vec![]);

        let nodes = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let f = nodes.iter().find(|n| n.branch_name == "feat").unwrap();
        assert_eq!(f.parent_branch_name.as_deref(), Some("main"));
        assert_eq!(f.commit_count_ahead_of_parent, 2);
    }

    /// An unknown current branch roots the breadcrumb at ITSELF, not at the
    /// literal string "main": master/trunk repos must never see a phantom
    /// main injected by the fallback.
    #[test]
    fn breadcrumb_for_unknown_branch_roots_at_itself() {
        let nodes = Vec::new();
        let chain = StackTreeEngine::get_ancestry_breadcrumbs(&nodes, "ghost");
        assert_eq!(chain.breadcrumb_chain, vec!["ghost"]);
        assert_eq!(chain.root_branch, "ghost");
    }

    /// Branch iteration order comes from a HashMap, so identical inputs used
    /// to produce differently-ordered output (and child lists) run to run.
    #[test]
    fn output_is_deterministic_across_runs() {
        let build = || {
            let mut tips = HashMap::new();
            for name in ["zeta", "alpha", "main", "mid"] {
                tips.insert(name.to_string(), format!("tip-{name}"));
            }
            let mut parents = HashMap::new();
            parents.insert("tip-mid".to_string(), vec!["tip-main".to_string()]);
            parents.insert("tip-alpha".to_string(), vec!["tip-main".to_string()]);
            StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main")
        };
        let a = build();
        let b = build();
        assert_eq!(a, b, "same input must give byte-identical output");
    }

    #[test]
    fn persisted_parent_retains_child_when_parent_is_amended_or_rebased() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "m1".to_string());
        // Parent was amended from p1 -> p1_amended, so p1 is no longer parent's tip.
        tips.insert("feat-parent".to_string(), "p1_amended".to_string());
        // Child still sits on top of the pre-amend commit p1 -> c1 -> c2.
        tips.insert("feat-child".to_string(), "c2".to_string());

        let mut parents = HashMap::new();
        parents.insert("m1".to_string(), vec![]);
        parents.insert("p1_amended".to_string(), vec!["m1".to_string()]);
        parents.insert("p1".to_string(), vec!["m1".to_string()]);
        parents.insert("c1".to_string(), vec!["p1".to_string()]);
        parents.insert("c2".to_string(), vec!["c1".to_string()]);

        // Without persisted metadata, feat-child falls back onto main (or misses feat-parent).
        let unpersisted = StackTreeEngine::build_stack_hierarchy(&tips, &parents, "main");
        let child_without = unpersisted
            .iter()
            .find(|n| n.branch_name == "feat-child")
            .unwrap();
        assert_eq!(child_without.parent_branch_name.as_deref(), Some("main"));

        // With persisted metadata, feat-child stays stacked on feat-parent with exact ahead count 2.
        let mut persisted = HashMap::new();
        persisted.insert(
            "feat-parent".to_string(),
            StackBranchMeta {
                parent_branch: "main".to_string(),
                base_oid: Some("m1".to_string()),
                one_of_several: false,
            },
        );
        persisted.insert(
            "feat-child".to_string(),
            StackBranchMeta {
                parent_branch: "feat-parent".to_string(),
                base_oid: Some("p1".to_string()),
                one_of_several: false,
            },
        );
        let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &tips, &parents, "main", &persisted,
        );
        let child = nodes
            .iter()
            .find(|n| n.branch_name == "feat-child")
            .unwrap();
        assert_eq!(child.parent_branch_name.as_deref(), Some("feat-parent"));
        assert_eq!(child.commit_count_ahead_of_parent, 2);

        let parent = nodes
            .iter()
            .find(|n| n.branch_name == "feat-parent")
            .unwrap();
        assert_eq!(parent.child_branch_names, vec!["feat-child".to_string()]);
    }

    #[test]
    fn persisted_metadata_ignores_deleted_or_cyclic_parent_and_falls_back() {
        let mut tips = HashMap::new();
        tips.insert("main".to_string(), "m0".to_string());
        tips.insert("feat-a".to_string(), "a1".to_string());
        tips.insert("feat-b".to_string(), "b1".to_string());

        let mut parents = HashMap::new();
        parents.insert("m0".to_string(), vec![]);
        parents.insert("a1".to_string(), vec!["m0".to_string()]);
        parents.insert("b1".to_string(), vec!["a1".to_string()]);

        let mut persisted = HashMap::new();
        // Deleted parent -> ignored, falls back to first-parent walk (main).
        persisted.insert(
            "feat-a".to_string(),
            StackBranchMeta {
                parent_branch: "deleted-branch".to_string(),
                base_oid: None,
                one_of_several: false,
            },
        );
        // Cyclic edge feat-b -> feat-a with feat-a -> feat-b would loop; ensure fallback still works.
        persisted.insert(
            "feat-b".to_string(),
            StackBranchMeta {
                parent_branch: "feat-a".to_string(),
                base_oid: Some("a1".to_string()),
                one_of_several: false,
            },
        );
        let nodes = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &tips, &parents, "main", &persisted,
        );
        let a = nodes.iter().find(|n| n.branch_name == "feat-a").unwrap();
        let b = nodes.iter().find(|n| n.branch_name == "feat-b").unwrap();
        assert_eq!(a.parent_branch_name.as_deref(), Some("main"));
        assert_eq!(b.parent_branch_name.as_deref(), Some("feat-a"));

        // Direct 2-cycle in persisted metadata must be rejected and fall back to history.
        persisted.insert(
            "feat-a".to_string(),
            StackBranchMeta {
                parent_branch: "feat-b".to_string(),
                base_oid: None,
                one_of_several: false,
            },
        );
        let nodes_cycle = StackTreeEngine::build_stack_hierarchy_with_metadata(
            &tips, &parents, "main", &persisted,
        );
        let a2 = nodes_cycle
            .iter()
            .find(|n| n.branch_name == "feat-a")
            .unwrap();
        assert_eq!(a2.parent_branch_name.as_deref(), Some("main"));
    }

    #[test]
    fn parse_stack_config_bytes_preserves_branch_case_and_handles_dots() {
        let raw =
            b"branch.feat/V1.2.waylodeparent\nmain\0branch.feat/V1.2.waylodebaseoid\nabc123\0";
        let parsed = parse_stack_config_bytes(raw);
        let entry = parsed.parents.get("feat/V1.2").expect("branch meta");
        assert_eq!(entry.parent_branch, "main");
        assert_eq!(entry.base_oid.as_deref(), Some("abc123"));
        assert_eq!(
            parsed.base_oids.get("feat/V1.2").map(String::as_str),
            Some("abc123")
        );
    }
}
