// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The pull requests of a stack: what a sync would do, and the table that links
//! them. Ported from `src/lib/stack/submitStack.ts` and
//! `src/lib/branches/forcePush.ts`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::text::{clause, count};
use crate::wire::{
    BranchInfo, GitHubContext, PrAction, PullRequestDetail, PullRequestInfo, StackedBranchNode,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncAction {
    Create,
    UpdateBase,
    InSync,
}

/// The remote branch a push replaces, and how many of its commits the local one
/// no longer has, as after a restack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewrites {
    pub remote: String,
    pub dropped: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanItem {
    pub branch: String,
    pub base_branch: String,
    pub depth: usize,
    pub commit_count_ahead: usize,
    pub existing_pr: Option<PullRequestInfo>,
    pub action: SyncAction,
    pub needs_push: bool,
    /// `None` when a plain push is enough.
    pub rewrites: Option<Rewrites>,
    pub suggested_title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StackPrPlan {
    pub root_branch: String,
    pub items: Vec<PlanItem>,
}

/// A pull request by its number and address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrLink {
    pub number: u64,
    pub url: String,
}

pub type Created = BTreeMap<String, PrLink>;

pub const NAV_START: &str = "<!-- waylode:stack -->";
pub const NAV_END: &str = "<!-- /waylode:stack -->";
pub const LEGACY_NAV_START: &str = "<!-- waylode:stack-nav:start -->";
pub const LEGACY_NAV_END: &str = "<!-- waylode:stack-nav:end -->";

/// Where the table stands in `text`: its start, and the end of its end marker.
fn nav_block(text: &str) -> Option<(usize, usize)> {
    let pairs = [(NAV_START, NAV_END), (LEGACY_NAV_START, LEGACY_NAV_END)];
    pairs.iter().find_map(|(open, close)| {
        let start = text.find(open)?;
        let after = start + open.len();
        let end = after + text[after..].find(close)?;
        Some((start, end + close.len()))
    })
}

fn humanize(branch: &str) -> String {
    let leaf = branch.rsplit('/').next().unwrap_or(branch);
    let words: Vec<&str> = leaf.split(['-', '_']).filter(|w| !w.is_empty()).collect();
    let spaced = words.join(" ");
    let mut chars = spaced.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => branch.to_string(),
    }
}

/// The one remote branch a forced push of a local branch replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForcePush {
    pub remote: String,
    pub branch: String,
}

/// Or why there is none. The host refuses a protected branch whatever this
/// answers; the default branch is refused here too, so nothing offers a push
/// that will not run.
pub fn plan_force_push(branch: Option<&BranchInfo>) -> Result<ForcePush, String> {
    let Some(branch) = branch.filter(|b| !b.is_remote) else {
        return Err("Check out a local branch first.".into());
    };
    let name = &branch.name;
    if branch.is_default || name == "main" || name == "master" {
        return Err(format!(
            "{name} is a protected branch, so its remote history is never rewritten."
        ));
    }
    let Some(upstream) = branch.upstream.as_deref().filter(|_| !branch.is_gone) else {
        return Err(format!(
            "{name} has no branch on a remote to replace. A plain push publishes it."
        ));
    };
    // A remote's own name may hold a slash, so the branch is what is cut off.
    let remote = upstream
        .strip_suffix(name.as_str())
        .and_then(|rest| rest.strip_suffix('/'))
        .filter(|remote| !remote.is_empty());
    let Some(remote) = remote else {
        return Err(format!(
            "{name} tracks {upstream}, a branch of another name."
        ));
    };
    if branch.behind_count == 0 {
        return Err(format!(
            "Nothing on {upstream} would be replaced. A plain push is enough."
        ));
    }
    Ok(ForcePush {
        remote: remote.into(),
        branch: name.clone(),
    })
}

pub fn is_open(pr: &PullRequestInfo) -> bool {
    !pr.state.eq_ignore_ascii_case("closed") && !pr.state.eq_ignore_ascii_case("merged")
}

