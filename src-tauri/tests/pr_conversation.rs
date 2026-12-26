// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The conversation read's pure halves: what is asked of GitHub, and what is
//! made of each answer. No `gh` and no network.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use serde_json::{json, Value};
use waylode_lib::github::pr_conversation::{
    load_pull_request_conversation, parse_pr_conversation, pr_conversation_query,
    PullRequestConversation, MAX_BODY_BYTES, MAX_REPORT_BYTES,
};

fn parse(answer: &Value) -> Result<PullRequestConversation, String> {
    parse_pr_conversation(7, answer.to_string().as_bytes())
}

fn answer(comments: Value, reviews: Value, threads: Value) -> Value {
    json!({ "data": { "repository": { "pullRequest": {
        "comments": comments, "reviews": reviews, "reviewThreads": threads,
    } } } })
}

fn section(nodes: Vec<Value>) -> Value {
    json!({ "totalCount": nodes.len(), "nodes": nodes })
}

fn comment(id: &str, at: &str, body: &str) -> Value {
    json!({
        "id": id, "url": format!("https://github.com/o/r/pull/7#{id}"),
        "author": { "login": "octo" }, "authorAssociation": "MEMBER",
        "body": body, "createdAt": at, "lastEditedAt": null,
        "isMinimized": false, "minimizedReason": null,
    })
}

fn thread(extra: Value) -> Value {
    let opening = json!({
        "id": "c1", "url": "https://github.com/o/r/pull/7#c1",
        "author": { "login": "hubot" }, "body": "Why?",
        "createdAt": "2026-03-01T00:00:00Z", "diffHunk": "@@ -1 +1 @@\n+a",
    });
    let mut node = json!({
        "id": "t1", "isResolved": false, "isOutdated": false, "path": "src/a.rs",
        "line": 12, "startLine": 10, "originalLine": 4, "originalStartLine": 2,
        "subjectType": "LINE", "resolvedBy": null,
        "opening": { "nodes": [opening.clone()] },
        "comments": { "totalCount": 1, "nodes": [opening] },
    });
    for (key, value) in extra.as_object().expect("object") {
        node[key] = value.clone();
    }
    node
}

fn one_thread(extra: Value) -> PullRequestConversation {
    let threads = section(vec![thread(extra)]);
    parse(&answer(section(vec![]), section(vec![]), threads)).unwrap()
}

#[test]
fn the_query_names_the_number_as_digits_and_reads_only() {
    let query = pr_conversation_query(4242);
    assert!(query.starts_with("query("), "{query}");
    assert!(query.contains("pullRequest(number:4242)"), "{query}");
    assert!(!query.contains("mutation"));
    // The transport passes only these two, as strings.
    assert_eq!(query.matches('$').count(), 4, "{query}");
    assert_eq!(query.matches('{').count(), query.matches('}').count());
    assert_eq!(query.matches('(').count(), query.matches(')').count());
    for newest in [
        "comments(last:100)",
        "reviews(last:100)",
        "reviewThreads(last:100)",
    ] {
        assert!(query.contains(newest), "{newest} missing: {query}");
    }
}

#[test]
fn a_whole_conversation_is_read_field_by_field() {
    let mut edited = comment("i1", "2026-03-01T00:00:00Z", "Hello");
    edited["lastEditedAt"] = json!("2026-03-02T00:00:00Z");
    edited["isMinimized"] = json!(true);
    edited["minimizedReason"] = json!("OUTDATED");
    let review = json!({
        "id": "r1", "url": "https://github.com/o/r/pull/7#r1",
        "author": { "login": "hubot" }, "state": "CHANGES_REQUESTED", "body": "",
        "submittedAt": "2026-03-03T00:00:00Z", "commit": { "oid": "abc" },
    });
    let resolved = json!({ "isResolved": true, "resolvedBy": { "login": "octo" } });
    let report = parse(&answer(
        section(vec![edited]),
        section(vec![review]),
        section(vec![thread(resolved), thread(json!({ "id": "t2" }))]),
    ))
    .unwrap();

    assert!(report.available && !report.truncated);
    assert_eq!((report.number, &report.error), (7, &None));
    assert!(report.partial_sections.is_empty());
    let c = &report.comments[0];
    assert_eq!(
        (c.author.as_str(), c.author_association.as_str()),
        ("octo", "MEMBER")
    );
    assert!(c.edited);
    assert_eq!(c.minimized_reason, "outdated");
    let r = &report.reviews[0];
    assert_eq!(
        (r.state.as_str(), r.commit_oid.as_str()),
        ("CHANGES_REQUESTED", "abc")
    );
    let t = &report.threads[0];
    assert_eq!((t.line, t.start_line), (Some(12), Some(10)));
    assert_eq!(t.resolved_by, "octo");
    assert_eq!(t.diff_hunk, "@@ -1 +1 @@\n+a");
    // The opening comment is asked for twice and shown once.
    assert_eq!((t.comments.len(), t.comments_total), (1, 1));
    assert_eq!(report.unresolved_threads, 1);
}

