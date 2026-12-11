use super::bundle::{
    atomic_replace_file, bundle_path_for_id, load_registry_lock, publish_bundle, quarantine_dir,
    read_sealed_bundle_file, save_registry_lock, BUNDLES_DIR_NAME, MAX_METADATA_FILE_BYTES,
    QUARANTINE_DIR_NAME,
};
use super::css_sanitizer::{sanitize_mod_css, MAX_MOD_CSS_BYTES};
use super::package::read_mod_from_local_dir;
use super::schema::{is_valid_mod_id, ModManifest, MOD_SCHEMA_ID};
use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
struct PersistedModState {
    #[serde(default)]
    enabled: BTreeMap<String, bool>,
    /// Map of `mod_id` -> approved content SHA-256 hex digest.
    #[serde(default)]
    consent_hashes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledModView {
    pub manifest: ModManifest,
    pub enabled: bool,
    pub active: bool,
    pub content_sha256: String,
    pub needs_consent: bool,
    pub consent_reason: Option<String>,
    pub sanitized_css: Option<String>,
    /// Size of the CSS file as read. What the person is shown before enabling
    /// is `sanitized_css` in full (the file is capped at 64 KiB).
    pub css_bytes: Option<usize>,
    pub css_warnings: Vec<String>,
    pub blocked_by_features: Vec<String>,
    pub error: Option<String>,
    pub install_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModsSnapshot {
    pub safe_mode: bool,
    pub safe_mode_reason: Option<String>,
    pub mods_dir: String,
    /// Set when the saved consent file or registry lockfile exists but could
    /// not be read: every mod is then treated as not consented to (disabled)
    /// until it is enabled again.
    pub state_error: Option<String>,
    /// Notices produced when legacy unpacked mod directories were quarantined
    /// during migration to the sealed bundle store.
    #[serde(default)]
    pub migration_notices: Vec<String>,
    pub mods: Vec<InstalledModView>,
}

pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// The hash a person's consent is bound to: the manifest text and the CSS
/// bytes, exactly as read. The same buffers are then sanitised, so what was
/// hashed is what is applied.
pub fn compute_mod_content_hash(raw_manifest: &str, css: Option<&[u8]>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_manifest.as_bytes());
    hasher.update(b"\0css:");
    if let Some(css_bytes) = css {
        hasher.update(css_bytes);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn error_mod_view(mod_id: &str, bundle_path: &Path, message: String) -> InstalledModView {
    InstalledModView {
        manifest: ModManifest {
            schema: MOD_SCHEMA_ID.into(),
            id: mod_id.to_string(),
            name: mod_id.to_string(),
            version: "0.0.0".into(),
            description: String::new(),
            author: String::new(),
            tier: 1,
            requires_features: Vec::new(),
            css_file: None,
            palette_commands: Vec::new(),
            slots: Vec::new(),
        },
        enabled: false,
        active: false,
        content_sha256: String::new(),
        needs_consent: false,
        consent_reason: None,
        sanitized_css: None,
        css_bytes: None,
        css_warnings: Vec::new(),
        blocked_by_features: Vec::new(),
        error: Some(message),
        install_dir: bundle_path.to_string_lossy().into_owned(),
    }
}

/// Moves an invalid or colliding legacy mod directory into `mods_root/quarantine/`.
fn quarantine_legacy_dir(mods_root: &Path, dir: &Path) -> Result<PathBuf, String> {
    let q_root = quarantine_dir(mods_root);
    fs::create_dir_all(&q_root).map_err(|e| e.to_string())?;
    let base_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("legacy-mod");
    let mut candidate = q_root.join(base_name);
    let mut suffix = 1u32;
    while candidate.exists() {
        candidate = q_root.join(format!("{base_name}-{suffix}"));
        suffix += 1;
    }
    fs::rename(dir, &candidate).map_err(|e| format!("Cannot quarantine '{base_name}': {e}"))?;
    Ok(candidate)
}

/// One-time migration pass for legacy unpacked mod directories under `mods_root`.
///
/// Only real (non-symlink) immediate subdirectories containing a `manifest.json`
/// entry are treated as legacy mod directories. Valid, unique mods are sealed
/// into `bundles/<mod_id>.wmod` and recorded in `registry.lock.json` before
/// removing the unpacked directory. Invalid or duplicate-ID directories are
/// moved to `mods_root/quarantine/` with a user-visible notice.
fn migrate_legacy_unpacked_dirs(mods_root: &Path) -> Vec<String> {
    let mut notices = Vec::new();
    let Ok(entries) = fs::read_dir(mods_root) else {
        return notices;
    };

    let mut legacy_dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                return false;
            };
            if name.starts_with('.') || name == BUNDLES_DIR_NAME || name == QUARANTINE_DIR_NAME {
                return false;
            }
            let Ok(meta) = fs::symlink_metadata(path) else {
                return false;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return false;
            }
            fs::symlink_metadata(path.join("manifest.json")).is_ok()
        })
        .collect();
    legacy_dirs.sort();

