//! File-backed portable keybindings (`~/.config/waylode/keybindings.json`).
//!
//! Resolves the configuration directory via [`crate::tool_config::default_config_dir`],
//! validates versioned JSON documents, writes updates atomically (preserving dotfiles
//! symlinks), keeps the last valid keymap active when hand-edited JSON is malformed,
//! and watches the file for live reloads under the `gui` feature.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const KEYBINDINGS_FILE_NAME: &str = "keybindings.json";
pub const KEYBINDINGS_SCHEMA_VERSION: u32 = 2;
pub const EVENT_KEYBINDINGS_CHANGED: &str = "waylode:keybindings-changed";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedKeyOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub views: Option<BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformKeyOverrides {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macos: Option<ScopedKeyOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<ScopedKeyOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linux: Option<ScopedKeyOverrides>,
}

impl PlatformKeyOverrides {
    pub fn is_empty(&self) -> bool {
        self.macos.is_none() && self.windows.is_none() && self.linux.is_none()
    }
}

fn default_version() -> u32 {
    KEYBINDINGS_SCHEMA_VERSION
}

/// Versioned portable keybindings schema persisted in `~/.config/waylode/keybindings.json`
/// and mirrored in [`UserConfigSnapshot::keys`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserKeysConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_key: Option<String>,
    #[serde(default)]
    pub global: BTreeMap<String, String>,
    #[serde(default)]
    pub terminal: BTreeMap<String, String>,
    #[serde(default)]
    pub tasks: BTreeMap<String, String>,
    #[serde(default)]
    pub diff: BTreeMap<String, String>,
    #[serde(default)]
    pub views: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub leader: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<PlatformKeyOverrides>,
}

