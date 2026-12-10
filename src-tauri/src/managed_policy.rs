//! Unified read-only enterprise MDM managed policy loader.
//!
//! Reads administrator-provisioned configuration from native OS locations:
//! - macOS: `/Library/Managed Preferences/dev.vbcr.waylode.plist` (XML and binary plists)
//! - Windows: `HKLM\SOFTWARE\Policies\Waylode` (registry) layered over
//!   `%ProgramData%\Waylode\managed\managed.json`
//! - Linux: root-owned `/etc/waylode/managed.json`
//!
//! Security posture:
//! - Read-only: never writes to system policy paths.
//! - Unmanaged consumer installs (no managed policy present) return
//!   `Ok(ManagedPolicy::default())` so `tools.json` and `channel.json` remain
//!   the default path.
//! - Fail-closed: if a managed policy path exists but is a symlink, writable by
//!   non-administrators, oversized, malformed, or contains invalid values,
//!   loading returns `Err(ManagedPolicyError)` so callers refuse silent fallback.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use url::Url;

/// macOS MDM Managed Preferences plist path.
pub const MACOS_MANAGED_PLIST_PATH: &str = "/Library/Managed Preferences/dev.vbcr.waylode.plist";
/// Linux managed policy JSON path.
pub const LINUX_MANAGED_JSON_PATH: &str = "/etc/waylode/managed.json";
/// Windows registry policy subkey under `HKEY_LOCAL_MACHINE`.
pub const WINDOWS_POLICY_SUBKEY: &str = r"SOFTWARE\Policies\Waylode";
/// Relative JSON filename inside Windows `%ProgramData%\Waylode\managed`.
pub const WINDOWS_MANAGED_JSON_FILE: &str = "managed.json";
/// Maximum allowed managed policy file size (1 MiB).
pub const MAX_POLICY_BYTES: u64 = 1024 * 1024;

/// Format of a file-backed managed policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyFileFormat {
    Json,
    Plist,
}

/// Fail-closed error returned when a managed policy exists but cannot be
/// trusted or parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagedPolicyError {
    SymlinkRejected(String),
    InsecurePermissions(String),
    OversizedFile { path: String, max_bytes: u64 },
    MalformedPolicy(String),
    InvalidPolicyValue(String),
    Io(String),
}

impl fmt::Display for ManagedPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SymlinkRejected(msg) => write!(f, "managed policy symlink rejected: {msg}"),
            Self::InsecurePermissions(msg) => {
                write!(f, "managed policy insecure permissions: {msg}")
            }
            Self::OversizedFile { path, max_bytes } => {
                write!(
                    f,
                    "managed policy '{path}' exceeds maximum size of {max_bytes} bytes"
                )
            }
            Self::MalformedPolicy(msg) => write!(f, "malformed managed policy: {msg}"),
            Self::InvalidPolicyValue(msg) => write!(f, "invalid managed policy value: {msg}"),
            Self::Io(msg) => write!(f, "managed policy I/O error: {msg}"),
        }
    }
}

impl std::error::Error for ManagedPolicyError {}

