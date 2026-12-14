use super::css_sanitizer::{sanitize_mod_css, MAX_MOD_CSS_BYTES};
use super::fs_guard::{
    ensure_no_symlinks_under, is_valid_folder_name, read_capped_no_follow,
    read_to_string_capped_no_follow, remove_folder_no_symlinks, SYMLINK_DISALLOWED_MSG,
};
use super::schema::{validate_manifest_json, ModManifest, MAX_MOD_MANIFEST_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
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
    /// Validated single-segment directory name under `mods_dir`.
    pub folder_name: String,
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
    /// Set when the saved consent file exists but could not be read: every mod
    /// is then treated as not consented to (disabled) until it is enabled again.
    pub state_error: Option<String>,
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

/// Reads a mod's CSS once without following symlinks, at most one byte past the
/// cap so an oversized file is seen as oversized without being read whole.
fn read_css_capped(dir: &Path, rel: &str) -> Result<Vec<u8>, String> {
    read_capped_no_follow(dir, Path::new(rel), MAX_MOD_CSS_BYTES)
        .map_err(|e| format!("Cannot read mod CSS file '{rel}': {e}"))
}

/// A mod's files, each read once.
struct ModFiles {
    manifest: ModManifest,
    css: Option<Result<Vec<u8>, String>>,
    hash: String,
}

fn read_mod_files(dir: &Path, raw: &str) -> Result<ModFiles, Vec<String>> {
    let manifest = validate_manifest_json(raw)?;
    let css = manifest
        .css_file
        .as_ref()
        .map(|rel| read_css_capped(dir, rel));
    let hash = compute_mod_content_hash(
        raw,
        css.as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice),
    );
    Ok(ModFiles {
        manifest,
        css,
        hash,
    })
}

fn fallback_error_view(
    folder_name: String,
    dir: &Path,
    content_sha256: String,
    error: String,
) -> InstalledModView {
    InstalledModView {
        manifest: ModManifest {
            schema: super::schema::MOD_SCHEMA_ID.into(),
            id: folder_name.clone(),
            name: folder_name.clone(),
            version: "0.0.0".into(),
            description: String::new(),
            author: String::new(),
            tier: 1,
            requires_features: Vec::new(),
            css_file: None,
            palette_commands: Vec::new(),
            slots: Vec::new(),
        },
        folder_name,
        enabled: false,
        active: false,
        content_sha256,
        needs_consent: false,
        consent_reason: None,
        sanitized_css: None,
        css_bytes: None,
        css_warnings: Vec::new(),
        blocked_by_features: Vec::new(),
        error: Some(error),
        install_dir: dir.to_string_lossy().into_owned(),
    }
}

fn append_error(slot: &mut Option<String>, msg: String) {
    match slot {
        Some(existing) => {
            existing.push_str("; ");
            existing.push_str(&msg);
        }
        None => *slot = Some(msg),
    }
}

pub struct ModRegistry {
    pub root_dir: PathBuf,
    persisted: PersistedModState,
    /// Why `state.json` could not be used, until the next successful save.
    state_error: Option<String>,
}

