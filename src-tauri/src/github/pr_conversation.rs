// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What people wrote on one pull request: comments, reviews and inline threads.
//!
//! One GraphQL call, because whether a thread is resolved or outdated is not in
//! the REST API at all. Each section is asked for its newest entries and its
//! total, so what was left out is a number and never a guess.
//!
//! Every gap is explicit. Nothing read at all is `available: false`; a section
//! GitHub did not answer is named in `partial_sections`; entries left out set
//! `truncated`. None of them may look like a pull request nobody commented on.
//!
//! The text is untrusted: anyone who can comment wrote it.

use super::avatars::{graphql_body, graphql_error_text};
use super::{
    bounded_error, discover_github_remote, gh_unavailable_reason, markdown_cut, probe_gh_cli,
    sanitize_gh_body, sanitize_gh_title,
};
use crate::engine::git_cli::validate_repo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Entries asked of each section: the most GitHub returns in one page.
const SECTION_PAGE: usize = 100;
/// Newest comments asked of each thread, beside the one that opened it.
const THREAD_COMMENTS: usize = 30;
/// How much of one comment or review the report carries.
pub const MAX_BODY_BYTES: usize = 16 * 1024;
/// How much of the hunk above a thread the report carries. The end is kept:
/// the thread hangs off its last line.
const MAX_HUNK_BYTES: usize = 4 * 1024;
/// How much text one report carries before its oldest entries are left out.
pub const MAX_REPORT_BYTES: usize = 512 * 1024;
/// Shorter than the 30 s the frontend waits (`COMMAND_DEADLINES_MS`), so a slow
/// GitHub is reported in this module's words and not as a silent command.
const CONVERSATION_TIMEOUT: Duration = Duration::from_secs(25);

/// GitHub's own stand-in for the author of a comment whose account is gone.
const DELETED_AUTHOR: &str = "ghost";

const COMMENTS: &str = "comments";
const REVIEWS: &str = "reviews";
const THREADS: &str = "threads";

/// A comment on the pull request itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrIssueComment {
    pub id: String,
    /// `ghost` for a deleted account, as GitHub shows it.
    pub author: String,
    /// GitHub's OWNER / MEMBER / COLLABORATOR / CONTRIBUTOR / NONE.
    pub author_association: String,
    pub body: String,
    pub body_truncated: bool,
    pub created_at: String,
    pub edited: bool,
    /// Why GitHub hides it (`outdated`, `resolved`, `spam`), `hidden` when it
    /// gives no reason, and empty when it does not hide it.
    pub minimized_reason: String,
    pub url: String,
}

/// A submitted review, or the reader's own pending one. A COMMENTED review with
/// an empty body is only the envelope of its inline comments; it is kept, and
/// the view decides whether to show it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewEntry {
    pub id: String,
    pub author: String,
    /// GitHub's APPROVED / CHANGES_REQUESTED / COMMENTED / DISMISSED / PENDING.
    pub state: String,
    pub body: String,
    pub body_truncated: bool,
    /// Empty for a pending review, which has not been submitted.
    pub submitted_at: String,
    pub commit_oid: String,
    pub url: String,
}

/// One comment in an inline thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrThreadComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub body_truncated: bool,
    pub created_at: String,
    pub url: String,
}

/// An inline review thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrReviewThread {
    pub id: String,
    pub path: String,
    /// `None` for a comment on the whole file. An outdated thread has no line in
    /// the current diff, so it keeps the one it was written on.
    pub line: Option<u64>,
    pub start_line: Option<u64>,
    pub resolved: bool,
    pub outdated: bool,
    pub resolved_by: String,
    /// The end of the hunk the thread was written on.
    pub diff_hunk: String,
    /// The comment that opened the thread, then the newest ones. When
    /// `comments_total` is larger, the gap is between those two.
    pub comments: Vec<PrThreadComment>,
    pub comments_total: u64,
}

/// One pull request's conversation, oldest entry first in each section.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestConversation {
    /// False when nothing could be read, with the reason in `error`.
    pub available: bool,
    pub number: u64,
    pub comments: Vec<PrIssueComment>,
    pub comments_total: u64,
    pub reviews: Vec<PrReviewEntry>,
    pub reviews_total: u64,
    pub threads: Vec<PrReviewThread>,
    pub threads_total: u64,
    /// Counted over the threads returned: a floor when `truncated`.
    pub unresolved_threads: u64,
    /// True when an entry was left out: past a page, or past
    /// [`MAX_REPORT_BYTES`]. A cut body says so itself, in `body_truncated`.
    pub truncated: bool,
    /// Sections (`comments`, `reviews`, `threads`) GitHub did not answer in full.
    pub partial_sections: Vec<String>,
    pub error: Option<String>,
}