impl Default for UserKeysConfig {
    fn default() -> Self {
        Self {
            version: KEYBINDINGS_SCHEMA_VERSION,
            preset: Some("default".to_string()),
            leader_key: Some("Ctrl+Space".to_string()),
            global: BTreeMap::new(),
            terminal: BTreeMap::new(),
            tasks: BTreeMap::new(),
            diff: BTreeMap::new(),
            views: BTreeMap::new(),
            leader: BTreeMap::new(),
            platform: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserUiConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFileError {
    pub file: String,
    pub message: String,
    pub sidecar_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfigSnapshot {
    pub config_dir: String,
    pub file_exists: bool,
    pub ui: UserUiConfig,
    pub keys: UserKeysConfig,
    pub errors: Vec<ConfigFileError>,
    pub migrated: bool,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeybindingsValidationResult {
    pub valid: bool,
    pub errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<UserKeysConfig>,
}

/// Resolves the Waylode config directory using [`crate::tool_config::default_config_dir`].
pub fn config_dir() -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("WAYLODE_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    crate::tool_config::default_config_dir()
}

pub fn keybindings_file_path(dir: &Path) -> PathBuf {
    dir.join(KEYBINDINGS_FILE_NAME)
}

fn is_escape_hatch_chord(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let sep = if lower.contains('+') { '+' } else { '-' };
    let mut parts: Vec<&str> = lower.split(sep).filter(|p| !p.is_empty()).collect();
    let Some(key) = parts.pop() else {
        return false;
    };
    if key != "escape" && key != "esc" {
        return false;
    }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut meta = false;
    for part in parts {
        match part {
            "ctrl" | "control" => ctrl = true,
            "alt" | "opt" | "option" => alt = true,
            "shift" => shift = true,
            "cmd" | "meta" | "super" | "command" | "cmdorctrl" | "mod" => meta = true,
            _ => return false,
        }
    }
    ctrl && alt && shift && !meta
}

fn strip_escape_hatch_from_map(map: &mut BTreeMap<String, String>) -> bool {
    let before = map.len();
    map.retain(|chord, _| !is_escape_hatch_chord(chord));
    map.len() != before
}

fn sanitize_escape_hatch(keys: &mut UserKeysConfig) -> bool {
    let mut stripped = false;
    stripped |= strip_escape_hatch_from_map(&mut keys.global);
    stripped |= strip_escape_hatch_from_map(&mut keys.terminal);
    stripped |= strip_escape_hatch_from_map(&mut keys.tasks);
    stripped |= strip_escape_hatch_from_map(&mut keys.diff);
    for view_map in keys.views.values_mut() {
        stripped |= strip_escape_hatch_from_map(view_map);
    }
    if let Some(platform) = keys.platform.as_mut() {
        for os_over in [
            &mut platform.macos,
            &mut platform.windows,
            &mut platform.linux,
        ] {
            if let Some(ov) = os_over.as_mut() {
                if let Some(m) = ov.global.as_mut() {
                    stripped |= strip_escape_hatch_from_map(m);
                }
                if let Some(m) = ov.terminal.as_mut() {
                    stripped |= strip_escape_hatch_from_map(m);
                }
                if let Some(m) = ov.tasks.as_mut() {
                    stripped |= strip_escape_hatch_from_map(m);
                }
                if let Some(m) = ov.diff.as_mut() {
                    stripped |= strip_escape_hatch_from_map(m);
                }
                if let Some(views) = ov.views.as_mut() {
                    for m in views.values_mut() {
                        stripped |= strip_escape_hatch_from_map(m);
                    }
                }
            }
        }
    }
    stripped
}

/// Validates a raw `keybindings.json` document without modifying disk state.
pub fn validate_keybindings_json(raw: &str) -> KeybindingsValidationResult {
    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(err) => {
            return KeybindingsValidationResult {
                valid: false,
                errors: vec![format!("Invalid JSON syntax: {err}")],
                keys: None,
            };
        }
    };
    if !value.is_object() {
        return KeybindingsValidationResult {
            valid: false,
            errors: vec!["Keybindings file root must be a JSON object.".to_string()],
            keys: None,
        };
    }

    let mut keys: UserKeysConfig = match serde_json::from_value(value) {
        Ok(parsed) => parsed,
        Err(err) => {
            return KeybindingsValidationResult {
                valid: false,
                errors: vec![format!("Invalid keybindings schema: {err}")],
                keys: None,
            };
        }
    };

    let mut errors = Vec::new();
    if keys.version == 0 || keys.version > KEYBINDINGS_SCHEMA_VERSION {
        errors.push(format!(
            "Unsupported keybindings schema version {} (expected 1..={}).",
            keys.version, KEYBINDINGS_SCHEMA_VERSION
        ));
    }
    if let Some(ref preset) = keys.preset {
        if preset != "default" && preset != "vim-triage" && preset != "git-keyboard" {
            errors.push(format!(
                "Unknown keymap preset \"{preset}\" (expected \"default\", \"vim-triage\", or \"git-keyboard\")."
            ));
        }
    }
    if let Some(ref platform) = keys.platform {
        if platform.is_empty() {
            keys.platform = None;
        }
    }

    // Never allow overriding the unbindable recovery escape hatch.
    let _ = sanitize_escape_hatch(&mut keys);

    if errors.is_empty() {
        KeybindingsValidationResult {
            valid: true,
            errors,
            keys: Some(keys),
        }
    } else {
        KeybindingsValidationResult {
            valid: false,
            errors,
            keys: None,
        }
    }
}

/// Atomically writes `bytes` to `target` using a temporary sibling file + rename.
/// If `target` is a symlink (e.g. managed in a dotfiles repository), resolves the
/// symlink target so the symlink itself is preserved and the dotfiles file is updated
/// atomically.
pub fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let effective_target = match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
        }
        _ => target.to_path_buf(),
    };

    let parent = effective_target
        .parent()
        .ok_or_else(|| format!("Invalid target path: {}", effective_target.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("Failed to create config directory: {e}"))?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = effective_target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(KEYBINDINGS_FILE_NAME);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to write temporary keybindings file: {err}"));
    }

    if let Err(err) = fs::rename(&tmp_path, &effective_target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to atomically replace {}: {err}",
            effective_target.display()
        ));
    }

    Ok(())
}

struct KeybindingsInner {
    config_dir: PathBuf,
    last_valid: UserKeysConfig,
    has_valid_file: bool,
    errors: Vec<ConfigFileError>,
    revision: u64,
}

impl KeybindingsInner {
    fn new(config_dir: PathBuf) -> Self {
        Self {
            config_dir,
            last_valid: UserKeysConfig::default(),
            has_valid_file: false,
            errors: Vec::new(),
            revision: 0,
        }
    }

