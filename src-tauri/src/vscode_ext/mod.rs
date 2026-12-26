// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Declarative VS Code extensions a person installed from a `.vsix` file.
//!
//! The rules are those of `mods::registry`. The store keeps each extension as
//! the one original `.vsix` file and reads its contributions from those bytes
//! every time, so what is hashed for consent is what is used, and nothing in
//! the archive is ever written out or run.
//!
//! - An extension is off until the person enables it, and enabling carries the
//!   hash of the content they were shown.
//! - A file that changed since is off again until it is reviewed.
//! - Saved approvals that cannot be read count as no approvals at all.
//! - Mods safe mode switches every extension off.

use crate::fs_entry::{read_bounded_nofollow, read_bounded_regular, BoundedRead};
use crate::mods::registry::sha256_hex_bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use waylode_explorer::vscode::{is_valid_id, read_vsix, ExtensionContributions, MAX_VSIX_BYTES};

#[cfg(test)]
mod tests;

pub const EVENT_VSCODE_EXTENSIONS_CHANGED: &str = "vscode-extensions-changed";

/// Every extension is read and hashed for each snapshot, so their number is
/// what bounds one.
const MAX_INSTALLED: usize = 32;
const MAX_STATE_BYTES: usize = 1024 * 1024;

/// TypeScript twin: `src/lib/vscode/types.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledExtensionView {
    pub contributions: ExtensionContributions,
    /// In effect now: approved, unchanged, readable, and not in safe mode.
    pub enabled: bool,
    /// What enabling is bound to. Empty when the file could not be read.
    pub content_sha256: String,
    /// It was enabled and its file changed since.
    pub needs_consent: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionsSnapshot {
    pub safe_mode: bool,
    pub extensions_dir: String,
    /// Set when the saved approvals exist but could not be read: every
    /// extension is then off until it is enabled again.
    pub state_error: Option<String>,
    pub extensions: Vec<InstalledExtensionView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Approvals {
    #[serde(default)]
    enabled: BTreeMap<String, bool>,
    /// Extension id to the approved content SHA-256.
    #[serde(default)]
    consent_hashes: BTreeMap<String, String>,
}

/// The extensions folder, beside the mods root.
pub fn extensions_root_dir() -> Result<PathBuf, String> {
    let mods = crate::mods::mods_root_dir()?;
    let parent = mods
        .parent()
        .ok_or("Unable to determine the Waylode config directory")?;
    Ok(parent.join("vscode-extensions"))
}

/// One reader or writer of the store at a time in this process. Nothing is
/// kept in memory between calls, so there is no copy to go stale.
pub fn store_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct ExtensionStore {
    root: PathBuf,
    approvals: Approvals,
    state_error: Option<String>,
}

fn show_read_error(error: BoundedRead, limit: usize) -> String {
    match error {
        BoundedRead::Io(e) => e.to_string(),
        BoundedRead::NotRegular => "it is not a regular file".into(),
        BoundedRead::TooLarge | BoundedRead::Grew => {
            format!("it is larger than the {} MB limit", limit / (1024 * 1024))
        }
    }
}

/// Reads an extension's bytes. A fault in the reader costs this extension,
/// never the app.
fn read_contributions(bytes: &[u8]) -> Result<ExtensionContributions, String> {
    std::panic::catch_unwind(|| read_vsix(bytes))
        .unwrap_or_else(|_| Err("The extension could not be read.".into()))
}

/// Writes `bytes` under a new name in `root` and renames it over `target`, so a
/// reader sees the old file or the new one and never part of one.
fn publish(root: &Path, target: &Path, bytes: &[u8]) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(root)?;
        let mut staged = tempfile_in(root)?;
        let result = staged
            .1
            .write_all(bytes)
            .and_then(|()| staged.1.sync_all())
            .and_then(|()| {
                drop(staged.1);
                fs::rename(&staged.0, target)
            });
        if result.is_err() {
            let _ = fs::remove_file(&staged.0);
        }
        result
    };
    write().map_err(|e| format!("Cannot save to the extensions folder: {e}"))
}