/// Unified read-only enterprise policy loaded from native OS MDM stores.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ManagedPolicy {
    /// When `Some(true)`, automatic and manual in-app updates are disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates_disabled: Option<bool>,
    /// When set (`"stable"` or `"preview"`), pins the update channel and locks
    /// `channel.json` against user overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_channel: Option<String>,
    /// When set, restricts update downloads/manifests to this HTTPS base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_update_base_url: Option<String>,
    /// Hex-encoded Ed25519 organization trust root public key for `wayloded`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_trust_root_pubkey_hex: Option<String>,
    /// Partial `ToolConfig` JSON object merged over user-writable `tools.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<serde_json::Map<String, serde_json::Value>>,
    /// Top-level `tools.json` field names locked by policy (automatically
    /// populated with every key present in `tools` plus any explicit entries).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub locked_fields: BTreeSet<String>,
    /// Human-readable source identifier (e.g. path or registry key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl ManagedPolicy {
    /// Returns `true` if any managed policy field is active.
    pub fn is_managed(&self) -> bool {
        self.updates_disabled.is_some()
            || self.pinned_channel.is_some()
            || self.custom_update_base_url.is_some()
            || self.org_trust_root_pubkey_hex.is_some()
            || self.has_tool_overrides()
            || !self.locked_fields.is_empty()
    }

    /// Returns `true` if managed policy specifies any `tools.json` overrides.
    pub fn has_tool_overrides(&self) -> bool {
        self.tools.as_ref().is_some_and(|map| !map.is_empty())
    }

    /// Returns `true` if the given top-level `tools.json` field is locked.
    pub fn is_tool_field_locked(&self, field: &str) -> bool {
        self.locked_fields.contains(field)
            || self
                .tools
                .as_ref()
                .is_some_and(|map| map.contains_key(field))
    }

    /// Validates all fields fail-closed and populates `locked_fields` from `tools`.
    pub fn validate(mut self) -> Result<Self, ManagedPolicyError> {
        if let Some(ref channel) = self.pinned_channel {
            let normalized = channel.trim().to_ascii_lowercase();
            if normalized != "stable" && normalized != "preview" {
                return Err(ManagedPolicyError::InvalidPolicyValue(format!(
                    "pinned_channel must be 'stable' or 'preview', got '{channel}'"
                )));
            }
            self.pinned_channel = Some(normalized);
        }

        if let Some(ref raw_url) = self.custom_update_base_url {
            let trimmed = raw_url.trim();
            let parsed = Url::parse(trimmed).map_err(|e| {
                ManagedPolicyError::InvalidPolicyValue(format!(
                    "custom_update_base_url '{raw_url}' is not a valid URL: {e}"
                ))
            })?;
            if parsed.scheme() != "https" {
                return Err(ManagedPolicyError::InvalidPolicyValue(format!(
                    "custom_update_base_url must use https, got '{}'",
                    parsed.scheme()
                )));
            }
            if parsed.host_str().is_none() {
                return Err(ManagedPolicyError::InvalidPolicyValue(
                    "custom_update_base_url must include a host".to_string(),
                ));
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(ManagedPolicyError::InvalidPolicyValue(
                    "custom_update_base_url must not embed credentials".to_string(),
                ));
            }
            if parsed.query().is_some() || parsed.fragment().is_some() {
                return Err(ManagedPolicyError::InvalidPolicyValue(
                    "custom_update_base_url must not contain query or fragment".to_string(),
                ));
            }
            self.custom_update_base_url =
                Some(parsed.to_string().trim_end_matches('/').to_string());
        }

        if let Some(ref key) = self.org_trust_root_pubkey_hex {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                return Err(ManagedPolicyError::InvalidPolicyValue(
                    "org_trust_root_pubkey_hex must not be empty".to_string(),
                ));
            }
            self.org_trust_root_pubkey_hex = Some(trimmed.to_string());
        }

        if let Some(ref tools) = self.tools {
            for key in tools.keys() {
                self.locked_fields.insert(key.clone());
            }
        }

        Ok(self)
    }

    /// Layers a higher-precedence policy (e.g. Windows HKLM Registry) over `self`.
    pub fn merge_overlay(mut self, overlay: Self) -> Self {
        if overlay.updates_disabled.is_some() {
            self.updates_disabled = overlay.updates_disabled;
        }
        if overlay.pinned_channel.is_some() {
            self.pinned_channel = overlay.pinned_channel;
        }
        if overlay.custom_update_base_url.is_some() {
            self.custom_update_base_url = overlay.custom_update_base_url;
        }
        if overlay.org_trust_root_pubkey_hex.is_some() {
            self.org_trust_root_pubkey_hex = overlay.org_trust_root_pubkey_hex;
        }
        if let Some(overlay_tools) = overlay.tools {
            let entry = self.tools.get_or_insert_with(serde_json::Map::new);
            for (k, v) in overlay_tools {
                self.locked_fields.insert(k.clone());
                entry.insert(k, v);
            }
        }
        for field in overlay.locked_fields {
            self.locked_fields.insert(field);
        }
        if overlay.source.is_some() {
            self.source = overlay.source;
        }
        self
    }
}

/// Returns the platform-native managed enterprise directories for isolation
/// posture bundles and managed configuration files.
pub fn managed_enterprise_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from(
            "/Library/Application Support/Waylode/managed",
        )]
    }
    #[cfg(target_os = "linux")]
    {
        vec![PathBuf::from("/etc/waylode")]
    }
    #[cfg(target_os = "windows")]
    {
        let program_data = std::env::var_os("ProgramData")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        vec![program_data.join("Waylode").join("managed")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Vec::new()
    }
}