/// This repository's open pull requests by branch. A fork's branch of the same
/// name is somebody else's.
pub fn pull_requests_by_head(prs: &[PullRequestInfo]) -> HashMap<&str, &PullRequestInfo> {
    let mut out = HashMap::new();
    for pr in prs {
        if !pr.head_ref.is_empty() && !pr.is_cross_repository && is_open(pr) {
            out.entry(pr.head_ref.as_str()).or_insert(pr);
        }
    }
    out
}

/// What a branch's name is judged against. An unknown part rules nothing out.
#[derive(Clone, Copy, Default)]
pub struct BranchScope<'a> {
    pub default_branch: Option<&'a str>,
    /// The remote the pull requests were read from.
    pub remote: Option<&'a str>,
}

/// `origin/feature/x` as a branch of `remote`.
fn on_remote<'a>(name: &'a str, remote: Option<&str>) -> Option<&'a str> {
    let rest = match remote {
        Some(remote) => name.strip_prefix(remote)?.strip_prefix('/')?,
        None => {
            name.split_once('/')
                .filter(|(first, _)| !first.is_empty())?
                .1
        }
    };
    Some(rest).filter(|rest| !rest.is_empty())
}

/// The open pull request of a local branch: the one its own name heads, or, for
/// a branch pushed under another name, the one its upstream heads.
///
/// An upstream alone proves little: `git switch -c part-2 origin/part-1` tracks
/// `part-1` without being its head. So it says nothing when it is the default
/// branch, when a local branch has its name, when this branch was pushed under
/// its own, or when this branch has commits the upstream lacks.
pub fn pull_request_for_branch<'a>(
    by_head: &HashMap<&str, &'a PullRequestInfo>,
    branch: &BranchInfo,
    scope: BranchScope,
    branches: &[BranchInfo],
) -> Option<&'a PullRequestInfo> {
    let upstream = branch.upstream.as_deref();
    let theirs = |up: &&str| up.ends_with(&format!("/{}", branch.name));
    if scope.remote.is_some()
        && upstream
            .filter(theirs)
            .is_some_and(|up| on_remote(up, scope.remote).is_none())
    {
        return None;
    }
    if let Some(own) = by_head.get(branch.name.as_str()) {
        return Some(own);
    }
    let full = upstream?;
    let head = on_remote(full, scope.remote)?;
    if Some(head) == scope.default_branch || branch.ahead_count > 0 {
        return None;
    }
    let pushed_as = format!("{}{}", &full[..full.len() - head.len()], branch.name);
    if branches
        .iter()
        .any(|b| b.name == head || b.name == pushed_as)
    {
        return None;
    }
    by_head.get(head).copied()
}