/// A new, exclusively created file whose name the listing ignores.
fn tempfile_in(root: &Path) -> std::io::Result<(PathBuf, fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut last = None;
    // A crash can leave a name behind, and process ids come round again.
    for _ in 0..16 {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = root.join(format!(".staging-{}-{id}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free name")))
}

impl ExtensionStore {
    /// Loads the saved approvals. A missing file is a fresh start; one that
    /// cannot be read or parsed approves nothing and is reported.
    pub fn load(root: &Path) -> Self {
        let path = root.join("state.json");
        let read = match read_bounded_nofollow(&path, MAX_STATE_BYTES) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(Approvals::default())
            }
            Err(e) => Err(show_read_error(e, MAX_STATE_BYTES)),
        };
        let (approvals, state_error) = match read {
            Ok(approvals) => (approvals, None),
            Err(e) => (
                Approvals::default(),
                Some(format!(
                    "The saved extension approvals could not be read ({e})"
                )),
            ),
        };
        Self {
            root: root.to_path_buf(),
            approvals,
            state_error,
        }
    }

    fn file_of(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.vsix"))
    }

    /// Saves first and takes the change into effect only when that worked.
    fn save(&mut self, approvals: Approvals) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(&approvals).map_err(|e| e.to_string())?;
        publish(&self.root, &self.root.join("state.json"), &body)?;
        self.approvals = approvals;
        self.state_error = None;
        Ok(())
    }

    /// Ids of the stored files, sorted.
    fn installed_ids(&self) -> Result<Vec<String>, String> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(format!("Cannot read the extensions folder: {e}")),
        };
        let mut ids: Vec<String> = entries
            .filter_map(|entry| {
                let name = entry.ok()?.file_name();
                let id = name.to_str()?.strip_suffix(".vsix")?;
                is_valid_id(id).then(|| id.to_string())
            })
            .collect();
        ids.sort();
        Ok(ids)
    }

    /// One stored extension: its hash, and what it contributes. Both come from
    /// the same buffer.
    fn read_installed(&self, id: &str) -> (String, Result<ExtensionContributions, String>) {
        let bytes = match read_bounded_nofollow(&self.file_of(id), MAX_VSIX_BYTES) {
            Ok(bytes) => bytes,
            Err(e) => {
                let reason = show_read_error(e, MAX_VSIX_BYTES);
                return (String::new(), Err(format!("Cannot read it: {reason}")));
            }
        };
        let contributions = read_contributions(&bytes).and_then(|found| {
            if found.id == id {
                Ok(found)
            } else {
                Err(format!(
                    "The file holds a different extension ({})",
                    found.id
                ))
            }
        });
        (sha256_hex_bytes(&bytes), contributions)
    }

    /// Copies a local `.vsix` into the store, replacing an older one with the
    /// same id. It is not enabled: a new one is off, and a replaced one is off
    /// because its hash is no longer the approved one.
    pub fn install(&self, source: &str) -> Result<String, String> {
        let path = Path::new(source.trim());
        if !path.is_absolute() {
            return Err("Choose a .vsix file on this computer.".into());
        }
        if path.is_dir() {
            return Err("Choose a .vsix file, not a folder.".into());
        }
        let is_vsix = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vsix"));
        if !is_vsix {
            return Err("Only .vsix files can be installed.".into());
        }
        let bytes = read_bounded_regular(path, MAX_VSIX_BYTES).map_err(|e| {
            format!(
                "Cannot read the extension: {}",
                show_read_error(e, MAX_VSIX_BYTES)
            )
        })?;
        let id = read_contributions(&bytes)?.id;
        let installed = self.installed_ids()?;
        if installed.len() >= MAX_INSTALLED && !installed.contains(&id) {
            return Err(format!(
                "{MAX_INSTALLED} extensions are installed, which is the limit. Uninstall one first."
            ));
        }
        self.sweep_staging();
        publish(&self.root, &self.file_of(&id), &bytes)?;
        Ok(id)
    }

    /// Removes what a crash in the middle of an earlier install left behind.
    fn sweep_staging(&self) {
        for entry in fs::read_dir(&self.root).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(".staging-") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Enabling is consent to exactly the bytes stored now, and is refused when
    /// they no longer hash to `expected`, the content the person was shown.
    /// Turning one off never needs to read it.
    pub fn set_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        expected: Option<&str>,
    ) -> Result<(), String> {
        if !is_valid_id(id) {
            return Err("Invalid extension id".into());
        }
        let mut approvals = self.approvals.clone();
        if enabled {
            let shown =
                expected.ok_or("Enabling an extension needs the content hash it was shown")?;
            let (hash, contributions) = self.read_installed(id);
            contributions?;
            if hash != shown {
                return Err("The extension changed since it was shown; review it again".into());
            }
            approvals.consent_hashes.insert(id.to_string(), hash);
        }
        approvals.enabled.insert(id.to_string(), enabled);
        self.save(approvals)
    }

    /// Withdraws the approval, then removes the file: if the second step fails
    /// the extension is still off.
    pub fn uninstall(&mut self, id: &str) -> Result<(), String> {
        if !is_valid_id(id) {
            return Err("Invalid extension id".into());
        }
        let mut approvals = self.approvals.clone();
        approvals.enabled.remove(id);
        approvals.consent_hashes.remove(id);
        self.save(approvals)?;
        match fs::remove_file(self.file_of(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Cannot remove the extension: {e}"))
            }
            _ => Ok(()),
        }
    }

    pub fn snapshot(&self) -> Result<ExtensionsSnapshot, String> {
        self.snapshot_in(crate::mods::is_safe_mode())
    }

    /// [`Self::snapshot`] with safe mode given, which is process-wide and so
    /// not something a test can set beside others.
    fn snapshot_in(&self, safe_mode: bool) -> Result<ExtensionsSnapshot, String> {
        let extensions = self
            .installed_ids()?
            .into_iter()
            .enumerate()
            .map(|(at, id)| {
                // Files put here by hand can outnumber what install allows.
                let (content_sha256, read) = if at < MAX_INSTALLED {
                    self.read_installed(&id)
                } else {
                    let reason = format!("Not read: only {MAX_INSTALLED} extensions are used");
                    (String::new(), Err(reason))
                };
                self.view(id, content_sha256, read, safe_mode)
            })
            .collect();
        Ok(ExtensionsSnapshot {
            safe_mode,
            extensions_dir: self.root.to_string_lossy().into_owned(),
            state_error: self.state_error.clone(),
            extensions,
        })
    }

    fn view(
        &self,
        id: String,
        content_sha256: String,
        read: Result<ExtensionContributions, String>,
        safe_mode: bool,
    ) -> InstalledExtensionView {
        let wanted = self.approvals.enabled.get(&id).copied().unwrap_or(false);
        let approved = !content_sha256.is_empty()
            && self.approvals.consent_hashes.get(&id) == Some(&content_sha256);
        let (contributions, error) = match read {
            Ok(contributions) => (contributions, None),
            Err(error) => (
                ExtensionContributions {
                    display_name: id.clone(),
                    id,
                    version: String::new(),
                    description: String::new(),
                    themes: Vec::new(),
                    snippets: Vec::new(),
                    languages: Vec::new(),
                    not_supported: Vec::new(),
                },
                Some(error),
            ),
        };
        InstalledExtensionView {
            contributions,
            enabled: wanted && approved && error.is_none() && !safe_mode,
            needs_consent: wanted && !approved && error.is_none(),
            content_sha256,
            error,
        }
    }
}