/// Checks whether `path` is administrator-owned and not writable by
/// unprivileged users, rejecting symlinks / reparse points.
#[cfg(unix)]
pub fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    Ok(meta.uid() == 0 && (meta.mode() & 0o022) == 0)
}

#[cfg(windows)]
pub fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Ok(false);
    }
    let program_data = std::env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let normalized_path = path.to_string_lossy().to_ascii_lowercase();
    let normalized_root = program_data.to_string_lossy().to_ascii_lowercase();
    Ok(normalized_path.starts_with(&normalized_root))
}

#[cfg(not(any(unix, windows)))]
pub fn is_admin_owned_non_writable(_path: &Path) -> Result<bool, String> {
    Ok(false)
}

/// Reads a managed policy file safely, failing closed on symlinks,
/// insecure ownership/permissions, or oversized payloads.
///
/// Returns `Ok(None)` only when the file does not exist (`NotFound`).
pub fn read_managed_bytes_safe(
    path: &Path,
    require_admin_ownership: bool,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ManagedPolicyError::Io(format!(
                "stat '{}': {err}",
                path.display()
            )))
        }
    };

    if meta.file_type().is_symlink() {
        return Err(ManagedPolicyError::SymlinkRejected(
            path.display().to_string(),
        ));
    }
    if !meta.file_type().is_file() {
        return Err(ManagedPolicyError::MalformedPolicy(format!(
            "'{}' is not a regular file",
            path.display()
        )));
    }

    if let Some(parent) = path.parent() {
        let parent_meta = std::fs::symlink_metadata(parent).map_err(|e| {
            ManagedPolicyError::Io(format!("stat parent '{}': {e}", parent.display()))
        })?;
        if parent_meta.file_type().is_symlink() {
            return Err(ManagedPolicyError::SymlinkRejected(
                parent.display().to_string(),
            ));
        }
        if require_admin_ownership {
            let parent_ok = is_admin_owned_non_writable(parent).map_err(ManagedPolicyError::Io)?;
            if !parent_ok {
                return Err(ManagedPolicyError::InsecurePermissions(format!(
                    "parent directory '{}' is not admin-owned and non-writable",
                    parent.display()
                )));
            }
        }
    }

    if require_admin_ownership {
        let file_ok = is_admin_owned_non_writable(path).map_err(ManagedPolicyError::Io)?;
        if !file_ok {
            return Err(ManagedPolicyError::InsecurePermissions(format!(
                "file '{}' is not admin-owned and non-writable",
                path.display()
            )));
        }
    }

    if meta.len() > MAX_POLICY_BYTES {
        return Err(ManagedPolicyError::OversizedFile {
            path: path.display().to_string(),
            max_bytes: MAX_POLICY_BYTES,
        });
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| ManagedPolicyError::Io(format!("open '{}': {e}", path.display())))?;

    // Re-check opened fd metadata to close TOCTOU windows.
    let fd_meta = file
        .metadata()
        .map_err(|e| ManagedPolicyError::Io(format!("fstat '{}': {e}", path.display())))?;
    if !fd_meta.is_file() {
        return Err(ManagedPolicyError::MalformedPolicy(format!(
            "'{}' is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    if require_admin_ownership {
        use std::os::unix::fs::MetadataExt;
        if fd_meta.uid() != 0 || (fd_meta.mode() & 0o022) != 0 {
            return Err(ManagedPolicyError::InsecurePermissions(format!(
                "file '{}' failed fstat admin-ownership/non-writable check",
                path.display()
            )));
        }
    }

    let mut buf = Vec::new();
    file.take(MAX_POLICY_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| ManagedPolicyError::Io(format!("read '{}': {e}", path.display())))?;
    if buf.len() as u64 > MAX_POLICY_BYTES {
        return Err(ManagedPolicyError::OversizedFile {
            path: path.display().to_string(),
            max_bytes: MAX_POLICY_BYTES,
        });
    }
    Ok(Some(buf))
}

fn plist_to_json(val: &plist::Value) -> Result<serde_json::Value, ManagedPolicyError> {
    match val {
        plist::Value::Boolean(b) => Ok(serde_json::Value::Bool(*b)),
        plist::Value::Integer(i) => {
            if let Some(signed) = i.as_signed() {
                Ok(serde_json::Value::Number(signed.into()))
            } else if let Some(unsigned) = i.as_unsigned() {
                Ok(serde_json::Value::Number(unsigned.into()))
            } else {
                Err(ManagedPolicyError::MalformedPolicy(
                    "plist integer out of range".to_string(),
                ))
            }
        }
        plist::Value::Real(r) => serde_json::Number::from_f64(*r)
            .map(serde_json::Value::Number)
            .ok_or_else(|| {
                ManagedPolicyError::MalformedPolicy("non-finite float in plist".to_string())
            }),
        plist::Value::String(s) => Ok(serde_json::Value::String(s.clone())),
        plist::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(plist_to_json(item)?);
            }
            Ok(serde_json::Value::Array(out))
        }
        plist::Value::Dictionary(dict) => {
            let mut map = serde_json::Map::new();
            for (k, v) in dict {
                map.insert(k.clone(), plist_to_json(v)?);
            }
            Ok(serde_json::Value::Object(map))
        }
        plist::Value::Date(d) => Ok(serde_json::Value::String(d.to_xml_format())),
        plist::Value::Data(bytes) => {
            use base64::Engine as _;
            Ok(serde_json::Value::String(
                base64::engine::general_purpose::STANDARD.encode(bytes),
            ))
        }
        plist::Value::Uid(u) => Ok(serde_json::Value::Number(u.get().into())),
        _ => Err(ManagedPolicyError::MalformedPolicy(
            "unsupported plist value type".to_string(),
        )),
    }
}