    if legacy_dirs.is_empty() {
        return notices;
    }

    let Ok(existing_lock) = load_registry_lock(mods_root) else {
        // Lockfile is unreadable/corrupt: do not touch legacy dirs while fail-closed.
        return notices;
    };
    let mut claimed_ids: HashSet<String> = existing_lock.mods.keys().cloned().collect();

    for dir in legacy_dirs {
        let dir_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();

        match read_mod_from_local_dir(&dir) {
            Ok(prepared) => {
                if !claimed_ids.insert(prepared.manifest.id.clone()) {
                    match quarantine_legacy_dir(mods_root, &dir) {
                        Ok(dest) => notices.push(format!(
                            "Quarantined duplicate legacy mod directory '{dir_name}' (duplicate id '{}') to {}",
                            prepared.manifest.id,
                            dest.display()
                        )),
                        Err(e) => notices.push(format!(
                            "Skipped duplicate legacy mod directory '{dir_name}' (duplicate id '{}'): {e}",
                            prepared.manifest.id
                        )),
                    }
                    continue;
                }
                match publish_bundle(
                    mods_root,
                    &prepared.manifest,
                    &prepared.manifest_raw,
                    prepared
                        .css
                        .as_ref()
                        .map(|(rel, bytes)| (rel.as_str(), bytes.as_slice())),
                ) {
                    Ok(_) => {
                        let _ = fs::remove_dir_all(&dir);
                    }
                    Err(err) => {
                        claimed_ids.remove(&prepared.manifest.id);
                        match quarantine_legacy_dir(mods_root, &dir) {
                            Ok(dest) => notices.push(format!(
                                "Quarantined legacy mod directory '{dir_name}' ({err}) to {}",
                                dest.display()
                            )),
                            Err(qe) => notices.push(format!(
                                "Failed to migrate legacy mod directory '{dir_name}': {err} ({qe})"
                            )),
                        }
                    }
                }
            }
            Err(err) => match quarantine_legacy_dir(mods_root, &dir) {
                Ok(dest) => notices.push(format!(
                    "Quarantined invalid legacy mod directory '{dir_name}' ({err}) to {}",
                    dest.display()
                )),
                Err(qe) => notices.push(format!(
                    "Failed to quarantine invalid legacy mod directory '{dir_name}': {err} ({qe})"
                )),
            },
        }
    }

    notices
}

pub struct ModRegistry {
    pub root_dir: PathBuf,
    persisted: PersistedModState,
    /// Why `state.json` could not be used, until the next successful save.
    state_error: Option<String>,
    /// Notices from quarantining invalid/colliding legacy mod directories.
    migration_notices: Vec<String>,
}

