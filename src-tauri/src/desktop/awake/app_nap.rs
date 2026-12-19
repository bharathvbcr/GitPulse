// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CFPreferences `NSAppSleepDisabled` management for agent host apps.
//!
//! Safety invariants:
//! - Strict [`is_restorable_bundle_id`] validation: starts with ASCII
//!   alphanumeric, contains only `[A-Za-z0-9._-]`, and NEVER accepts
//!   `NSGlobalDomain`.
//! - Refuses to overwrite non-boolean existing `NSAppSleepDisabled` values.
//! - Pre-write journaling: persists [`AppNapOverride`] (including `prior_value`)
//!   BEFORE calling `CFPreferencesSetAppValue`, so crashes/backstops always know
//!   whether to restore a prior boolean or delete the key (`None`).

use super::model::AppNapOverride;

/// Preference key controlled by this module.
pub const APP_SLEEP_DISABLED_KEY: &str = "NSAppSleepDisabled";

/// Existing value read from `CFPreferencesCopyAppValue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingAppSleepPref {
    Absent,
    Boolean(bool),
    NonBoolean,
}

/// Validates that `bundle_id` is a safe, restorable per-app preference domain.
///
/// Must start with an ASCII alphanumeric character, consist solely of
/// `[A-Za-z0-9._-]`, be at most 255 bytes, and NEVER be `NSGlobalDomain`.
pub fn is_restorable_bundle_id(bundle_id: &str) -> bool {
    if bundle_id.is_empty() || bundle_id.len() > 255 {
        return false;
    }
    if bundle_id.eq_ignore_ascii_case("NSGlobalDomain") {
        return false;
    }
    let bytes = bundle_id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
}

/// Abstraction over reading, setting, and deleting `NSAppSleepDisabled`.
pub trait AppNapPreferencing: Send + Sync {
    fn is_supported(&self) -> bool;
    fn read_app_sleep_disabled(&self, bundle_id: &str) -> Result<ExistingAppSleepPref, String>;
    fn write_app_sleep_disabled(&self, bundle_id: &str, value: Option<bool>) -> Result<(), String>;
}

/// No-op fallback for unsupported platforms and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopAppNapPrefs;

impl AppNapPreferencing for NoopAppNapPrefs {
    fn is_supported(&self) -> bool {
        false
    }

    fn read_app_sleep_disabled(&self, _bundle_id: &str) -> Result<ExistingAppSleepPref, String> {
        Ok(ExistingAppSleepPref::Absent)
    }