fn get_opt_bool(
    map: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<bool>, ManagedPolicyError> {
    for key in keys {
        if let Some(val) = map.get(*key) {
            return match val {
                serde_json::Value::Bool(b) => Ok(Some(*b)),
                serde_json::Value::Number(n) if n.as_u64() == Some(0) => Ok(Some(false)),
                serde_json::Value::Number(n) if n.as_u64() == Some(1) => Ok(Some(true)),
                _ => Err(ManagedPolicyError::InvalidPolicyValue(format!(
                    "field '{key}' must be a boolean"
                ))),
            };
        }
    }
    Ok(None)
}

fn get_opt_string(
    map: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<String>, ManagedPolicyError> {
    for key in keys {
        if let Some(val) = map.get(*key) {
            return match val {
                serde_json::Value::String(s) => Ok(Some(s.clone())),
                serde_json::Value::Null => Ok(None),
                _ => Err(ManagedPolicyError::InvalidPolicyValue(format!(
                    "field '{key}' must be a string"
                ))),
            };
        }
    }
    Ok(None)
}

fn parse_policy_object(
    map: &serde_json::Map<String, serde_json::Value>,
    source: Option<String>,
) -> Result<ManagedPolicy, ManagedPolicyError> {
    let updates_disabled = get_opt_bool(map, &["updates_disabled", "UpdatesDisabled"])?;
    let pinned_channel = get_opt_string(map, &["pinned_channel", "PinnedChannel"])?;
    let custom_update_base_url =
        get_opt_string(map, &["custom_update_base_url", "CustomUpdateBaseUrl"])?;
    let org_trust_root_pubkey_hex =
        get_opt_string(map, &["org_trust_root_pubkey_hex", "OrgTrustRootPubkeyHex"])?;

    let mut tools: Option<serde_json::Map<String, serde_json::Value>> = None;
    for key in ["tools", "Tools"] {
        if let Some(val) = map.get(key) {
            match val {
                serde_json::Value::Object(obj) => {
                    tools = Some(obj.clone());
                    break;
                }
                serde_json::Value::String(raw_json) => {
                    let parsed: serde_json::Value =
                        serde_json::from_str(raw_json).map_err(|e| {
                            ManagedPolicyError::MalformedPolicy(format!(
                                "invalid JSON in '{key}': {e}"
                            ))
                        })?;
                    let obj = parsed.as_object().ok_or_else(|| {
                        ManagedPolicyError::InvalidPolicyValue(format!(
                            "field '{key}' must be a JSON object"
                        ))
                    })?;
                    tools = Some(obj.clone());
                    break;
                }
                serde_json::Value::Null => {}
                _ => {
                    return Err(ManagedPolicyError::InvalidPolicyValue(format!(
                        "field '{key}' must be an object or JSON object string"
                    )));
                }
            }
        }
    }

    let mut locked_fields = BTreeSet::new();
    for key in ["locked_fields", "LockedFields"] {
        if let Some(val) = map.get(key) {
            match val {
                serde_json::Value::Array(items) => {
                    for item in items {
                        let s = item.as_str().ok_or_else(|| {
                            ManagedPolicyError::InvalidPolicyValue(format!(
                                "entries in '{key}' must be strings"
                            ))
                        })?;
                        if !s.trim().is_empty() {
                            locked_fields.insert(s.trim().to_string());
                        }
                    }
                    break;
                }
                serde_json::Value::Null => {}
                _ => {
                    return Err(ManagedPolicyError::InvalidPolicyValue(format!(
                        "field '{key}' must be an array of strings"
                    )));
                }
            }
        }
    }

    ManagedPolicy {
        updates_disabled,
        pinned_channel,
        custom_update_base_url,
        org_trust_root_pubkey_hex,
        tools,
        locked_fields,
        source,
    }
    .validate()
}

/// Parses a JSON managed policy document (Linux `/etc/waylode/managed.json` or
/// Windows `%ProgramData%\Waylode\managed\managed.json`).
pub fn parse_json_bytes(
    bytes: &[u8],
    source: Option<String>,
) -> Result<ManagedPolicy, ManagedPolicyError> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| ManagedPolicyError::MalformedPolicy(format!("invalid JSON: {e}")))?;
    let map = value.as_object().ok_or_else(|| {
        ManagedPolicyError::MalformedPolicy("top-level managed policy must be a JSON object".into())
    })?;
    parse_policy_object(map, source)
}

