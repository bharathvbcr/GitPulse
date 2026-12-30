// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the corpus `src/lib/branches/sidebarParityFixtures.test.ts` writes, so
//! the native sidebar and the Svelte one list the same rows.

/// The test home, set up before `main`: the crate can link the app library,
/// whose stores would otherwise be the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use serde_json::{json, Value};
use waylode_gpui_views::sidebar::model::{
    flatten, group, leaf_name, Branch, Change, Filter, Folds, Row, Tab, Tag,
};

fn list<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    value[name].as_array().expect(name)
}

fn text(value: &Value) -> String {
    value.as_str().expect("text").to_string()
}

fn flag(value: &Value) -> bool {
    value.as_bool().expect("flag")
}

fn tab(name: &Value) -> Tab {
    match name.as_str().expect("tab") {
        "all" => Tab::All,
        "local" => Tab::Local,
        "remote" => Tab::Remote,
        "pinned" => Tab::Pinned,
        "active" => Tab::Active,
        "stale" => Tab::Stale,
        "tags" => Tab::Tags,
        other => panic!("no tab {other}"),
    }
}

#[test]
fn the_same_rows_are_listed_as_in_the_svelte_sidebar() {
    let corpus: Value =
        serde_json::from_str(include_str!("../fixtures/sidebar-parity-fixtures.json"))
            .expect("corpus is JSON");
    let now = corpus["now"].as_f64().expect("now");
    let lists = list(&corpus, "lists");
    assert!(lists.len() >= 80);
    for (at, case) in lists.iter().enumerate() {
        let input = &case["input"];
        let branch = |b: &Value| Branch {
            name: text(&b["name"]),
            is_current: flag(&b["is_current"]),
            is_default: flag(&b["is_default"]),
            remote: b["remote_name"].as_str().map(str::to_string),
            timestamp: b["last_commit_timestamp"].as_i64().expect("time"),
            author: text(&b["last_author"]),
            summary: text(&b["last_summary"]),
            ..Branch::default()
        };
        let tag = |t: &Value| Tag {
            name: text(&t["name"]),
            message: t["message"].as_str().map(str::to_string),
            ..Tag::default()
        };
        let branches: Vec<Branch> = list(input, "branches").iter().map(branch).collect();
        let tags: Vec<Tag> = list(input, "tags").iter().map(tag).collect();
        let pinned = list(input, "pinned").iter().map(text).collect();
        let sections = group(&branches, &tags, &pinned);
        for (view, expected) in list(input, "views").iter().zip(list(case, "expected")) {
            let mut folds = Folds::default();
            for (id, open) in expected["folds"].as_object().expect("folds") {
                folds.set(id, flag(open));
            }
            let filter = Filter::new(view["query"].as_str().expect("query"), tab(&view["tab"]));
            let shown = filter.apply(&sections, &branches, &tags, now);
            let rows: Vec<Value> = flatten(&shown, &folds)
                .into_iter()
                .map(|row| match row {
                    Row::Section { label, count, .. } => json!(["section", label, count]),
                    Row::Folder {
                        depth, id, count, ..
                    } => json!(["folder", depth, id, count]),
                    Row::Branch { depth, branch, .. } => {
                        let branch = &branches[branch];
                        json!(["branch", depth, branch.name, leaf_name(branch)])
                    }
                    Row::Tag { tag } => json!(["tag", tags[tag].name]),
                })
                .collect();
            assert_eq!(json!(rows), expected["rows"], "list {at}, {view}");
        }
    }
    for case in list(&corpus, "unstaged") {
        let change = Change {
            code: text(&case[0]),
            is_staged: flag(&case[1]),
            ..Change::default()
        };
        assert_eq!(change.has_unstaged(), flag(&case[2]), "{case}");
    }
}
