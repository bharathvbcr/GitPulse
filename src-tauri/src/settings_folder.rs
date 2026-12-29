// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Settings kept in step through a file in a folder the person chose: their
//! own synced folder, or a dotfiles repository.
//!
//! There is no account and no server here. This module only reads and writes
//! two files. What the settings mean, and how two computers' changes are
//! merged, is `src/lib/settings/folderSync.ts`.
//!
//! - `<folder>/waylode-settings.json` is shared. It is replaced only if it is
//!   still what the caller last read, looked at again just before the
//!   replacement. A file cannot be compared and replaced in one step, so a sync
//!   app can still land a copy in the instant between. The computer that wrote
//!   that copy then finds its write missing from the file's history, and asks.
//! - `<state>/settings-folder.json` is this computer's own: which folder, and
//!   what both sides held when they last agreed. It is kept with the state and
//!   not with the settings, which people put in a dotfiles repository: two
//!   computers sharing this record would each take the other's for its own.
//!
//! The page can never name the folder. It comes from the system's own dialog,
//! or a page that was taken over could write a file anywhere.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// The shared file's name in the chosen folder.
pub const SHARED_FILE: &str = "waylode-settings.json";
/// What the shared file must say it is.
pub const SHARED_SCHEMA: &str = "waylode-settings/1";
const STATE_FILE: &str = "settings-folder.json";
/// Far more than the settings need. The folder is shared, so what is in it is
/// not trusted to be small.
const MAX_BYTES: u64 = 256 * 1024;

/// One read-check-write at a time in this process.
static WRITER: Mutex<()> = Mutex::new(());

/// This computer's own record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    folder: Option<String>,
    /// Names this computer in the shared file's history. Random, so that the
    /// file says nothing about the computer.
    #[serde(default)]
    computer: String,
    /// Opaque here: the merge's own notes, as JSON text.
    base: Option<String>,
}

/// What the merge needs to know. Exactly one of `text` and `problem` can be
/// set; neither means the folder is there and has no settings file yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SettingsFolderStatus {
    pub folder: Option<String>,
    /// The shared file as it is now.
    pub text: Option<String>,
    /// Names the content of `text`; handed back to replace it.
    pub revision: Option<String>,
    pub base: Option<String>,
    pub computer: String,
    /// Why the shared file cannot be used now. It is never written over.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsFolderCommit {
    /// The shared file had changed since it was read: nothing was written, and
    /// `status` holds what is there now.
    pub stale: bool,
    pub status: SettingsFolderStatus,
}

fn revision_of(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Reads a small regular file. A link is refused: the folder may be written by
/// others, and following one would read, and later replace, some other file.
fn read_small(path: &Path) -> Result<Option<String>, String> {
    let shown = path.display();
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{shown} could not be read: {error}")),
        Ok(meta) if !meta.is_file() => {
            return Err(format!("{shown} is a link or a folder, not a plain file."))
        }
        Ok(_) => {}
    }
    let mut bytes = Vec::new();
    open_plain(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("{shown} could not be read: {error}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("{shown} is too large to be a settings file."));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{shown} is not text."))
}

/// Opens a plain file, and nothing that took its place since it was looked at.
///
/// Windows has no such flag that is safe here: the one that does not follow
/// links also stops OneDrive from fetching a file it keeps online only.
fn open_plain(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Not waiting: a pipe put here would hold the open for ever.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a plain file"));
    }
    Ok(file)
}

fn new_name() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random numbers: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Puts `bytes` at `path` in one step, so that nobody reads half a file.
/// `still_wanted` is asked last, once the bytes are safely on disk: writing them
/// is the slow part. False, with nothing changed, when it says no.
///
/// Not `devmap_query::write_atomic`: that refuses to pass through a link, and on
/// Windows through the folders OneDrive and iCloud make, and those are where
/// people keep this file. Here the folder is the person's own choice, so how it
/// is reached is theirs too. What is in it is not trusted: the temporary name
/// cannot be guessed, and an existing one is never opened.
fn replace_file(
    path: &Path,
    bytes: &[u8],
    still_wanted: impl FnOnce() -> Result<bool, String>,
) -> Result<bool, String> {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}.tmp", new_name()?));
    let temporary = path.with_file_name(name);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    let failed = |error| format!("{} could not be written: {error}", path.display());
    let done = written.map_err(failed).and_then(|()| {
        let wanted = still_wanted()?;
        if wanted {
            std::fs::rename(&temporary, path).map_err(failed)?;
        }
        Ok(wanted)
    });
    if done != Ok(true) {
        let _ = std::fs::remove_file(&temporary);
    }
    done
}