impl ModRegistry {
    /// Loads the saved consent and runs one-time migration for any legacy
    /// unpacked mod directories. A missing `state.json` is a fresh start. One
    /// that exists but cannot be read or parsed is NOT replaced by
    /// `state.json.bak` (an older file could carry consent the person has since
    /// withdrawn): every mod is treated as not consented to, and the reason is
    /// reported.
    pub fn load(root_dir: &Path) -> Self {
        let state_path = root_dir.join("state.json");
        let (persisted, state_error) =
            match read_bounded_nofollow(&state_path, MAX_METADATA_FILE_BYTES) {
                Ok(bytes) => match std::str::from_utf8(&bytes) {
                    Ok(text) => match serde_json::from_str::<PersistedModState>(text) {
                        Ok(state) => (state, None),
                        Err(e) => (
                            PersistedModState::default(),
                            Some(format!("The saved mod approvals could not be read ({e})")),
                        ),
                    },
                    Err(e) => (
                        PersistedModState::default(),
                        Some(format!("The saved mod approvals could not be read ({e})")),
                    ),
                },
                Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                    (PersistedModState::default(), None)
                }
                Err(BoundedRead::NotRegular) => (
                    PersistedModState::default(),
                    Some("The saved mod approvals file is not a regular file".into()),
                ),
                Err(BoundedRead::TooLarge | BoundedRead::Grew) => (
                    PersistedModState::default(),
                    Some("The saved mod approvals file exceeds the maximum size".into()),
                ),
                Err(BoundedRead::Io(e)) => (
                    PersistedModState::default(),
                    Some(format!("The saved mod approvals could not be read ({e})")),
                ),
            };
        let migration_notices = migrate_legacy_unpacked_dirs(root_dir);
        Self {
            root_dir: root_dir.to_path_buf(),
            persisted,
            state_error,
            migration_notices,
        }
    }

    fn save_state(&mut self) -> Result<(), String> {
        fs::create_dir_all(&self.root_dir).map_err(|e| e.to_string())?;
        let state_path = self.root_dir.join("state.json");
        let bak_path = self.root_dir.join("state.json.bak");
        let tmp_path = self.root_dir.join("state.json.tmp");
        if state_path.exists() {
            if let Ok(prev) = read_bounded_nofollow(&state_path, MAX_METADATA_FILE_BYTES) {
                let _ = fs::write(&bak_path, prev);
            }
        }
        let body = serde_json::to_string_pretty(&self.persisted).map_err(|e| e.to_string())?;
        fs::write(&tmp_path, body).map_err(|e| e.to_string())?;
        atomic_replace_file(&tmp_path, &state_path)?;
        self.state_error = None;
        Ok(())
    }

    /// Content hash (manifest + CSS bytes) of the installed sealed bundle at
    /// `mods_root/bundles/<mod_id>.wmod`: what enabling it would bind the
    /// person's consent to.
    fn content_hash_on_disk(&self, mod_id: &str) -> Result<String, String> {
        let bundle_path = bundle_path_for_id(&self.root_dir, mod_id)?;
        let bundle = read_sealed_bundle_file(&bundle_path)
            .map_err(|e| format!("Cannot read mod '{mod_id}': {e}"))?;
        if bundle.manifest.id != mod_id {
            return Err(format!(
                "Mod bundle id mismatch: expected '{mod_id}', found '{}'",
                bundle.manifest.id
            ));
        }
        Ok(bundle.content_sha256)
    }

    /// Turning a mod on is the person's consent to exactly the bytes in the
    /// sealed bundle now: the content hash is stored with the flag, and a later
    /// change to the bundle switches the mod off again until it is re-enabled.
    /// Turning it off never needs to read the mod.
    pub fn set_enabled(
        &mut self,
        mod_id: &str,
        enabled: bool,
        expected_hash: Option<&str>,
    ) -> Result<(), String> {
        if !is_valid_mod_id(mod_id) {
            return Err("Invalid mod id".into());
        }
        if enabled {
            let shown =
                expected_hash.ok_or("Enabling a mod needs the content hash it was shown")?;
            let hash = self.content_hash_on_disk(mod_id)?;
            if hash != shown {
                return Err("The mod changed since it was shown; review it again".into());
            }
            self.persisted
                .consent_hashes
                .insert(mod_id.to_string(), hash);
        }
        self.persisted.enabled.insert(mod_id.to_string(), enabled);
        self.save_state()
    }

    /// Enables the mod for the content the person was shown (`sha256`). A hash
    /// that is no longer the content on disk is refused, so an approval of old
    /// bytes can never enable new ones.
    pub fn approve_consent(&mut self, mod_id: &str, sha256: &str) -> Result<(), String> {
        if !is_valid_mod_id(mod_id) || sha256.len() != 64 {
            return Err("Invalid mod consent approval parameters".into());
        }
        self.set_enabled(mod_id, true, Some(sha256))
    }

    /// Removes the sealed bundle at `mods_root/bundles/<mod_id>.wmod`, deletes
    /// its entry from `registry.lock.json`, and clears its persisted consent.
    pub fn remove_mod(&mut self, mod_id: &str) -> Result<(), String> {
        let bundle_path = bundle_path_for_id(&self.root_dir, mod_id)?;
        match fs::remove_file(&bundle_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        if let Ok(mut lock) = load_registry_lock(&self.root_dir) {
            if lock.mods.remove(mod_id).is_some() {
                save_registry_lock(&self.root_dir, &lock)?;
            }
        }
        self.persisted.enabled.remove(mod_id);
        self.persisted.consent_hashes.remove(mod_id);
        self.save_state()
    }

    pub fn snapshot(&self, disabled_features: &[String]) -> ModsSnapshot {
        let safe_mode = super::is_safe_mode();
        let safe_mode_reason = super::safe_mode_reason();
        let disabled_set: HashSet<&str> = disabled_features.iter().map(String::as_str).collect();
        let mut mods = Vec::new();
        let mut state_error = self.state_error.clone();

        let lock = match load_registry_lock(&self.root_dir) {
            Ok(lock) => lock,
            Err(err) => {
                if state_error.is_none() {
                    state_error = Some(err);
                }
                return ModsSnapshot {
                    state_error,
                    safe_mode,
                    safe_mode_reason,
                    mods_dir: self.root_dir.to_string_lossy().into_owned(),
                    migration_notices: self.migration_notices.clone(),
                    mods,
                };
            }
        };

        for (mod_id, locked) in &lock.mods {
            let Ok(bundle_path) = bundle_path_for_id(&self.root_dir, mod_id) else {
                continue;
            };
            let expected_file = format!("{mod_id}.wmod");
            if locked.mod_id != *mod_id || locked.bundle_file != expected_file {
                mods.push(error_mod_view(
                    mod_id,
                    &bundle_path,
                    "Registry lockfile entry does not match canonical bundle path".into(),
                ));
                continue;
            }

            let sealed = match read_sealed_bundle_file(&bundle_path) {
                Ok(bundle) => bundle,
                Err(err) => {
                    mods.push(error_mod_view(mod_id, &bundle_path, err));
                    continue;
                }
            };

            if sealed.manifest.id != *mod_id {
                mods.push(error_mod_view(
                    mod_id,
                    &bundle_path,
                    format!(
                        "Bundle manifest id '{}' does not match locked id '{mod_id}'",
                        sealed.manifest.id
                    ),
                ));
                continue;
            }

            if sealed.bundle_sha256 != locked.bundle_sha256 {
                mods.push(error_mod_view(
                    mod_id,
                    &bundle_path,
                    "Sealed bundle checksum does not match registry.lock.json; re-install this mod"
                        .into(),
                ));
                continue;
            }

            let content_sha256 = sealed.content_sha256;
            let approved = self.state_error.is_none()
                && self
                    .persisted
                    .consent_hashes
                    .get(&sealed.manifest.id)
                    .map(String::as_str)
                    == Some(content_sha256.as_str());
            let user_enabled = self.state_error.is_none()
                && self
                    .persisted
                    .enabled
                    .get(&sealed.manifest.id)
                    .copied()
                    .unwrap_or(false);
            let changed_since_enabled = user_enabled && !approved;
            let consent_reason =
                changed_since_enabled.then(|| "Changed since you enabled it".to_string());
            let needs_consent = consent_reason.is_some();

            let mut sanitized_css = None;
            let mut css_warnings = Vec::new();
            let mut css_bytes = None;
            let mut error = None;

            match sealed.css {
                None => {}
                Some(bytes) if bytes.len() > MAX_MOD_CSS_BYTES => {
                    css_bytes = Some(bytes.len());
                    error = Some("Mod CSS file exceeds 64 KiB limit".into());
                }
                Some(bytes) => {
                    css_bytes = Some(bytes.len());
                    let css_str = String::from_utf8_lossy(&bytes).into_owned();
                    let outcome = std::panic::catch_unwind(|| sanitize_mod_css(&css_str))
                        .unwrap_or_else(|_| Err("the CSS sanitiser failed on this file".into()));
                    match outcome {
                        Ok(res) => {
                            sanitized_css = Some(res.css);
                            css_warnings = res.warnings;
                        }
                        Err(e) => error = Some(format!("CSS rejected: {e}")),
                    }
                }
            }

            let blocked_by_features: Vec<String> = sealed
                .manifest
                .requires_features
                .iter()
                .filter(|f| disabled_set.contains(f.as_str()))
                .cloned()
                .collect();

            let enabled = user_enabled && approved;
            let active = !safe_mode
                && enabled
                && !needs_consent
                && blocked_by_features.is_empty()
                && error.is_none();

            mods.push(InstalledModView {
                manifest: sealed.manifest,
                enabled,
                active,
                content_sha256,
                needs_consent,
                consent_reason,
                sanitized_css,
                css_bytes,
                css_warnings,
                blocked_by_features,
                error,
                install_dir: bundle_path.to_string_lossy().into_owned(),
            });
        }

        ModsSnapshot {
            state_error,
            safe_mode,
            safe_mode_reason,
            mods_dir: self.root_dir.to_string_lossy().into_owned(),
            migration_notices: self.migration_notices.clone(),
            mods,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::bundle::{bundles_dir, lockfile_path, pack_canonical_bundle, RegistryLock};
    use crate::mods::package::install_mod_from_source;
    use crate::mods::schema::MOD_SCHEMA_ID;

    fn install_manifest_only(mods_root: &Path, manifest_json: &str) {
        let stage = tempfile::tempdir().unwrap();
        let src = stage.path().join("mod.json");
        fs::write(&src, manifest_json).unwrap();
        install_mod_from_source(src.to_str().unwrap(), mods_root).unwrap();
    }

    fn install_css_mod(mods_root: &Path, id: &str, name: &str, version: &str, css: &str) {
        let stage = tempfile::tempdir().unwrap();
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": id,
            "name": name,
            "version": version,
            "css_file": "theme.css"
        });
        fs::write(stage.path().join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(stage.path().join("theme.css"), css).unwrap();
        install_mod_from_source(stage.path().to_str().unwrap(), mods_root).unwrap();
    }

    #[test]
    fn exact_content_consent_invalidates_when_one_byte_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = |label: &str| {
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "cmd-mod",
                "name": "Command Mod",
                "version": "1.0.0",
                "palette_commands": [{ "id": "go", "label": label, "action_id": "view.code" }]
            }))
            .unwrap()
        };
        install_manifest_only(tmp.path(), &manifest("Go to Code"));

        let mut reg = ModRegistry::load(tmp.path());
        let snap1 = reg.snapshot(&[]);
        assert_eq!(snap1.mods.len(), 1);
        assert!(!snap1.mods[0].active, "off until approved");

        reg.approve_consent("cmd-mod", &snap1.mods[0].content_sha256)
            .unwrap();
        let snap2 = reg.snapshot(&[]);
        assert!(!snap2.mods[0].needs_consent);
        assert!(snap2.mods[0].active);

        // One byte of a palette label changes on reinstall: consent is revoked.
        install_manifest_only(tmp.path(), &manifest("Go to Cod3"));
        let snap3 = reg.snapshot(&[]);
        assert!(snap3.mods[0].needs_consent);
        assert!(!snap3.mods[0].active);
    }

    fn enable(reg: &mut ModRegistry, id: &str) {
        let shown = reg
            .snapshot(&[])
            .mods
            .iter()
            .find(|m| m.manifest.id == id)
            .unwrap()
            .content_sha256
            .clone();
        reg.set_enabled(id, true, Some(&shown)).unwrap();
    }

    #[test]
    fn a_newly_installed_mod_is_off_until_the_person_enables_it() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: red }",
        );
        let reg = ModRegistry::load(tmp.path());
        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 1);
        assert!(!snap.mods[0].enabled);
        assert!(!snap.mods[0].active, "an unseen mod must not apply its CSS");
    }

    #[test]
    fn enabling_binds_consent_to_the_content_and_any_change_switches_it_off_again() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: red }",
        );
        let mut reg = ModRegistry::load(tmp.path());
        enable(&mut reg, "theme-mod");
        let on = reg.snapshot(&[]);
        assert!(on.mods[0].enabled && on.mods[0].active);

        // One byte of CSS changes: off, and it says why.
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: reb }",
        );
        let changed = reg.snapshot(&[]);
        assert!(!changed.mods[0].enabled && !changed.mods[0].active);
        assert!(changed.mods[0].needs_consent);
        assert_eq!(
            changed.mods[0].consent_reason.as_deref(),
            Some("Changed since you enabled it")
        );
        let reloaded = ModRegistry::load(tmp.path());
        assert!(!reloaded.snapshot(&[]).mods[0].active);

        let mut reg = reloaded;
        enable(&mut reg, "theme-mod");
        assert!(reg.snapshot(&[]).mods[0].active);

        // A manifest change counts the same as a CSS change.
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod 2",
            "1.0.1",
            ".gp-card { color: reb }",
        );
        assert!(!reg.snapshot(&[]).mods[0].active);
    }

    #[test]
    fn approving_a_stale_hash_never_enables_new_content() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: red }",
        );
        let mut reg = ModRegistry::load(tmp.path());
        let shown = reg.snapshot(&[]).mods[0].content_sha256.clone();
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: blue }",
        );
        assert!(reg.approve_consent("theme-mod", &shown).is_err());
        assert!(!reg.snapshot(&[]).mods[0].active);
        let now = reg.snapshot(&[]).mods[0].content_sha256.clone();
        reg.approve_consent("theme-mod", &now).unwrap();
        assert!(reg.snapshot(&[]).mods[0].active);
    }

    #[test]
    fn disabling_a_mod_does_not_need_it_to_be_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let mut reg = ModRegistry::load(tmp.path());
        assert!(reg
            .set_enabled("ghost-mod", true, Some(&"0".repeat(64)))
            .is_err());
        reg.set_enabled("ghost-mod", false, None).unwrap();
    }

    #[test]
    fn enabling_needs_the_hash_the_person_was_shown_and_refuses_a_different_one() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: red }",
        );
        let mut reg = ModRegistry::load(tmp.path());
        let shown = reg.snapshot(&[]).mods[0].content_sha256.clone();

        assert!(reg.set_enabled("theme-mod", true, None).is_err());
        assert!(reg
            .set_enabled("theme-mod", true, Some(&"0".repeat(64)))
            .is_err());
        assert!(!reg.snapshot(&[]).mods[0].active);

        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: blue }",
        );
        let error = reg
            .set_enabled("theme-mod", true, Some(&shown))
            .unwrap_err();
        assert!(error.contains("changed since it was shown"), "{error}");
        assert!(!reg.snapshot(&[]).mods[0].active);

        reg.set_enabled("theme-mod", false, None).unwrap();
    }

    #[test]
    fn the_card_shows_all_of_the_css_that_would_apply() {
        let tmp = tempfile::tempdir().unwrap();
        let css = ".gp-card { color: red }";
        install_css_mod(tmp.path(), "theme-mod", "Theme Mod", "1.0.0", css);
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        let view = &snap.mods[0];
        assert_eq!(view.css_bytes, Some(css.len()));
        assert!(view
            .sanitized_css
            .as_deref()
            .unwrap()
            .contains("color: red"));

        let long = format!(
            ".gp-card {{ color: red }}\n{}",
            ".gp-card { color: blue }\n".repeat(100)
        );
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(tmp.path(), "theme-mod", "Theme Mod", "1.0.0", &long);
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        let shown = snap.mods[0].sanitized_css.as_ref().unwrap();
        assert_eq!(shown.matches("color: blue").count(), 100, "no truncation");
    }

    #[test]
    fn a_corrupt_state_file_or_lockfile_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "theme-mod",
            "Theme Mod",
            "1.0.0",
            ".gp-card { color: red }",
        );
        let mut reg = ModRegistry::load(tmp.path());
        let shown = reg.snapshot(&[]).mods[0].content_sha256.clone();
        reg.set_enabled("theme-mod", true, Some(&shown)).unwrap();
        reg.set_enabled("theme-mod", true, Some(&shown)).unwrap();
        assert!(tmp.path().join("state.json.bak").exists());
        assert!(reg.snapshot(&[]).mods[0].active);

        fs::write(tmp.path().join("state.json"), "{ not json").unwrap();
        let reloaded = ModRegistry::load(tmp.path());
        let snap = reloaded.snapshot(&[]);
        assert!(snap.state_error.is_some());
        assert!(!snap.mods[0].enabled);
        assert!(!snap.mods[0].active);

        let mut reloaded = reloaded;
        reloaded
            .set_enabled("theme-mod", true, Some(&shown))
            .unwrap();
        assert!(reloaded.snapshot(&[]).state_error.is_none());

        // Corrupt registry.lock.json also fails closed.
        fs::write(lockfile_path(tmp.path()), "{ corrupt lock").unwrap();
        let snap = reloaded.snapshot(&[]);
        assert!(snap.state_error.is_some());
        assert!(snap.mods.is_empty());
    }

    #[test]
    fn the_hash_covers_the_same_bytes_that_are_sanitised() {
        let tmp = tempfile::tempdir().unwrap();
        let css = ".gp-card { color: red }";
        install_css_mod(tmp.path(), "theme-mod", "Theme Mod", "1.0.0", css);
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        let view = &snap.mods[0];
        let sealed =
            read_sealed_bundle_file(&bundle_path_for_id(tmp.path(), "theme-mod").unwrap()).unwrap();
        assert_eq!(
            view.content_sha256,
            compute_mod_content_hash(&sealed.manifest_raw, sealed.css.as_deref())
        );
        assert_ne!(
            view.content_sha256,
            compute_mod_content_hash(&sealed.manifest_raw, None)
        );
    }

    #[test]
    fn a_hostile_stylesheet_costs_that_mod_its_css_and_never_panics() {
        let tmp = tempfile::tempdir().unwrap();
        for hostile in [
            "@media (a) {".repeat(4000),
            format!(
                ".a {{ color: {}red{} }}",
                "var(".repeat(4000),
                ")".repeat(4000)
            ),
            "\\".to_string(),
            ".a { content: \"{\" } body{display:none}".to_string(),
        ] {
            install_css_mod(tmp.path(), "theme-mod", "Theme Mod", "1.0.0", &hostile);
            let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
            assert_eq!(snap.mods.len(), 1);
            let view = &snap.mods[0];
            assert!(!view.active);
            assert!(
                view.error.is_some() || view.sanitized_css.as_deref().is_some_and(|c| c.is_empty())
            );
        }
    }

    #[test]
    fn snapshot_ignores_arbitrary_subdirectories_and_symlinks_dropped_into_mods_root() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "real-mod",
            "Real Mod",
            "1.0.0",
            ".gp-card { color: green }",
        );
        let reg = ModRegistry::load(tmp.path());

        // Drop an arbitrary unpacked mod directory into mods_root after load.
        let rogue_dir = tmp.path().join("rogue-dir");
        fs::create_dir_all(&rogue_dir).unwrap();
        let rogue_manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "rogue-mod",
            "name": "Rogue Mod",
            "version": "1.0.0"
        });
        fs::write(rogue_dir.join("manifest.json"), rogue_manifest.to_string()).unwrap();

        // Drop a symlinked directory and a symlinked .wmod into bundles/.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&rogue_dir, tmp.path().join("sym-dir")).unwrap();
            let external_bundle = tmp.path().join("external.wmod");
            let bytes = pack_canonical_bundle(&rogue_manifest.to_string(), None).unwrap();
            fs::write(&external_bundle, &bytes).unwrap();
            std::os::unix::fs::symlink(
                &external_bundle,
                bundles_dir(tmp.path()).join("sym-bundle.wmod"),
            )
            .unwrap();
        }

        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 1);
        assert_eq!(snap.mods[0].manifest.id, "real-mod");

        // Even if a lockfile entry points at a symlinked .wmod, read_bounded_nofollow refuses it.
        #[cfg(unix)]
        {
            let mut lock: RegistryLock = load_registry_lock(tmp.path()).unwrap();
            lock.mods.insert(
                "sym-bundle".into(),
                crate::mods::bundle::LockedModEntry {
                    mod_id: "sym-bundle".into(),
                    bundle_file: "sym-bundle.wmod".into(),
                    bundle_sha256: "0".repeat(64),
                    content_sha256: "0".repeat(64),
                    size_bytes: 100,
                },
            );
            save_registry_lock(tmp.path(), &lock).unwrap();
            let snap = reg.snapshot(&[]);
            let sym_view = snap
                .mods
                .iter()
                .find(|m| m.manifest.id == "sym-bundle")
                .unwrap();
            assert!(!sym_view.active);
            assert!(sym_view.error.is_some());
        }
    }

    #[test]
    fn migration_converts_valid_legacy_dirs_and_quarantines_invalid_or_duplicate_dirs() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Valid legacy unpacked mod directory.
        let valid_dir = tmp.path().join("alpha-legacy");
        fs::create_dir_all(&valid_dir).unwrap();
        let valid_manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "alpha-mod",
            "name": "Alpha Mod",
            "version": "1.0.0",
            "css_file": "theme.css"
        });
        fs::write(valid_dir.join("manifest.json"), valid_manifest.to_string()).unwrap();
        fs::write(valid_dir.join("theme.css"), ".gp-card { color: teal }").unwrap();

        // 2. Duplicate-ID legacy directory (sorts after alpha-legacy).
        let dup_dir = tmp.path().join("beta-duplicate");
        fs::create_dir_all(&dup_dir).unwrap();
        fs::write(dup_dir.join("manifest.json"), valid_manifest.to_string()).unwrap();
        fs::write(dup_dir.join("theme.css"), ".gp-card { color: purple }").unwrap();

        // 3. Invalid legacy directory (broken manifest).
        let broken_dir = tmp.path().join("gamma-broken");
        fs::create_dir_all(&broken_dir).unwrap();
        fs::write(broken_dir.join("manifest.json"), "{ not valid json").unwrap();

        // 4. Unrelated subdirectory without manifest.json (left untouched).
        let unrelated_dir = tmp.path().join("notes");
        fs::create_dir_all(&unrelated_dir).unwrap();
        fs::write(unrelated_dir.join("readme.txt"), "hello").unwrap();

        let reg = ModRegistry::load(tmp.path());
        let snap = reg.snapshot(&[]);

        // Valid mod was packed into bundles/alpha-mod.wmod and old dir removed.
        assert_eq!(snap.mods.len(), 1);
        assert_eq!(snap.mods[0].manifest.id, "alpha-mod");
        assert!(bundle_path_for_id(tmp.path(), "alpha-mod")
            .unwrap()
            .exists());
        assert!(!valid_dir.exists());

        // Duplicate and broken dirs were quarantined with clear notices.
        assert!(!dup_dir.exists());
        assert!(!broken_dir.exists());
        assert!(quarantine_dir(tmp.path()).join("beta-duplicate").exists());
        assert!(quarantine_dir(tmp.path()).join("gamma-broken").exists());
        assert_eq!(snap.migration_notices.len(), 2);
        assert!(snap
            .migration_notices
            .iter()
            .any(|n| n.contains("beta-duplicate") && n.contains("duplicate")));
        assert!(snap
            .migration_notices
            .iter()
            .any(|n| n.contains("gamma-broken")));

        // Unrelated directory was ignored.
        assert!(unrelated_dir.exists());
    }

    #[test]
    fn remove_mod_deletes_sealed_bundle_and_lockfile_entry() {
        let tmp = tempfile::tempdir().unwrap();
        install_css_mod(
            tmp.path(),
            "removable",
            "Removable",
            "1.0.0",
            ".gp-card { color: red }",
        );
        let mut reg = ModRegistry::load(tmp.path());
        assert_eq!(reg.snapshot(&[]).mods.len(), 1);
        reg.remove_mod("removable").unwrap();
        assert!(!bundle_path_for_id(tmp.path(), "removable")
            .unwrap()
            .exists());
        assert!(reg.snapshot(&[]).mods.is_empty());
        assert!(!load_registry_lock(tmp.path())
            .unwrap()
            .mods
            .contains_key("removable"));
    }
}