impl ModRegistry {
    /// Loads the saved consent. A missing `state.json` is a fresh start. One that
    /// exists but cannot be read or parsed is NOT replaced by `state.json.bak`
    /// (an older file could carry consent the person has since withdrawn): every
    /// mod is treated as not consented to, and the reason is reported.
    pub fn load(root_dir: &Path) -> Self {
        let state_path = root_dir.join("state.json");
        let (persisted, state_error) = match fs::read_to_string(&state_path) {
            Ok(text) => match serde_json::from_str::<PersistedModState>(&text) {
                Ok(state) => (state, None),
                Err(e) => (
                    PersistedModState::default(),
                    Some(format!("The saved mod approvals could not be read ({e})")),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (PersistedModState::default(), None)
            }
            Err(e) => (
                PersistedModState::default(),
                Some(format!("The saved mod approvals could not be read ({e})")),
            ),
        };
        Self {
            root_dir: root_dir.to_path_buf(),
            persisted,
            state_error,
        }
    }

    fn save_state(&mut self) -> Result<(), String> {
        fs::create_dir_all(&self.root_dir).map_err(|e| e.to_string())?;
        let state_path = self.root_dir.join("state.json");
        let bak_path = self.root_dir.join("state.json.bak");
        let tmp_path = self.root_dir.join("state.json.tmp");
        if state_path.exists() {
            if let Ok(prev) = fs::read(&state_path) {
                let _ = fs::write(&bak_path, prev);
            }
        }
        let body = serde_json::to_string_pretty(&self.persisted).map_err(|e| e.to_string())?;
        fs::write(&tmp_path, body).map_err(|e| e.to_string())?;
        fs::rename(&tmp_path, &state_path).map_err(|e| e.to_string())?;
        self.state_error = None;
        Ok(())
    }

    /// Content hash (manifest + CSS bytes) of the installed mod in `folder_name`
    /// as it is on disk right now: what enabling it would bind the person's
    /// consent to. Rejects symlinks on the directory, manifest, and CSS path.
    fn content_hash_on_disk(&self, folder_name: &str) -> Result<(ModManifest, String), String> {
        if !is_valid_folder_name(folder_name) {
            return Err("Invalid mod folder name".into());
        }
        let dir = ensure_no_symlinks_under(&self.root_dir, Path::new(folder_name))
            .map_err(|e| format!("Cannot read mod '{folder_name}': {e}"))?;
        let raw = read_to_string_capped_no_follow(
            &dir,
            Path::new("manifest.json"),
            MAX_MOD_MANIFEST_BYTES,
        )
        .map_err(|e| format!("Cannot read mod '{folder_name}': {e}"))?;
        let files = read_mod_files(&dir, &raw).map_err(|errs| errs.join("; "))?;
        if let Some(Err(e)) = files.css {
            return Err(e);
        }
        Ok((files.manifest, files.hash))
    }

    fn count_folders_with_manifest_id(&self, target_id: &str) -> usize {
        let Ok(entries) = fs::read_dir(&self.root_dir) else {
            return 0;
        };
        let mut count = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !is_valid_folder_name(name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            let Ok(raw) = read_to_string_capped_no_follow(
                &path,
                Path::new("manifest.json"),
                MAX_MOD_MANIFEST_BYTES,
            ) else {
                continue;
            };
            if let Ok(manifest) = validate_manifest_json(&raw) {
                if manifest.id == target_id {
                    count += 1;
                }
            }
        }
        count
    }

    /// Turning a mod on is the person's consent to exactly the bytes on disk
    /// now: the content hash is stored with the flag, and a later change to
    /// the manifest or its CSS switches the mod off again until it is
    /// re-enabled. Turning it off never needs to read the mod.
    ///
    /// Enabling must carry the hash of the content the person was shown
    /// (`expected_hash`), and is refused when the files on disk no longer hash
    /// to it, when `folder_name` does not match `manifest.id`, or when another
    /// folder declares the same `manifest.id`.
    pub fn set_enabled(
        &mut self,
        folder_name: &str,
        enabled: bool,
        expected_hash: Option<&str>,
    ) -> Result<(), String> {
        if !is_valid_folder_name(folder_name) {
            return Err("Invalid mod folder name".into());
        }
        if enabled {
            let shown =
                expected_hash.ok_or("Enabling a mod needs the content hash it was shown")?;
            let (manifest, hash) = self.content_hash_on_disk(folder_name)?;
            if folder_name != manifest.id {
                return Err(format!(
                    "Cannot enable mod in folder '{folder_name}': folder name does not match manifest id '{}'",
                    manifest.id
                ));
            }
            if self.count_folders_with_manifest_id(&manifest.id) > 1 {
                return Err(format!(
                    "Cannot enable mod '{}': duplicate mod id found in multiple folders",
                    manifest.id
                ));
            }
            if hash != shown {
                return Err("The mod changed since it was shown; review it again".into());
            }
            self.persisted
                .consent_hashes
                .insert(manifest.id.clone(), hash);
            self.persisted.enabled.insert(manifest.id, true);
        } else {
            self.persisted
                .enabled
                .insert(folder_name.to_string(), false);
        }
        self.save_state()
    }

    /// Enables the mod for the content the person was shown (`sha256`). A hash
    /// that is no longer the content on disk is refused, so an approval of old
    /// bytes can never enable new ones.
    pub fn approve_consent(&mut self, folder_name: &str, sha256: &str) -> Result<(), String> {
        if !is_valid_folder_name(folder_name) || sha256.len() != 64 {
            return Err("Invalid mod consent approval parameters".into());
        }
        self.set_enabled(folder_name, true, Some(sha256))
    }

    /// Removes only the targeted `folder_name` after validating it as a single
    /// normal path component and verifying it is not a symlink.
    pub fn remove_mod(&mut self, folder_name: &str) -> Result<(), String> {
        if !is_valid_folder_name(folder_name) {
            return Err("Invalid mod folder name".into());
        }
        remove_folder_no_symlinks(&self.root_dir, folder_name)?;
        self.persisted.enabled.remove(folder_name);
        self.persisted.consent_hashes.remove(folder_name);
        self.save_state()
    }

    pub fn snapshot(&self, disabled_features: &[String]) -> ModsSnapshot {
        let safe_mode = super::is_safe_mode();
        let safe_mode_reason = super::safe_mode_reason();
        let disabled_set: HashSet<&str> = disabled_features.iter().map(String::as_str).collect();
        let mut collected: Vec<(InstalledModView, bool)> = Vec::new();
        let mut id_counts: HashMap<String, usize> = HashMap::new();

        if let Ok(entries) = fs::read_dir(&self.root_dir) {
            let mut dirs: Vec<(String, PathBuf, fs::Metadata)> = entries
                .filter_map(|e| e.ok())
                .filter_map(|entry| {
                    let path = entry.path();
                    let name = path.file_name()?.to_str()?.to_string();
                    if name.starts_with('.') || !is_valid_folder_name(&name) {
                        return None;
                    }
                    let meta = fs::symlink_metadata(&path).ok()?;
                    if meta.is_dir() || meta.file_type().is_symlink() {
                        Some((name, path, meta))
                    } else {
                        None
                    }
                })
                .collect();
            dirs.sort_by(|a, b| a.0.cmp(&b.0));

            for (folder_name, dir, meta) in dirs {
                if meta.file_type().is_symlink() {
                    collected.push((
                        fallback_error_view(
                            folder_name,
                            &dir,
                            String::new(),
                            SYMLINK_DISALLOWED_MSG.into(),
                        ),
                        false,
                    ));
                    continue;
                }

                let manifest_path = dir.join("manifest.json");
                match fs::symlink_metadata(&manifest_path) {
                    Ok(m) if m.file_type().is_symlink() => {
                        collected.push((
                            fallback_error_view(
                                folder_name,
                                &dir,
                                String::new(),
                                format!("{SYMLINK_DISALLOWED_MSG} (manifest.json)"),
                            ),
                            false,
                        ));
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        collected.push((
                            fallback_error_view(
                                folder_name,
                                &dir,
                                String::new(),
                                format!("Cannot read manifest.json: {e}"),
                            ),
                            false,
                        ));
                        continue;
                    }
                }

                let raw = match read_to_string_capped_no_follow(
                    &dir,
                    Path::new("manifest.json"),
                    MAX_MOD_MANIFEST_BYTES,
                ) {
                    Ok(text) => text,
                    Err(e) => {
                        collected.push((
                            fallback_error_view(
                                folder_name,
                                &dir,
                                String::new(),
                                format!("Cannot read manifest.json: {e}"),
                            ),
                            false,
                        ));
                        continue;
                    }
                };

                match read_mod_files(&dir, &raw) {
                    Ok(ModFiles {
                        manifest,
                        css,
                        hash: content_sha256,
                    }) => {
                        *id_counts.entry(manifest.id.clone()).or_insert(0) += 1;

                        let folder_matches_id = folder_name == manifest.id;
                        let approved = folder_matches_id
                            && self
                                .persisted
                                .consent_hashes
                                .get(&manifest.id)
                                .map(String::as_str)
                                == Some(content_sha256.as_str());
                        let user_enabled = folder_matches_id
                            && self
                                .persisted
                                .enabled
                                .get(&manifest.id)
                                .copied()
                                .unwrap_or(false);
                        // Off until the person turns it on, and off again when
                        // its content stops being what they turned on.
                        let changed_since_enabled = user_enabled && !approved;
                        let consent_reason = changed_since_enabled
                            .then(|| "Changed since you enabled it".to_string());
                        let needs_consent = consent_reason.is_some();

                        let mut sanitized_css = None;
                        let mut css_warnings = Vec::new();
                        let mut css_bytes = None;
                        let mut error = None;

                        if !folder_matches_id {
                            append_error(
                                &mut error,
                                format!(
                                    "Mod folder '{folder_name}' does not match manifest id '{}'",
                                    manifest.id
                                ),
                            );
                        }

                        // The buffer that was hashed is the buffer that is sanitised.
                        match css {
                            None => {}
                            Some(Err(e)) => append_error(&mut error, e),
                            Some(Ok(bytes)) if bytes.len() > MAX_MOD_CSS_BYTES => {
                                css_bytes = Some(bytes.len());
                                append_error(
                                    &mut error,
                                    "Mod CSS file exceeds 64 KiB limit".into(),
                                );
                            }
                            Some(Ok(bytes)) => {
                                css_bytes = Some(bytes.len());
                                let css_str = String::from_utf8_lossy(&bytes).into_owned();
                                // A sanitiser fault must cost this mod its CSS, never the app.
                                let outcome =
                                    std::panic::catch_unwind(|| sanitize_mod_css(&css_str))
                                        .unwrap_or_else(|_| {
                                            Err("the CSS sanitiser failed on this file".into())
                                        });
                                match outcome {
                                    Ok(res) => {
                                        sanitized_css = Some(res.css);
                                        css_warnings = res.warnings;
                                    }
                                    Err(e) => {
                                        append_error(&mut error, format!("CSS rejected: {e}"))
                                    }
                                }
                            }
                        }

                        let blocked_by_features: Vec<String> = manifest
                            .requires_features
                            .iter()
                            .filter(|f| disabled_set.contains(f.as_str()))
                            .cloned()
                            .collect();

                        let enabled = folder_matches_id && user_enabled && approved;
                        let active = !safe_mode
                            && enabled
                            && !needs_consent
                            && blocked_by_features.is_empty()
                            && error.is_none();

                        collected.push((
                            InstalledModView {
                                manifest,
                                folder_name,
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
                                install_dir: dir.to_string_lossy().into_owned(),
                            },
                            true,
                        ));
                    }
                    Err(errs) => {
                        collected.push((
                            fallback_error_view(
                                folder_name,
                                &dir,
                                sha256_hex_bytes(raw.as_bytes()),
                                errs.join("; "),
                            ),
                            false,
                        ));
                    }
                }
            }
        }

        let mods = collected
            .into_iter()
            .map(|(mut view, has_valid_manifest)| {
                if has_valid_manifest && id_counts.get(&view.manifest.id).copied().unwrap_or(0) > 1
                {
                    view.enabled = false;
                    view.active = false;
                    view.needs_consent = false;
                    view.consent_reason = None;
                    append_error(
                        &mut view.error,
                        format!(
                            "Duplicate mod id '{}' found in multiple folders",
                            view.manifest.id
                        ),
                    );
                }
                view
            })
            .collect();

        ModsSnapshot {
            state_error: self.state_error.clone(),
            safe_mode,
            safe_mode_reason,
            mods_dir: self.root_dir.to_string_lossy().into_owned(),
            mods,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::schema::MOD_SCHEMA_ID;

    #[test]
    fn exact_content_consent_invalidates_when_one_byte_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let mod_dir = tmp.path().join("cmd-mod");
        fs::create_dir_all(&mod_dir).unwrap();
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
        fs::write(mod_dir.join("manifest.json"), manifest("Go to Code")).unwrap();

        let mut reg = ModRegistry::load(tmp.path());
        let snap1 = reg.snapshot(&[]);
        assert_eq!(snap1.mods.len(), 1);
        assert!(!snap1.mods[0].active, "off until approved");

        reg.approve_consent("cmd-mod", &snap1.mods[0].content_sha256)
            .unwrap();
        let snap2 = reg.snapshot(&[]);
        assert!(!snap2.mods[0].needs_consent);
        assert!(snap2.mods[0].active);

        // One byte of a palette label changes: consent is revoked.
        fs::write(mod_dir.join("manifest.json"), manifest("Go to Cod3")).unwrap();
        let snap3 = reg.snapshot(&[]);
        assert!(snap3.mods[0].needs_consent);
        assert!(!snap3.mods[0].active);
    }

    /// Enables with the hash the snapshot shows, as the Mods pane does.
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

    fn write_css_mod(root: &Path, css: &str) -> PathBuf {
        let dir = root.join("theme-mod");
        fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "theme-mod",
            "name": "Theme Mod",
            "version": "1.0.0",
            "css_file": "theme.css"
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("theme.css"), css).unwrap();
        dir
    }

    #[test]
    fn a_mod_dropped_into_the_folder_is_off_until_the_person_enables_it() {
        let tmp = tempfile::tempdir().unwrap();
        write_css_mod(tmp.path(), ".gp-card { color: red }");
        let reg = ModRegistry::load(tmp.path());
        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 1);
        assert!(!snap.mods[0].enabled);
        assert!(!snap.mods[0].active, "an unseen mod must not apply its CSS");
    }