#[test]
fn a_pull_request_nobody_wrote_on_is_complete_and_empty() {
    let report = parse(&answer(section(vec![]), section(vec![]), section(vec![]))).unwrap();
    assert!(report.available && !report.truncated);
    assert!(report.partial_sections.is_empty() && report.error.is_none());
    assert!(report.comments.is_empty() && report.threads.is_empty());
}

#[test]
fn a_section_github_did_not_answer_is_named_and_never_empty() {
    let mut partial = answer(
        section(vec![comment("i1", "2026-03-01T00:00:00Z", "Hi")]),
        section(vec![]),
        Value::Null,
    );
    partial["errors"] = json!([{ "message": "Something went wrong" }]);
    let report = parse(&partial).unwrap();
    assert!(report.available);
    assert_eq!(report.partial_sections, ["threads"]);
    assert_eq!(report.error.as_deref(), Some("Something went wrong"));
    assert_eq!(report.comments.len(), 1);

    // An entry withheld inside a section is a gap too.
    let withheld = json!({ "totalCount": 2, "nodes": [
        null, comment("i2", "2026-03-01T00:00:00Z", "Hi") ] });
    let report = parse(&answer(withheld, section(vec![]), section(vec![]))).unwrap();
    assert_eq!(report.partial_sections, ["comments"]);
    assert_eq!((report.comments.len(), report.comments_total), (1, 2));
    assert!(report.truncated);

    // So is a thread whose comments did not come.
    let report = one_thread(json!({ "comments": null }));
    assert_eq!(report.partial_sections, ["threads"]);
    assert_eq!((report.threads.len(), report.threads_total), (0, 1));
}

#[test]
fn an_answer_with_no_conversation_is_an_error_in_githubs_words() {
    let missing = json!({
        "data": { "repository": { "pullRequest": null } },
        "errors": [{ "message": "Could not resolve to a PullRequest with the number of 7." }],
    });
    assert!(parse(&missing).unwrap_err().contains("number of 7"));
    let refused = json!({ "message": "Bad credentials" });
    assert_eq!(parse(&refused).unwrap_err(), "Bad credentials");
    let nothing = json!({ "data": { "repository": null } });
    assert!(parse(&nothing).unwrap_err().contains("#7"));
    // Every section refused is nothing read, not an empty conversation.
    assert!(parse(&answer(Value::Null, Value::Null, Value::Null)).is_err());
    assert!(parse_pr_conversation(7, b"").is_err());
    assert!(parse_pr_conversation(7, b"[]").is_err());
}

#[test]
fn a_deleted_author_is_ghost_as_on_github() {
    let mut gone = comment("i1", "2026-03-01T00:00:00Z", "Hi");
    gone["author"] = Value::Null;
    let report = parse(&answer(
        section(vec![gone]),
        section(vec![]),
        section(vec![]),
    ))
    .unwrap();
    assert_eq!(report.comments[0].author, "ghost");
}

#[test]
fn an_outdated_thread_keeps_its_line_and_a_file_thread_has_none() {
    let outdated = one_thread(json!({ "isOutdated": true, "line": null, "startLine": null }));
    let t = &outdated.threads[0];
    assert!(t.outdated);
    assert_eq!((t.line, t.start_line), (Some(4), Some(2)));

    // A single line today never borrows the old range's start.
    let single = one_thread(json!({ "startLine": null }));
    assert_eq!(single.threads[0].line, Some(12));
    assert_eq!(single.threads[0].start_line, None);

    let file = one_thread(json!({ "subjectType": "FILE", "line": null, "originalLine": 1 }));
    assert_eq!(
        (file.threads[0].line, file.threads[0].start_line),
        (None, None)
    );
}

#[test]
fn a_long_thread_keeps_its_opening_comment_and_counts_the_gap() {
    let newest = json!({ "totalCount": 90, "nodes": [
        { "id": "c90", "author": { "login": "octo" }, "body": "Done", "createdAt": "2026-04-01T00:00:00Z" }
    ] });
    let report = one_thread(json!({ "comments": newest }));
    let t = &report.threads[0];
    let ids: Vec<_> = t.comments.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["c1", "c90"]);
    assert_eq!(t.comments_total, 90);
    assert!(report.truncated);
}