/// The shared file's text, or why it cannot be used. `Ok(None)` is a folder
/// with no settings file.
fn read_shared(folder: &Path) -> Result<Option<String>, String> {
    if !folder.is_dir() {
        return Err(format!(
            "The folder {} is not there now. Is its drive or sync app running?",
            folder.display()
        ));
    }
    let text = read_small(&folder.join(SHARED_FILE))?;
    // iCloud Drive leaves this in place of a file it has not downloaded.
    // Writing now would make a second copy beside the real one.
    if text.is_none() && folder.join(format!(".{SHARED_FILE}.icloud")).exists() {
        return Err(format!(
            "iCloud has not downloaded {SHARED_FILE} to this computer yet."
        ));
    }
    Ok(text)
}

fn record_path(state: &Path) -> PathBuf {
    state.join(STATE_FILE)
}

fn load_record(state: &Path) -> Result<Record, String> {
    let path = record_path(state);
    match read_small(&path)? {
        None => Ok(Record::default()),
        Some(text) => serde_json::from_str(&text)
            .map_err(|error| format!("{} is not valid: {error}", path.display())),
    }
}

fn save_record(state: &Path, record: &Record) -> Result<(), String> {
    std::fs::create_dir_all(state)
        .map_err(|error| format!("failed to create {}: {error}", state.display()))?;
    let path = record_path(state);
    let body = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    if body.len() as u64 > MAX_BYTES {
        return Err("The settings are too large to sync.".to_string());
    }
    replace_file(&path, &body, || Ok(true)).map(|_| ())
}

fn status_of(record: Record) -> SettingsFolderStatus {
    let mut status = SettingsFolderStatus {
        base: record.base,
        computer: record.computer,
        folder: record.folder,
        ..SettingsFolderStatus::default()
    };
    if let Some(folder) = &status.folder {
        match read_shared(Path::new(folder)) {
            Ok(text) => {
                status.revision = text.as_deref().map(revision_of);
                status.text = text;
            }
            Err(problem) => status.problem = Some(problem),
        }
    }
    status
}

/// Refuses to publish anything but a settings document.
fn check_shared(text: &str) -> Result<(), String> {
    if text.len() as u64 > MAX_BYTES {
        return Err("The settings are too large to sync.".to_string());
    }
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|error| format!("The settings are not valid JSON: {error}"))?;
    let named = value.get("schema").and_then(|schema| schema.as_str()) == Some(SHARED_SCHEMA);
    if !named || !value.get("settings").is_some_and(|it| it.is_object()) {
        return Err(format!("The settings are not a {SHARED_SCHEMA} document."));
    }
    Ok(())
}

pub fn status(state: &Path) -> Result<SettingsFolderStatus, String> {
    Ok(status_of(load_record(state)?))
}

/// Starts using `folder`. What was agreed with another folder says nothing
/// about this one, so it is forgotten.
pub fn use_folder(state: &Path, folder: &Path) -> Result<SettingsFolderStatus, String> {
    let _one = WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    let name = folder
        .to_str()
        .ok_or("That folder's name cannot be saved: it is not valid text.")?;
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("{name} is not a folder on this computer."));
    }
    let record = Record {
        folder: Some(name.to_string()),
        computer: new_name()?,
        base: None,
    };
    save_record(state, &record)?;
    Ok(status_of(record))
}

/// Stops syncing. The shared file stays: other computers may use it.
pub fn stop(state: &Path) -> Result<SettingsFolderStatus, String> {
    let _one = WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    save_record(state, &Record::default())?;
    Ok(SettingsFolderStatus::default())
}