    fn reload_from_disk(&mut self) -> UserConfigSnapshot {
        let path = keybindings_file_path(&self.config_dir);
        let file_exists = path.exists();
        if !file_exists {
            self.errors.clear();
            self.has_valid_file = false;
            self.revision = self.revision.saturating_add(1);
            return self.snapshot(false, false);
        }

        match fs::read_to_string(&path) {
            Ok(raw) => {
                let validation = validate_keybindings_json(&raw);
                if validation.valid {
                    if let Some(keys) = validation.keys {
                        self.last_valid = keys;
                        self.has_valid_file = true;
                        self.errors.clear();
                        self.revision = self.revision.saturating_add(1);
                    }
                } else {
                    self.errors = vec![ConfigFileError {
                        file: KEYBINDINGS_FILE_NAME.to_string(),
                        message: validation.errors.join(" "),
                        sidecar_path: path.display().to_string(),
                    }];
                    self.revision = self.revision.saturating_add(1);
                }
            }
            Err(err) => {
                self.errors = vec![ConfigFileError {
                    file: KEYBINDINGS_FILE_NAME.to_string(),
                    message: format!("Unable to read {KEYBINDINGS_FILE_NAME}: {err}"),
                    sidecar_path: path.display().to_string(),
                }];
                self.revision = self.revision.saturating_add(1);
            }
        }

        self.snapshot(true, false)
    }

    fn write_to_disk(
        &mut self,
        mut keys: UserKeysConfig,
        force: bool,
        migrated: bool,
    ) -> Result<UserConfigSnapshot, String> {
        let path = keybindings_file_path(&self.config_dir);

        // Guard: never silently overwrite a malformed hand-edited file unless
        // the caller explicitly requested a forced reset.
        if !force && path.exists() {
            if let Ok(existing) = fs::read_to_string(&path) {
                let check = validate_keybindings_json(&existing);
                if !check.valid {
                    self.errors = vec![ConfigFileError {
                        file: KEYBINDINGS_FILE_NAME.to_string(),
                        message: check.errors.join(" "),
                        sidecar_path: path.display().to_string(),
                    }];
                    return Err(format!(
                        "Refusing to overwrite malformed {KEYBINDINGS_FILE_NAME}. Fix the JSON syntax error or reset keybindings explicitly."
                    ));
                }
            }
        }

        if keys.version == 0 || keys.version > KEYBINDINGS_SCHEMA_VERSION {
            keys.version = KEYBINDINGS_SCHEMA_VERSION;
        }
        if let Some(ref platform) = keys.platform {
            if platform.is_empty() {
                keys.platform = None;
            }
        }
        let _ = sanitize_escape_hatch(&mut keys);

        let mut json = serde_json::to_string_pretty(&keys)
            .map_err(|e| format!("Failed to serialize keybindings: {e}"))?;
        json.push('\n');

        write_file_atomic(&path, json.as_bytes())?;

        self.last_valid = keys;
        self.has_valid_file = true;
        self.errors.clear();
        self.revision = self.revision.saturating_add(1);
        Ok(self.snapshot(true, migrated))
    }

    fn snapshot(&self, file_exists: bool, migrated: bool) -> UserConfigSnapshot {
        UserConfigSnapshot {
            config_dir: self.config_dir.display().to_string(),
            file_exists,
            ui: UserUiConfig {
                leader_key: self.last_valid.leader_key.clone(),
            },
            keys: self.last_valid.clone(),
            errors: self.errors.clone(),
            migrated,
            revision: self.revision,
        }
    }
}

#[derive(Clone)]
pub struct KeybindingsStore {
    inner: Arc<Mutex<KeybindingsInner>>,
}

impl KeybindingsStore {
    pub fn read_snapshot(&self) -> UserConfigSnapshot {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.reload_from_disk()
    }

    pub fn write_keys(
        &self,
        keys: UserKeysConfig,
        force: bool,
        migrated: bool,
    ) -> Result<UserConfigSnapshot, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.write_to_disk(keys, force, migrated)
    }
}

pub struct KeybindingsState {
    inner: Arc<Mutex<KeybindingsInner>>,
    #[cfg(feature = "gui")]
    pub watcher: Mutex<Option<KeybindingsWatcher>>,
}

