//! Windows [`HostCapabilities`] implementation.
//!
//! Uses `windows-sys` directly for:
//! - NTFS volume persistent-ACL verification (`GetVolumeInformationW`) and
//!   owner SID / DACL checks (`win_private::sys::of_path`), failing closed on
//!   FAT32/exFAT, reparse points, or unreadable ACLs;
//! - Managed atomic CLI binary upgrades in `%LOCALAPPDATA%\Waylode\bin`;
//! - Strictly opt-in, reversible `HKCU\Environment` `Path` registration;
//! - Non-interactive Windows Credential Manager reads via `CredReadW`;
//! - `ms-settings:` deep links via `ShellExecuteW`.

use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::Security::Credentials::{
    CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetVolumeInformationW, MoveFileExW, FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH,
};

/// Win32 `FILE_PERSISTENT_ACLS` (`0x00000008`, WinNT.h): volume preserves and
/// enforces access control lists (NTFS/ReFS; absent on FAT32/exFAT).
const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_SHOWNORMAL, WM_SETTINGCHANGE,
};
use zeroize::Zeroizing;

use super::{
    sha256_file, windows_path_ops, windows_settings_uri, BundleTrustProbe, CapabilityStatus,
    CliBinaryInspection, CliBinaryState, HostCapabilities, HostCapabilityCheck,
    ManagedBinaryManifest, NativeNotificationProbe, PathRegistrationOutcome, MAX_SECRET_BYTES,
};

pub struct WindowsCapabilities;

const WIN_PATH_NOTE: &str = "The MCP registration uses the full path and works either way; \
     Claude Code hooks call waylode-hook by name, so %LOCALAPPDATA%\\Waylode\\bin should be on your user PATH.";

fn wide_null(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

fn wide_str_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

/// Checks whether the volume containing `path` supports persistent NTFS ACLs.
/// Fails closed (returns `Err`) if the volume root cannot be resolved or lacks
/// `FILE_PERSISTENT_ACLS` (e.g., FAT32 / exFAT).
fn verify_volume_supports_acls(path: &Path, what: &str) -> Result<(), String> {
    let canonical = fs::canonicalize(path)
        .map_err(|e| format!("cannot resolve {what} volume: {e}"))?;
    let mut root = PathBuf::new();
    for comp in canonical.components() {
        match comp {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => root.push(comp),
            _ => break,
        }
    }
    if root.as_os_str().is_empty() {
        return Err(format!("cannot determine volume root for {what}"));
    }
    let mut root_wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    if root_wide.last().copied() != Some(b'\\' as u16) {
        root_wide.push(b'\\' as u16);
    }
    root_wide.push(0);

    let mut flags: u32 = 0;
    // SAFETY: `root_wide` is NUL-terminated; all optional output buffers are null
    // and `flags` is a valid writable u32 pointer.
    let ok = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return Err(format!(
            "cannot inspect filesystem flags for {what}: {}",
            std::io::Error::last_os_error()
        ));
    }
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Err(format!(
            "{what} resides on a filesystem without NTFS persistent ACL support"
        ));
    }
    Ok(())
}

