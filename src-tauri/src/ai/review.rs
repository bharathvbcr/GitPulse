// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A review of one diff by the model the AI features run on: the engine behind
//! "Review with AI" and behind the review of an ended agent run.
//!
//! It is advice. Nothing here approves, blocks, posts or stores anything, and
//! the request goes out through [`super::run`] like every other AI feature, so
//! the loopback consent gate and the cloud secret scan both apply to it.
//!
//! The patch is always read here, from Git or from GitHub, never taken from
//! the page. The reply is untrusted twice over (a model wrote it, about text
//! somebody else wrote): it is bounded, stripped of hidden characters, and
//! every place it names is checked against the diff the model was shown.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    append_visible_answer_retry, discovery, prompt, run, run_advisory_with_empty_retry,
    AiGeneration, Feature, Route, Turn,
};
use crate::engine::budget;
use crate::engine::git_cli::{git_text_capped, validate_repo};
use crate::engine::git_writer::is_full_oid;
use crate::engine::GitReader;
use crate::ipc_error::CommandError;

/// Findings kept from one reply.
const MAX_FINDINGS: usize = 50;
/// Characters kept of a finding's title and of its body or suggestion.
const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 4_000;
/// File names listed as not sent. The count says how many there were.
const MAX_NAMED_SKIPS: usize = 200;
/// How much of the untracked-file list is read.
const MAX_UNTRACKED_LIST_BYTES: usize = 256 * 1024;

/// What to review. The page names it; this side reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    /// Everything not committed: staged and unstaged changes to tracked files.
    WorkingTree,
    Commit {
        commit_id: String,
    },
    /// The change from one commit to another, by full object id.
    Range {
        base: String,
        head: String,
    },
    /// A pull request, as long as its head is still the one on screen.
    PullRequest {
        number: u64,
        head_oid: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiReviewSeverity {
    Critical,
    High,
    Medium,
    Low,
}

impl AiReviewSeverity {
    /// The severity a model meant. An unknown word is `Medium`: neither
    /// dropped to the bottom of the list nor raised above what was named.
    pub(crate) fn read(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" | "blocker" => Self::Critical,
            "high" | "error" | "major" => Self::High,
            "low" | "minor" | "info" | "nit" | "note" => Self::Low,
            _ => Self::Medium,
        }
    }
}

/// How exactly a finding's place was confirmed against the diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiReviewAnchor {
    /// The file and the line are both in the diff.
    Line,
    /// The file is in the diff; the line was missing or is not.
    File,
    /// No file, or one the diff does not change.
    General,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReviewFinding {
    pub id: String,
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    /// `new` or `old`: which side of the diff the lines are numbered on.
    pub side: String,
    pub severity: AiReviewSeverity,
    pub category: String,
    pub title: String,
    pub body: String,
    pub suggestion: Option<String>,
    pub anchor: AiReviewAnchor,
}

/// One finished review, with what it did not cover.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiReview {
    pub summary: String,
    pub findings: Vec<AiReviewFinding>,
    pub generation: AiGeneration,
    /// Files the model was not shown, up to a bound; `skipped_total` counts them all.
    pub skipped_files: Vec<String>,
    pub skipped_total: usize,
    /// The reply could not be read as findings. Never "no problems found".
    pub unparsed: bool,
}

/// Refuses a route that leaves this machine unless the person confirmed exactly
/// the model it goes to. The page reads Manvi's choice some time before the
/// click, so the route resolved now can be another one.
pub fn require_confirmed(route: &Route, confirmed_model: Option<&str>) -> Result<(), CommandError> {
    match route {
        Route::Manvi(manvi)
            if manvi.provider != "local" && confirmed_model != Some(manvi.model.as_str()) =>
        {
            Err(format!(
                "This would go to {} ({}), which was not confirmed. Nothing was sent. Try again to confirm it.",
                manvi.destination, manvi.model
            )
            .into())
        }
        _ => Ok(()),
    }
}

/// Reviews `target` on `route`.
pub fn review(
    repo_path: &str,
    target: &ReviewTarget,
    route: impl Into<Route>,
) -> Result<AiReview, CommandError> {
    review_patch(repo_path, read_patch(repo_path, target)?, route.into())
}