/// Parses a macOS managed preferences plist (XML or binary `bplist00`).
pub fn parse_plist_bytes(
    bytes: &[u8],
    source: Option<String>,
) -> Result<ManagedPolicy, ManagedPolicyError> {
    let val = plist::Value::from_reader(Cursor::new(bytes))
        .map_err(|e| ManagedPolicyError::MalformedPolicy(format!("invalid plist: {e}")))?;
    let json_val = plist_to_json(&val)?;
    let map = json_val.as_object().ok_or_else(|| {
        ManagedPolicyError::MalformedPolicy(
            "top-level managed plist must be a dictionary".to_string(),
        )
    })?;
    parse_policy_object(map, source)
}

/// Loads a managed policy from a specific file path with explicit format and
/// ownership checks. Returns `Ok(ManagedPolicy::default())` if the file is absent.
pub fn load_from_file(
    path: &Path,
    format: PolicyFileFormat,
    require_admin_ownership: bool,
) -> Result<ManagedPolicy, ManagedPolicyError> {
    let Some(bytes) = read_managed_bytes_safe(path, require_admin_ownership)? else {
        return Ok(ManagedPolicy::default());
    };
    let source = Some(path.display().to_string());
    match format {
        PolicyFileFormat::Json => parse_json_bytes(&bytes, source),
        PolicyFileFormat::Plist => parse_plist_bytes(&bytes, source),
    }
}