/// The chain from the base upward, each branch with what a sync would do to it.
/// With `target`, only that branch and what it stands on.
pub fn plan_stack_pr_chain(
    nodes: &[StackedBranchNode],
    default_branch: &str,
    branches: &[BranchInfo],
    existing: &[PullRequestInfo],
    target: Option<&str>,
) -> StackPrPlan {
    let by: HashMap<&str, &StackedBranchNode> =
        nodes.iter().map(|n| (n.branch_name.as_str(), n)).collect();
    let info: HashMap<&str, &BranchInfo> = branches.iter().map(|b| (b.name.as_str(), b)).collect();
    let prs = pull_requests_by_head(existing);
    let parent = |node: &'_ StackedBranchNode| node.parent_branch_name.clone();
    let counts =
        |n: &StackedBranchNode| n.parent_branch_name.is_some() || n.branch_name != default_branch;
    let mut ordered: Vec<&StackedBranchNode> = Vec::new();
    let mut seen = HashSet::new();
    if let Some(start) = target.and_then(|name| by.get(name)) {
        let mut at = Some(*start);
        while let Some(node) = at.filter(|n| seen.insert(n.branch_name.as_str())) {
            if counts(node) {
                ordered.push(node);
            }
            at = node
                .parent_branch_name
                .as_deref()
                .and_then(|p| by.get(p))
                .copied();
        }
        ordered.reverse();
    } else {
        let is_root = |n: &&StackedBranchNode| {
            let parent = n.parent_branch_name.as_deref();
            !parent.is_some_and(|p| by.contains_key(p))
        };
        let mut queue: VecDeque<_> = nodes.iter().filter(is_root).collect();
        while let Some(node) = queue.pop_front() {
            if !seen.insert(node.branch_name.as_str()) {
                continue;
            }
            if counts(node) {
                ordered.push(node);
            }
            let kids = node.child_branch_names.iter();
            queue.extend(kids.filter_map(|name| by.get(name.as_str()).copied()));
        }
    }
    let root_branch = ordered
        .first()
        .and_then(|n| parent(n))
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| match default_branch {
            "" => "main".into(),
            name => name.into(),
        });
    let items = ordered.iter().enumerate().map(|(at, node)| {
        let base_branch = parent(node).unwrap_or_else(|| root_branch.clone());
        let existing_pr = prs.get(node.branch_name.as_str()).map(|pr| (*pr).clone());
        let info = info.get(node.branch_name.as_str()).copied();
        let needs_push =
            info.is_none_or(|i| i.upstream.is_none() || i.is_gone || i.ahead_count > 0);
        // The same rule as every other forced push: it leaves alone a branch
        // that tracks one of another name, which is often its base.
        let forced = needs_push.then(|| plan_force_push(info).ok()).flatten();
        PlanItem {
            branch: node.branch_name.clone(),
            action: match &existing_pr {
                None => SyncAction::Create,
                Some(pr) if pr.base_ref != base_branch => SyncAction::UpdateBase,
                Some(_) => SyncAction::InSync,
            },
            base_branch,
            depth: at + 1,
            commit_count_ahead: node.commit_count_ahead_of_parent,
            needs_push,
            rewrites: forced.map(|f| Rewrites {
                remote: f.remote,
                dropped: info.map_or(0, |i| i.behind_count),
            }),
            suggested_title: match &existing_pr {
                Some(pr) => pr.title.clone(),
                None => humanize(&node.branch_name),
            },
            existing_pr,
        }
    });
    let items = items.collect();
    StackPrPlan { root_branch, items }
}

/// What the preview must say about the read its plan rests on. A read that
/// failed arrives with an empty list, which plans every branch as "create".
pub fn stack_read_note(context: Result<&GitHubContext, &str>) -> Option<String> {
    const DOUBT: &str = "A branch marked \"create PR\" may already have one.";
    let (read, reason) = match context {
        Ok(c) => {
            let first = [&c.error, &c.prs_error].into_iter().flatten();
            let reason = first.map(|e| clause(e)).find(|e| !e.is_empty());
            (c.available, reason.unwrap_or("").to_string())
        }
        Err(why) => (false, clause(why).to_string()),
    };
    if !read || !reason.is_empty() {
        let reason = if reason.is_empty() {
            reason
        } else {
            format!(": {reason}")
        };
        return Some(format!(
            "Couldn't read this repository's open pull requests{reason}. {DOUBT}"
        ));
    }
    let context = context.ok().filter(|c| c.prs_truncated)?;
    Some(format!(
        "Only {} open pull requests were read, and there are more. {DOUBT}",
        context.pull_requests.len()
    ))
}

/// The table that links the pull requests of a stack, as Markdown.
pub fn build_navigation_table(plan: &StackPrPlan, current: &str, links: &Created) -> String {
    let mut lines = vec![
        NAV_START.to_string(),
        format!("**Stack** (base: `{}`):", plan.root_branch),
        String::new(),
        "| # | Branch | Base | PR |".into(),
        "| --- | --- | --- | --- |".into(),
    ];
    for item in &plan.items {
        let here = item.branch == current;
        let existing = item.existing_pr.as_ref();
        let link = links
            .get(&item.branch)
            .map(|link| (link.number, link.url.as_str()))
            .or_else(|| existing.map(|pr| (pr.number, pr.url.as_str())))
            .filter(|(number, _)| *number != 0);
        let cell = match link {
            Some((number, "")) => format!("#{number}"),
            Some((number, url)) => format!("[#{number}]({url})"),
            None if here => "_this PR_".into(),
            None => "_pending_".into(),
        };
        let marker = if here { "**\u{2192}** " } else { "" };
        lines.push(format!(
            "| {} | {marker}`{}` | `{}` | {cell} |",
            item.depth, item.branch, item.base_branch
        ));
    }
    lines.push(NAV_END.into());
    lines.join("\n")
}