impl PullRequestConversation {
    /// The report for a conversation that was never read.
    pub fn unavailable(number: u64, error: String) -> Self {
        Self {
            available: false,
            number,
            comments: Vec::new(),
            comments_total: 0,
            reviews: Vec::new(),
            reviews_total: 0,
            threads: Vec::new(),
            threads_total: 0,
            unresolved_threads: 0,
            truncated: false,
            partial_sections: Vec::new(),
            error: Some(bounded_error(error)),
        }
    }
}

/// Reads the conversation of one pull request. Read-only, and never fails the
/// caller: whatever prevents the read comes back as `available: false`.
pub fn load_pull_request_conversation(repo_path: &str, number: u64) -> PullRequestConversation {
    let unavailable = |error: String| PullRequestConversation::unavailable(number, error);
    if number == 0 {
        return unavailable("Invalid pull request number".to_string());
    }
    if let Err(err) = validate_repo(repo_path) {
        return unavailable(err.into_message());
    }
    if let Some(reason) = gh_unavailable_reason(&probe_gh_cli()) {
        return unavailable(reason);
    }
    let remote = match discover_github_remote(repo_path) {
        Ok(Some(remote)) => remote,
        Ok(None) => return unavailable("No GitHub remote configured".to_string()),
        Err(err) => return unavailable(err.into_message()),
    };
    graphql_body(
        &remote,
        &pr_conversation_query(number),
        CONVERSATION_TIMEOUT,
    )
    .and_then(|body| parse_pr_conversation(number, body.as_bytes()))
    .unwrap_or_else(unavailable)
}

/// The one query. `number` is spliced in as digits: variables go through
/// `gh -f`, which sends strings, and GitHub refuses a string for an `Int!`.
///
/// `last` asks for the newest entries, returned oldest first. A thread is asked
/// for its opening comment as well, because replies mean nothing without it,
/// and only that one carries the hunk, which is the same for the whole thread.
pub fn pr_conversation_query(number: u64) -> String {
    let thread_comment = "id url author{login} body createdAt";
    format!(
        "query($owner:String!,$name:String!){{\
repository(owner:$owner,name:$name){{\
pullRequest(number:{number}){{\
comments(last:{SECTION_PAGE}){{totalCount nodes{{\
id url author{{login}} authorAssociation body createdAt lastEditedAt isMinimized minimizedReason}}}} \
reviews(last:{SECTION_PAGE}){{totalCount nodes{{\
id url author{{login}} state body submittedAt commit{{oid}}}}}} \
reviewThreads(last:{SECTION_PAGE}){{totalCount nodes{{\
id isResolved isOutdated path line startLine originalLine originalStartLine subjectType \
resolvedBy{{login}} \
opening:comments(first:1){{nodes{{{thread_comment} diffHunk}}}} \
comments(last:{THREAD_COMMENTS}){{totalCount nodes{{{thread_comment}}}}}}}}}}}}}}}"
    )
}

/// Reads GitHub's answer to [`pr_conversation_query`]. `Err` is an answer with
/// no conversation in it: not JSON, no such pull request, no access, or every
/// section refused.
pub fn parse_pr_conversation(
    number: u64,
    stdout: &[u8],
) -> Result<PullRequestConversation, String> {
    let value: Value = serde_json::from_slice(stdout)
        .map_err(|error| format!("GitHub's answer was not readable: {error}"))?;
    let reason = graphql_error_text(&value).map(|text| sanitize_gh_title(&text));
    let Some(pull) = value
        .pointer("/data/repository/pullRequest")
        .filter(|pull| pull.is_object())
    else {
        return Err(
            reason.unwrap_or_else(|| format!("GitHub has no pull request #{number} to show here"))
        );
    };

    let comments = Section::read(pull, "comments", |node| Some(issue_comment(node)));
    let reviews = Section::read(pull, "reviews", |node| Some(review_entry(node)));
    let threads = Section::read(pull, "reviewThreads", review_thread);
    if comments.missing && reviews.missing && threads.missing {
        return Err(
            reason.unwrap_or_else(|| "GitHub did not answer for this conversation".to_string())
        );
    }

    let partial_sections = [
        (COMMENTS, comments.partial()),
        (REVIEWS, reviews.partial()),
        (THREADS, threads.partial()),
    ]
    .into_iter()
    .filter(|(_, partial)| *partial)
    .map(|(name, _)| name.to_string())
    .collect();
    let mut report = PullRequestConversation {
        available: true,
        number,
        comments_total: comments.total,
        comments: comments.entries,
        reviews_total: reviews.total,
        reviews: reviews.entries,
        threads_total: threads.total,
        threads: threads.entries,
        unresolved_threads: 0,
        truncated: false,
        partial_sections,
        error: reason,
    };
    drop_oldest_past(&mut report, MAX_REPORT_BYTES);
    report.unresolved_threads = report.threads.iter().filter(|t| !t.resolved).count() as u64;
    report.truncated = (report.comments.len() as u64) < report.comments_total
        || (report.reviews.len() as u64) < report.reviews_total
        || (report.threads.len() as u64) < report.threads_total
        || report
            .threads
            .iter()
            .any(|t| (t.comments.len() as u64) < t.comments_total);
    Ok(report)
}