#[cfg(target_os = "windows")]
fn load_windows_registry_policy() -> Result<Option<ManagedPolicy>, ManagedPolicyError> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_DWORD, REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn query_dword(hkey: HKEY, name: &str) -> Result<Option<u32>, ManagedPolicyError> {
        let wname = wide(name);
        let mut reg_type: u32 = 0;
        let mut data: u32 = 0;
        let mut len: u32 = std::mem::size_of::<u32>() as u32;
        let status = RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            (&mut data as *mut u32).cast::<u8>(),
            &mut len,
        );
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(ManagedPolicyError::Io(format!(
                "RegQueryValueExW('{name}') failed with code {status}"
            )));
        }
        if reg_type != REG_DWORD {
            return Err(ManagedPolicyError::InvalidPolicyValue(format!(
                "registry value '{name}' must be REG_DWORD"
            )));
        }
        Ok(Some(data))
    }

    unsafe fn query_sz(hkey: HKEY, name: &str) -> Result<Option<String>, ManagedPolicyError> {
        let wname = wide(name);
        let mut reg_type: u32 = 0;
        let mut len: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut len,
        );
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(ManagedPolicyError::Io(format!(
                "RegQueryValueExW('{name}') size query failed with code {status}"
            )));
        }
        if reg_type != REG_SZ {
            return Err(ManagedPolicyError::InvalidPolicyValue(format!(
                "registry value '{name}' must be REG_SZ"
            )));
        }
        if len as u64 > MAX_POLICY_BYTES {
            return Err(ManagedPolicyError::OversizedFile {
                path: format!(r"HKLM\{WINDOWS_POLICY_SUBKEY}\{name}"),
                max_bytes: MAX_POLICY_BYTES,
            });
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        let status = RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            buf.as_mut_ptr().cast::<u8>(),
            &mut len,
        );
        if status != ERROR_SUCCESS {
            return Err(ManagedPolicyError::Io(format!(
                "RegQueryValueExW('{name}') read failed with code {status}"
            )));
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let s = OsString::from_wide(&buf).into_string().map_err(|_| {
            ManagedPolicyError::InvalidPolicyValue(format!("'{name}' invalid UTF-16"))
        })?;
        Ok(Some(s))
    }

    let subkey = wide(WINDOWS_POLICY_SUBKEY);
    let mut hkey: HKEY = std::ptr::null_mut();
    let status =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        return Err(ManagedPolicyError::Io(format!(
            "RegOpenKeyExW(HKLM\\{WINDOWS_POLICY_SUBKEY}) failed with code {status}"
        )));
    }

    let result = (|| {
        let mut map = serde_json::Map::new();
        if let Some(v) = unsafe { query_dword(hkey, "UpdatesDisabled")? } {
            map.insert(
                "UpdatesDisabled".to_string(),
                serde_json::Value::Bool(v != 0),
            );
        }
        if let Some(v) = unsafe { query_sz(hkey, "PinnedChannel")? } {
            map.insert("PinnedChannel".to_string(), serde_json::Value::String(v));
        }
        if let Some(v) = unsafe { query_sz(hkey, "CustomUpdateBaseUrl")? } {
            map.insert(
                "CustomUpdateBaseUrl".to_string(),
                serde_json::Value::String(v),
            );
        }
        if let Some(v) = unsafe { query_sz(hkey, "OrgTrustRootPubkeyHex")? } {
            map.insert(
                "OrgTrustRootPubkeyHex".to_string(),
                serde_json::Value::String(v),
            );
        }
        if let Some(v) = unsafe { query_sz(hkey, "ToolsJson")? } {
            map.insert("Tools".to_string(), serde_json::Value::String(v));
        }
        parse_policy_object(&map, Some(format!(r"HKLM\{WINDOWS_POLICY_SUBKEY}")))
    })();

    unsafe {
        RegCloseKey(hkey);
    }

    result.map(Some)
}

/// Loads the active native OS managed policy.
///
/// - Unmanaged machines (no policy file/key present) return `Ok(ManagedPolicy::default())`.
/// - Tampered, symlinked, user-writable, or malformed policies fail closed with `Err`.
pub fn load() -> Result<ManagedPolicy, ManagedPolicyError> {
    #[cfg(target_os = "macos")]
    {
        load_from_file(
            Path::new(MACOS_MANAGED_PLIST_PATH),
            PolicyFileFormat::Plist,
            true,
        )
    }
    #[cfg(target_os = "linux")]
    {
        load_from_file(
            Path::new(LINUX_MANAGED_JSON_PATH),
            PolicyFileFormat::Json,
            true,
        )
    }
    #[cfg(target_os = "windows")]
    {
        let mut policy = ManagedPolicy::default();
        for dir in managed_enterprise_dirs() {
            let file_policy = load_from_file(
                &dir.join(WINDOWS_MANAGED_JSON_FILE),
                PolicyFileFormat::Json,
                true,
            )?;
            if file_policy.is_managed() {
                policy = policy.merge_overlay(file_policy);
            }
        }
        if let Some(reg_policy) = load_windows_registry_policy()? {
            if reg_policy.is_managed() {
                policy = policy.merge_overlay(reg_policy);
            }
        }
        Ok(policy)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(ManagedPolicy::default())
    }
}

