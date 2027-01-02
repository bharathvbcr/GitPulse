// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which campaign has a given folder in its record.
//!
//! The record is read as plain JSON, and every text in it is looked at. So a
//! folder a later version writes down is found as well, and a record that
//! cannot be read is an error, not an answer.

use crate::campaigns::dag::{campaign_store_dir, old_campaign_dir, record_files, MAX_RECORD_BYTES};
use crate::engine::git_cli::resolve_git_common_dir;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// What the campaigns of a repository have to do with a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NamedBy {
    Nothing,
    /// The title of a campaign that has steps to run or to land.
    Unfinished(String),
    /// The title of one that is over.
    Finished(String),
}

/// Asks `names` about every text in the campaign records of `repo`, those that only an
/// earlier version wrote included: their worktrees are found by their folders too.
pub(crate) fn named_by(repo: &Path, names: &dyn Fn(&str) -> bool) -> Result<NamedBy, String> {
    let common = resolve_git_common_dir(repo).map_err(|e| e.into_message())?;
    let mut records: Vec<(String, Value)> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    match crate::repo_records_store::resolve_repo_id_for_read(&common) {
        crate::repo_records_store::ReadRepoIdentity::Portable(repo_id) => {
            let db_path = crate::repo_records_store::db_path()?;
            let mut conn = crate::repo_records_store::open_db(&db_path)?;
            let outcome =
                crate::repo_records_store::import_legacy_campaigns(&mut conn, &repo_id, &common)?;
            if let Some((path, err)) = outcome.errors.first() {
                return Err(format!(
                    "the campaign record {} is unreadable: {err}",
                    path.display()
                ));
            }
            for (record_id, raw) in crate::repo_records_store::list_campaigns(&conn, &repo_id)? {
                let record: Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("the campaign record {record_id} is unreadable: {e}"))?;
                seen_ids.insert(record_id.clone());
                records.push((record_id, record));
            }
        }
        crate::repo_records_store::ReadRepoIdentity::ReadOnlyFallback => {
            let files = campaign_store_dir(repo)
                .and_then(|dir| record_files(&dir))
                .map_err(|e| e.to_string())?;
            for path in files {
                let record = read(&path).map_err(|e| {
                    format!("the campaign record {} is unreadable: {e}", path.display())
                })?;
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    seen_ids.insert(stem.to_owned());
                    records.push((stem.to_owned(), record));
                }
            }
        }
    }

    let old_dir = old_campaign_dir(repo).map_err(|e| e.to_string())?;
    let old_files = record_files(&old_dir).map_err(|e| e.to_string())?;
    for path in old_files {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if seen_ids.contains(stem) {
            continue;
        }
        let record = read(&path)
            .map_err(|e| format!("the campaign record {} is unreadable: {e}", path.display()))?;
        records.push((stem.to_owned(), record));
    }

    let mut found = NamedBy::Nothing;
    for (_id, record) in records {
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
    let bytes = crate::fs_entry::read_bounded_nofollow(path, MAX_RECORD_BYTES)
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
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

    /// Where versions up to 0.2.0-beta.2 kept the records.
    #[test]
    fn a_campaign_of_an_earlier_version_still_holds_its_folder() {
        let (main, _parent, _) = repo_with_worktrees(0);
        trust_repo(main.path());
        let old = main.path().join(".git/gitpulse/campaigns");
        std::fs::create_dir_all(&old).unwrap();
        let ask = || named_by(main.path(), &|text| text == "/w/lane");
        let running = campaign(false, &["running"], "/w/lane");
        std::fs::write(old.join("c-1.json"), running).unwrap();
        assert_eq!(ask(), Ok(NamedBy::Unfinished("Port".to_owned())));

        // The record in the state folder is the newer one.
        let new = campaign_store_dir(main.path()).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        let over = campaign(false, &["cancelled"], "/w/lane");
        std::fs::write(new.join("c-1.json"), over).unwrap();
        assert_eq!(ask(), Ok(NamedBy::Finished("Port".to_owned())));

        std::fs::write(old.join("c-2.json"), "{").unwrap();
        let error = ask().unwrap_err();
        assert!(error.contains("c-2.json"), "{error}");
        #[cfg(unix)]
        {
            std::fs::remove_file(old.join("c-2.json")).unwrap();
            std::os::unix::fs::symlink(new.join("c-1.json"), old.join("c-2.json")).unwrap();
            ask().expect_err("a link is not a record");
        }
    }
}
