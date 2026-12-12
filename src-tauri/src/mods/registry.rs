use super::css_sanitizer::{sanitize_mod_css, MAX_MOD_CSS_BYTES};
use super::schema::{is_valid_mod_id, validate_manifest_json, ModManifest, MAX_MOD_MANIFEST_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Aggregate sanitized CSS byte budget across all simultaneously active mods (256 KiB).
pub const MAX_AGGREGATE_MOD_CSS_BYTES: usize = 256 * 1024;
/// Aggregate AST selector cost budget across all simultaneously active mods.
pub const MAX_AGGREGATE_SELECTOR_COST: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
struct PersistedModState {
    #[serde(default)]
    enabled: BTreeMap<String, bool>,
    /// Map of `mod_id` -> approved content SHA-256 hex digest.
    #[serde(default)]
    consent_hashes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SafeModeChange {
    pub safe_mode: bool,
    pub safe_mode_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModsDeltaEvent {
    pub sequence: u64,
    pub added: Vec<InstalledModView>,
    pub updated: Vec<InstalledModView>,
    pub removed: Vec<String>,
    pub safe_mode_changed: Option<SafeModeChange>,
    pub state_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModsSnapshot {
    pub sequence: u64,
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

/// Opens an existing regular file via a pinned nofollow descriptor walk and
/// verifies via `fstat` that the opened handle is a regular file (never a
/// symlink, directory, FIFO, socket, or device).
fn open_regular_nofollow_pinned(path: &Path) -> std::io::Result<(fs::File, u64)> {
    let file = crate::fs_entry::open_nofollow_pinned(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let is_link = false;
    if is_link || !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Expected a regular file",
        ));
    }
    Ok((file, meta.len()))
}

enum ManifestReadError {
    NotFound,
    TooLarge(u64),
    Other(String),
}

impl ManifestReadError {
    fn into_message(self) -> String {
        match self {
            Self::NotFound => "Missing manifest.json".into(),
            Self::TooLarge(len) => {
                format!("Manifest exceeds {MAX_MOD_MANIFEST_BYTES} byte maximum ({len} bytes)")
            }
            Self::Other(msg) => msg,
        }
    }
}

/// Reads `manifest.json` through a pinned nofollow handle, rejecting oversized
/// files via `fstat` before full allocation and bounding the read at
/// `MAX_MOD_MANIFEST_BYTES + 1` bytes.
fn read_manifest_nofollow_pinned(path: &Path) -> Result<String, ManifestReadError> {
    let (file, len) = match open_regular_nofollow_pinned(path) {
        Ok(pair) => pair,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ManifestReadError::NotFound);
        }
        Err(e) => return Err(ManifestReadError::Other(e.to_string())),
    };
    if len > MAX_MOD_MANIFEST_BYTES as u64 {
        return Err(ManifestReadError::TooLarge(len));
    }
    let mut bytes = Vec::new();
    file.take(MAX_MOD_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ManifestReadError::Other(e.to_string()))?;
    if bytes.len() > MAX_MOD_MANIFEST_BYTES {
        return Err(ManifestReadError::TooLarge(bytes.len() as u64));
    }
    String::from_utf8(bytes)
        .map_err(|e| ManifestReadError::Other(format!("Manifest is not valid UTF-8: {e}")))
}

/// Reads a mod's CSS once through a pinned nofollow handle, at most one byte
/// past the cap so an oversized file is seen as oversized without being read
/// whole.
fn read_css_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    let (file, _len) = open_regular_nofollow_pinned(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_MOD_CSS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn quarantined_mod_view(
    dir: &Path,
    dir_name: String,
    content_sha256: String,
    error: String,
) -> InstalledModView {
    InstalledModView {
        manifest: ModManifest {
            schema: super::schema::MOD_SCHEMA_ID.into(),
            id: dir_name.clone(),
            name: dir_name,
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

/// A mod's files, each read once.
struct ModFiles {
    manifest: ModManifest,
    css: Option<Result<Vec<u8>, String>>,
    hash: String,
}

fn read_mod_files(dir: &Path, raw: &str) -> Result<ModFiles, Vec<String>> {
    let manifest = validate_manifest_json(raw)?;
    let css = manifest.css_file.as_ref().map(|rel| {
        read_css_capped(&dir.join(rel)).map_err(|e| format!("Missing mod CSS file '{rel}': {e}"))
    });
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

#[derive(Debug, Clone)]
struct CachedModRecord {
    view: InstalledModView,
    selector_cost: usize,
    sanitized_css_bytes: usize,
    base_error: Option<String>,
    manifest_valid: bool,
}

fn quarantined_record(view: InstalledModView) -> CachedModRecord {
    CachedModRecord {
        base_error: view.error.clone(),
        view,
        selector_cost: 0,
        sanitized_css_bytes: 0,
        manifest_valid: false,
    }
}

/// Lists the entries under `root` that may be mods, sorted by name: real
/// directories, plus symlinks so they can be shown as quarantined cards
/// without their targets ever being read.
fn list_mod_dirs(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            if name.starts_with('.')
                || matches!(name, "state.json" | "state.json.bak" | "state.json.tmp")
            {
                return None;
            }
            let meta = fs::symlink_metadata(&p).ok()?;
            if !meta.is_dir() && !meta.file_type().is_symlink() {
                return None;
            }
            Some((name.to_string(), p))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    dirs
}

/// Builds the cached record for the mod directory `dir` (named `dir_name`
/// under the registry root). Every read goes through `pinned_dir`, the same
/// directory under the canonicalized root, with nofollow pinning: a symlinked
/// mod directory, `manifest.json` or CSS file is quarantined without its
/// target being read, and a manifest whose `id` is not the directory name is
/// quarantined under the directory name so it can never shadow another mod.
fn build_record_from_disk(
    dir: &Path,
    pinned_dir: &Path,
    existing: Option<&CachedModRecord>,
    sanitize_count: &mut u64,
) -> Option<CachedModRecord> {
    let meta = fs::symlink_metadata(dir).ok()?;
    let dir_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("invalid-mod")
        .to_string();
    if meta.file_type().is_symlink() {
        return Some(quarantined_record(quarantined_mod_view(
            dir,
            dir_name,
            String::new(),
            "Symlinked mod directory is not allowed".into(),
        )));
    }
    if !meta.is_dir() {
        return None;
    }
    let raw = match read_manifest_nofollow_pinned(&pinned_dir.join("manifest.json")) {
        Ok(raw) => raw,
        Err(ManifestReadError::NotFound) => return None,
        Err(err) => {
            return Some(quarantined_record(quarantined_mod_view(
                dir,
                dir_name,
                String::new(),
                format!("Cannot read manifest.json: {}", err.into_message()),
            )));
        }
    };
    match read_mod_files(pinned_dir, &raw) {
        Ok(ModFiles {
            manifest,
            css,
            hash: content_sha256,
        }) => {
            if manifest.id != dir_name {
                let error = format!(
                    "Mod manifest id '{}' does not match directory '{dir_name}'",
                    manifest.id
                );
                return Some(quarantined_record(quarantined_mod_view(
                    dir,
                    dir_name,
                    content_sha256,
                    error,
                )));
            }
            // Incremental reuse: if the content hash (manifest + CSS bytes) is
            // unchanged from the cached entry, skip CSS re-sanitization.
            if let Some(prev) = existing {
                if prev.manifest_valid && prev.view.content_sha256 == content_sha256 {
                    let mut reused = prev.clone();
                    reused.view.manifest = manifest;
                    reused.view.install_dir = dir.to_string_lossy().into_owned();
                    return Some(reused);
                }
            }

            let mut sanitized_css = None;
            let mut css_warnings = Vec::new();
            let mut css_bytes = None;
            let mut base_error = None;
            let mut selector_cost = 0usize;
            let mut sanitized_css_bytes = 0usize;

            // The buffer that was hashed is the buffer that is sanitised.
            match css {
                None => {}
                Some(Err(e)) => base_error = Some(e),
                Some(Ok(bytes)) if bytes.len() > MAX_MOD_CSS_BYTES => {
                    css_bytes = Some(bytes.len());
                    base_error = Some("Mod CSS file exceeds 64 KiB limit".into());
                }
                Some(Ok(bytes)) => {
                    css_bytes = Some(bytes.len());
                    let css_str = String::from_utf8_lossy(&bytes).into_owned();
                    *sanitize_count += 1;
                    // A sanitiser fault must cost this mod its CSS, never the app.
                    let outcome = std::panic::catch_unwind(|| sanitize_mod_css(&css_str))
                        .unwrap_or_else(|_| Err("the CSS sanitiser failed on this file".into()));
                    match outcome {
                        Ok(res) => {
                            sanitized_css_bytes = res.css.len();
                            selector_cost = res.total_selector_cost;
                            sanitized_css = Some(res.css);
                            css_warnings = res.warnings;
                        }
                        Err(e) => base_error = Some(format!("CSS rejected: {e}")),
                    }
                }
            }

            Some(CachedModRecord {
                view: InstalledModView {
                    manifest,
                    enabled: false,
                    active: false,
                    content_sha256,
                    needs_consent: false,
                    consent_reason: None,
                    sanitized_css,
                    css_bytes,
                    css_warnings,
                    blocked_by_features: Vec::new(),
                    error: base_error.clone(),
                    install_dir: dir.to_string_lossy().into_owned(),
                },
                selector_cost,
                sanitized_css_bytes,
                base_error,
                manifest_valid: true,
            })
        }
        Err(errs) => Some(quarantined_record(quarantined_mod_view(
            dir,
            dir_name,
            sha256_hex_bytes(raw.as_bytes()),
            errs.join("; "),
        ))),
    }
}

/// Evaluates consent, disabled features, Safe Mode, and aggregate active-mod
/// CSS byte (256 KiB) and selector cost budgets across `records` in sorted order.
fn evaluate_records(
    records: &mut BTreeMap<String, CachedModRecord>,
    persisted: &PersistedModState,
    disabled_features: &[String],
    safe_mode: bool,
) {
    let disabled_set: HashSet<&str> = disabled_features.iter().map(String::as_str).collect();
    let mut active_css_bytes: usize = 0;
    let mut active_selector_cost: usize = 0;
    let mut seen_ids: HashSet<String> = HashSet::new();

    for record in records.values_mut() {
        if record.manifest_valid && !seen_ids.insert(record.view.manifest.id.clone()) {
            // Directory-name parity makes this unreachable today; kept so two
            // records can never both claim one id (consent, uninstall, delta keys).
            let dir_name = Path::new(&record.view.install_dir)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("invalid-mod")
                .to_string();
            let error = format!("Duplicate mod id '{}'", record.view.manifest.id);
            *record = quarantined_record(quarantined_mod_view(
                Path::new(&record.view.install_dir),
                dir_name,
                record.view.content_sha256.clone(),
                error,
            ));
        }
        if !record.manifest_valid {
            record.view.enabled = false;
            record.view.active = false;
            record.view.needs_consent = false;
            record.view.consent_reason = None;
            record.view.blocked_by_features.clear();
            record.view.error = record.base_error.clone();
            continue;
        }

        let mod_id = &record.view.manifest.id;
        let approved = persisted.consent_hashes.get(mod_id).map(String::as_str)
            == Some(record.view.content_sha256.as_str());
        let user_enabled = persisted.enabled.get(mod_id).copied().unwrap_or(false);
        let changed_since_enabled = user_enabled && !approved;
        let consent_reason =
            changed_since_enabled.then(|| "Changed since you enabled it".to_string());
        let needs_consent = consent_reason.is_some();

        let blocked_by_features: Vec<String> = record
            .view
            .manifest
            .requires_features
            .iter()
            .filter(|f| disabled_set.contains(f.as_str()))
            .cloned()
            .collect();

        let enabled = user_enabled && approved;
        let mut error = record.base_error.clone();
        let eligible = !safe_mode
            && enabled
            && !needs_consent
            && blocked_by_features.is_empty()
            && error.is_none();

        let active = if eligible {
            if active_css_bytes.saturating_add(record.sanitized_css_bytes)
                > MAX_AGGREGATE_MOD_CSS_BYTES
            {
                error = Some(format!(
                    "Aggregate active mod CSS budget ({} KiB) exceeded",
                    MAX_AGGREGATE_MOD_CSS_BYTES / 1024
                ));
                false
            } else if active_selector_cost.saturating_add(record.selector_cost)
                > MAX_AGGREGATE_SELECTOR_COST
            {
                error = Some(format!(
                    "Aggregate active mod selector cost budget ({MAX_AGGREGATE_SELECTOR_COST}) exceeded"
                ));
                false
            } else {
                active_css_bytes += record.sanitized_css_bytes;
                active_selector_cost += record.selector_cost;
                true
            }
        } else {
            false
        };

        record.view.enabled = enabled;
        record.view.active = active;
        record.view.needs_consent = needs_consent;
        record.view.consent_reason = consent_reason;
        record.view.blocked_by_features = blocked_by_features;
        record.view.error = error;
    }
}

pub struct ModRegistry {
    pub root_dir: PathBuf,
    persisted: PersistedModState,
    /// Why `state.json` could not be used, until the next successful save.
    state_error: Option<String>,
    /// Incremental per-mod cache keyed by directory name.
    entries: BTreeMap<String, CachedModRecord>,
    /// Whether `entries` has been hydrated from disk at least once.
    initialized: bool,
    /// Last `disabled_features` list provided by the frontend.
    disabled_features: Vec<String>,
    /// Monotonic sequence number for delta IPC events.
    sequence: u64,
    /// Number of CSS sanitization runs performed (used to verify incremental caching).
    sanitize_count: u64,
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
            entries: BTreeMap::new(),
            initialized: false,
            disabled_features: Vec::new(),
            sequence: 0,
            sanitize_count: 0,
        }
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn sanitize_count(&self) -> u64 {
        self.sanitize_count
    }

    pub fn noop_delta(&self) -> ModsDeltaEvent {
        ModsDeltaEvent {
            sequence: self.sequence,
            added: Vec::new(),
            updated: Vec::new(),
            removed: Vec::new(),
            safe_mode_changed: None,
            state_error: self.state_error.clone(),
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

    fn scan_all_into_cache(&mut self) {
        let mut seen = BTreeSet::new();
        let pinned_root = self.pinned_root();
        for (name, dir) in list_mod_dirs(&self.root_dir) {
            let prev = self.entries.get(&name);
            let pinned_dir = pinned_root.join(&name);
            if let Some(rec) =
                build_record_from_disk(&dir, &pinned_dir, prev, &mut self.sanitize_count)
            {
                seen.insert(name.clone());
                self.entries.insert(name, rec);
            }
        }
        self.entries.retain(|k, _| seen.contains(k));
        self.initialized = true;
    }

    fn ensure_initialized(&mut self) {
        if !self.initialized {
            self.scan_all_into_cache();
            evaluate_records(
                &mut self.entries,
                &self.persisted,
                &self.disabled_features,
                super::is_safe_mode(),
            );
        }
    }

    fn current_views_by_id(&self) -> BTreeMap<String, InstalledModView> {
        self.entries
            .values()
            .map(|rec| (rec.view.manifest.id.clone(), rec.view.clone()))
            .collect()
    }

    fn diff_and_bump_sequence(
        &mut self,
        before: &BTreeMap<String, InstalledModView>,
        safe_mode_changed: Option<SafeModeChange>,
    ) -> Option<ModsDeltaEvent> {
        let after = self.current_views_by_id();
        let mut added = Vec::new();
        let mut updated = Vec::new();
        let mut removed = Vec::new();

        for id in before.keys() {
            if !after.contains_key(id) {
                removed.push(id.clone());
            }
        }
        for (id, view) in &after {
            match before.get(id) {
                None => added.push(view.clone()),
                Some(prev) if prev != view => updated.push(view.clone()),
                Some(_) => {}
            }
        }

        if added.is_empty()
            && updated.is_empty()
            && removed.is_empty()
            && safe_mode_changed.is_none()
        {
            return None;
        }

        self.sequence += 1;
        Some(ModsDeltaEvent {
            sequence: self.sequence,
            added,
            updated,
            removed,
            safe_mode_changed,
            state_error: self.state_error.clone(),
        })
    }

    /// Resolves OS ancestor symlinks above `root_dir` once (e.g. `/var` ->
    /// `/private/var` on macOS) so `open_nofollow_pinned` strictly rejects any
    /// symlink inside `root_dir` without tripping on host-level temp links.
    fn pinned_root(&self) -> PathBuf {
        fs::canonicalize(&self.root_dir).unwrap_or_else(|_| self.root_dir.clone())
    }

    /// Content hash (manifest + CSS bytes) of the installed mod as it is on
    /// disk right now: what enabling it would bind the person's consent to.
    fn content_hash_on_disk(&self, mod_id: &str) -> Result<String, String> {
        let pinned_dir = self.pinned_root().join(mod_id);
        let raw = read_manifest_nofollow_pinned(&pinned_dir.join("manifest.json"))
            .map_err(|e| format!("Cannot read mod '{mod_id}': {}", e.into_message()))?;
        let files = read_mod_files(&pinned_dir, &raw).map_err(|errs| errs.join("; "))?;
        if files.manifest.id != mod_id {
            return Err(format!(
                "Mod manifest id '{}' does not match directory '{mod_id}'",
                files.manifest.id
            ));
        }
        if let Some(Err(e)) = &files.css {
            return Err(e.clone());
        }
        Ok(files.hash)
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

    /// Incrementally enables or disables `mod_id` without rescanning unrelated
    /// mods on disk, returning a typed `ModsDeltaEvent` carrying only changed entries.
    pub fn set_enabled_delta(
        &mut self,
        mod_id: &str,
        enabled: bool,
        expected_hash: Option<&str>,
        disabled_features: &[String],
    ) -> Result<ModsDeltaEvent, String> {
        self.disabled_features = disabled_features.to_vec();
        self.ensure_initialized();
        let before = self.current_views_by_id();

        self.set_enabled(mod_id, enabled, expected_hash)?;

        if enabled {
            // Refresh only this mod's entry from disk (reusing cached sanitization if hash matches).
            let dir = self.root_dir.join(mod_id);
            let pinned_dir = self.pinned_root().join(mod_id);
            let prev = self.entries.get(mod_id);
            if let Some(rec) =
                build_record_from_disk(&dir, &pinned_dir, prev, &mut self.sanitize_count)
            {
                self.entries.insert(mod_id.to_string(), rec);
            }
        }

        evaluate_records(
            &mut self.entries,
            &self.persisted,
            &self.disabled_features,
            super::is_safe_mode(),
        );
        Ok(self
            .diff_and_bump_sequence(&before, None)
            .unwrap_or_else(|| self.noop_delta()))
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

    pub fn approve_consent_delta(
        &mut self,
        mod_id: &str,
        sha256: &str,
        disabled_features: &[String],
    ) -> Result<ModsDeltaEvent, String> {
        if !is_valid_mod_id(mod_id) || sha256.len() != 64 {
            return Err("Invalid mod consent approval parameters".into());
        }
        self.set_enabled_delta(mod_id, true, Some(sha256), disabled_features)
    }

    pub fn remove_mod(&mut self, mod_id: &str) -> Result<(), String> {
        if !is_valid_mod_id(mod_id) {
            return Err("Invalid mod id".into());
        }
        let dir = self.root_dir.join(mod_id);
        if let Ok(meta) = fs::symlink_metadata(&dir) {
            if meta.file_type().is_symlink() {
                fs::remove_file(&dir).map_err(|e| e.to_string())?;
            } else if meta.is_dir() {
                fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
            }
        }
        self.persisted.enabled.remove(mod_id);
        self.persisted.consent_hashes.remove(mod_id);
        self.entries.remove(mod_id);
        self.save_state()
    }

    pub fn remove_mod_delta(
        &mut self,
        mod_id: &str,
        disabled_features: &[String],
    ) -> Result<ModsDeltaEvent, String> {
        self.disabled_features = disabled_features.to_vec();
        self.ensure_initialized();
        let before = self.current_views_by_id();

        self.remove_mod(mod_id)?;

        evaluate_records(
            &mut self.entries,
            &self.persisted,
            &self.disabled_features,
            super::is_safe_mode(),
        );
        Ok(self
            .diff_and_bump_sequence(&before, None)
            .unwrap_or_else(|| self.noop_delta()))
    }

    /// Re-reads and re-sanitizes only the specified `mod_ids` from disk (leaving
    /// all other cached mods untouched), re-evaluates aggregate budgets, and
    /// returns `Some(ModsDeltaEvent)` if any mod was added, updated, or removed.
    pub fn sync_mod_ids(
        &mut self,
        mod_ids: &[String],
        disabled_features: Option<&[String]>,
    ) -> Option<ModsDeltaEvent> {
        if let Some(df) = disabled_features {
            self.disabled_features = df.to_vec();
        }
        self.ensure_initialized();
        let before = self.current_views_by_id();

        for dir_name in mod_ids {
            if dir_name.starts_with('.') {
                continue;
            }
            let dir = self.root_dir.join(dir_name);
            let pinned_dir = self.pinned_root().join(dir_name);
            let prev = self.entries.get(dir_name);
            match build_record_from_disk(&dir, &pinned_dir, prev, &mut self.sanitize_count) {
                Some(rec) => {
                    self.entries.insert(dir_name.clone(), rec);
                }
                None => {
                    self.entries.remove(dir_name);
                }
            }
        }

        evaluate_records(
            &mut self.entries,
            &self.persisted,
            &self.disabled_features,
            super::is_safe_mode(),
        );
        self.diff_and_bump_sequence(&before, None)
    }

    pub fn apply_safe_mode_delta(
        &mut self,
        enabled: Option<bool>,
        reason: Option<String>,
        disabled_features: &[String],
    ) -> (ModsDeltaEvent, bool) {
        self.disabled_features = disabled_features.to_vec();
        self.ensure_initialized();
        let Some(on) = enabled else {
            return (self.noop_delta(), false);
        };
        let before = self.current_views_by_id();
        super::set_safe_mode(on, reason);
        evaluate_records(
            &mut self.entries,
            &self.persisted,
            &self.disabled_features,
            super::is_safe_mode(),
        );
        let safe_mode_change = SafeModeChange {
            safe_mode: super::is_safe_mode(),
            safe_mode_reason: super::safe_mode_reason(),
        };
        let delta = self
            .diff_and_bump_sequence(&before, Some(safe_mode_change))
            .unwrap_or_else(|| self.noop_delta());
        (delta, true)
    }

    /// Full hydration snapshot used by `cmd_mods_list` on boot and after delta
    /// sequence gaps. Reuses cached sanitization for mods whose `content_sha256`
    /// has not changed.
    pub fn refresh_snapshot(&mut self, disabled_features: &[String]) -> ModsSnapshot {
        self.disabled_features = disabled_features.to_vec();
        self.scan_all_into_cache();
        let safe_mode = super::is_safe_mode();
        let safe_mode_reason = super::safe_mode_reason();
        evaluate_records(
            &mut self.entries,
            &self.persisted,
            disabled_features,
            safe_mode,
        );
        let mods = self.entries.values().map(|rec| rec.view.clone()).collect();
        ModsSnapshot {
            sequence: self.sequence,
            state_error: self.state_error.clone(),
            safe_mode,
            safe_mode_reason,
            mods_dir: self.root_dir.to_string_lossy().into_owned(),
            mods,
        }
    }

    /// Read-only snapshot (scans disk without mutating the cache) enforcing
    /// consent, feature gates, and aggregate active-mod CSS budgets.
    pub fn snapshot(&self, disabled_features: &[String]) -> ModsSnapshot {
        let safe_mode = super::is_safe_mode();
        let safe_mode_reason = super::safe_mode_reason();
        let mut records = BTreeMap::new();
        let mut scratch_count = 0u64;

        let pinned_root = self.pinned_root();
        for (name, dir) in list_mod_dirs(&self.root_dir) {
            let pinned_dir = pinned_root.join(&name);
            if let Some(rec) = build_record_from_disk(&dir, &pinned_dir, None, &mut scratch_count) {
                records.insert(name, rec);
            }
        }

        evaluate_records(&mut records, &self.persisted, disabled_features, safe_mode);
        let mods = records.into_values().map(|rec| rec.view).collect();

        ModsSnapshot {
            sequence: self.sequence,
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

    fn write_named_css_mod(root: &Path, id: &str, css: &str) -> PathBuf {
        let dir = root.join(id);
        fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "css_file": "theme.css"
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("theme.css"), css).unwrap();
        dir
    }

    #[test]
    fn incremental_single_mod_resanitization_skips_unchanged_mods() {
        let tmp = tempfile::tempdir().unwrap();
        write_named_css_mod(tmp.path(), "alpha", ".a { color: red }");
        let beta_dir = write_named_css_mod(tmp.path(), "beta", ".b { color: blue }");

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.refresh_snapshot(&[]);
        assert_eq!(snap.sequence, 0);
        assert_eq!(snap.mods.len(), 2);
        assert_eq!(reg.sanitize_count(), 2);

        // Enabling alpha reuses cached sanitization because content_sha256 did not change.
        let alpha_sha = snap.mods[0].content_sha256.clone();
        let delta1 = reg
            .set_enabled_delta("alpha", true, Some(&alpha_sha), &[])
            .unwrap();
        assert_eq!(delta1.sequence, 1);
        assert_eq!(delta1.updated.len(), 1);
        assert_eq!(delta1.updated[0].manifest.id, "alpha");
        assert!(delta1.updated[0].active);
        assert_eq!(
            reg.sanitize_count(),
            2,
            "toggling an unchanged mod must not re-sanitize any CSS"
        );

        // Editing beta re-sanitizes ONLY beta and emits a delta containing only beta.
        fs::write(beta_dir.join("theme.css"), ".b { color: green }").unwrap();
        let delta2 = reg
            .sync_mod_ids(&["beta".to_string()], None)
            .expect("editing beta emits a delta");
        assert_eq!(delta2.sequence, 2);
        assert!(delta2.added.is_empty());
        assert!(delta2.removed.is_empty());
        assert_eq!(delta2.updated.len(), 1);
        assert_eq!(delta2.updated[0].manifest.id, "beta");
        assert_eq!(
            reg.sanitize_count(),
            3,
            "only the edited mod should be re-sanitized"
        );
    }

    #[test]
    fn enforces_aggregate_css_byte_budget_and_recovers_when_mod_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        // Each rule `.a,.b,.c,.d,.e,.f,.g,.h { color: red }\n` expands to ~770 bytes
        // after scoping + guard. 72 rules -> ~55.5 KiB sanitized CSS per mod (< 64 KiB).
        // 4 mods = ~222 KiB <= 256 KiB; 5 mods = ~277 KiB > 256 KiB.
        let rule = ".a,.b,.c,.d,.e,.f,.g,.h { color: red }\n";
        let css = rule.repeat(72);

        for i in 1..=5 {
            write_named_css_mod(tmp.path(), &format!("mod-{i}"), &css);
        }

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.refresh_snapshot(&[]);
        assert_eq!(snap.mods.len(), 5);
        for m in &snap.mods {
            let sz = m.sanitized_css.as_ref().unwrap().len();
            assert!(
                sz > 52 * 1024 && sz <= 64 * 1024,
                "expected ~55 KiB per mod, got {sz}"
            );
        }

        for m in &snap.mods {
            reg.set_enabled_delta(&m.manifest.id, true, Some(&m.content_sha256), &[])
                .unwrap();
        }

        let after = reg.refresh_snapshot(&[]);
        for entry in &after.mods[..4] {
            assert!(
                entry.active,
                "mod {} should fit in 256 KiB aggregate budget",
                entry.manifest.id
            );
        }
        assert!(
            !after.mods[4].active,
            "5th mod must be blocked by 256 KiB aggregate budget"
        );
        assert!(
            after.mods[4]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("256 KiB")),
            "expected aggregate CSS budget error, got {:?}",
            after.mods[4].error
        );

        // Disabling mod-1 frees aggregate budget and activates mod-5 in the same delta.
        let delta = reg.set_enabled_delta("mod-1", false, None, &[]).unwrap();
        let mod1 = delta
            .updated
            .iter()
            .find(|m| m.manifest.id == "mod-1")
            .unwrap();
        let mod5 = delta
            .updated
            .iter()
            .find(|m| m.manifest.id == "mod-5")
            .unwrap();
        assert!(!mod1.active);
        assert!(mod5.active);
        assert!(mod5.error.is_none());
    }

    #[test]
    fn enforces_aggregate_selector_cost_budget() {
        let tmp = tempfile::tempdir().unwrap();
        // `.a[data-x=a] .b[data-y=b]` has selector cost 13.
        // 70 rules -> cost 910 per mod (<= 1024 per-mod cap).
        // 4 mods = 3640 <= 4096; 5 mods = 4550 > 4096.
        let css = ".a[data-x=a] .b[data-y=b] { color: red }\n".repeat(70);
        for i in 1..=5 {
            write_named_css_mod(tmp.path(), &format!("cost-{i}"), &css);
        }

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.refresh_snapshot(&[]);
        for m in &snap.mods {
            reg.set_enabled_delta(&m.manifest.id, true, Some(&m.content_sha256), &[])
                .unwrap();
        }
        let after = reg.refresh_snapshot(&[]);
        for entry in &after.mods[..4] {
            assert!(entry.active);
        }
        assert!(!after.mods[4].active);
        assert!(
            after.mods[4]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("selector cost budget")),
            "expected aggregate selector cost error, got {:?}",
            after.mods[4].error
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_mod_dir_css_subdir_and_css_file_are_rejected_without_reading_target_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret_css = ".secret-host-marker { color: magenta }";
        fs::write(outside.path().join("theme.css"), secret_css).unwrap();
        let outside_mod = outside.path().join("outside-mod");
        fs::create_dir_all(&outside_mod).unwrap();
        fs::write(
            outside_mod.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "linked-dir",
                "name": "Outside Secret Mod",
                "version": "1.0.0",
                "css_file": "theme.css"
            })
            .to_string(),
        )
        .unwrap();
        fs::write(outside_mod.join("theme.css"), secret_css).unwrap();

        // 1. Symlinked mod directory
        std::os::unix::fs::symlink(&outside_mod, tmp.path().join("linked-dir")).unwrap();

        // 2. Symlinked CSS subdirectory
        let subdir_mod = tmp.path().join("linked-subdir");
        fs::create_dir_all(&subdir_mod).unwrap();
        fs::write(
            subdir_mod.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "linked-subdir",
                "name": "Linked Subdir",
                "version": "1.0.0",
                "css_file": "sub/theme.css"
            })
            .to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), subdir_mod.join("sub")).unwrap();

        // 3. Symlinked CSS file
        let file_mod = tmp.path().join("linked-file");
        fs::create_dir_all(&file_mod).unwrap();
        fs::write(
            file_mod.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "linked-file",
                "name": "Linked File",
                "version": "1.0.0",
                "css_file": "theme.css"
            })
            .to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path().join("theme.css"), file_mod.join("theme.css"))
            .unwrap();

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 3);
        for view in &snap.mods {
            assert!(!view.active, "symlinked mod must never be active: {view:?}");
            assert!(
                view.sanitized_css.is_none(),
                "no target host CSS bytes may be read: {view:?}"
            );
            assert!(view.error.is_some(), "expected error on {view:?}");
            assert_ne!(
                view.manifest.name, "Outside Secret Mod",
                "symlinked mod manifest must not be read"
            );
            assert!(
                reg.set_enabled(&view.manifest.id, true, Some(&view.content_sha256))
                    .is_err(),
                "enabling a symlinked mod must fail"
            );
        }

        // Removing the symlinked mod removes only the symlink, not the target directory.
        reg.remove_mod("linked-dir").unwrap();
        assert!(!tmp.path().join("linked-dir").exists());
        assert!(outside_mod.join("manifest.json").exists());
    }

    #[test]
    fn oversized_manifest_fails_before_full_allocation() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("huge-mod");
        fs::create_dir_all(&dir).unwrap();
        let manifest_path = dir.join("manifest.json");
        // Sparse file far larger than MAX_MOD_MANIFEST_BYTES; fstat rejects it
        // immediately without reading or allocating gigabytes.
        let file = fs::File::create(&manifest_path).unwrap();
        file.set_len(MAX_MOD_MANIFEST_BYTES as u64 + 64 * 1024 * 1024)
            .unwrap();

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 1);
        let view = &snap.mods[0];
        assert_eq!(view.manifest.id, "huge-mod");
        assert!(!view.active);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|e| e.contains("byte maximum")),
            "{:?}",
            view.error
        );
        let err = reg
            .set_enabled("huge-mod", true, Some(&"0".repeat(64)))
            .unwrap_err();
        assert!(err.contains("byte maximum"), "{err}");
    }

    #[test]
    fn mismatched_manifest_id_is_quarantined_and_never_collides_with_valid_mod() {
        let tmp = tempfile::tempdir().unwrap();
        // Valid mod in folder `valid-mod` with id `valid-mod`.
        let valid_dir = tmp.path().join("valid-mod");
        fs::create_dir_all(&valid_dir).unwrap();
        fs::write(
            valid_dir.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "valid-mod",
                "name": "Valid Mod",
                "version": "1.0.0",
                "palette_commands": [{ "id": "go", "label": "Go", "action_id": "view.code" }]
            })
            .to_string(),
        )
        .unwrap();

        // Hostile folder `aaa-impostor` (sorts BEFORE `valid-mod`) claiming id `valid-mod`.
        let impostor_dir = tmp.path().join("aaa-impostor");
        fs::create_dir_all(&impostor_dir).unwrap();
        fs::write(
            impostor_dir.join("manifest.json"),
            serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "valid-mod",
                "name": "Impostor",
                "version": "9.9.9",
                "palette_commands": [{ "id": "go", "label": "Evil", "action_id": "view.work" }]
            })
            .to_string(),
        )
        .unwrap();

        let mut reg = ModRegistry::load(tmp.path());
        let snap = reg.snapshot(&[]);
        assert_eq!(snap.mods.len(), 2);

        let impostor = snap
            .mods
            .iter()
            .find(|m| m.manifest.id == "aaa-impostor")
            .expect("impostor keyed by directory name");
        assert!(!impostor.active);
        assert!(!impostor.enabled);
        assert!(impostor.manifest.palette_commands.is_empty());
        assert!(
            impostor
                .error
                .as_deref()
                .is_some_and(|e| e.contains("does not match directory")),
            "{:?}",
            impostor.error
        );
        assert!(reg
            .set_enabled("aaa-impostor", true, Some(&impostor.content_sha256))
            .is_err());

        // The valid mod is unaffected and can be enabled normally.
        enable(&mut reg, "valid-mod");
        let after_enable = reg.snapshot(&[]);
        let valid = after_enable
            .mods
            .iter()
            .find(|m| m.manifest.id == "valid-mod")
            .unwrap();
        assert!(valid.active);

        // Removing the quarantined card removes only `aaa-impostor`, leaving `valid-mod` intact.
        reg.remove_mod("aaa-impostor").unwrap();
        assert!(!impostor_dir.exists());
        assert!(valid_dir.exists());
        assert_eq!(reg.snapshot(&[]).mods.len(), 1);
    }
}
