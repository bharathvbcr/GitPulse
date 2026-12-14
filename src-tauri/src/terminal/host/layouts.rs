//! Persistent host-side store for terminal split groups and saved split recipes.
//!
//! Lives under `<ServeConfig.dir>/layouts/` (`0700` directory, `0600` files) so
//! multiplexer layouts and recipes survive app restarts and stay authoritative
//! in `waylode-ptyd` rather than browser `localStorage`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Maximum saved split recipes retained by the host store.
pub const MAX_SAVED_SPLIT_RECIPES: usize = 24;
/// Maximum persisted layout file size accepted on read (256 KiB).
const MAX_LAYOUT_FILE_BYTES: u64 = 256 * 1024;
/// Maximum number of distinct split-group scopes retained.
const MAX_SPLIT_GROUP_SCOPES: usize = 128;

const RECIPES_FILE: &str = "recipes.json";
const SPLIT_GROUPS_FILE: &str = "split-groups.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RecipesDoc {
    version: u32,
    #[serde(default)]
    recipes: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SplitGroupsDoc {
    version: u32,
    #[serde(default)]
    scopes: BTreeMap<String, Vec<serde_json::Value>>,
}

/// Authoritative host-side store for split recipes and per-scope split groups.
pub struct Layouts {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl Layouts {
    /// Opens (creating if needed) the private layouts directory.
    pub fn open(dir: PathBuf) -> Result<Self, String> {
        #[cfg(unix)]
        crate::local_socket::private_dir(&dir)?;
        #[cfg(not(unix))]
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        Ok(Self {
            dir,
            lock: Mutex::new(()),
        })
    }

    fn recipes_path(&self) -> PathBuf {
        self.dir.join(RECIPES_FILE)
    }

    fn split_groups_path(&self) -> PathBuf {
        self.dir.join(SPLIT_GROUPS_FILE)
    }

    /// Lists all saved split recipes.
    pub fn list_recipes(&self) -> Vec<serde_json::Value> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.read_recipes_locked()
    }