/// Records what both sides now agree on (`base`), after publishing `text` when
/// there is something to publish. `folder` and `revision` are what the caller
/// merged against: if either is out of date nothing is changed.
pub fn commit(
    state: &Path,
    folder: &str,
    revision: Option<&str>,
    text: Option<&str>,
    base: String,
) -> Result<SettingsFolderCommit, String> {
    let _one = WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    let record = load_record(state)?;
    let current = status_of(record);
    if let Some(problem) = &current.problem {
        return Err(problem.clone());
    }
    if current.folder.as_deref() != Some(folder) || current.revision.as_deref() != revision {
        return Ok(SettingsFolderCommit {
            stale: true,
            status: current,
        });
    }
    if let Some(text) = text {
        check_shared(text)?;
        let path = Path::new(folder).join(SHARED_FILE);
        let unchanged =
            || Ok(read_small(&path)?.as_deref().map(revision_of).as_deref() == revision);
        if !replace_file(&path, text.as_bytes(), unchanged)? {
            return Ok(SettingsFolderCommit {
                stale: true,
                status: status(state)?,
            });
        }
    }
    let record = Record {
        folder: Some(folder.to_string()),
        computer: current.computer,
        base: Some(base),
    };
    save_record(state, &record)?;
    Ok(SettingsFolderCommit {
        stale: false,
        status: status_of(record),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"{"schema":"waylode-settings/1","settings":{"tabWidth":2}}"#;
    const TWO: &str = r#"{"schema":"waylode-settings/1","settings":{"tabWidth":4}}"#;

    struct Place {
        _root: tempfile::TempDir,
        base: PathBuf,
    }

    impl Place {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir(root.path().join("shared")).unwrap();
            // macOS keeps its temporary folder behind a link.
            #[cfg(unix)]
            let base = root.path().canonicalize().unwrap();
            #[cfg(not(unix))]
            let base = root.path().to_path_buf();
            Self { _root: root, base }
        }
        fn config(&self, computer: &str) -> PathBuf {
            self.base.join(computer)
        }
        fn shared(&self) -> PathBuf {
            self.base.join("shared")
        }
        fn file(&self) -> PathBuf {
            self.shared().join(SHARED_FILE)
        }
        fn join(&self, computer: &str) -> SettingsFolderStatus {
            use_folder(&self.config(computer), &self.shared()).unwrap()
        }
        fn publish(
            &self,
            computer: &str,
            revision: Option<&str>,
            text: &str,
        ) -> Result<SettingsFolderCommit, String> {
            commit(
                &self.config(computer),
                self.shared().to_str().unwrap(),
                revision,
                Some(text),
                "{}".into(),
            )
        }
    }

    #[test]
    fn nothing_is_read_or_written_until_a_folder_is_chosen() {
        let place = Place::new();
        let config = place.config("a");
        assert_eq!(status(&config).unwrap(), SettingsFolderStatus::default());
        assert!(!config.exists(), "asking must not leave a file");
        let refused = place.publish("a", None, ONE).unwrap();
        assert!(refused.stale);
        assert!(!place.file().exists());
    }

    #[test]
    fn a_change_from_another_computer_is_never_written_over() {
        let place = Place::new();
        let a = place.join("a");
        let b = place.join("b");
        assert_eq!((a.text, a.revision), (None, None));
        let first = place.publish("a", None, ONE).unwrap();
        assert!(!first.stale);
        // B read an empty folder.
        let late = place.publish("b", b.revision.as_deref(), TWO).unwrap();
        assert!(late.stale);
        assert_eq!(late.status.text.as_deref(), Some(ONE));
        assert_eq!(std::fs::read_to_string(place.file()).unwrap(), ONE);
        // Having read it, B may replace it, and then A's copy is the old one.
        let read = late.status.revision;
        assert!(!place.publish("b", read.as_deref(), TWO).unwrap().stale);
        let old = first.status.revision;
        assert!(place.publish("a", old.as_deref(), ONE).unwrap().stale);
        assert_eq!(std::fs::read_to_string(place.file()).unwrap(), TWO);
    }

    #[test]
    fn a_folder_that_is_away_is_a_problem_and_not_an_empty_one() {
        let place = Place::new();
        place.join("a");
        place.publish("a", None, ONE).unwrap();
        let away = place.base.join("away");
        std::fs::rename(place.shared(), &away).unwrap();
        let seen = status(&place.config("a")).unwrap();
        assert!(seen.problem.is_some() && seen.text.is_none() && seen.folder.is_some());
        assert!(place.publish("a", None, TWO).is_err());
        assert!(
            !place.shared().exists(),
            "the folder must not be made again"
        );
    }

    #[test]
    fn a_file_icloud_has_not_downloaded_is_not_made_twice() {
        let place = Place::new();
        place.join("a");
        std::fs::write(place.shared().join(".waylode-settings.json.icloud"), "x").unwrap();
        assert!(status(&place.config("a")).unwrap().problem.is_some());
        assert!(place.publish("a", None, ONE).is_err());
        assert!(!place.file().exists());
    }

    #[test]
    fn only_a_settings_document_of_a_sane_size_is_used() {
        let place = Place::new();
        place.join("a");
        for text in ["", "[]", "{}", r#"{"schema":"other/1","settings":{}}"#] {
            assert!(place.publish("a", None, text).is_err(), "{text}");
        }
        let huge = format!(
            r#"{{"schema":"waylode-settings/1","settings":{{"a":"{}"}}}}"#,
            "x".repeat(MAX_BYTES as usize)
        );
        assert!(place.publish("a", None, &huge).is_err());
        assert!(!place.file().exists());
        std::fs::write(place.file(), &huge).unwrap();
        let seen = status(&place.config("a")).unwrap();
        assert!(seen.problem.is_some() && seen.text.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_shared_folder_is_neither_read_nor_replaced() {
        let place = Place::new();
        place.join("a");
        let other = place.base.join("other.json");
        std::fs::write(&other, ONE).unwrap();
        std::os::unix::fs::symlink(&other, place.file()).unwrap();
        let seen = status(&place.config("a")).unwrap();
        assert!(seen.problem.is_some() && seen.text.is_none());
        assert!(place.publish("a", None, TWO).is_err());
        assert_eq!(std::fs::read_to_string(&other).unwrap(), ONE);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_pipe_that_takes_the_files_place_is_not_opened() {
        // As if it had been swapped in after the file was looked at.
        let place = Place::new();
        let other = place.base.join("other.json");
        std::fs::write(&other, ONE).unwrap();
        std::os::unix::fs::symlink(&other, place.file()).unwrap();
        assert!(open_plain(&place.file()).is_err());
        assert!(open_plain(&other).is_ok());
        let pipe = place.base.join("pipe");
        let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: `name` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(open_plain(&pipe).is_err());
    }

    #[test]
    fn a_copy_that_lands_while_ours_is_being_written_is_kept() {
        let place = Place::new();
        std::fs::write(place.file(), ONE).unwrap();
        let done = replace_file(&place.file(), b"ours", || {
            std::fs::write(place.file(), TWO).unwrap();
            Ok(std::fs::read_to_string(place.file()).unwrap() == ONE)
        });
        assert_eq!(done, Ok(false));
        assert_eq!(std::fs::read_to_string(place.file()).unwrap(), TWO);
        let names: Vec<_> = std::fs::read_dir(place.shared()).unwrap().collect();
        assert_eq!(names.len(), 1, "no temporary file is left");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_reached_through_a_link_is_used() {
        let place = Place::new();
        let link = place.base.join("Dropbox");
        std::os::unix::fs::symlink(place.shared(), &link).unwrap();
        let config = place.config("a");
        let joined = use_folder(&config, &link).unwrap();
        let folder = joined.folder.unwrap();
        let done = commit(&config, &folder, None, Some(ONE), "{}".into()).unwrap();
        assert!(!done.stale);
        assert_eq!(std::fs::read_to_string(place.file()).unwrap(), ONE);
        let names: Vec<_> = std::fs::read_dir(place.shared()).unwrap().collect();
        assert_eq!(names.len(), 1, "no temporary file is left");
    }

    #[cfg(unix)]
    #[test]
    fn this_computers_folder_may_be_reached_through_a_link() {
        let place = Place::new();
        let real = place.base.join("dotfiles");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, place.config("a")).unwrap();
        place.join("a");
        assert!(!place.publish("a", None, ONE).unwrap().stale);
        assert!(status(&place.config("a")).unwrap().base.is_some());
    }

    #[test]
    fn each_computer_has_its_own_name_and_keeps_it() {
        let place = Place::new();
        let (a, b) = (place.join("a"), place.join("b"));
        assert_eq!(a.computer.len(), 16);
        assert_ne!(a.computer, b.computer);
        let after = place.publish("a", None, ONE).unwrap().status;
        assert_eq!(after.computer, a.computer);
        assert_eq!(status(&place.config("a")).unwrap().computer, a.computer);
    }

    #[test]
    fn another_folder_starts_afresh_and_stopping_leaves_the_file() {
        let place = Place::new();
        place.join("a");
        assert!(place.publish("a", None, ONE).unwrap().status.base.is_some());
        let second = place.base.join("second");
        std::fs::create_dir(&second).unwrap();
        let moved = use_folder(&place.config("a"), &second).unwrap();
        assert_eq!((moved.base, moved.text), (None, None));
        // A merge that began against the first folder does not land in the second.
        assert!(place.publish("a", None, TWO).unwrap().stale);
        assert!(!second.join(SHARED_FILE).exists());
        stop(&place.config("a")).unwrap();
        assert_eq!(status(&place.config("a")).unwrap().folder, None);
        assert_eq!(std::fs::read_to_string(place.file()).unwrap(), ONE);
    }

    #[test]
    fn a_damaged_record_is_reported_and_not_replaced() {
        let place = Place::new();
        let config = place.config("a");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(record_path(&config), "{").unwrap();
        assert!(status(&config).is_err());
        assert!(place.publish("a", None, ONE).is_err());
        assert_eq!(std::fs::read_to_string(record_path(&config)).unwrap(), "{");
    }
}