impl KeybindingsState {
    pub fn store(&self) -> KeybindingsStore {
        KeybindingsStore {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn for_dir(dir: PathBuf) -> Self {
        let mut inner = KeybindingsInner::new(dir);
        let _ = inner.reload_from_disk();
        Self {
            inner: Arc::new(Mutex::new(inner)),
            #[cfg(feature = "gui")]
            watcher: Mutex::new(None),
        }
    }

    pub fn load_default() -> Self {
        let dir = config_dir().unwrap_or_else(|| std::env::temp_dir().join("waylode"));
        Self::for_dir(dir)
    }

    pub fn read_snapshot(&self) -> UserConfigSnapshot {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.reload_from_disk()
    }

    pub fn write_keys(
        &self,
        keys: UserKeysConfig,
        force: bool,
        migrated: bool,
    ) -> Result<UserConfigSnapshot, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.write_to_disk(keys, force, migrated)
    }

    pub fn config_dir(&self) -> PathBuf {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.config_dir.clone()
    }

    #[cfg(feature = "gui")]
    pub fn start_watcher<R: tauri::Runtime>(&self, app: tauri::AppHandle<R>) -> Result<(), String> {
        let dir = self.config_dir();
        let watcher = KeybindingsWatcher::start(app, dir, Arc::clone(&self.inner))?;
        let mut guard = self
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(watcher);
        Ok(())
    }
}

#[cfg(feature = "gui")]
pub struct KeybindingsWatcher {
    _watcher: notify::RecommendedWatcher,
}

#[cfg(feature = "gui")]
impl KeybindingsWatcher {
    fn start<R: tauri::Runtime>(
        app: tauri::AppHandle<R>,
        config_dir: PathBuf,
        inner: Arc<Mutex<KeybindingsInner>>,
    ) -> Result<Self, String> {
        use notify::{Event, RecursiveMode, Watcher};
        use std::sync::mpsc::{self, RecvTimeoutError};
        use std::time::{Duration, Instant};
        use tauri::Emitter;

        fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })
        .map_err(|e| e.to_string())?;