/// Convenience helper for `wayloded` to read the pinned organization trust root
/// public key hex from the unified native MDM policy layer.
pub fn load_org_trust_root_pubkey_hex() -> Result<Option<String>, ManagedPolicyError> {
    Ok(load()?.org_trust_root_pubkey_hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_xml_plist_with_mdm_keys() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>UpdatesDisabled</key>
  <true/>
  <key>PinnedChannel</key>
  <string>stable</string>
  <key>CustomUpdateBaseUrl</key>
  <string>https://updates.corp.example.com/waylode/</string>
  <key>OrgTrustRootPubkeyHex</key>
  <string>0123456789abcdef</string>
  <key>Tools</key>
  <dict>
    <key>devmap</key>
    <dict>
      <key>disabled</key>
      <true/>
    </dict>
  </dict>
</dict>
</plist>"#;
        let policy = parse_plist_bytes(xml.as_bytes(), Some("test.plist".into())).unwrap();
        assert_eq!(policy.updates_disabled, Some(true));
        assert_eq!(policy.pinned_channel.as_deref(), Some("stable"));
        assert_eq!(
            policy.custom_update_base_url.as_deref(),
            Some("https://updates.corp.example.com/waylode")
        );
        assert_eq!(
            policy.org_trust_root_pubkey_hex.as_deref(),
            Some("0123456789abcdef")
        );
        assert!(policy.is_tool_field_locked("devmap"));
        assert!(policy.is_managed());
    }

    #[test]
    fn parses_binary_plist_bplist00() {
        let mut dict = plist::Dictionary::new();
        dict.insert("UpdatesDisabled".into(), plist::Value::Boolean(false));
        dict.insert(
            "PinnedChannel".into(),
            plist::Value::String("preview".into()),
        );
        dict.insert(
            "OrgTrustRootPubkeyHex".into(),
            plist::Value::String("deadbeef".into()),
        );
        let mut tools = plist::Dictionary::new();
        let mut manvi = plist::Dictionary::new();
        manvi.insert(
            "binary".into(),
            plist::Value::String("/usr/local/bin/manvi".into()),
        );
        tools.insert("manvi".into(), plist::Value::Dictionary(manvi));
        dict.insert("Tools".into(), plist::Value::Dictionary(tools));

        let mut binary_bytes = Vec::new();
        plist::to_writer_binary(&mut binary_bytes, &plist::Value::Dictionary(dict)).unwrap();
        assert!(binary_bytes.starts_with(b"bplist00"));

        let policy = parse_plist_bytes(&binary_bytes, Some("binary.plist".into())).unwrap();
        assert_eq!(policy.updates_disabled, Some(false));
        assert_eq!(policy.pinned_channel.as_deref(), Some("preview"));
        assert_eq!(
            policy.org_trust_root_pubkey_hex.as_deref(),
            Some("deadbeef")
        );
        assert!(policy.is_tool_field_locked("manvi"));
    }

    #[test]
    fn parses_linux_json_and_fails_closed_on_invalid_values() {
        let json = br#"{
            "updates_disabled": true,
            "pinned_channel": "stable",
            "custom_update_base_url": "https://mirror.internal.example/waylode",
            "tools": {
                "devmap": { "disabled": true }
            }
        }"#;
        let policy = parse_json_bytes(json, Some("/etc/waylode/managed.json".into())).unwrap();
        assert_eq!(policy.updates_disabled, Some(true));
        assert_eq!(policy.pinned_channel.as_deref(), Some("stable"));
        assert!(policy.is_tool_field_locked("devmap"));

        // Non-HTTPS mirror URL fails closed.
        let bad_url = br#"{ "custom_update_base_url": "http://insecure.example.com" }"#;
        assert!(matches!(
            parse_json_bytes(bad_url, None),
            Err(ManagedPolicyError::InvalidPolicyValue(_))
        ));

        // Unknown channel fails closed.
        let bad_channel = br#"{ "pinned_channel": "canary" }"#;
        assert!(matches!(
            parse_json_bytes(bad_channel, None),
            Err(ManagedPolicyError::InvalidPolicyValue(_))
        ));

        // Malformed JSON fails closed.
        assert!(matches!(
            parse_json_bytes(b"{not valid json", None),
            Err(ManagedPolicyError::MalformedPolicy(_))
        ));
    }

    #[test]
    fn absent_file_returns_unmanaged_default() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("managed.json");
        let policy = load_from_file(&missing, PolicyFileFormat::Json, true).unwrap();
        assert!(!policy.is_managed());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_and_user_writable_policy_files() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real.json");
        std::fs::write(&real, r#"{"updates_disabled": true}"#).unwrap();

        // Symlink must always be rejected (even with require_admin_ownership = false).
        let link = dir.path().join("managed.json");
        symlink(&real, &link).unwrap();
        assert!(matches!(
            load_from_file(&link, PolicyFileFormat::Json, false),
            Err(ManagedPolicyError::SymlinkRejected(_))
        ));

        // World-writable / non-root file must be rejected when admin ownership is required.
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(matches!(
            load_from_file(&real, PolicyFileFormat::Json, true),
            Err(ManagedPolicyError::InsecurePermissions(_))
        ));
    }
}