    /// Saves or updates a split recipe (deduplicating by case-insensitive name,
    /// placing the newly saved recipe first, capped at [`MAX_SAVED_SPLIT_RECIPES`]).
    pub fn save_recipe(&self, recipe: serde_json::Value) -> Result<Vec<serde_json::Value>, String> {
        let name = recipe
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "split recipe requires a non-empty name".to_string())?
            .to_lowercase();
        let id = recipe
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "split recipe requires a non-empty id".to_string())?
            .to_string();

        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut recipes = self.read_recipes_locked();
        recipes.retain(|existing| {
            let same_name = existing
                .get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.trim().to_lowercase() == name);
            let same_id = existing
                .get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|existing_id| existing_id == id);
            !same_name && !same_id
        });
        recipes.insert(0, recipe);
        recipes.truncate(MAX_SAVED_SPLIT_RECIPES);
        self.write_recipes_locked(&recipes)?;
        Ok(recipes)
    }

    /// Deletes a saved split recipe by `id`.
    pub fn delete_recipe(&self, id: &str) -> Result<Vec<serde_json::Value>, String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut recipes = self.read_recipes_locked();
        let before = recipes.len();
        recipes.retain(|r| r.get("id").and_then(|v| v.as_str()) != Some(id));
        if recipes.len() != before {
            self.write_recipes_locked(&recipes)?;
        }
        Ok(recipes)
    }

    /// Replaces the full saved split recipe list (e.g. config import or clear).
    pub fn replace_recipes(
        &self,
        mut recipes: Vec<serde_json::Value>,
    ) -> Result<Vec<serde_json::Value>, String> {
        recipes.truncate(MAX_SAVED_SPLIT_RECIPES);
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.write_recipes_locked(&recipes)?;
        Ok(recipes)
    }

    /// Reads persisted split groups for `scope` (e.g. repository path or panel key).
    pub fn get_split_groups(&self, scope: &str) -> Vec<serde_json::Value> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.read_split_groups_locked()
            .scopes
            .remove(scope)
            .unwrap_or_default()
    }

    /// Persists split groups for `scope`. An empty list removes the scope entry.
    pub fn save_split_groups(
        &self,
        scope: &str,
        groups: Vec<serde_json::Value>,
    ) -> Result<(), String> {
        if scope.trim().is_empty() || scope.len() > 1024 {
            return Err("split group scope must be 1..=1024 bytes".into());
        }
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut doc = self.read_split_groups_locked();
        if groups.is_empty() {
            doc.scopes.remove(scope);
        } else {
            if !doc.scopes.contains_key(scope) && doc.scopes.len() >= MAX_SPLIT_GROUP_SCOPES {
                if let Some(oldest) = doc.scopes.keys().next().cloned() {
                    doc.scopes.remove(&oldest);
                }
            }
            doc.scopes.insert(scope.to_owned(), groups);
        }
        self.write_split_groups_locked(&doc)
    }

    /// Deletes persisted split groups for `scope`.
    pub fn delete_split_groups(&self, scope: &str) -> Result<(), String> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut doc = self.read_split_groups_locked();
        if doc.scopes.remove(scope).is_some() {
            self.write_split_groups_locked(&doc)?;
        }
        Ok(())
    }

    fn read_recipes_locked(&self) -> Vec<serde_json::Value> {
        let path = self.recipes_path();
        read_json_bounded::<RecipesDoc>(&path)
            .map(|doc| {
                let mut list = doc.recipes;
                list.truncate(MAX_SAVED_SPLIT_RECIPES);
                list
            })
            .unwrap_or_default()
    }

    fn write_recipes_locked(&self, recipes: &[serde_json::Value]) -> Result<(), String> {
        let doc = RecipesDoc {
            version: 1,
            recipes: recipes.to_vec(),
        };
        write_json_atomic(&self.recipes_path(), &doc)
    }

    fn read_split_groups_locked(&self) -> SplitGroupsDoc {
        let path = self.split_groups_path();
        read_json_bounded::<SplitGroupsDoc>(&path).unwrap_or(SplitGroupsDoc {
            version: 1,
            scopes: BTreeMap::new(),
        })
    }

    fn write_split_groups_locked(&self, doc: &SplitGroupsDoc) -> Result<(), String> {
        write_json_atomic(&self.split_groups_path(), doc)
    }
}

fn read_json_bounded<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_LAYOUT_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_LAYOUT_FILE_BYTES {
        return Err(format!(
            "layout store payload exceeds {MAX_LAYOUT_FILE_BYTES} byte limit"
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| "layout store path has no parent".to_string())?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("layout"),
        std::process::id()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("could not open {}: {e}", tmp.display()))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not persist {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_and_split_groups_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = Layouts::open(dir.path().join("layouts")).unwrap();

        let r1 = serde_json::json!({
            "id": "r1",
            "name": "Dev",
            "tree": { "kind": "leaf", "slot": 0 },
            "panes": [{ "slot": 0, "label": "Shell", "launcher": "shell" }],
            "createdAt": 100
        });
        let r2 = serde_json::json!({
            "id": "r2",
            "name": "dev",
            "tree": { "kind": "leaf", "slot": 0 },
            "panes": [{ "slot": 0, "label": "Agent", "launcher": "claude" }],
            "createdAt": 200
        });
        store.save_recipe(r1).unwrap();
        let after = store.save_recipe(r2.clone()).unwrap();
        assert_eq!(after.len(), 1, "case-insensitive name deduplication");
        assert_eq!(after[0]["id"], "r2");

        let groups = vec![serde_json::json!({
            "id": "group-1",
            "tree": { "kind": "leaf", "paneId": "p1" },
            "activePaneId": "p1"
        })];
        store.save_split_groups("/repo/a", groups.clone()).unwrap();
        drop(store);

        let reopened = Layouts::open(dir.path().join("layouts")).unwrap();
        assert_eq!(reopened.list_recipes(), vec![r2]);
        assert_eq!(reopened.get_split_groups("/repo/a"), groups);

        let after_del = reopened.delete_recipe("r2").unwrap();
        assert!(after_del.is_empty());
        reopened.delete_split_groups("/repo/a").unwrap();
        assert!(reopened.get_split_groups("/repo/a").is_empty());
    }
}