        watcher
            .watch(&config_dir, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;

        // If keybindings.json is a symlink into a dotfiles repo, watch the
        // resolved parent directory as well so edits to the dotfiles target
        // trigger live reload.
        let target_path = keybindings_file_path(&config_dir);
        let mut watched_names = vec![KEYBINDINGS_FILE_NAME.to_string()];
        if let Ok(meta) = fs::symlink_metadata(&target_path) {
            if meta.file_type().is_symlink() {
                if let Ok(resolved) = fs::canonicalize(&target_path) {
                    if let Some(name) = resolved.file_name().and_then(|n| n.to_str()) {
                        watched_names.push(name.to_string());
                    }
                    if let Some(parent) = resolved.parent() {
                        if parent != config_dir {
                            let _ = watcher.watch(parent, RecursiveMode::NonRecursive);
                        }
                    }
                }
            }
        }

        crate::supervisor::spawn_once(
            "waylode-keybindings-watcher",
            "keybindings watcher",
            move || {
                let quiet = Duration::from_millis(150);
                let mut pending = false;
                let mut last_event: Option<Instant> = None;

                let is_relevant = |ev: &Event| -> bool {
                    if ev.paths.is_empty() {
                        return true;
                    }
                    ev.paths.iter().any(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|name| watched_names.iter().any(|w| w == name))
                    })
                };

                loop {
                    let wait = if pending {
                        let elapsed = last_event.map_or(Duration::ZERO, |t| {
                            Instant::now().saturating_duration_since(t)
                        });
                        Some(quiet.saturating_sub(elapsed))
                    } else {
                        None
                    };

                    let received = match wait {
                        Some(timeout) => rx.recv_timeout(timeout),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };

                    match received {
                        Ok(Ok(ev)) => {
                            if is_relevant(&ev) {
                                pending = true;
                                last_event = Some(Instant::now());
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            if pending {
                                pending = false;
                                let snapshot = {
                                    let mut guard = inner
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    guard.reload_from_disk()
                                };
                                let _ = app.emit(EVENT_KEYBINDINGS_CHANGED, snapshot);
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            if pending {
                                let snapshot = {
                                    let mut guard = inner
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    guard.reload_from_disk()
                                };
                                let _ = app.emit(EVENT_KEYBINDINGS_CHANGED, snapshot);
                            }
                            break;
                        }
                    }
                }
            },
        )
        .map_err(|e| e.to_string())?;

        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(label: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "waylode-keybindings-{label}-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("create temp test dir");
        base
    }

    #[test]
    fn writes_atomically_and_reloads_valid_schema() {
        let dir = temp_test_dir("valid-roundtrip");
        let state = KeybindingsState::for_dir(dir.clone());
        let initial = state.read_snapshot();
        assert!(!initial.file_exists);
        assert!(initial.errors.is_empty());

        let mut keys = UserKeysConfig {
            preset: Some("vim-triage".to_string()),
            leader_key: Some("Space".to_string()),
            ..UserKeysConfig::default()
        };
        keys.global
            .insert("CmdOrCtrl+Shift+P".to_string(), "git.pull".to_string());
        keys.global
            .insert("CmdOrCtrl+K".to_string(), "unbind".to_string());
        keys.platform = Some(PlatformKeyOverrides {
            macos: Some(ScopedKeyOverrides {
                global: Some(BTreeMap::from([(
                    "Cmd+Shift+G".to_string(),
                    "git.commit".to_string(),
                )])),
                ..Default::default()
            }),
            windows: None,
            linux: None,
        });

        let written = state
            .write_keys(keys.clone(), false, false)
            .expect("atomic write should succeed");
        assert!(written.file_exists);
        assert!(written.errors.is_empty());
        assert_eq!(written.ui.leader_key.as_deref(), Some("Space"));
        assert_eq!(written.keys, keys);

        let raw = fs::read_to_string(keybindings_file_path(&dir)).expect("file readable");
        assert!(raw.ends_with('\n'));
        assert!(raw.contains("\"git.pull\""));
        assert!(raw.contains("\"unbind\""));

        let reloaded = state.read_snapshot();
        assert!(reloaded.file_exists);
        assert!(reloaded.errors.is_empty());
        assert_eq!(reloaded.keys, keys);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_json_preserves_last_valid_and_refuses_silent_overwrite() {
        let dir = temp_test_dir("malformed-guard");
        let state = KeybindingsState::for_dir(dir.clone());

        let mut valid_keys = UserKeysConfig::default();
        valid_keys
            .global
            .insert("CmdOrCtrl+J".to_string(), "palette.open".to_string());
        state
            .write_keys(valid_keys.clone(), false, false)
            .expect("initial write");

        let broken = "{ \"version\": 2, \"global\": { broken json";
        fs::write(keybindings_file_path(&dir), broken).expect("write broken json");

        let snap = state.read_snapshot();
        assert!(snap.file_exists);
        assert_eq!(snap.errors.len(), 1);
        assert_eq!(snap.errors[0].file, KEYBINDINGS_FILE_NAME);
        assert!(snap.errors[0].message.contains("Invalid JSON syntax"));
        // Last valid bindings are preserved!
        assert_eq!(snap.keys, valid_keys);

        // Non-forced write must refuse to overwrite the broken file.
        let refused = state.write_keys(UserKeysConfig::default(), false, false);
        assert!(refused.is_err());
        assert_eq!(
            fs::read_to_string(keybindings_file_path(&dir)).unwrap(),
            broken
        );

        // Explicit forced reset succeeds and clears errors.
        let reset = state
            .write_keys(UserKeysConfig::default(), true, false)
            .expect("forced reset should succeed");
        assert!(reset.errors.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strips_escape_hatch_override_attempts() {
        let raw = r#"{
            "version": 2,
            "global": {
                "ctrl-alt-shift-escape": "palette.open",
                "CmdOrCtrl+J": "palette.open"
            }
        }"#;
        let res = validate_keybindings_json(raw);
        assert!(res.valid);
        let keys = res.keys.expect("parsed keys");
        assert!(!keys.global.contains_key("ctrl-alt-shift-escape"));
        assert_eq!(
            keys.global.get("CmdOrCtrl+J").map(String::as_str),
            Some("palette.open")
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_preserves_dotfiles_symlink() {
        use std::os::unix::fs::symlink;

        let dir = temp_test_dir("symlink-dotfiles");
        let dotfiles_dir = dir.join("dotfiles");
        let cfg_dir = dir.join("config");
        fs::create_dir_all(&dotfiles_dir).unwrap();
        fs::create_dir_all(&cfg_dir).unwrap();

        let real_file = dotfiles_dir.join("keybindings.json");
        fs::write(&real_file, "{ \"version\": 2 }\n").unwrap();
        let link_path = keybindings_file_path(&cfg_dir);
        symlink(&real_file, &link_path).unwrap();

        let state = KeybindingsState::for_dir(cfg_dir.clone());
        let mut keys = UserKeysConfig::default();
        keys.global
            .insert("CmdOrCtrl+Shift+U".to_string(), "git.push".to_string());
        state
            .write_keys(keys, false, false)
            .expect("write through symlink");

        assert!(
            fs::symlink_metadata(&link_path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "symlink must be preserved"
        );
        let dotfiles_content = fs::read_to_string(&real_file).unwrap();
        assert!(dotfiles_content.contains("\"git.push\""));

        let _ = fs::remove_dir_all(&dir);
    }
}
