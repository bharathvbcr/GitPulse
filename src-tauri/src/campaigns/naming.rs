// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which campaign has a given folder in its record.
//!
//! The record is read as plain JSON, and every text in it is looked at. So a
//! folder a later version writes down is found as well, and a record that
//! cannot be read is an error, not an answer.

use crate::campaigns::dag::campaign_store_dir;
use serde_json::Value;
use std::path::Path;

const MAX_RECORD_BYTES: u64 = 16 * 1024 * 1024;

/// What the campaigns of a repository have to do with a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NamedBy {
    Nothing,
    /// The title of a campaign that has steps to run or to land.
    Unfinished(String),
    /// The title of one that is over.
    Finished(String),
}

/// Asks `names` about every text in the campaign records of `repo`.
pub(crate) fn named_by(repo: &Path, names: &dyn Fn(&str) -> bool) -> Result<NamedBy, String> {
    let dir = campaign_store_dir(repo).map_err(|e| e.to_string())?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(NamedBy::Nothing),
        Err(e) => return Err(format!("the campaigns could not be read: {e}")),
    };
    let mut found = NamedBy::Nothing;
    for entry in entries {
        let path = entry
            .map_err(|e| format!("the campaigns could not be read: {e}"))?
            .path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let record = read(&path)
            .map_err(|e| format!("the campaign record {} is unreadable: {e}", path.display()))?;
        if !mentions(&record, names) {
            continue;
        }
        let title = title_of(&record);
        if !is_over(&record) {
            return Ok(NamedBy::Unfinished(title));
        }
        found = NamedBy::Finished(title);
    }
    Ok(found)
}

fn read(path: &Path) -> Result<Value, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_RECORD_BYTES {
        return Err(format!("it is larger than {MAX_RECORD_BYTES} bytes"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn mentions(value: &Value, names: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::String(text) => names(text),
        Value::Array(items) => items.iter().any(|item| mentions(item, names)),
        Value::Object(fields) => fields.values().any(|field| mentions(field, names)),
        _ => false,
    }
}

fn title_of(record: &Value) -> String {
    ["title", "id"]
        .iter()
        .filter_map(|field| record["dag"][*field].as_str())
        .find(|text| !text.trim().is_empty())
        .unwrap_or("without a name")
        .to_owned()
}

/// Landed, or stopped by a step that did not pass. All steps passed but not
/// landed is a campaign that waits.
fn is_over(record: &Value) -> bool {
    if record["landed"] == Value::Bool(true) {
        return true;
    }
    let Some(steps) = record["dag"]["nodes"].as_array() else {
        return false;
    };
    let ended = |step: &Value| {
        matches!(
            step["status"].as_str(),
            Some("failed" | "blocked" | "cancelled")
        )
    };
    let passed = |step: &Value| step["status"] == "passed";
    steps.iter().any(ended) && steps.iter().all(|step| ended(step) || passed(step))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{repo_with_worktrees, trust_repo};
    use serde_json::json;

    fn asked(records: &[(&str, String)]) -> Result<NamedBy, String> {
        let (main, _parent, _) = repo_with_worktrees(0);
        trust_repo(main.path());
        let dir = campaign_store_dir(main.path()).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in records {
            std::fs::write(dir.join(name), text).unwrap();
        }
        named_by(main.path(), &|text| text == "/w/lane")
    }

    fn campaign(landed: bool, steps: &[&str], lane: &str) -> String {
        let nodes: Vec<Value> = steps
            .iter()
            .map(|status| json!({"status": status, "worktree_path": lane}))
            .collect();
        json!({"dag": {"id": "c-1", "title": "Port", "nodes": nodes}, "landed": landed}).to_string()
    }

    #[test]
    fn a_campaign_with_anything_left_to_do_is_not_over() {
        let cases: [(bool, &[&str], bool); 8] = [
            (false, &["running"], false),
            (false, &["passed", "pending"], false),
            (false, &["failed", "running"], false),
            // Waits to be landed.
            (false, &["passed", "passed"], false),
            (false, &["passed", "someday"], false),
            (true, &["passed"], true),
            (false, &["failed", "blocked", "passed"], true),
            (false, &["cancelled"], true),
        ];
        for (landed, steps, over) in cases {
            let expected = if over {
                NamedBy::Finished("Port".to_owned())
            } else {
                NamedBy::Unfinished("Port".to_owned())
            };
            let record = campaign(landed, steps, "/w/lane");
            assert_eq!(asked(&[("a.json", record)]), Ok(expected), "{steps:?}");
        }
    }

    #[test]
    fn only_a_record_with_the_folder_counts_and_an_unfinished_one_wins() {
        let other = campaign(false, &["running"], "/w/lane-2");
        assert_eq!(asked(&[("a.json", other)]), Ok(NamedBy::Nothing));
        assert_eq!(asked(&[]), Ok(NamedBy::Nothing));
        assert_eq!(
            asked(&[
                ("a.json", campaign(true, &["passed"], "/w/lane")),
                ("b.json", campaign(false, &["running"], "/w/lane")),
                ("c.json", campaign(true, &["passed"], "/w/lane")),
            ]),
            Ok(NamedBy::Unfinished("Port".to_owned()))
        );
    }

    #[test]
    fn a_record_that_cannot_be_read_is_no_answer() {
        let error = asked(&[("a.json", "{".to_owned())]).unwrap_err();
        assert!(error.contains("a.json"), "{error}");
        // One that is being written is not a record yet.
        assert_eq!(
            asked(&[("a.json.tmp", "{".to_owned())]),
            Ok(NamedBy::Nothing)
        );
    }

    #[test]
    fn legacy_git_dir_campaign_records_are_ignored() {
        let (main, _parent, _) = repo_with_worktrees(0);
        trust_repo(main.path());
        let legacy_dir = main.path().join(".git/gitpulse/campaigns");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(
            legacy_dir.join("forged.json"),
            campaign(false, &["running"], "/w/lane"),
        )
        .unwrap();
        assert_eq!(
            named_by(main.path(), &|text| text == "/w/lane"),
            Ok(NamedBy::Nothing)
        );
    }
}