#[test]
fn entries_past_the_page_are_counted() {
    let paged =
        json!({ "totalCount": 340, "nodes": [comment("i1", "2026-03-01T00:00:00Z", "Hi")] });
    let report = parse(&answer(paged, section(vec![]), section(vec![]))).unwrap();
    assert_eq!((report.comments.len(), report.comments_total), (1, 340));
    assert!(report.truncated);
    assert!(report.partial_sections.is_empty());
}

#[test]
fn a_long_body_keeps_its_beginning_on_a_character_boundary() {
    let body = format!("First line\n{}", "é".repeat(MAX_BODY_BYTES));
    let long = comment("i1", "2026-03-01T00:00:00Z", &body);
    let report = parse(&answer(
        section(vec![long]),
        section(vec![]),
        section(vec![]),
    ))
    .unwrap();
    let c = &report.comments[0];
    assert!(c.body_truncated && c.body.len() <= MAX_BODY_BYTES);
    assert!(c.body.starts_with("First line\né"));
    // The body says it was cut; no entry was left out.
    assert!(!report.truncated);
}

#[test]
fn a_huge_conversation_leaves_out_its_oldest_entries_in_any_section() {
    let filler = "x".repeat(MAX_BODY_BYTES);
    let day = |n: usize| format!("2026-01-{n:02}T00:00:00Z");
    // 40 comments of 16 KiB are 640 KiB; the review is older than all of them.
    let comments: Vec<Value> = (0..40)
        .map(|i| {
            comment(
                &format!("i{i}"),
                &format!("2026-02-01T00:{i:02}:00Z"),
                &filler,
            )
        })
        .collect();
    let review = |id: &str, at: Value| {
        json!({ "id": id, "author": { "login": "octo" }, "state": "PENDING", "body": "note",
                "submittedAt": at })
    };
    let report = parse(&answer(
        section(comments),
        section(vec![
            review("old", json!(day(1))),
            review("mine", Value::Null),
        ]),
        section(vec![thread(
            json!({ "comments": { "totalCount": 1, "nodes": [
            { "id": "c1", "body": "Why?", "createdAt": "2026-05-01T00:00:00Z" } ] } }),
        )]),
    ))
    .unwrap();
    assert!(report.truncated);
    assert_eq!((report.comments_total, report.reviews_total), (40, 2));
    let carried: usize = report.comments.iter().map(|c| c.body.len()).sum();
    assert!(carried <= MAX_REPORT_BYTES);
    assert!(carried > MAX_REPORT_BYTES - 2 * MAX_BODY_BYTES, "{carried}");
    assert_eq!(report.comments.last().unwrap().id, "i39");
    let first = report.comments[0].id[1..].parse::<usize>().unwrap();
    assert_eq!(first, 40 - report.comments.len(), "the newest run is kept");
    // A pending review has no time and is the reader's newest work.
    let reviews: Vec<_> = report.reviews.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(reviews, ["mine"]);
    assert_eq!(report.threads.len(), 1);
}

#[test]
fn hostile_text_is_cleaned_and_only_https_links_pass() {
    let mut hostile = comment(
        "i1",
        "2026-03-01T00:00:00Z",
        "a\u{202E}b\u{1b}[31m\u{200B} \u{1F468}\u{200D}\u{1F469}\n\tkept",
    );
    hostile["author"]["login"] = json!("oc\u{202E}to\n");
    hostile["url"] = json!("javascript:alert(1)");
    let report = parse(&answer(
        section(vec![hostile]),
        section(vec![]),
        section(vec![]),
    ))
    .unwrap();
    let c = &report.comments[0];
    assert_eq!(c.body, "ab[31m \u{1F468}\u{200D}\u{1F469}\n\tkept");
    assert_eq!(c.author, "octo");
    assert_eq!(c.url, "");
}

#[test]
fn a_long_hunk_keeps_the_end_the_thread_hangs_off() {
    let hunk: String = (0..2000).map(|i| format!("+line {i}\n")).collect();
    let mut node = thread(json!({}));
    node["opening"]["nodes"][0]["diffHunk"] = json!(format!("{hunk}+last"));
    let report = parse(&answer(
        section(vec![]),
        section(vec![]),
        section(vec![node]),
    ))
    .unwrap();
    let shown = &report.threads[0].diff_hunk;
    assert!(shown.len() <= 4096);
    assert!(
        shown.starts_with("+line ") && shown.ends_with("\n+last"),
        "{shown}"
    );
}

#[test]
fn nothing_read_is_unavailable_with_a_reason() {
    let report = load_pull_request_conversation("/nonexistent/waylode", 0);
    assert!(!report.available);
    assert_eq!(report.error.as_deref(), Some("Invalid pull request number"));
    let report = load_pull_request_conversation("/nonexistent/waylode", 7);
    assert!(!report.available && report.error.is_some());
}