/// Puts the table into a description, in place of the one it has.
pub fn upsert_navigation(body: &str, table: &str) -> String {
    let body = body.trim();
    if let Some((start, end)) = nav_block(body) {
        let parts = [body[..start].trim_end(), table, body[end..].trim_start()];
        return parts
            .iter()
            .filter(|p| !p.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    if body.is_empty() {
        table.into()
    } else {
        format!("{body}\n\n{table}")
    }
}

/// The branches the table in a description lists, bottom first.
fn listed_branches(body: &str) -> Vec<&str> {
    let Some((start, end)) = nav_block(body) else {
        return Vec::new();
    };
    // The branch is the first name in backticks of its row; head rows have none.
    let rows = body[start..end]
        .lines()
        .filter(|line| line.starts_with("| "));
    rows.filter_map(|line| line.split('`').nth(1).filter(|n| !n.is_empty()))
        .collect()
}

/// The pull request `gh pr create` printed the address of.
pub fn created_pull_request(output: &str) -> Option<PrLink> {
    output.split_whitespace().find_map(|word| {
        let word = &word[word.find("https://")?..];
        let after = word.rfind("/pull/")? + "/pull/".len();
        let digits = word[after..]
            .chars()
            .take_while(char::is_ascii_digit)
            .count();
        let number = word[after..after + digits].parse().ok()?;
        Some(PrLink {
            number,
            url: word[..after + digits].into(),
        })
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filled {
    pub updated: usize,
    pub failed: Vec<String>,
}

/// Brings the tables up to date once every number is known: a pull request
/// opened early has "_pending_" for the ones above it.
///
/// A description without a table, or one that was cut when it was read, is left
/// alone. So is a table that goes past the top of `plan`: a sync from the middle
/// of a stack knows only the branches below it. One that fails does not stop the
/// others.
pub fn fill_stack_tables(
    plan: &StackPrPlan,
    created: &Created,
    mut read: impl FnMut(u64) -> Result<PullRequestDetail, String>,
    mut edit: impl FnMut(PrAction) -> Result<(), String>,
) -> Filled {
    let mut out = Filled::default();
    let known: HashSet<&str> = plan.items.iter().map(|i| i.branch.as_str()).collect();
    for item in &plan.items {
        let number = created.get(&item.branch).map(|link| link.number);
        let Some(number) = number.or(item.existing_pr.as_ref().map(|pr| pr.number)) else {
            continue;
        };
        let change = read(number).and_then(|detail| {
            let body = detail.body;
            if detail.body_truncated || nav_block(&body).is_none() {
                return Ok(false);
            }
            if listed_branches(&body)
                .last()
                .is_some_and(|top| !known.contains(top))
            {
                return Ok(false);
            }
            let table = build_navigation_table(plan, &item.branch, created);
            let next = upsert_navigation(&body, &table);
            if next == body.trim() {
                return Ok(false);
            }
            edit(PrAction::Edit {
                number,
                title: None,
                base: None,
                body: Some(next),
                expected_body: Some(body),
            })?;
            Ok(true)
        });
        match change {
            Ok(changed) => out.updated += usize::from(changed),
            Err(error) => out.failed.push(format!("#{number}: {error}")),
        }
    }
    out
}

/// Why the plan can't run with these choices. Asked before anything is pushed.
pub fn sync_refusal(plan: &StackPrPlan, push: bool, force: bool) -> Option<String> {
    let rewritten: Vec<&str> = plan
        .items
        .iter()
        .filter(|item| item.rewrites.is_some())
        .map(|item| item.branch.as_str())
        .collect();
    if !push || force || rewritten.is_empty() {
        return None;
    }
    let (s, them) = if rewritten.len() == 1 {
        ("s", "it")
    } else {
        ("", "them")
    };
    Some(format!(
        "Nothing was pushed or changed: {} no longer contain{s} what is on the remote, so only a force push can update {them}. Turn on the force push, or turn off pushing.",
        rewritten.join(", ")
    ))
}

/// The remote each branch is pushed to, asked before the first push. A forced
/// push names the remote it rewrites. Refusals are told together, so that one
/// round of settings answers them all.
pub fn push_remotes(
    plan: &StackPrPlan,
    mut destination: impl FnMut(&str, Option<&str>) -> Result<String, String>,
) -> Result<HashMap<String, String>, String> {
    let mut remotes = HashMap::new();
    let mut refused: Vec<String> = Vec::new();
    for item in plan.items.iter().filter(|item| item.needs_push) {
        let rewrites = item.rewrites.as_ref().map(|r| r.remote.as_str());
        match destination(&item.branch, rewrites) {
            Ok(remote) => {
                remotes.insert(item.branch.clone(), remote);
            }
            Err(error) if !refused.contains(&error) => refused.push(error),
            Err(_) => {}
        }
    }
    if refused.is_empty() {
        Ok(remotes)
    } else {
        Err(refused.join("\n\n"))
    }
}

/// The pull request a "create" item opens. `pushed_to` is the remote its branch
/// goes to; the host refuses one GitHub can't use.
pub fn create_action(
    plan: &StackPrPlan,
    item: &PlanItem,
    created: &Created,
    title: Option<&str>,
    draft: bool,
    pushed_to: Option<&str>,
) -> PrAction {
    let title = title.unwrap_or(&item.suggested_title).trim();
    let title = if title.is_empty() {
        &item.branch
    } else {
        title
    };
    let table = build_navigation_table(plan, &item.branch, created);
    PrAction::Create {
        title: title.into(),
        body: upsert_navigation("", &table),
        base: item.base_branch.clone(),
        draft,
        head: Some(item.branch.clone()),
        head_remote: pushed_to.map(Into::into),
    }
}

/// The title and message of the question before the plan's forced pushes.
pub fn describe_force_push(plan: &StackPrPlan) -> Option<(String, String)> {
    let rows: Vec<String> = plan
        .items
        .iter()
        .filter_map(|item| {
            let r = item.rewrites.as_ref()?;
            let commits = count(r.dropped, "commit");
            Some(format!(
                "{}/{}: {commits} there will be dropped",
                r.remote, item.branch
            ))
        })
        .collect();
    let count = match rows.len() {
        0 => return None,
        1 => "1 branch".to_string(),
        n => format!("{n} branches"),
    };
    let message = [
        "This replaces these remote branches with your local ones:",
        &rows.join("\n"),
        "Git refuses a push if the remote branch has work you have not fetched and seen (--force-with-lease --force-if-includes).",
    ]
    .join("\n\n");
    Some((format!("Force push {count}?"), message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::tree::tests::{branch, node};

    fn nodes() -> Vec<StackedBranchNode> {
        vec![
            node("main", None, &["feat/b1"]),
            node("feat/b1", Some("main"), &["feat/b2"]),
            node("feat/b2", Some("feat/b1"), &["feat/b3"]),
            node("feat/b3", Some("feat/b2"), &[]),
        ]
    }

    fn pr(number: u64, head: &str, base: &str) -> PullRequestInfo {
        PullRequestInfo {
            number,
            title: format!("PR {number}"),
            state: "OPEN".into(),
            head_ref: head.into(),
            base_ref: base.into(),
            url: format!("https://github.com/o/r/pull/{number}"),
            ..Default::default()
        }
    }

    fn plan(nodes: &[StackedBranchNode], prs: &[PullRequestInfo]) -> StackPrPlan {
        plan_stack_pr_chain(nodes, "main", &[], prs, None)
    }

    fn created() -> Created {
        let link = |n: u64| PrLink {
            number: n,
            url: format!("https://github.com/o/r/pull/{n}"),
        };
        (1..=3).map(|n| (format!("feat/b{n}"), link(n))).collect()
    }

    fn opened(plan: &StackPrPlan, branch: &str) -> String {
        upsert_navigation("", &build_navigation_table(plan, branch, &Created::new()))
    }

    fn detail(body: &str) -> Result<PullRequestDetail, String> {
        Ok(PullRequestDetail {
            body: body.into(),
            ..Default::default()
        })
    }

    #[test]
    fn each_branch_is_based_on_the_one_below_it() {
        let prs = [pr(101, "feat/b1", "main"), pr(102, "feat/b2", "main")];
        let p = plan(&nodes(), &prs);
        assert_eq!(p.root_branch, "main");
        let seen: Vec<_> = p
            .items
            .iter()
            .map(|i| (i.branch.as_str(), i.base_branch.as_str(), i.action))
            .collect();
        assert_eq!(
            seen,
            [
                ("feat/b1", "main", SyncAction::InSync),
                ("feat/b2", "feat/b1", SyncAction::UpdateBase),
                ("feat/b3", "feat/b2", SyncAction::Create),
            ]
        );
        let nav = build_navigation_table(&p, "feat/b2", &Created::new());
        assert!(
            nav.contains("| 1 | `feat/b1` | `main` | [#101](https://github.com/o/r/pull/101) |")
        );
        assert!(nav.contains(
            "| 2 | **\u{2192}** `feat/b2` | `feat/b1` | [#102](https://github.com/o/r/pull/102) |"
        ));
        assert!(nav.contains("| 3 | `feat/b3` | `feat/b2` | _pending_ |"));
        let merged = upsert_navigation("Implements B2.", &nav);
        assert!(merged.contains("Implements B2."));
        assert_eq!(upsert_navigation(&merged, &nav), merged);
    }

    #[test]
    fn an_upstream_alone_does_not_make_a_pull_request_the_branchs() {
        let prs = [pr(1, "part-1", "main"), pr(2, "develop", "main")];
        let by = pull_requests_by_head(&prs);
        let scope = BranchScope {
            default_branch: Some("main"),
            remote: Some("origin"),
        };
        let of = |b: &BranchInfo, all: &[BranchInfo]| {
            pull_request_for_branch(&by, b, scope, all).map(|pr| pr.number)
        };
        let mut b = branch("mine");
        b.upstream = Some("origin/part-1".into());
        assert_eq!(of(&b, &[]), Some(1));
        assert_eq!(of(&b, &[branch("part-1")]), None);
        assert_eq!(of(&b, &[branch("origin/mine")]), None);
        b.ahead_count = 1;
        assert_eq!(of(&b, &[]), None);
        let mut other = branch("develop");
        assert_eq!(of(&other, &[]), Some(2));
        other.upstream = Some("alice/develop".into());
        assert_eq!(of(&other, &[]), None);
    }

    #[test]
    fn a_forks_branch_of_the_same_name_is_not_ours() {
        let mut fork = pr(9, "feat/b1", "main");
        fork.is_cross_repository = true;
        let p = plan(&nodes(), &[fork]);
        assert_eq!(
            (p.items[0].action, &p.items[0].existing_pr),
            (SyncAction::Create, &None)
        );
    }

    #[test]
    fn a_new_pull_request_is_read_from_what_gh_printed() {
        let link = created_pull_request("https://github.com/o/r/pull/12\n").unwrap();
        assert_eq!(
            (link.number, link.url.as_str()),
            (12, "https://github.com/o/r/pull/12")
        );
        assert_eq!(created_pull_request("done"), None);
    }

    #[test]
    fn every_number_is_put_into_the_tables_opened_with_pending_ones() {
        let p = plan(&nodes(), &[]);
        let bodies = std::cell::RefCell::new(BTreeMap::from([
            (1, format!("Text\n\n{}", opened(&p, "feat/b1"))),
            (2, opened(&p, "feat/b2")),
            (3, opened(&p, "feat/b3")),
        ]));
        let before = bodies.borrow()[&1].clone();
        let run = || {
            fill_stack_tables(
                &p,
                &created(),
                |n| detail(&bodies.borrow()[&n]),
                |action| {
                    let PrAction::Edit {
                        number,
                        body,
                        expected_body,
                        ..
                    } = action
                    else {
                        panic!("only edits");
                    };
                    if number == 1 {
                        assert_eq!(expected_body.as_ref(), Some(&before));
                    }
                    bodies.borrow_mut().insert(number, body.unwrap());
                    Ok(())
                },
            )
        };
        assert_eq!(
            run(),
            Filled {
                updated: 3,
                failed: vec![]
            }
        );
        let one = bodies.borrow()[&1].clone();
        assert!(one.contains("Text") && one.contains("[#3](https://github.com/o/r/pull/3)"));
        assert!(bodies.borrow().values().all(|b| !b.contains("_pending_")));
        assert_eq!(run(), Filled::default());
    }

    #[test]
    fn a_sync_from_the_middle_cuts_no_table_short() {
        let full = plan(&nodes(), &[]);
        let middle = plan_stack_pr_chain(&nodes(), "main", &[], &[], Some("feat/b2"));
        let read = |n: u64| detail(&opened(&full, &format!("feat/b{n}")));
        let done = fill_stack_tables(&middle, &created(), read, |_| panic!("no edit"));
        assert_eq!(done, Filled::default());
        // A branch merged off the bottom is dropped.
        let above: Vec<_> = nodes()
            .into_iter()
            .filter(|n| n.branch_name != "feat/b1")
            .collect();
        let above = plan_stack_pr_chain(&above, "main", &[], &[], Some("feat/b3"));
        assert_eq!(
            fill_stack_tables(&above, &created(), read, |_| Ok(())).updated,
            2
        );
    }

    #[test]
    fn a_description_without_a_table_or_cut_is_left_alone() {
        let p = plan(&nodes(), &[]);
        let mut edits = 0;
        let done = fill_stack_tables(
            &p,
            &created(),
            |n| match n {
                1 => detail("No table"),
                n => Ok(PullRequestDetail {
                    body: opened(&p, &format!("feat/b{n}")),
                    body_truncated: n == 2,
                    ..Default::default()
                }),
            },
            |_| {
                edits += 1;
                Err("changed on GitHub".into())
            },
        );
        assert_eq!(
            done,
            Filled {
                updated: 0,
                failed: vec!["#3: changed on GitHub".into()]
            }
        );
        assert_eq!(edits, 1);
    }

    #[test]
    fn a_table_with_the_old_markers_is_replaced() {
        let p = plan(&nodes(), &[]);
        let table = build_navigation_table(&p, "feat/b1", &created());
        assert!(table.starts_with(NAV_START) && table.ends_with(NAV_END));
        let old = format!(
            "Intro paragraph.\n\n{LEGACY_NAV_START}\n| # | Branch | Base | PR |\n| --- | --- | --- | --- |\n| 1 | `feat/b1` | `main` | _this PR_ |\n{LEGACY_NAV_END}\n\nFooter notes."
        );
        let new = upsert_navigation(&old, &table);
        assert!(new.contains("Intro paragraph.") && new.contains("Footer notes."));
        assert!(!new.contains("stack-nav") && !new.contains("_pending_"));
        assert_eq!(new.matches(NAV_START).count(), 1);
    }

    #[test]
    fn the_note_is_silent_only_when_everything_was_read() {
        let read = GitHubContext {
            available: true,
            ..Default::default()
        };
        assert_eq!(stack_read_note(Ok(&read)), None);
        let down = GitHubContext {
            error: Some("rate limited.".into()),
            ..Default::default()
        };
        assert_eq!(
            stack_read_note(Ok(&down)).unwrap(),
            "Couldn't read this repository's open pull requests: rate limited. A branch marked \"create PR\" may already have one."
        );
        assert!(stack_read_note(Ok(&GitHubContext::default()))
            .unwrap()
            .contains("Couldn't read"));
        let bad = GitHubContext {
            prs_error: Some("bad JSON".into()),
            ..read.clone()
        };
        assert!(stack_read_note(Ok(&bad)).unwrap().contains("bad JSON"));
        assert!(stack_read_note(Err("offline")).unwrap().contains("offline"));
        let cut = GitHubContext {
            prs_truncated: true,
            ..read
        };
        assert!(stack_read_note(Ok(&cut))
            .unwrap()
            .contains("there are more"));
    }

    fn item(branch: &str, rewrites: Option<(&str, usize)>) -> PlanItem {
        PlanItem {
            branch: branch.into(),
            base_branch: "main".into(),
            depth: 1,
            commit_count_ahead: 1,
            existing_pr: None,
            action: SyncAction::Create,
            needs_push: true,
            rewrites: rewrites.map(|(remote, dropped)| Rewrites {
                remote: remote.into(),
                dropped,
            }),
            suggested_title: branch.into(),
        }
    }

    fn of(items: Vec<PlanItem>) -> StackPrPlan {
        StackPrPlan {
            root_branch: "main".into(),
            items,
        }
    }

    fn rewritten() -> StackPrPlan {
        of(vec![
            item("feat/a", None),
            item("feat/b", Some(("team", 1))),
            item("feat/c", Some(("origin", 3))),
        ])
    }

    #[test]
    fn a_forced_push_is_asked_for_by_name() {
        assert_eq!(describe_force_push(&of(vec![item("feat/a", None)])), None);
        let (title, message) = describe_force_push(&rewritten()).unwrap();
        assert_eq!(title, "Force push 2 branches?");
        assert!(message.contains("team/feat/b: 1 commit there will be dropped"));
        assert!(message.contains("origin/feat/c: 3 commits there will be dropped"));
        assert!(!message.contains("feat/a"));
    }

    #[test]
    fn rewritten_branches_need_the_forced_push_or_no_push() {
        let told = sync_refusal(&rewritten(), true, false).unwrap();
        assert!(told.contains("feat/b, feat/c no longer contain what"));
        assert_eq!(sync_refusal(&rewritten(), true, true), None);
        assert_eq!(sync_refusal(&rewritten(), false, false), None);
        assert_eq!(
            sync_refusal(&of(vec![item("feat/a", None)]), true, false),
            None
        );
    }

    #[test]
    fn each_pull_request_opens_from_the_remote_its_branch_goes_to() {
        let mut p = rewritten();
        p.items.push(PlanItem {
            needs_push: false,
            ..item("feat/d", None)
        });
        let mut asked = Vec::new();
        let remotes = push_remotes(&p, |branch, remote| {
            asked.push((branch.to_string(), remote.map(str::to_string)));
            Ok(remote.unwrap_or("fork").into())
        })
        .unwrap();
        let want = [
            ("feat/a", None),
            ("feat/b", Some("team")),
            ("feat/c", Some("origin")),
        ];
        assert_eq!(
            asked,
            want.map(|(b, r)| (b.to_string(), r.map(str::to_string)))
        );
        let heads: Vec<_> = p
            .items
            .iter()
            .map(|i| {
                let to = remotes.get(&i.branch).map(String::as_str);
                match create_action(&p, i, &Created::new(), None, false, to) {
                    PrAction::Create {
                        head_remote, body, ..
                    } => {
                        assert!(body.contains(NAV_START));
                        head_remote
                    }
                    PrAction::Edit { .. } => panic!("a create"),
                }
            })
            .collect();
        let want = [Some("fork"), Some("team"), Some("origin"), None];
        assert_eq!(heads, want.map(|r| r.map(str::to_string)));
    }

    #[test]
    fn refusals_are_told_together_and_the_same_one_once() {
        let p = of(["feat/a", "feat/b", "feat/c", "feat/d"]
            .map(|b| item(b, None))
            .into());
        let told = push_remotes(&p, |branch, _| match branch {
            "feat/b" => Ok("origin".into()),
            "feat/a" => Err("choose for feat/a".into()),
            _ => Err("no remotes".into()),
        });
        assert_eq!(told.unwrap_err(), "choose for feat/a\n\nno remotes");
    }

    #[test]
    fn a_rewritten_branch_is_pushed_by_force_only_to_its_own_name() {
        let mut b = branch("feat/b1");
        b.upstream = Some("origin/feat/b1".into());
        let needs = |b: &BranchInfo| {
            let p = plan_stack_pr_chain(&nodes(), "main", std::slice::from_ref(b), &[], None);
            (p.items[0].needs_push, p.items[0].rewrites.clone())
        };
        assert_eq!(needs(&b), (false, None));
        b.ahead_count = 1;
        assert_eq!(needs(&b), (true, None));
        b.behind_count = 2;
        let to = Rewrites {
            remote: "origin".into(),
            dropped: 2,
        };
        assert_eq!(needs(&b), (true, Some(to)));
        b.upstream = Some("origin/main".into());
        assert_eq!(needs(&b), (true, None));
        b.upstream = Some("my/team/feat/b1".into());
        assert_eq!(plan_force_push(Some(&b)).unwrap().remote, "my/team");
        b.is_gone = true;
        assert_eq!(needs(&b), (true, None));
        assert!(plan_force_push(Some(&branch("main")))
            .unwrap_err()
            .contains("protected"));
    }
}