/// A patch as it was read, and what is missing from it.
#[derive(Debug, Default)]
struct Patch {
    text: String,
    /// Why the read stopped early, as a clause after "This diff".
    cut: Option<String>,
    /// Changed files whose content is not in `text`.
    left_out: Vec<String>,
}

fn read_patch(repo_path: &str, target: &ReviewTarget) -> Result<Patch, CommandError> {
    let from_git = |diff: crate::engine::git_reader::DiffPayload| Patch {
        text: diff.text,
        cut: diff.truncation_reason,
        left_out: Vec::new(),
    };
    match target {
        ReviewTarget::WorkingTree => read_working_tree(repo_path),
        ReviewTarget::Commit { commit_id } => {
            GitReader::get_commit_diff(repo_path, commit_id).map(from_git)
        }
        ReviewTarget::Range { base, head } => {
            if !is_full_oid(base) || !is_full_oid(head) {
                return Err("A range is reviewed between two full commit ids.".into());
            }
            GitReader::get_compare_diff(repo_path, base, head).map(from_git)
        }
        ReviewTarget::PullRequest { number, head_oid } => pull_request_patch(
            crate::github::fetch_pull_request_diff(repo_path, *number)?,
            head_oid,
        ),
    }
}

/// The diff GitHub answered with, only while its head is the one the person
/// was looking at.
fn pull_request_patch(
    diff: crate::github::PullRequestDiff,
    head_oid: &str,
) -> Result<Patch, CommandError> {
    if diff.head_oid.is_empty() || head_oid.is_empty() {
        return Err(
            "Couldn't tell which commit this pull request is at. Nothing was sent. Refresh it, then review again."
                .into(),
        );
    }
    if diff.head_oid != head_oid {
        return Err("This pull request has a newer commit. Refresh it, then review again.".into());
    }
    Ok(Patch {
        cut: diff
            .truncated
            .then(|| "is larger than Waylode reads in one go".to_string()),
        text: diff.patch,
        left_out: Vec::new(),
    })
}

/// Staged and unstaged changes as one patch. New files Git does not track are
/// named as left out, not sent: nobody has said they belong to the change.
fn read_working_tree(repo_path: &str) -> Result<Patch, CommandError> {
    let repo = validate_repo(repo_path)?;
    let mut patch = Patch::default();
    for args in [
        &["diff", "--cached", "--no-color", "-U3"][..],
        &["diff", "--no-color", "-U3"][..],
    ] {
        let (text, cut) = git_text_capped(&repo, args, budget::MAX_DIFF_BYTES)?;
        match cut {
            Some(reason) => {
                patch.text.push_str(&budget::drop_partial_last_line(text));
                patch.cut.get_or_insert_with(|| reason.describe());
            }
            None => patch.text.push_str(&text),
        }
    }
    let (untracked, _) = git_text_capped(
        &repo,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        MAX_UNTRACKED_LIST_BYTES,
    )?;
    // A cut listing may end mid-path; drop the partial tail entry.
    let complete = untracked.rsplit_once('\0').map_or("", |(done, _)| done);
    patch.left_out = complete
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect();
    Ok(patch)
}