/// One connection of the answer.
struct Section<T> {
    entries: Vec<T>,
    total: u64,
    /// GitHub sent null (or nothing) for the whole connection.
    missing: bool,
    /// An entry came back that could not be read.
    unread: bool,
}

impl<T> Section<T> {
    /// `read` answers `None` for an entry GitHub gave only part of. A null entry
    /// is one GitHub withheld; both stay in the total.
    fn read(parent: &Value, key: &str, read: impl Fn(&Value) -> Option<T>) -> Self {
        let connection = parent.get(key);
        let Some(nodes) = connection
            .and_then(|c| c.get("nodes"))
            .and_then(Value::as_array)
        else {
            return Self {
                entries: Vec::new(),
                total: 0,
                missing: true,
                unread: false,
            };
        };
        let entries: Vec<T> = nodes
            .iter()
            .filter(|node| node.is_object())
            .filter_map(read)
            .collect();
        let total = connection
            .and_then(|c| c.get("totalCount"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .max(nodes.len() as u64);
        Self {
            unread: entries.len() < nodes.len(),
            entries,
            total,
            missing: false,
        }
    }

    fn partial(&self) -> bool {
        self.missing || self.unread
    }
}

fn raw<'a>(node: &'a Value, key: &str) -> &'a str {
    node.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Text for one line: names, states, paths and times.
fn line_text(node: &Value, key: &str) -> String {
    sanitize_gh_title(raw(node, key))
}

fn flag(node: &Value, key: &str) -> bool {
    node.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn login(node: &Value, key: &str) -> Option<String> {
    node.get(key)
        .map(|account| line_text(account, "login"))
        .filter(|login| !login.is_empty())
}

fn author(node: &Value) -> String {
    login(node, "author").unwrap_or_else(|| DELETED_AUTHOR.to_string())
}

fn body(node: &Value) -> (String, bool) {
    markdown_cut(sanitize_gh_body(raw(node, "body")), MAX_BODY_BYTES)
}

/// A link the view may offer: `https`, or nothing.
fn link(node: &Value) -> String {
    let url = line_text(node, "url");
    if url.starts_with("https://") {
        url
    } else {
        String::new()
    }
}

fn issue_comment(node: &Value) -> PrIssueComment {
    let (body, body_truncated) = body(node);
    let reason = line_text(node, "minimizedReason").to_ascii_lowercase();
    PrIssueComment {
        id: line_text(node, "id"),
        author: author(node),
        author_association: line_text(node, "authorAssociation"),
        body,
        body_truncated,
        created_at: line_text(node, "createdAt"),
        edited: !raw(node, "lastEditedAt").is_empty(),
        minimized_reason: match (flag(node, "isMinimized"), reason.is_empty()) {
            (false, _) => String::new(),
            (true, true) => "hidden".to_string(),
            (true, false) => reason,
        },
        url: link(node),
    }
}

fn review_entry(node: &Value) -> PrReviewEntry {
    let (body, body_truncated) = body(node);
    PrReviewEntry {
        id: line_text(node, "id"),
        author: author(node),
        state: line_text(node, "state"),
        body,
        body_truncated,
        submitted_at: line_text(node, "submittedAt"),
        commit_oid: node
            .get("commit")
            .map(|commit| line_text(commit, "oid"))
            .unwrap_or_default(),
        url: link(node),
    }
}

fn thread_comment(node: &Value) -> PrThreadComment {
    let (body, body_truncated) = body(node);
    PrThreadComment {
        id: line_text(node, "id"),
        author: author(node),
        body,
        body_truncated,
        created_at: line_text(node, "createdAt"),
        url: link(node),
    }
}

/// `None` when GitHub gave the thread but not its comments: an empty thread
/// would read as one nobody wrote in.
fn review_thread(node: &Value) -> Option<PrReviewThread> {
    let newest = Section::read(node, "comments", |c| Some(thread_comment(c)));
    let opening = node.pointer("/opening/nodes/0").filter(|c| c.is_object());
    if newest.missing {
        return None;
    }
    let mut comments = newest.entries;
    if let Some(opening) = opening {
        let opening = thread_comment(opening);
        if !comments.iter().any(|c| c.id == opening.id) {
            comments.insert(0, opening);
        }
    }
    if comments.is_empty() {
        return None;
    }

    let whole_file = raw(node, "subjectType").eq_ignore_ascii_case("FILE");
    let number = |key: &str| node.get(key).and_then(Value::as_u64);
    // The two pairs are never mixed: a start line in today's diff says nothing
    // about a line in the diff the thread was written on.
    let (line, start_line) = match (whole_file, number("line")) {
        (true, _) => (None, None),
        (false, Some(line)) => (Some(line), number("startLine")),
        (false, None) => (number("originalLine"), number("originalStartLine")),
    };
    Some(PrReviewThread {
        id: line_text(node, "id"),
        path: line_text(node, "path"),
        line,
        start_line,
        resolved: flag(node, "isResolved"),
        outdated: flag(node, "isOutdated"),
        resolved_by: login(node, "resolvedBy").unwrap_or_default(),
        diff_hunk: opening
            .map(|c| hunk_tail(&sanitize_gh_body(raw(c, "diffHunk"))))
            .unwrap_or_default(),
        comments_total: newest.total.max(comments.len() as u64),
        comments,
    })
}

/// The last [`MAX_HUNK_BYTES`] of a hunk, starting at a line.
fn hunk_tail(hunk: &str) -> String {
    if hunk.len() <= MAX_HUNK_BYTES {
        return hunk.to_string();
    }
    let mut start = hunk.len() - MAX_HUNK_BYTES;
    while !hunk.is_char_boundary(start) {
        start += 1;
    }
    let tail = &hunk[start..];
    // The cut line is dropped even when it was cut exactly at its start, which
    // costs one line of context. A single line longer than the cap is kept as is.
    tail.split_once('\n')
        .map_or(tail, |(_, whole)| whole)
        .to_string()
}

/// Leaves out the oldest entries, whatever section they are in, until the
/// report's text fits `max`. The newest entry always stays.
fn drop_oldest_past(report: &mut PullRequestConversation, max: usize) {
    // (when, section, index in that section, bytes). A thread is as recent as
    // its last comment.
    let mut entries: Vec<(String, &'static str, usize, usize)> = Vec::new();
    for (i, c) in report.comments.iter().enumerate() {
        let bytes = c.body.len() + c.id.len() + c.url.len() + c.author.len();
        entries.push((c.created_at.clone(), COMMENTS, i, bytes));
    }
    for (i, r) in report.reviews.iter().enumerate() {
        let bytes = r.body.len() + r.id.len() + r.url.len() + r.author.len();
        entries.push((r.submitted_at.clone(), REVIEWS, i, bytes));
    }
    for (i, t) in report.threads.iter().enumerate() {
        let written: usize = t
            .comments
            .iter()
            .map(|c| c.body.len() + c.id.len() + c.url.len() + c.author.len())
            .sum();
        let when = t.comments.iter().map(|c| c.created_at.as_str()).max();
        let bytes = written + t.id.len() + t.path.len() + t.diff_hunk.len();
        entries.push((when.unwrap_or_default().to_string(), THREADS, i, bytes));
    }
    // Timestamps from one source sort as text. No time means a pending review,
    // the reader's own and unsent, so it sorts as the newest.
    entries.sort_by(|a, b| (a.0.is_empty(), &a.0).cmp(&(b.0.is_empty(), &b.0)));

    let mut total: usize = entries.iter().map(|e| e.3).sum();
    let mut dropped: Vec<(&'static str, usize)> = Vec::new();
    for (_, section, index, bytes) in entries.iter().take(entries.len().saturating_sub(1)) {
        if total <= max {
            break;
        }
        total -= bytes;
        dropped.push((section, *index));
    }
    if dropped.is_empty() {
        return;
    }
    fn keep<T>(entries: &mut Vec<T>, section: &'static str, dropped: &[(&'static str, usize)]) {
        let mut index = 0;
        entries.retain(|_| {
            let kept = !dropped.contains(&(section, index));
            index += 1;
            kept
        });
    }
    keep(&mut report.comments, COMMENTS, &dropped);
    keep(&mut report.reviews, REVIEWS, &dropped);
    keep(&mut report.threads, THREADS, &dropped);
}