    fn write_app_sleep_disabled(
        &self,
        _bundle_id: &str,
        _value: Option<bool>,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Disables App Nap (`NSAppSleepDisabled = true`) for `bundle_ids` with
/// validation, non-boolean refusal, and pre-write journaling.
pub fn apply_app_nap_overrides(
    prefs: &dyn AppNapPreferencing,
    bundle_ids: &[String],
    overrides: &mut Vec<AppNapOverride>,
    persist_journal: &mut dyn FnMut(&[AppNapOverride]) -> Result<(), String>,
) -> Result<Vec<String>, String> {
    if !prefs.is_supported() {
        return Ok(Vec::new());
    }
    let mut warnings = Vec::new();

    for raw in bundle_ids {
        let bundle_id = raw.trim();
        if !is_restorable_bundle_id(bundle_id) {
            warnings.push(format!(
                "Refused invalid or global App Nap domain {bundle_id:?}"
            ));
            continue;
        }
        if overrides.iter().any(|o| o.bundle_id == bundle_id) {
            continue;
        }

        let prior_value = match prefs.read_app_sleep_disabled(bundle_id)? {
            ExistingAppSleepPref::Absent => None,
            ExistingAppSleepPref::Boolean(b) => Some(b),
            ExistingAppSleepPref::NonBoolean => {
                warnings.push(format!(
                    "Refused to overwrite non-boolean NSAppSleepDisabled on {bundle_id}"
                ));
                continue;
            }
        };

        if prior_value == Some(true) {
            // Already disabled by the user; no override needed.
            continue;
        }

        // Pre-write journal BEFORE mutating CFPreferences.
        overrides.push(AppNapOverride {
            bundle_id: bundle_id.to_string(),
            prior_value,
        });
        if let Err(err) = persist_journal(overrides) {
            overrides.pop();
            return Err(format!(
                "Aborted App Nap override for {bundle_id}: journal write failed: {err}"
            ));
        }

        if let Err(err) = prefs.write_app_sleep_disabled(bundle_id, Some(true)) {
            overrides.pop();
            let _ = persist_journal(overrides);
            warnings.push(format!(
                "Could not set NSAppSleepDisabled for {bundle_id}: {err}"
            ));
        }
    }

    Ok(warnings)
}

/// Restores all recorded `NSAppSleepDisabled` overrides to their `prior_value`
/// (deleting the key when `prior_value` was `None`).
pub fn restore_app_nap_overrides(
    prefs: &dyn AppNapPreferencing,
    overrides: &mut Vec<AppNapOverride>,
) -> Vec<String> {
    if overrides.is_empty() || !prefs.is_supported() {
        if !prefs.is_supported() {
            overrides.clear();
        }
        return Vec::new();
    }

    let mut remaining = Vec::new();
    let mut warnings = Vec::new();

    for entry in overrides.drain(..) {
        if !is_restorable_bundle_id(&entry.bundle_id) {
            warnings.push(format!(
                "Skipped restoring non-restorable bundle ID {:?}",
                entry.bundle_id
            ));
            continue;
        }
        if let Err(err) = prefs.write_app_sleep_disabled(&entry.bundle_id, entry.prior_value) {
            warnings.push(format!(
                "Failed to restore NSAppSleepDisabled for {}: {err}",
                entry.bundle_id
            ));
            remaining.push(entry);
        }
    }

    *overrides = remaining;
    warnings
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type CFIndex = libc::c_long;
    type CFTypeID = libc::c_ulong;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFBooleanFalse: CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
        fn CFBooleanGetTypeID() -> CFTypeID;
        fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFTypeRef;
        fn CFPreferencesCopyAppValue(key: CFTypeRef, application_id: CFTypeRef) -> CFTypeRef;
        fn CFPreferencesSetAppValue(key: CFTypeRef, value: CFTypeRef, application_id: CFTypeRef);
        fn CFPreferencesAppSynchronize(application_id: CFTypeRef) -> u8;
    }

    struct CfOwned(CFTypeRef);

    impl CfOwned {
        fn new(ptr: CFTypeRef) -> Result<Self, String> {
            if ptr.is_null() {
                Err("CoreFoundation allocation failed".into())
            } else {
                Ok(Self(ptr))
            }
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned CF object.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_str(s: &str) -> Result<CfOwned, String> {
        // SAFETY: `s` is valid UTF-8.
        let ptr = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        CfOwned::new(ptr)
    }

    /// Live macOS CFPreferences `NSAppSleepDisabled` controller.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CfPreferencesAppNap;

    impl CfPreferencesAppNap {
        pub const fn new() -> Self {
            Self
        }
    }

    impl AppNapPreferencing for CfPreferencesAppNap {
        fn is_supported(&self) -> bool {
            true
        }

        fn read_app_sleep_disabled(&self, bundle_id: &str) -> Result<ExistingAppSleepPref, String> {
            if !is_restorable_bundle_id(bundle_id) {
                return Err(format!("Refused invalid bundle ID {bundle_id:?}"));
            }
            let key = cf_str(APP_SLEEP_DISABLED_KEY)?;
            let app = cf_str(bundle_id)?;
            // SAFETY: `key` and `app` are valid CFStringRefs.
            let val = unsafe { CFPreferencesCopyAppValue(key.0, app.0) };
            if val.is_null() {
                return Ok(ExistingAppSleepPref::Absent);
            }
            let owned = CfOwned(val);
            // SAFETY: `owned.0` is non-null CFPropertyListRef.
            if unsafe { CFGetTypeID(owned.0) != CFBooleanGetTypeID() } {
                return Ok(ExistingAppSleepPref::NonBoolean);
            }
            // SAFETY: type ID verified to be CFBoolean above.
            let b = unsafe { CFBooleanGetValue(owned.0) };
            Ok(ExistingAppSleepPref::Boolean(b))
        }

        fn write_app_sleep_disabled(
            &self,
            bundle_id: &str,
            value: Option<bool>,
        ) -> Result<(), String> {
            if !is_restorable_bundle_id(bundle_id) {
                return Err(format!("Refused invalid bundle ID {bundle_id:?}"));
            }
            let key = cf_str(APP_SLEEP_DISABLED_KEY)?;
            let app = cf_str(bundle_id)?;
            // SAFETY: `kCFBooleanTrue`/`kCFBooleanFalse` are static CFBooleanRefs;
            // NULL removes the preference key.
            let cf_val = unsafe {
                match value {
                    Some(true) => kCFBooleanTrue,
                    Some(false) => kCFBooleanFalse,
                    None => std::ptr::null(),
                }
            };
            // SAFETY: `key`, `cf_val` (nullable), and `app` are valid CF refs.
            unsafe {
                CFPreferencesSetAppValue(key.0, cf_val, app.0);
            }
            // SAFETY: `app` is a valid CFStringRef.
            let synced = unsafe { CFPreferencesAppSynchronize(app.0) };
            if synced == 0 {
                return Err(format!(
                    "CFPreferencesAppSynchronize failed for {bundle_id}"
                ));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::CfPreferencesAppNap;

#[cfg(target_os = "macos")]
pub type PlatformAppNapPrefs = CfPreferencesAppNap;

#[cfg(not(target_os = "macos"))]
pub type PlatformAppNapPrefs = NoopAppNapPrefs;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeAppNap {
        prefs: Mutex<HashMap<String, ExistingAppSleepPref>>,
        log: Mutex<Vec<String>>,
    }

    impl FakeAppNap {
        fn new() -> Self {
            Self {
                prefs: Mutex::new(HashMap::new()),
                log: Mutex::new(Vec::new()),
            }
        }
    }

    impl AppNapPreferencing for FakeAppNap {
        fn is_supported(&self) -> bool {
            true
        }

        fn read_app_sleep_disabled(&self, bundle_id: &str) -> Result<ExistingAppSleepPref, String> {
            Ok(self
                .prefs
                .lock()
                .unwrap()
                .get(bundle_id)
                .copied()
                .unwrap_or(ExistingAppSleepPref::Absent))
        }

        fn write_app_sleep_disabled(
            &self,
            bundle_id: &str,
            value: Option<bool>,
        ) -> Result<(), String> {
            self.log
                .lock()
                .unwrap()
                .push(format!("write:{bundle_id}:{value:?}"));
            let mut map = self.prefs.lock().unwrap();
            match value {
                Some(b) => {
                    map.insert(bundle_id.to_string(), ExistingAppSleepPref::Boolean(b));
                }
                None => {
                    map.remove(bundle_id);
                }
            }
            Ok(())
        }
    }

    #[test]
    fn restorable_bundle_id_validation_rejects_global_and_malformed() {
        assert!(is_restorable_bundle_id("com.anthropic.claudefordesktop"));
        assert!(is_restorable_bundle_id("dev.zed.Zed-Preview_1"));
        assert!(!is_restorable_bundle_id("NSGlobalDomain"));
        assert!(!is_restorable_bundle_id("nsglobaldomain"));
        assert!(!is_restorable_bundle_id(".GlobalPreferences"));
        assert!(!is_restorable_bundle_id("-leading-dash"));
        assert!(!is_restorable_bundle_id("com.bad/slash"));
        assert!(!is_restorable_bundle_id("com.bad space"));
        assert!(!is_restorable_bundle_id(""));
    }

    #[test]
    fn non_boolean_existing_value_is_refused_and_prewrite_journal_runs_first() {
        let fake = FakeAppNap::new();
        fake.prefs.lock().unwrap().insert(
            "com.example.NonBool".into(),
            ExistingAppSleepPref::NonBoolean,
        );
        fake.prefs.lock().unwrap().insert(
            "com.example.WasFalse".into(),
            ExistingAppSleepPref::Boolean(false),
        );

        let mut overrides = Vec::new();
        let mut journal_snapshots = Vec::new();
        let bundles = vec![
            "NSGlobalDomain".into(),
            "com.example.NonBool".into(),
            "com.example.WasAbsent".into(),
            "com.example.WasFalse".into(),
        ];

        let warnings = apply_app_nap_overrides(&fake, &bundles, &mut overrides, &mut |ov| {
            // Confirm CFPreferences write hasn't happened yet for the newest override!
            let latest = ov.last().unwrap();
            let current_written = fake.log.lock().unwrap().clone();
            assert!(!current_written
                .iter()
                .any(|entry| entry.starts_with(&format!("write:{}:", latest.bundle_id))));
            journal_snapshots.push(ov.to_vec());
            Ok(())
        })
        .unwrap();

        assert_eq!(warnings.len(), 2);
        assert_eq!(journal_snapshots.len(), 2);
        assert_eq!(
            overrides,
            vec![
                AppNapOverride {
                    bundle_id: "com.example.WasAbsent".into(),
                    prior_value: None,
                },
                AppNapOverride {
                    bundle_id: "com.example.WasFalse".into(),
                    prior_value: Some(false),
                },
            ]
        );

        // Restore sets WasFalse back to false and deletes WasAbsent.
        let restore_warnings = restore_app_nap_overrides(&fake, &mut overrides);
        assert!(restore_warnings.is_empty());
        assert!(overrides.is_empty());
        assert_eq!(
            fake.read_app_sleep_disabled("com.example.WasAbsent")
                .unwrap(),
            ExistingAppSleepPref::Absent
        );
        assert_eq!(
            fake.read_app_sleep_disabled("com.example.WasFalse")
                .unwrap(),
            ExistingAppSleepPref::Boolean(false)
        );
    }

    #[test]
    fn journal_write_failure_aborts_before_cfpreferences_mutation() {
        let fake = FakeAppNap::new();
        let mut overrides = Vec::new();
        let err = apply_app_nap_overrides(
            &fake,
            &["com.example.Agent".into()],
            &mut overrides,
            &mut |_| Err("disk full".into()),
        )
        .unwrap_err();
        assert!(err.contains("journal write failed"));
        assert!(overrides.is_empty());
        assert!(fake.log.lock().unwrap().is_empty());
    }
}