fn review_patch(repo_path: &str, patch: Patch, route: Route) -> Result<AiReview, CommandError> {
    if patch.text.trim().is_empty() {
        return Err(if patch.left_out.is_empty() {
            "There are no changes to review.".into()
        } else {
            "The only changes are new files Git does not track yet. Stage them to include them."
                .into()
        });
    }
    // The text the last request carried: what the model can have an opinion on.
    let sent = RefCell::new(String::new());
    let mut generation = run_advisory_with_empty_retry("review", |retry| {
        run(Feature::Review, repo_path, route.clone(), |max_bytes| {
            let budgeted = prompt::budget_diff(&patch.text, max_bytes);
            sent.borrow_mut().clone_from(&budgeted.text);
            let mut system = prompt::review_system();
            append_visible_answer_retry(&mut system, retry);
            Ok(Turn {
                system,
                user: prompt::review_user(&budgeted.text),
                diff: budgeted,
            })
        })
    })?;
    if let Some(reason) = &patch.cut {
        generation.warnings.push(format!(
            "This diff {reason}, so the review covers only the part that was read."
        ));
    }

    let shown = changed_lines(&sent.into_inner());
    let mut left_out: Vec<String> = changed_lines(&patch.text)
        .into_keys()
        .filter(|path| !shown.contains_key(path))
        .collect();
    left_out.extend(patch.left_out);
    let skipped_total = left_out.len();
    left_out.truncate(MAX_NAMED_SKIPS);

    let Some(reply) = read_reply(&generation.text) else {
        return Ok(AiReview {
            summary: String::new(),
            findings: Vec::new(),
            generation,
            skipped_files: left_out,
            skipped_total,
            unparsed: true,
        });
    };
    let mut findings = reply.findings;
    let moved = findings
        .iter_mut()
        .map(|finding| anchor(finding, &shown))
        .filter(|moved| *moved)
        .count();
    if moved > 0 {
        generation.warnings.push(format!(
            "{moved} of the findings named a file or line that is not in the diff, so they are shown without that place."
        ));
    }
    if reply.unreadable > 0 {
        generation.warnings.push(format!(
            "{} of the findings couldn't be read and are not shown.",
            reply.unreadable
        ));
    }
    findings.sort_by(|a, b| {
        (a.severity, &a.file_path, a.start_line.unwrap_or(u32::MAX)).cmp(&(
            b.severity,
            &b.file_path,
            b.start_line.unwrap_or(u32::MAX),
        ))
    });
    if findings.len() > MAX_FINDINGS {
        generation.warnings.push(format!(
            "The model reported {} findings; the {MAX_FINDINGS} most severe are shown.",
            findings.len()
        ));
        findings.truncate(MAX_FINDINGS);
    }
    for (index, finding) in findings.iter_mut().enumerate() {
        finding.id = format!("finding-{index}");
    }
    Ok(AiReview {
        summary: reply.summary,
        findings,
        generation,
        skipped_files: left_out,
        skipped_total,
        unparsed: false,
    })
}

struct Reply {
    summary: String,
    findings: Vec<AiReviewFinding>,
    /// Entries that were not findings at all.
    unreadable: usize,
}

/// Reads the model's answer, or `None` when it is not the shape that was asked
/// for. Fences and prose around the JSON are tolerated; one bad entry does not
/// lose the others.
fn read_reply(raw: &str) -> Option<Reply> {
    let cleaned = prompt::strip_think_tags(raw);
    let text = cleaned.trim();
    let unfenced = text.trim_matches('`').trim_start_matches("json").trim();
    let between = |open: char, close: char| {
        let start = text.find(open)?;
        let end = text.rfind(close)?;
        text.get(start..=end)
    };
    let reply = [Some(text), between('{', '}'), between('[', ']')]
        .into_iter()
        .flatten()
        .filter_map(|candidate| serde_json::from_str::<Value>(candidate).ok())
        .find_map(|value| {
            let (summary, items) = match &value {
                // An empty pair of brackets inside prose or a broken object is
                // no answer: only a reply that is nothing else says "none".
                Value::Array(items) if items.is_empty() && unfenced != "[]" => return None,
                Value::Array(items) => (String::new(), items),
                Value::Object(map) => (
                    block(map.get("summary"), MAX_BODY_CHARS),
                    map.get("findings")?.as_array()?,
                ),
                _ => return None,
            };
            let findings: Vec<AiReviewFinding> = items.iter().filter_map(read_finding).collect();
            // A list in which nothing is a finding is some other answer.
            if findings.is_empty() && !items.is_empty() {
                return None;
            }
            Some(Reply {
                summary,
                unreadable: items.len() - findings.len(),
                findings,
            })
        });
    reply
}

