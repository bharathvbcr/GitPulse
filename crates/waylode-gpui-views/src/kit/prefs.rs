// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small settings a view keeps between runs, by key.
//!
//! The Svelte app keeps these in the web view's `localStorage`, which a native
//! window cannot read, so they live in one JSON file here. Use the same key and
//! the same shape as the TypeScript module a setting was ported from.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// A file larger than this is not ours.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Where settings are kept. Object-safe, so views hold an `Arc<dyn Prefs>`.
pub trait Prefs: Send + Sync {
    fn read(&self, key: &str) -> Option<Value>;
    /// `None` removes the key.
    fn write(&self, key: &str, value: Option<Value>) -> Result<(), String>;
}

impl dyn Prefs {
    /// The setting, or `None` when it is missing or has another shape.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_value(self.read(key)?).ok()
    }

    pub fn set<T: Serialize>(&self, key: &str, value: &T) -> Result<(), String> {
        let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
        self.write(key, Some(value))
    }
}

/// Settings that last as long as the process, for tests and examples.
#[derive(Default)]
pub struct MemoryPrefs(Mutex<BTreeMap<String, Value>>);

impl MemoryPrefs {
    pub fn shared() -> Arc<dyn Prefs> {
        Arc::new(Self::default())
    }
}

impl Prefs for MemoryPrefs {
    fn read(&self, key: &str) -> Option<Value> {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(key).cloned()
    }

    fn write(&self, key: &str, value: Option<Value>) -> Result<(), String> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match value {
            Some(value) => map.insert(key.to_string(), value),
            None => map.remove(key),
        };
        Ok(())
    }
}

/// Settings in one JSON file, replaced whole at each change.
pub struct FilePrefs {
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    map: BTreeMap<String, Value>,
    /// Why the file could not be read. It is not written over while this is
    /// set: a file we failed to understand may hold somebody's settings.
    broken: Option<String>,
}

impl FilePrefs {
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let (map, broken) = match read_map(&path) {
            Ok(map) => (map, None),
            Err(error) => (BTreeMap::new(), Some(error)),
        };
        Self {
            path,
            state: Mutex::new(State { map, broken }),
        }
    }

    /// Why the settings on disk are not in use, if they are not.
    pub fn problem(&self) -> Option<String> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.broken.clone()
    }
}

fn read_map(path: &Path) -> Result<BTreeMap<String, Value>, String> {
    let size = match std::fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    if size > MAX_BYTES {
        return Err(format!("{} is too large to be settings", path.display()));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{} is damaged: {error}", path.display()))
}

fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let scratch = folder.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&scratch)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&scratch, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&scratch);
    }
    result
}

impl Prefs for FilePrefs {
    fn read(&self, key: &str) -> Option<Value> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.map.get(key).cloned()
    }

    fn write(&self, key: &str, value: Option<Value>) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(broken) = &state.broken {
            return Err(format!("not saved: {broken}"));
        }
        let mut next = state.map.clone();
        match value {
            Some(value) => next.insert(key.to_string(), value),
            None => next.remove(key),
        };
        if next == state.map {
            return Ok(());
        }
        let text = serde_json::to_string_pretty(&next).map_err(|error| error.to_string())?;
        replace(&self.path, &text)
            .map_err(|error| format!("could not save {}: {error}", self.path.display()))?;
        state.map = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_back_after_a_restart() {
        let folder = tempfile::tempdir().expect("folder");
        let path = folder.path().join("deep/prefs.json");
        let prefs: Arc<dyn Prefs> = Arc::new(FilePrefs::open(&path));
        prefs.set("density", &"compact").expect("saved");
        prefs.set("gone", &1).expect("saved");
        prefs.write("gone", None).expect("removed");
        let again: Arc<dyn Prefs> = Arc::new(FilePrefs::open(&path));
        assert_eq!(again.get::<String>("density").as_deref(), Some("compact"));
        assert_eq!(again.get::<u32>("gone"), None);
        assert_eq!(again.get::<u32>("density"), None, "another shape");
    }

    #[test]
    fn a_damaged_file_is_reported_and_left_alone() {
        let folder = tempfile::tempdir().expect("folder");
        let path = folder.path().join("prefs.json");
        std::fs::write(&path, "{ not json").expect("write");
        let prefs = FilePrefs::open(&path);
        assert!(prefs.problem().is_some_and(|why| why.contains("damaged")));
        assert!(prefs.write("a", Some(Value::Bool(true))).is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "{ not json");
    }
}
