// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pinned branches, remembered for each repository. Port of
//! `src/lib/branches/pins.ts`, over the keys the Svelte sidebar writes.

use std::collections::BTreeSet;

use super::Store;
use serde_json::Value;

pub const INDEX_KEY: &str = "gitpulse:pinned-index:v1";
/// Older repositories lose their pins past this many, so the file stays small.
pub const MAX_REPOS: usize = 64;

pub fn key(repo: &str) -> String {
    format!("gitpulse:pinned:{repo}")
}

fn names(value: Option<Value>) -> Vec<String> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| match item {
            Value::String(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// Repositories with pins, the last one changed first.
pub fn index(prefs: &Store) -> Vec<String> {
    let mut seen = BTreeSet::new();
    names(prefs.read(INDEX_KEY))
        .into_iter()
        .filter(|path| !path.is_empty() && seen.insert(path.clone()))
        .collect()
}

pub fn load(prefs: &Store, repo: &str) -> BTreeSet<String> {
    names(prefs.read(&key(repo))).into_iter().collect()
}

pub fn save(prefs: &Store, repo: &str, pins: &BTreeSet<String>) -> Result<(), String> {
    if repo.is_empty() {
        return Err("No repository is open.".to_string());
    }
    prefs.set(&key(repo), pins)?;
    let mut paths = index(prefs);
    paths.retain(|path| path != repo);
    paths.insert(0, repo.to_string());
    prefs.set(INDEX_KEY, &paths)
}

/// Forgets the repositories past [`MAX_REPOS`], and those without pins.
pub fn prune(prefs: &Store) {
    let paths = index(prefs);
    let mut kept = Vec::new();
    for (at, path) in paths.iter().enumerate() {
        let forget = if at < MAX_REPOS {
            prefs.read(&key(path)).is_none()
        } else {
            prefs.write(&key(path), None).is_ok()
        };
        if !forget {
            kept.push(path.clone());
        }
    }
    if kept.len() != paths.len() {
        // Kept as it was when it cannot be written: the next start tries again.
        let _ = prefs.set(INDEX_KEY, &kept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use waylode_gpui_views::kit::MemoryPrefs;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn pins_come_back_sorted_and_once() {
        let prefs = MemoryPrefs::shared();
        prefs
            .write(&key("/r"), Some(json!(["b", "a", "b", 3, null])))
            .unwrap();
        assert_eq!(load(&*prefs, "/r"), set(&["a", "b"]));
        assert!(load(&*prefs, "/other").is_empty());
    }

    #[test]
    fn a_value_that_is_no_list_is_no_pins() {
        let prefs = MemoryPrefs::shared();
        for bad in [json!("x"), json!({"a": 1}), json!(null)] {
            prefs.write(&key("/r"), Some(bad.clone())).unwrap();
            prefs.write(INDEX_KEY, Some(bad)).unwrap();
            assert!(load(&*prefs, "/r").is_empty());
            assert!(index(&*prefs).is_empty());
        }
    }

    #[test]
    fn saving_puts_the_repository_first_in_the_index() {
        let prefs = MemoryPrefs::shared();
        save(&*prefs, "/a", &set(&["x"])).unwrap();
        save(&*prefs, "/b", &set(&["y"])).unwrap();
        save(&*prefs, "/a", &set(&["x", "z"])).unwrap();
        assert_eq!(index(&*prefs), ["/a", "/b"]);
        assert_eq!(load(&*prefs, "/a"), set(&["x", "z"]));
        assert!(save(&*prefs, "", &set(&[])).is_err());
    }

    #[test]
    fn pruning_forgets_the_oldest_repositories() {
        let prefs = MemoryPrefs::shared();
        for n in 0..MAX_REPOS + 3 {
            save(&*prefs, &format!("/r{n}"), &set(&["x"])).unwrap();
        }
        prefs.write(&key("/r40"), None).unwrap();
        prune(&*prefs);
        assert_eq!(index(&*prefs).len(), MAX_REPOS - 1);
        assert!(load(&*prefs, "/r0").is_empty());
        assert_eq!(load(&*prefs, "/r66"), set(&["x"]));
    }
}