fn read_finding(item: &Value) -> Option<AiReviewFinding> {
    let map = item.as_object()?;
    let mut title = line(map.get("title"), MAX_TITLE_CHARS);
    let body = block(map.get("body"), MAX_BODY_CHARS);
    if title.is_empty() {
        title = line(map.get("body"), MAX_TITLE_CHARS);
    }
    if title.is_empty() {
        return None;
    }
    let number = |key: &str| {
        let value = map.get(key)?;
        value
            .as_u64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
    };
    let start_line = number("start_line");
    let old = matches!(
        map.get("side").and_then(Value::as_str).map(str::trim),
        Some("old" | "left" | "deleted" | "removed")
    );
    let suggestion = block(map.get("suggestion"), MAX_BODY_CHARS);
    let path = map.get("file_path").and_then(Value::as_str).unwrap_or("");
    Some(AiReviewFinding {
        id: String::new(),
        file_path: path_of(path),
        start_line,
        end_line: start_line.map(|start| number("end_line").unwrap_or(start).max(start)),
        side: if old { "old" } else { "new" }.to_string(),
        severity: AiReviewSeverity::read(map.get("severity").and_then(Value::as_str).unwrap_or("")),
        category: line(map.get("category"), 40),
        title,
        body,
        suggestion: (!suggestion.is_empty()).then_some(suggestion),
        anchor: AiReviewAnchor::General,
    })
}

/// One line of model text: hidden characters gone, whitespace collapsed.
pub(crate) fn line(value: Option<&Value>, max: usize) -> String {
    let raw = value.and_then(Value::as_str).unwrap_or("");
    let words: Vec<&str> = raw.split_whitespace().collect();
    // `display_safe` drops whitespace with the control characters, so each
    // word is cleaned on its own.
    let cleaned: Vec<String> = words
        .iter()
        .map(|word| discovery::display_safe(word, max))
        .filter(|word| !word.is_empty())
        .collect();
    budget::truncate_chars_ellipsis(&cleaned.join(" "), max)
}

/// Several lines of model text, indentation kept.
pub(crate) fn block(value: Option<&Value>, max: usize) -> String {
    let raw = value.and_then(Value::as_str).unwrap_or("");
    let cleaned: String = raw
        .chars()
        .filter(|c| {
            matches!(c, '\n' | '\t') || !(c.is_control() || crate::alerts::text::is_hidden(*c))
        })
        .collect();
    budget::truncate_chars_ellipsis(cleaned.trim(), max)
}

/// A path as Git prints it in a diff header, without its side prefix.
fn path_of(raw: &str) -> String {
    let path = raw.trim().trim_matches('"');
    let path = path
        .strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .or_else(|| path.strip_prefix("./"))
        .unwrap_or(path);
    let shown: String = path
        .chars()
        .filter(|c| !(c.is_control() || crate::alerts::text::is_hidden(*c)))
        .collect();
    budget::truncate_chars_ellipsis(&shown, 1_024)
}

/// The line numbers one file's hunks show, on each side.
#[derive(Debug, Default)]
struct ShownLines {
    old: HashSet<u32>,
    new: HashSet<u32>,
}

/// Every file `diff` changes, with the lines its hunks show. Hunk bodies are
/// counted by their header, so a removed `-- x` line is not read as a path.
fn changed_lines(diff: &str) -> BTreeMap<String, ShownLines> {
    let mut files: BTreeMap<String, ShownLines> = BTreeMap::new();
    let mut current = String::new();
    let (mut old_no, mut new_no, mut old_left, mut new_left) = (0u32, 0u32, 0u32, 0u32);
    for text in diff.lines() {
        if old_left > 0 || new_left > 0 {
            let first = text.as_bytes().first().copied().unwrap_or(b' ');
            let (on_old, on_new) = match first {
                b'+' => (false, true),
                b'-' => (true, false),
                b' ' => (true, true),
                b'\\' => continue,
                // The text was cut inside the hunk.
                _ => {
                    (old_left, new_left) = (0, 0);
                    (false, false)
                }
            };
            if on_old || on_new {
                let shown = files.entry(current.clone()).or_default();
                if on_old {
                    shown.old.insert(old_no);
                    old_no = old_no.saturating_add(1);
                    old_left = old_left.saturating_sub(1);
                }
                if on_new {
                    shown.new.insert(new_no);
                    new_no = new_no.saturating_add(1);
                    new_left = new_left.saturating_sub(1);
                }
                continue;
            }
        }
        if let Some(rest) = text.strip_prefix("diff --git ") {
            current = path_of(rest.rsplit_once(" b/").map_or(rest, |(_, path)| path));
            files.entry(current.clone()).or_default();
        } else if let Some(rest) = text
            .strip_prefix("diff --cc ")
            .or_else(|| text.strip_prefix("diff --combined "))
        {
            current = path_of(rest);
            files.entry(current.clone()).or_default();
        } else if let Some(hunk) = text.strip_prefix("@@ -") {
            if let Some(((old_from, old_len), (new_from, new_len))) = hunk_ranges(hunk) {
                (old_no, old_left, new_no, new_left) = (old_from, old_len, new_from, new_len);
            }
        }
    }
    files
}