    #[test]
    fn enabling_binds_consent_to_the_content_and_any_change_switches_it_off_again() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_css_mod(tmp.path(), ".gp-card { color: red }");
        let mut reg = ModRegistry::load(tmp.path());
        enable(&mut reg, "theme-mod");
        let on = reg.snapshot(&[]);
        assert!(on.mods[0].enabled && on.mods[0].active);

        // One byte of CSS changes: off, and it says why.
        fs::write(dir.join("theme.css"), ".gp-card { color: reb }").unwrap();
        let changed = reg.snapshot(&[]);
        assert!(!changed.mods[0].enabled && !changed.mods[0].active);
        assert!(changed.mods[0].needs_consent);
        assert_eq!(
            changed.mods[0].consent_reason.as_deref(),
            Some("Changed since you enabled it")
        );
        // The same holds after a restart: the flag on disk is not enough.
        let reloaded = ModRegistry::load(tmp.path());
        assert!(!reloaded.snapshot(&[]).mods[0].active);

        // Re-enabling consents to the new bytes.
        let mut reg = reloaded;
        enable(&mut reg, "theme-mod");
        assert!(reg.snapshot(&[]).mods[0].active);

        // A manifest change counts the same as a CSS change.
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID, "id": "theme-mod", "name": "Theme Mod 2",
            "version": "1.0.1", "css_file": "theme.css"
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        assert!(!reg.snapshot(&[]).mods[0].active);
    }

    #[test]
    fn approving_a_stale_hash_never_enables_new_content() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_css_mod(tmp.path(), ".gp-card { color: red }");
        let mut reg = ModRegistry::load(tmp.path());
        let shown = reg.snapshot(&[]).mods[0].content_sha256.clone();
        fs::write(dir.join("theme.css"), ".gp-card { color: blue }").unwrap();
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
        let dir = write_css_mod(tmp.path(), ".gp-card { color: red }");
        let mut reg = ModRegistry::load(tmp.path());
        let shown = reg.snapshot(&[]).mods[0].content_sha256.clone();

        assert!(
            reg.set_enabled("theme-mod", true, None).is_err(),
            "no hash, no consent"
        );
        assert!(reg
            .set_enabled("theme-mod", true, Some(&"0".repeat(64)))
            .is_err());
        assert!(!reg.snapshot(&[]).mods[0].active);

        // The files change between the card being drawn and the click.
        fs::write(dir.join("theme.css"), ".gp-card { color: blue }").unwrap();
        let error = reg
            .set_enabled("theme-mod", true, Some(&shown))
            .unwrap_err();
        assert!(error.contains("changed since it was shown"), "{error}");
        assert!(!reg.snapshot(&[]).mods[0].active);

        // Turning a mod off needs no hash.
        reg.set_enabled("theme-mod", false, None).unwrap();
    }

    #[test]
    fn the_card_shows_all_of_the_css_that_would_apply() {
        let tmp = tempfile::tempdir().unwrap();
        let css = ".gp-card { color: red }";
        write_css_mod(tmp.path(), css);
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
        write_css_mod(tmp.path(), &long);
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        let shown = snap.mods[0].sanitized_css.as_ref().unwrap();
        assert_eq!(shown.matches("color: blue").count(), 100, "no truncation");
    }

    #[test]
    fn a_corrupt_state_file_is_never_replaced_by_the_backup() {
        let tmp = tempfile::tempdir().unwrap();
        write_css_mod(tmp.path(), ".gp-card { color: red }");
        let mut reg = ModRegistry::load(tmp.path());
        let shown = reg.snapshot(&[]).mods[0].content_sha256.clone();
        reg.set_enabled("theme-mod", true, Some(&shown)).unwrap();
        // A second save copies the consenting state into state.json.bak.
        reg.set_enabled("theme-mod", true, Some(&shown)).unwrap();
        assert!(tmp.path().join("state.json.bak").exists());
        assert!(reg.snapshot(&[]).mods[0].active);

        fs::write(tmp.path().join("state.json"), "{ not json").unwrap();
        let reloaded = ModRegistry::load(tmp.path());
        let snap = reloaded.snapshot(&[]);
        assert!(snap.state_error.is_some());
        assert!(!snap.mods[0].enabled);
        assert!(!snap.mods[0].active);

        // Enabling again is a fresh consent and clears the notice.
        let mut reloaded = reloaded;
        reloaded
            .set_enabled("theme-mod", true, Some(&shown))
            .unwrap();
        assert!(reloaded.snapshot(&[]).state_error.is_none());
    }

    #[test]
    fn the_hash_covers_the_same_bytes_that_are_sanitised() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_css_mod(tmp.path(), ".gp-card { color: red }");
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        let view = &snap.mods[0];
        let raw = fs::read_to_string(dir.join("manifest.json")).unwrap();
        let css = fs::read(dir.join("theme.css")).unwrap();
        assert_eq!(
            view.content_sha256,
            compute_mod_content_hash(&raw, Some(&css))
        );
        assert_ne!(view.content_sha256, compute_mod_content_hash(&raw, None));
    }

    #[test]
    fn a_hostile_or_oversized_stylesheet_costs_that_mod_its_css_and_never_panics() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = write_css_mod(tmp.path(), "");
        for hostile in [
            "@media (a) {".repeat(9000),
            format!(
                ".a {{ color: {}red{} }}",
                "var(".repeat(9000),
                ")".repeat(9000)
            ),
            "\\".to_string(),
            ".a { content: \"{\" } body{display:none}".to_string(),
            " ".repeat(MAX_MOD_CSS_BYTES + 10),
        ] {
            fs::write(dir.join("theme.css"), &hostile).unwrap();
            let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
            assert_eq!(snap.mods.len(), 1);
            let view = &snap.mods[0];
            assert!(!view.active);
            // Either refused with a reason, or sanitised to nothing that applies.
            assert!(
                view.error.is_some() || view.sanitized_css.as_deref().is_some_and(|c| c.is_empty())
            );
        }
    }

    fn write_mod_in_folder(root: &Path, folder: &str, id: &str, css: Option<&str>) -> PathBuf {
        let dir = root.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": id,
            "name": format!("Mod {id}"),
            "version": "1.0.0",
        });
        if let Some(css_body) = css {
            manifest["css_file"] = serde_json::json!("theme.css");
            fs::write(dir.join("theme.css"), css_body).unwrap();
        }
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        dir
    }

    #[test]
    fn uninstalling_a_renamed_or_duplicate_folder_leaves_the_canonical_mod_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let canonical_dir = write_mod_in_folder(
            tmp.path(),
            "theme-mod",
            "theme-mod",
            Some(".gp-card { color: red }"),
        );
        let mut reg = ModRegistry::load(tmp.path());
        enable(&mut reg, "theme-mod");
        assert!(reg.snapshot(&[]).mods[0].active);

        // User copies the mod into a duplicate folder with the same manifest.id.
        let copy_dir = write_mod_in_folder(
            tmp.path(),
            "theme-mod-copy",
            "theme-mod",
            Some(".gp-card { color: blue }"),
        );
        // And also drops a renamed mod with a different id.
        let renamed_dir = write_mod_in_folder(
            tmp.path(),
            "wrong-folder",
            "other-mod",
            Some(".gp-card { color: green }"),
        );

        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 3);

        let canonical = snap
            .mods
            .iter()
            .find(|m| m.folder_name == "theme-mod")
            .unwrap();
        let copy = snap
            .mods
            .iter()
            .find(|m| m.folder_name == "theme-mod-copy")
            .unwrap();
        let renamed = snap
            .mods
            .iter()
            .find(|m| m.folder_name == "wrong-folder")
            .unwrap();

        // Both duplicate folders are flagged and disabled; renamed folder is also flagged.
        assert!(!canonical.active && !canonical.enabled);
        assert!(canonical
            .error
            .as_deref()
            .unwrap()
            .contains("Duplicate mod id"));
        assert!(!copy.active && !copy.enabled);
        assert!(copy.error.as_deref().unwrap().contains("Duplicate mod id"));
        assert!(copy.error.as_deref().unwrap().contains("does not match"));
        assert!(!renamed.active && !renamed.enabled);
        assert!(renamed.error.as_deref().unwrap().contains("does not match"));

        // Enabling any mismatched or duplicate folder is refused.
        assert!(reg
            .set_enabled("theme-mod", true, Some(&canonical.content_sha256))
            .is_err());
        assert!(reg
            .set_enabled("theme-mod-copy", true, Some(&copy.content_sha256))
            .is_err());
        assert!(reg
            .set_enabled("wrong-folder", true, Some(&renamed.content_sha256))
            .is_err());

        // Uninstall only the duplicate copy and the renamed folder.
        reg.remove_mod("theme-mod-copy").unwrap();
        reg.remove_mod("wrong-folder").unwrap();
        assert!(!copy_dir.exists());
        assert!(!renamed_dir.exists());
        assert!(canonical_dir.exists());

        // Canonical mod and its saved consent survive untouched and return to active.
        let after = reg.snapshot(&[]);
        assert_eq!(after.mods.len(), 1);
        assert_eq!(after.mods[0].folder_name, "theme-mod");
        assert!(after.mods[0].enabled);
        assert!(after.mods[0].active);
        assert!(after.mods[0].error.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn runtime_snapshot_enable_and_remove_reject_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "keep-me").unwrap();
        fs::write(
            outside.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "linked-mod",
                "name": "Linked Mod",
                "version": "1.0.0"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(outside.join("theme.css"), ".gp-card { color: red }").unwrap();

        let mods_root = tmp.path().join("mods");
        fs::create_dir_all(&mods_root).unwrap();

        // 1. Symlinked mod folder
        symlink(&outside, mods_root.join("linked-mod")).unwrap();

        // 2. Real folder with symlinked manifest.json
        let linked_manifest = mods_root.join("linked-manifest");
        fs::create_dir_all(&linked_manifest).unwrap();
        symlink(
            outside.join("manifest.json"),
            linked_manifest.join("manifest.json"),
        )
        .unwrap();

        // 3. Real folder with symlinked nested CSS subpath
        let linked_css = mods_root.join("linked-css");
        fs::create_dir_all(&linked_css).unwrap();
        fs::write(
            linked_css.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "linked-css",
                "name": "Linked CSS",
                "version": "1.0.0",
                "css_file": "sub/theme.css"
            })
            .to_string(),
        )
        .unwrap();
        symlink(&outside, linked_css.join("sub")).unwrap();

        let mut reg = ModRegistry::load(&mods_root);
        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 3);
        for view in &snap.mods {
            assert!(!view.active && !view.enabled, "{}", view.folder_name);
            assert!(
                view.error.as_deref().unwrap_or("").contains("Symlinks"),
                "{}: {:?}",
                view.folder_name,
                view.error
            );
        }

        // Enabling any symlinked mod is refused.
        let css_hash = snap
            .mods
            .iter()
            .find(|m| m.folder_name == "linked-css")
            .unwrap()
            .content_sha256
            .clone();
        assert!(reg
            .set_enabled("linked-mod", true, Some(&"0".repeat(64)))
            .is_err());
        assert!(reg
            .set_enabled("linked-manifest", true, Some(&"0".repeat(64)))
            .is_err());
        assert!(reg
            .set_enabled("linked-css", true, Some(&css_hash))
            .is_err());

        // Removing a symlinked mod folder is refused and leaves outside untouched.
        let err = reg.remove_mod("linked-mod").unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");
        assert!(outside.join("secret.txt").exists());
    }
}