/// Reads `HKCU\Environment` `Path` and its registry value type (`REG_EXPAND_SZ` or `REG_SZ`).
fn read_hkcu_user_path() -> Result<(String, u32), String> {
    let subkey = wide_str_null("Environment");
    let value_name = wide_str_null("Path");
    let mut hkey: HKEY = std::ptr::null_mut();

    // SAFETY: `subkey` is NUL-terminated and `hkey` receives the opened handle.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("could not open HKCU\\Environment (error {status})"));
    }

    let result = (|| {
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: Querying required byte length with null data pointer.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                std::ptr::null_mut(),
                &mut reg_type,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok((String::new(), REG_EXPAND_SZ));
        }
        if status != ERROR_SUCCESS {
            return Err(format!("could not query HKCU\\Environment\\Path (error {status})"));
        }
        if byte_len == 0 {
            return Ok((String::new(), reg_type));
        }
        let u16_len = (byte_len as usize).div_ceil(2);
        let mut buf = vec![0u16; u16_len];
        let mut actual_bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` has space for `actual_bytes` bytes.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                value_name.as_ptr(),
                std::ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr().cast::<u8>(),
                &mut actual_bytes,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!("could not read HKCU\\Environment\\Path (error {status})"));
        }
        let read_u16s = (actual_bytes as usize) / 2;
        buf.truncate(read_u16s);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let text = std::ffi::OsString::from_wide(&buf)
            .to_string_lossy()
            .into_owned();
        Ok((text, reg_type))
    })();

    // SAFETY: `hkey` was opened by `RegOpenKeyExW`.
    unsafe { RegCloseKey(hkey) };
    result
}

/// Writes `HKCU\Environment` `Path` and broadcasts `WM_SETTINGCHANGE` with a
/// 1500ms timeout (strictly under the 2-second guardrail).
fn write_hkcu_user_path(new_value: &str, reg_type: u32) -> Result<(), String> {
    let subkey = wide_str_null("Environment");
    let value_name = wide_str_null("Path");
    let mut hkey: HKEY = std::ptr::null_mut();

    // SAFETY: `subkey` is NUL-terminated.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "could not open HKCU\\Environment for write (error {status})"
        ));
    }

    let wide = wide_str_null(new_value);
    let byte_len = u32::try_from(wide.len() * 2)
        .map_err(|_| "PATH value exceeds Windows registry size limit".to_string())?;
    let write_type = if reg_type == REG_SZ {
        REG_SZ
    } else {
        REG_EXPAND_SZ
    };

    // SAFETY: `wide` is NUL-terminated UTF-16 with exact byte length.
    let status = unsafe {
        RegSetValueExW(
            hkey,
            value_name.as_ptr(),
            0,
            write_type,
            wide.as_ptr().cast::<u8>(),
            byte_len,
        )
    };
    // SAFETY: `hkey` was opened by `RegOpenKeyExW`.
    unsafe { RegCloseKey(hkey) };

    if status != ERROR_SUCCESS {
        return Err(format!(
            "could not update HKCU\\Environment\\Path (error {status})"
        ));
    }

    let env_wide = wide_str_null("Environment");
    let mut _result: usize = 0;
    // SAFETY: Broadcasts environment change with 1500ms abort-if-hung timeout.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            env_wide.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1500,
            &mut _result,
        );
    }
    Ok(())
}

/// Reads a generic credential from Windows Credential Manager via `CredReadW`.
fn cred_read_target(target_name: &str) -> Result<Option<Zeroizing<String>>, String> {
    let target_wide = wide_str_null(target_name);
    let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();

    // SAFETY: `target_wide` is NUL-terminated; `cred_ptr` receives the allocated credential.
    let ok = unsafe {
        CredReadW(
            target_wide.as_ptr(),
            CRED_TYPE_GENERIC,
            0,
            &mut cred_ptr,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32)
            || err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32)
        {
            return Ok(None);
        }
        return Err(format!("Windows Credential Manager read failed: {err}"));
    }

    let parsed = (|| -> Result<Option<Zeroizing<String>>, String> {
        if cred_ptr.is_null() {
            return Ok(None);
        }
        // SAFETY: `CredReadW` succeeded and populated `cred_ptr`.
        let cred = unsafe { &*cred_ptr };
        let blob_len = cred.CredentialBlobSize as usize;
        if blob_len == 0 || cred.CredentialBlob.is_null() {
            return Ok(None);
        }
        if blob_len > MAX_SECRET_BYTES {
            return Err("Stored credential exceeds maximum size".into());
        }
        // SAFETY: `CredentialBlob` is valid for `blob_len` bytes until `CredFree`.
        let raw = unsafe { std::slice::from_raw_parts(cred.CredentialBlob, blob_len) };

        // Windows generic credentials may be stored as UTF-8 or UTF-16LE.
        let decoded = if let Ok(utf8) = std::str::from_utf8(raw) {
            if !utf8.contains('\0') {
                utf8.to_string()
            } else if raw.len() % 2 == 0 {
                let u16s: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16(&u16s)
                    .map_err(|_| "Stored token is not valid UTF-8 or UTF-16".to_string())?
            } else {
                return Err("Stored token is not valid UTF-8".into());
            }
        } else if raw.len() % 2 == 0 {
            let u16s: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16(&u16s)
                .map_err(|_| "Stored token is not valid UTF-8 or UTF-16".to_string())?
        } else {
            return Err("Stored token is not valid UTF-8".into());
        };

        let trimmed = decoded.trim_end_matches(['\0', '\r', '\n']).to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Zeroizing::new(trimmed)))
        }
    })();

    if !cred_ptr.is_null() {
        // SAFETY: `cred_ptr` was allocated by `CredReadW` and is freed exactly once.
        unsafe { CredFree(cred_ptr.cast()) };
    }
    parsed
}

impl HostCapabilities for WindowsCapabilities {
    fn os_id(&self) -> &'static str {
        "windows"
    }

    fn os_label(&self) -> &'static str {
        "Windows"
    }

    fn verify_private_ownership(&self, path: &Path, what: &str) -> Result<(), String> {
        let meta = fs::symlink_metadata(path)
            .map_err(|e| format!("cannot inspect {what}: {e}"))?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(format!("{what} is a reparse point or symlink"));
        }
        verify_volume_supports_acls(path, what)?;
        let security = crate::win_private::sys::of_path(path).ok_or_else(|| {
            format!("cannot read NTFS owner and DACL for {what}")
        })?;
        if !security.owned_by_me() {
            return Err(format!("{what} is not owned by this user"));
        }
        if !security.private_to_me() {
            return Err(format!(
                "{what} has NTFS permissions granting access to other users"
            ));
        }
        Ok(())
    }

    fn cli_bin_dir(&self, home: &Path) -> PathBuf {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            PathBuf::from(local_app_data).join("Waylode").join("bin")
        } else {
            home.join("AppData").join("Local").join("Waylode").join("bin")
        }
    }

    fn cli_bin_display_dir(&self) -> &'static str {
        r"%LOCALAPPDATA%\Waylode\bin"
    }

    fn inspect_cli_binary(&self, dest: &Path, source: &Path) -> CliBinaryInspection {
        if let Some(dir) = dest.parent() {
            if dir.exists() && !dir.is_dir() {
                return CliBinaryInspection {
                    state: CliBinaryState::Blocked,
                    detail: format!("{} exists and is not a directory", dir.display()),
                    commands: Vec::new(),
                };
            }
        }
        match fs::symlink_metadata(dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => CliBinaryInspection {
                state: CliBinaryState::Todo,
                detail: format!("Installs {} into {}. {WIN_PATH_NOTE}", source.display(), dest.display()),
                commands: Vec::new(),
            },
            Err(e) => CliBinaryInspection {
                state: CliBinaryState::Blocked,
                detail: format!("could not inspect {}: {e}", dest.display()),
                commands: Vec::new(),
            },
            Ok(meta) if meta.is_file() => {
                let Ok(dest_hash) = sha256_file(dest) else {
                    return CliBinaryInspection {
                        state: CliBinaryState::Blocked,
                        detail: format!("could not read {}", dest.display()),
                        commands: Vec::new(),
                    };
                };
                if let Ok(source_hash) = sha256_file(source) {
                    if dest_hash == source_hash {
                        return CliBinaryInspection {
                            state: CliBinaryState::Done,
                            detail: format!("Already installed for this app. {WIN_PATH_NOTE}"),
                            commands: Vec::new(),
                        };
                    }
                }
                let file_name = dest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                let manifest = dest
                    .parent()
                    .map(ManagedBinaryManifest::load)
                    .unwrap_or_default();
                if manifest.is_managed(file_name, &dest_hash) {
                    CliBinaryInspection {
                        state: CliBinaryState::Todo,
                        detail: format!(
                            "Updates managed Waylode binary at {} atomically. {WIN_PATH_NOTE}",
                            dest.display()
                        ),
                        commands: Vec::new(),
                    }
                } else {
                    CliBinaryInspection {
                        state: CliBinaryState::Blocked,
                        detail: "Left alone: a file you put there is not managed by Waylode.".into(),
                        commands: Vec::new(),
                    }
                }
            }
            Ok(_) => CliBinaryInspection {
                state: CliBinaryState::Blocked,
                detail: format!("Left alone: {} is not a regular file.", dest.display()),
                commands: Vec::new(),
            },
        }
    }

    fn install_cli_binary(&self, dest: &Path, source: &Path) -> Result<(), String> {
        static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

        let parent = dest
            .parent()
            .ok_or_else(|| format!("missing parent directory for {}", dest.display()))?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;

        let source_hash = sha256_file(source)?;
        let file_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("invalid target filename for {}", dest.display()))?;

        // Refuse to overwrite unmanaged foreign files.
        let mut manifest = ManagedBinaryManifest::load(parent);
        if dest.exists() {
            let dest_hash = sha256_file(dest)?;
            if dest_hash == source_hash {
                manifest.record(file_name, source_hash);
                let _ = manifest.save(parent);
                return Ok(());
            }
            if !manifest.is_managed(file_name, &dest_hash) {
                return Err(format!(
                    "refusing to overwrite unmanaged file at {}",
                    dest.display()
                ));
            }
        }

        // Stage into the same directory (hard link if same volume, else copy),
        // then replace atomically via MoveFileExW.
        let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stage = parent.join(format!(".{file_name}.stage-{}-{seq}.tmp", std::process::id()));
        if fs::hard_link(source, &stage).is_err() {
            fs::copy(source, &stage)
                .map_err(|e| format!("could not stage {}: {e}", stage.display()))?;
        }

        let stage_wide = wide_null(stage.as_os_str());
        let dest_wide = wide_null(dest.as_os_str());
        // SAFETY: Both paths are NUL-terminated UTF-16 strings.
        let moved = unsafe {
            MoveFileExW(
                stage_wide.as_ptr(),
                dest_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved == 0 {
            // If `dest` is currently running, Windows permits renaming the running
            // executable aside, then moving the new binary into place.
            let old = parent.join(format!(".{file_name}.old-{}-{seq}", std::process::id()));
            let old_wide = wide_null(old.as_os_str());
            let renamed_old = unsafe {
                MoveFileExW(
                    dest_wide.as_ptr(),
                    old_wide.as_ptr(),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            };
            if renamed_old != 0 {
                let retry = unsafe {
                    MoveFileExW(
                        stage_wide.as_ptr(),
                        dest_wide.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                };
                if retry != 0 {
                    let _ = fs::remove_file(&old);
                    manifest.record(file_name, source_hash);
                    manifest.save(parent)?;
                    return Ok(());
                }
                // Roll back if the second move failed.
                let _ = unsafe {
                    MoveFileExW(
                        old_wide.as_ptr(),
                        dest_wide.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                };
            }
            let err = std::io::Error::last_os_error();
            let _ = fs::remove_file(&stage);
            return Err(format!("could not atomically install {}: {err}", dest.display()));
        }

        manifest.record(file_name, source_hash);
        manifest.save(parent)?;
        Ok(())
    }

    fn is_cli_bin_on_user_path(&self, bin_dir: &Path) -> bool {
        let dir_str = bin_dir.to_string_lossy();
        if let Ok((user_path, _)) = read_hkcu_user_path() {
            if windows_path_ops::contains_entry(&user_path, &dir_str)
                || windows_path_ops::contains_entry(&user_path, self.cli_bin_display_dir())
            {
                return true;
            }
        }
        if let Some(proc_path) = std::env::var_os("PATH") {
            let proc_str = proc_path.to_string_lossy();
            if windows_path_ops::contains_entry(&proc_str, &dir_str) {
                return true;
            }
        }
        false
    }

    fn register_cli_bin_on_user_path(
        &self,
        bin_dir: &Path,
    ) -> Result<PathRegistrationOutcome, String> {
        let dir_str = bin_dir.to_string_lossy().into_owned();
        let (current_path, reg_type) = read_hkcu_user_path()?;
        if windows_path_ops::contains_entry(&current_path, &dir_str)
            || windows_path_ops::contains_entry(&current_path, self.cli_bin_display_dir())
        {
            return Ok(PathRegistrationOutcome {
                added: false,
                already_present: true,
                detail: format!("{} is already on your user PATH.", self.cli_bin_display_dir()),
            });
        }
        let (updated, added) = windows_path_ops::add_entry(&current_path, &dir_str);
        if added {
            write_hkcu_user_path(&updated, reg_type)?;
        }
        Ok(PathRegistrationOutcome {
            added,
            already_present: !added,
            detail: format!("Added {} to user PATH (HKCU\\Environment).", self.cli_bin_display_dir()),
        })
    }

    fn unregister_cli_bin_from_user_path(&self, bin_dir: &Path) -> Result<bool, String> {
        let dir_str = bin_dir.to_string_lossy().into_owned();
        let (current_path, reg_type) = read_hkcu_user_path()?;
        let (after_dir, r1) = windows_path_ops::remove_entry(&current_path, &dir_str);
        let (after_env, r2) =
            windows_path_ops::remove_entry(&after_dir, self.cli_bin_display_dir());
        let removed = r1 || r2;
        if removed {
            write_hkcu_user_path(&after_env, reg_type)?;
        }
        Ok(removed)
    }

    fn read_secret(&self, service: &str, account: &str) -> Result<Option<Zeroizing<String>>, String> {
        super::validate_secret_field(service)?;
        super::validate_secret_field(account)?;

        let qualified = format!("{service}:{account}");
        if let Some(secret) = cred_read_target(&qualified)? {
            return Ok(Some(secret));
        }
        cred_read_target(service)
    }

    fn open_system_settings(&self, pane: &str) -> Result<(), String> {
        let uri = windows_settings_uri(pane)?;
        let verb = wide_str_null("open");
        let target = wide_str_null(uri);
        // SAFETY: `verb` and `target` are NUL-terminated UTF-16 strings; `uri` is
        // strictly validated against the `ms-settings:` allowlist.
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        } as isize;
        if rc > 32 {
            Ok(())
        } else {
            Err(format!(
                "Could not open Windows Settings pane ({pane}, code {rc})."
            ))
        }
    }

    fn collect_capability_checks(
        &self,
        home: Option<&Path>,
        _native_notif: Option<NativeNotificationProbe<'_>>,
        _bundle: Option<BundleTrustProbe<'_>>,
    ) -> Vec<HostCapabilityCheck> {
        let bin_dir = home
            .map(|h| self.cli_bin_dir(h))
            .unwrap_or_else(|| PathBuf::from(self.cli_bin_display_dir()));
        let on_path = self.is_cli_bin_on_user_path(&bin_dir);

        vec![
            HostCapabilityCheck {
                id: "inert_admission".into(),
                title: "Inert repository admission".into(),
                status: CapabilityStatus::Ready,
                summary: "NTFS owner and ACL verification active.".into(),
                code_snippet: None,
                action_id: None,
                action_label: None,
                detail: None,
            },
            HostCapabilityCheck {
                id: "agent_cli_path".into(),
                title: "Agent CLI PATH".into(),
                status: if on_path {
                    CapabilityStatus::Ready
                } else {
                    CapabilityStatus::ActionNeeded
                },
                summary: if on_path {
                    "is on your user PATH.".into()
                } else {
                    "is not on user PATH.".into()
                },
                code_snippet: Some(self.cli_bin_display_dir().into()),
                action_id: (!on_path).then(|| "add_to_user_path".into()),
                action_label: (!on_path).then(|| "Add to user PATH".into()),
                detail: None,
            },
            HostCapabilityCheck {
                id: "credential_storage".into(),
                title: "Windows Credential Manager".into(),
                status: CapabilityStatus::Ready,
                summary: "Non-interactive token lookup available.".into(),
                code_snippet: None,
                action_id: None,
                action_label: None,
                detail: None,
            },
            HostCapabilityCheck {
                id: "desktop_notifications".into(),
                title: "Desktop notifications".into(),
                status: CapabilityStatus::Optional,
                summary: "Managed in Windows Settings.".into(),
                code_snippet: None,
                action_id: Some("open_system_settings:notifications".into()),
                action_label: Some("Open Windows Settings".into()),
                detail: None,
            },
        ]
    }
}
