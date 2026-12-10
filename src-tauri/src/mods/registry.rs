use super::css_sanitizer::{sanitize_mod_css, MAX_MOD_CSS_BYTES};
use super::schema::{is_valid_mod_id, validate_manifest_json, ModManifest, MAX_MOD_THEME_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
    /// Parsed JSON payloads for `manifest.themes`, validated on the frontend by
    /// `themeSchema.ts` before reaching `planAppearance`.
    pub themes: Vec<Value>,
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

/// The hash a person's consent is bound to: the manifest text, CSS bytes, and
/// bundled theme JSON bytes, exactly as read. The same buffers are then
/// sanitised and parsed, so what was hashed is what is applied.
pub fn compute_mod_content_hash(
    raw_manifest: &str,
    css: Option<&[u8]>,
    themes: &[(&str, &[u8])],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw_manifest.as_bytes());
    hasher.update(b"\0css:");
    if let Some(css_bytes) = css {
        hasher.update(css_bytes);
    }
    for (rel, bytes) in themes {
        hasher.update(b"\0theme:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Reads a mod file once, at most one byte past `max_bytes` so an oversized
/// file is seen as oversized without being read whole.
fn read_file_capped(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A mod's files, each read once.
struct ModFiles {
    manifest: ModManifest,
    css: Option<Result<Vec<u8>, String>>,
    themes: Vec<(String, Result<Vec<u8>, String>)>,
    hash: String,
}

fn read_mod_files(dir: &Path, raw: &str) -> Result<ModFiles, Vec<String>> {
    let manifest = validate_manifest_json(raw)?;
    let css = manifest.css_file.as_ref().map(|rel| {
        read_file_capped(&dir.join(rel), MAX_MOD_CSS_BYTES)
            .map_err(|e| format!("Missing mod CSS file '{rel}': {e}"))
    });
    let themes: Vec<(String, Result<Vec<u8>, String>)> = manifest
        .themes
        .iter()
        .map(|rel| {
            let res = read_file_capped(&dir.join(rel), MAX_MOD_THEME_BYTES)
                .map_err(|e| format!("Missing mod theme file '{rel}': {e}"));
            (rel.clone(), res)
        })
        .collect();
    let theme_slices: Vec<(&str, &[u8])> = themes
        .iter()
        .filter_map(|(rel, res)| res.as_ref().ok().map(|b| (rel.as_str(), b.as_slice())))
        .collect();
    let hash = compute_mod_content_hash(
        raw,
        css.as_ref()
            .and_then(|r| r.as_ref().ok())
            .map(Vec::as_slice),
        &theme_slices,
    );
    Ok(ModFiles {
        manifest,
        css,
        themes,
        hash,
    })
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

    /// Content hash (manifest + CSS bytes) of the installed mod as it is on
    /// disk right now: what enabling it would bind the person's consent to.
    fn content_hash_on_disk(&self, mod_id: &str) -> Result<String, String> {
        let dir = self.root_dir.join(mod_id);
        let raw = fs::read_to_string(dir.join("manifest.json"))
            .map_err(|e| format!("Cannot read mod '{mod_id}': {e}"))?;
        read_mod_files(&dir, &raw)
            .map(|files| files.hash)
            .map_err(|errs| errs.join("; "))
    }

    /// Turning a mod on is the person's consent to exactly the bytes on disk
    /// now: the content hash is stored with the flag, and a later change to
    /// the manifest or its CSS switches the mod off again until it is
    /// re-enabled. Turning it off never needs to read the mod.
    ///
    /// Enabling must carry the hash of the content the person was shown
    /// (`expected_hash`), and is refused when the files on disk no longer hash
    /// to it: consent to old bytes never enables new ones.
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

    pub fn remove_mod(&mut self, mod_id: &str) -> Result<(), String> {
        if !is_valid_mod_id(mod_id) {
            return Err("Invalid mod id".into());
        }
        let dir = self.root_dir.join(mod_id);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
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

        if let Ok(entries) = fs::read_dir(&self.root_dir) {
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|entry| entry.path()))
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| !n.starts_with('.'))
                })
                .collect();
            dirs.sort();

            for dir in dirs {
                let manifest_path = dir.join("manifest.json");
                if !manifest_path.exists() {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&manifest_path) else {
                    continue;
                };
                match read_mod_files(&dir, &raw) {
                    Ok(ModFiles {
                        manifest,
                        css,
                        themes,
                        hash: content_sha256,
                    }) => {
                        let approved = self
                            .persisted
                            .consent_hashes
                            .get(&manifest.id)
                            .map(String::as_str)
                            == Some(content_sha256.as_str());
                        let user_enabled = self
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

                        // The buffer that was hashed is the buffer that is sanitised.
                        match css {
                            None => {}
                            Some(Err(e)) => error = Some(e),
                            Some(Ok(bytes)) if bytes.len() > MAX_MOD_CSS_BYTES => {
                                css_bytes = Some(bytes.len());
                                error = Some("Mod CSS file exceeds 64 KiB limit".into());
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
                                    Err(e) => error = Some(format!("CSS rejected: {e}")),
                                }
                            }
                        }

                        let mut parsed_themes = Vec::new();
                        for (rel, theme_res) in themes {
                            match theme_res {
                                Err(e) => {
                                    if error.is_none() {
                                        error = Some(e);
                                    }
                                }
                                Ok(bytes) if bytes.len() > MAX_MOD_THEME_BYTES => {
                                    if error.is_none() {
                                        error = Some(format!(
                                            "Mod theme file '{rel}' exceeds {} KiB limit",
                                            MAX_MOD_THEME_BYTES / 1024
                                        ));
                                    }
                                }
                                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                                    Ok(val) => parsed_themes.push(val),
                                    Err(e) => {
                                        if error.is_none() {
                                            error = Some(format!(
                                                "Invalid mod theme JSON '{rel}': {e}"
                                            ));
                                        }
                                    }
                                },
                            }
                        }

                        let blocked_by_features: Vec<String> = manifest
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
                            manifest,
                            enabled,
                            active,
                            content_sha256,
                            needs_consent,
                            consent_reason,
                            sanitized_css,
                            css_bytes,
                            css_warnings,
                            themes: parsed_themes,
                            blocked_by_features,
                            error,
                            install_dir: dir.to_string_lossy().into_owned(),
                        });
                    }
                    Err(errs) => {
                        let fallback_id = dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("invalid-mod")
                            .to_string();
                        mods.push(InstalledModView {
                            manifest: ModManifest {
                                schema: super::schema::MOD_SCHEMA_ID.into(),
                                id: fallback_id.clone(),
                                name: fallback_id,
                                version: "0.0.0".into(),
                                description: String::new(),
                                author: String::new(),
                                tier: 1,
                                requires_features: Vec::new(),
                                css_file: None,
                                themes: Vec::new(),
                                palette_commands: Vec::new(),
                                slots: Vec::new(),
                            },
                            enabled: false,
                            active: false,
                            content_sha256: sha256_hex_bytes(raw.as_bytes()),
                            needs_consent: false,
                            consent_reason: None,
                            sanitized_css: None,
                            css_bytes: None,
                            css_warnings: Vec::new(),
                            themes: Vec::new(),
                            blocked_by_features: Vec::new(),
                            error: Some(errs.join("; ")),
                            install_dir: dir.to_string_lossy().into_owned(),
                        });
                    }
                }
            }
        }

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
            compute_mod_content_hash(&raw, Some(&css), &[])
        );
        assert_ne!(
            view.content_sha256,
            compute_mod_content_hash(&raw, None, &[])
        );
    }

    #[test]
    fn bundled_theme_json_files_are_parsed_and_covered_by_content_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("theme-pack");
        fs::create_dir_all(dir.join("themes")).unwrap();
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "theme-pack",
            "name": "Theme Pack",
            "version": "1.0.0",
            "themes": ["themes/dark.json"]
        });
        let dark_v1 = serde_json::json!({
            "schema": "waylode-theme/1",
            "name": "Midnight",
            "appearance": "dark",
            "colors": { "base": "#0d1117", "accent": "#58a6ff" }
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("themes/dark.json"), dark_v1.to_string()).unwrap();

        let mut reg = ModRegistry::load(tmp.path());
        enable(&mut reg, "theme-pack");
        let snap1 = reg.snapshot(&[]);
        assert!(snap1.mods[0].active);
        assert_eq!(snap1.mods[0].themes.len(), 1);
        assert_eq!(snap1.mods[0].themes[0]["name"], "Midnight");
        let hash1 = snap1.mods[0].content_sha256.clone();

        // Changing a single byte in a bundled theme invalidates content_sha256 and consent.
        let dark_v2 = serde_json::json!({
            "schema": "waylode-theme/1",
            "name": "Midnigh7",
            "appearance": "dark",
            "colors": { "base": "#0d1117", "accent": "#58a6ff" }
        });
        fs::write(dir.join("themes/dark.json"), dark_v2.to_string()).unwrap();
        let snap2 = reg.snapshot(&[]);
        assert_ne!(snap2.mods[0].content_sha256, hash1);
        assert!(snap2.mods[0].needs_consent);
        assert!(!snap2.mods[0].active);
    }

    #[test]
    fn oversized_or_invalid_theme_json_sets_error_and_disables_mod() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bad-theme");
        fs::create_dir_all(dir.join("themes")).unwrap();
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "bad-theme",
            "name": "Bad Theme",
            "version": "1.0.0",
            "themes": ["themes/dark.json"]
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();

        // Malformed JSON
        fs::write(dir.join("themes/dark.json"), "{ not valid json").unwrap();
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        assert!(!snap.mods[0].active);
        assert!(snap.mods[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("Invalid mod theme JSON")));

        // Oversized JSON (> MAX_MOD_THEME_BYTES)
        fs::write(
            dir.join("themes/dark.json"),
            " ".repeat(MAX_MOD_THEME_BYTES + 10),
        )
        .unwrap();
        let snap = ModRegistry::load(tmp.path()).snapshot(&[]);
        assert!(!snap.mods[0].active);
        assert!(snap.mods[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("exceeds")));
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
}