/// `10,3 +10,5 @@ …` as `((10, 3), (10, 5))`; a missing length is one line.
fn hunk_ranges(hunk: &str) -> Option<((u32, u32), (u32, u32))> {
    let (old, rest) = hunk.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| -> Option<(u32, u32)> {
        match text.split_once(',') {
            Some((from, len)) => Some((from.parse().ok()?, len.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    Some((range(old)?, range(new)?))
}

/// Checks a finding's place against the diff that was shown and corrects it.
/// True when it named a place that is not there.
fn anchor(finding: &mut AiReviewFinding, shown: &BTreeMap<String, ShownLines>) -> bool {
    let claimed_line = finding.start_line.take();
    let claimed_end = finding.end_line.take();
    let known = if shown.contains_key(&finding.file_path) {
        Some(finding.file_path.clone())
    } else if finding.file_path.is_empty() {
        None
    } else {
        // `assist.rs` for `src/commands/assist.rs`, when only one file ends so.
        let suffix = format!("/{}", finding.file_path);
        let mut matches = shown.keys().filter(|path| path.ends_with(&suffix));
        matches.next().filter(|_| matches.next().is_none()).cloned()
    };
    let Some(path) = known else {
        finding.anchor = AiReviewAnchor::General;
        return !finding.file_path.is_empty();
    };
    let lines = &shown[&path];
    finding.file_path = path;
    finding.anchor = AiReviewAnchor::File;
    let Some(start) = claimed_line else {
        return false;
    };
    let (named, other) = if finding.side == "old" {
        (&lines.old, ("new", &lines.new))
    } else {
        (&lines.new, ("old", &lines.old))
    };
    let on = if named.contains(&start) {
        named
    } else if other.1.contains(&start) {
        finding.side = other.0.to_string();
        other.1
    } else {
        return true;
    };
    finding.anchor = AiReviewAnchor::Line;
    finding.start_line = Some(start);
    finding.end_line = Some(claimed_end.filter(|end| on.contains(end)).unwrap_or(start));
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{ManviError, ManviRoute};
    use crate::test_support::git_in;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    type Calls = Arc<Mutex<Vec<Value>>>;

    /// A route whose model answers `text`, and every call made to it.
    fn route(provider: &'static str, text: &str) -> (Route, Calls) {
        let calls: Calls = Arc::default();
        let record = calls.clone();
        let text = text.to_string();
        let manvi = ManviRoute {
            model: "test-model".into(),
            provider,
            destination: "Claude API via Manvi".into(),
            complete: Arc::new(move |params: Value| -> Result<Value, ManviError> {
                record.lock().unwrap().push(params.clone());
                Ok(serde_json::json!({
                    "ok": true, "provider": provider, "model": "test-model",
                    "context_window": 200_000, "max_output_tokens": 4_096,
                    "text": if params["dry_run"] == true { "" } else { text.as_str() },
                    "stop_reason": "end_turn", "input_tokens": 5, "output_tokens": 5,
                }))
            }),
        };
        (Route::Manvi(manvi), calls)
    }

    fn patch(text: &str) -> Patch {
        Patch {
            text: text.to_string(),
            ..Patch::default()
        }
    }

    const DIFF: &str = "\
diff --git a/src/router.rs b/src/router.rs
--- a/src/router.rs
+++ b/src/router.rs
@@ -10,3 +10,5 @@ fn route() {
 let a = 1;
--- a/not/a/path.rs
+let new_val = 3;
+let another = 4;
+let third = 5;
 let end = 6;
";

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        write(dir.path(), "tracked.txt", "one\n");
        git_in(dir.path(), &["add", "tracked.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "seed"]);
        dir
    }

    fn write(root: &Path, name: &str, text: &str) {
        std::fs::write(root.join(name), text).unwrap();
    }

    #[test]
    fn findings_are_anchored_to_the_diff_and_sorted_by_severity() {
        let reply = r#"<think>hm</think>Here you go:
```json
{"summary": "Mostly fine.", "findings": [
  {"file_path": "router.rs", "start_line": 11, "end_line": 12, "side": "new", "severity": "medium", "title": "Right line", "body": "b"},
  {"file_path": "src/router.rs", "start_line": 999, "severity": "critical", "title": "Wrong line", "body": "b"},
  {"file_path": "src/nowhere.rs", "start_line": 5, "severity": "high", "title": "Wrong file", "body": "b"},
  {"file_path": "src/router.rs", "start_line": "11", "side": "old", "severity": "low", "title": "Old side", "body": "b"},
  "not a finding"
]}
```"#;
        let (route, _) = route("local", reply);
        let review = review_patch("/repo", patch(DIFF), route).expect("review");
        assert!(!review.unparsed);
        assert_eq!(review.summary, "Mostly fine.");
        let seen: Vec<_> = review
            .findings
            .iter()
            .map(|f| (f.title.as_str(), f.anchor, f.start_line, f.end_line))
            .collect();
        assert_eq!(
            seen,
            [
                ("Wrong line", AiReviewAnchor::File, None, None),
                ("Wrong file", AiReviewAnchor::General, None, None),
                ("Right line", AiReviewAnchor::Line, Some(11), Some(12)),
                ("Old side", AiReviewAnchor::Line, Some(11), Some(11)),
            ]
        );
        assert_eq!(review.findings[2].file_path, "src/router.rs");
        assert_eq!(review.findings[3].side, "old");
        let warnings = review.generation.warnings.join("\n");
        assert!(warnings.contains("2 of the findings named"), "{warnings}");
        assert!(
            warnings.contains("1 of the findings couldn't be read"),
            "{warnings}"
        );
    }

    #[test]
    fn a_reply_that_is_not_findings_is_unparsed_and_never_no_problems() {
        for reply in [
            "Looks good to me!",
            "{\"findings\": [{\"title\": ",
            "{\"verdict\": \"ok\"}",
            "[1, 2, 3]",
            "The loop reads `rows[]` past its end.",
            "{\"summary\": \"cut off, \"findings\": []}",
        ] {
            let (route, _) = route("local", reply);
            let review = review_patch("/repo", patch(DIFF), route).expect("review");
            assert!(review.unparsed, "{reply}");
            assert!(review.findings.is_empty(), "{reply}");
        }
        for reply in [
            "{\"summary\": \"ok\", \"findings\": []}",
            "[]",
            "```json\n[]\n```",
        ] {
            let (route, _) = route("local", reply);
            let clean = review_patch("/repo", patch(DIFF), route).expect("review");
            assert!(!clean.unparsed, "{reply}");
        }
    }

    #[test]
    fn a_flood_of_findings_is_bounded_and_hidden_characters_are_dropped() {
        let items: Vec<Value> = (0..MAX_FINDINGS + 9)
            .map(|n| serde_json::json!({"title": format!("t{n}\u{202e}\nx"), "body": "é".repeat(MAX_BODY_CHARS * 2)}))
            .collect();
        let (route, _) = route(
            "local",
            &serde_json::json!({ "findings": items }).to_string(),
        );
        let review = review_patch("/repo", patch(DIFF), route).expect("review");
        assert_eq!(review.findings.len(), MAX_FINDINGS);
        assert_eq!(review.findings[0].title, "t0 x");
        assert_eq!(review.findings[0].body.chars().count(), MAX_BODY_CHARS + 1);
        assert_eq!(review.findings[0].severity, AiReviewSeverity::Medium);
    }

    /// A GitHub token shape, assembled at run time so this file holds none.
    fn token() -> String {
        format!(
            "ghp_{}",
            concat!("aB3dE5gH7jK9mN1p", "Q3sT5vW7yZ9bC1dE3fG5")
        )
    }

    #[test]
    fn a_diff_holding_a_secret_is_not_sent_to_a_cloud_model() {
        let secret = token();
        let diff = format!(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -0,0 +1 @@\n+const T: &str = \"{secret}\";\n"
        );
        let (route, calls) = route("anthropic", "{\"findings\": []}");
        let Err(error) = review_patch("/repo", patch(&diff), route) else {
            panic!("a diff holding a secret was reviewed");
        };
        assert!(error.kind() == crate::ipc_error::IpcErrorKind::SecretScanBlocked);
        assert!(!error.message().contains(&secret));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "only the capability question was asked");
        assert!(calls[0]["dry_run"] == true);
    }

    #[test]
    fn a_route_off_this_machine_needs_the_model_that_was_confirmed() {
        let (cloud, _) = route("anthropic", "");
        assert!(require_confirmed(&cloud, None).is_err());
        assert!(require_confirmed(&cloud, Some("another-model")).is_err());
        assert!(require_confirmed(&cloud, Some("test-model")).is_ok());
        let (local, _) = route("local", "");
        assert!(require_confirmed(&local, None).is_ok());
        assert!(require_confirmed(&Route::Local(None), None).is_ok());
    }

    #[test]
    fn a_pull_request_that_moved_on_is_refused() {
        let at = |head: &str| crate::github::PullRequestDiff {
            number: 7,
            patch: DIFF.to_string(),
            truncated: false,
            total_bytes: DIFF.len(),
            head_oid: head.to_string(),
        };
        let (old, new) = ("a".repeat(40), "b".repeat(40));
        assert_eq!(pull_request_patch(at(&old), &old).unwrap().text, DIFF);
        let moved = pull_request_patch(at(&new), &old).unwrap_err();
        assert!(
            moved.message().contains("newer commit"),
            "{}",
            moved.message()
        );
        assert!(pull_request_patch(at(""), &old).is_err());
    }

    #[test]
    fn a_working_tree_review_sends_tracked_changes_and_names_the_new_files() {
        let dir = repo();
        write(dir.path(), "tracked.txt", "one\ntwo\n");
        write(dir.path(), "new.txt", "private draft\n");
        let (route, calls) = route("local", "{\"findings\": []}");
        let review = review(
            &dir.path().to_string_lossy(),
            &ReviewTarget::WorkingTree,
            route,
        )
        .expect("review");
        assert_eq!(review.skipped_files, ["new.txt"]);
        let calls = calls.lock().unwrap();
        let sent = calls[1]["user"].as_str().unwrap();
        assert!(sent.contains("+two"), "{sent}");
        assert!(
            !sent.contains("private draft") && !sent.contains("new.txt"),
            "{sent}"
        );
    }

    #[test]
    fn a_range_is_reviewed_between_full_ids_and_a_clean_tree_is_refused() {
        let dir = repo();
        let root = dir.path().to_string_lossy().to_string();
        let (route, calls) = route("local", "{\"findings\": []}");
        let short = ReviewTarget::Range {
            base: "abc1234".into(),
            head: "def5678".into(),
        };
        assert!(review(&root, &short, route.clone()).is_err());
        assert!(review(&root, &ReviewTarget::WorkingTree, route).is_err());
        assert!(calls.lock().unwrap().is_empty());
    }

    /// `diff.external` names a program. The review reads git's own diff.
    #[cfg(unix)]
    #[test]
    fn an_external_diff_program_does_not_run() {
        use std::os::unix::fs::PermissionsExt;
        let dir = repo();
        let outside = tempfile::TempDir::new().unwrap();
        let ran = outside.path().join("ran");
        let program = outside.path().join("difft");
        std::fs::write(&program, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        git_in(
            dir.path(),
            &["config", "diff.external", program.to_str().unwrap()],
        );
        crate::test_support::trust_repo(dir.path());
        write(dir.path(), "tracked.txt", "changed\n");
        let (route, calls) = route("local", "{\"findings\": []}");
        review(
            &dir.path().to_string_lossy(),
            &ReviewTarget::WorkingTree,
            route,
        )
        .expect("review");
        assert!(!ran.exists(), "the repository's diff program ran");
        assert!(calls.lock().unwrap()[1]["user"]
            .as_str()
            .unwrap()
            .contains("+changed"));
    }
}
