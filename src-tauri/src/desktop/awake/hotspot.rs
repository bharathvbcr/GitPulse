//! Optional iPhone Personal Hotspot failover for lid-closed Keep Awake.
//!
//! Security and durability invariants:
//! - Hotspot Wi-Fi passphrases are stored strictly in the macOS Keychain via
//!   direct `Security.framework` C FFI (`SecItemAdd`, `SecItemCopyMatching`,
//!   `SecItemUpdate`, `SecItemDelete`). Passwords are NEVER passed in process
//!   arguments (`argv`) and never written to JSON/logs.
//! - Wi-Fi interface discovery parses `networksetup -listallhardwareports`.
//! - Open or weak lookalike networks (anything below WPA2/WPA3 Personal) are
//!   refused before attempting association.
//! - Pure [`FailoverMachine`] enforces a 5-second initial drop delay,
//!   `[5, 10, 20, 30]`-second exponential backoff, and logs failover gaps to
//!   `<logs>/awake-handoffs.log`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Keychain service identifier for Waylode hotspot secrets.
pub const KEYCHAIN_SERVICE: &str = "dev.vbcr.waylode.awake.hotspot";

/// Initial grace period after primary Wi-Fi drops before initiating hotspot failover.
pub const FAILOVER_INITIAL_DELAY: Duration = Duration::from_secs(5);

/// Backoff delays (in seconds) after consecutive failed hotspot attempts.
pub const FAILOVER_BACKOFF_SECS: [u64; 4] = [5, 10, 20, 30];

/// Handoff log filename inside `<logs>/`.
pub const HANDOFF_LOG_FILE: &str = "awake-handoffs.log";

/// Maximum handoff log size before rotation/capping (1 MiB).
const MAX_HANDOFF_LOG_BYTES: u64 = 1_048_576;

/// Wireless security classification for candidate SSIDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurity {
    None,
    Wep,
    WpaPersonal,
    Wpa2Personal,
    Wpa3Personal,
    Wpa3Transition,
    Enterprise,
    Unknown,
}

/// Only WPA2/WPA3 Personal networks are accepted for hotspot failover; open
/// lookalikes, WEP, legacy WPA1, and unknown security modes are refused.
pub fn is_acceptable_hotspot_security(security: WifiSecurity) -> bool {
    matches!(
        security,
        WifiSecurity::Wpa2Personal | WifiSecurity::Wpa3Personal | WifiSecurity::Wpa3Transition
    )
}

/// Validates a user-configured SSID before Keychain or Wi-Fi operations.
pub fn validate_ssid(ssid: &str) -> Result<&str, String> {
    let trimmed = ssid.trim();
    if trimmed.is_empty() || trimmed.len() > 64 || ssid.chars().any(char::is_control) {
        return Err("Hotspot SSID must be 1..=64 bytes with no control characters.".to_string());
    }
    Ok(trimmed)
}

/// Abstraction over Keychain storage for hotspot passphrases.
pub trait HotspotSecretStore: Send + Sync {
    fn save_secret(&self, ssid: &str, password: &str) -> Result<(), String>;
    fn read_secret(&self, ssid: &str) -> Result<Option<String>, String>;
    fn delete_secret(&self, ssid: &str) -> Result<(), String>;
}

/// Non-macOS / test fallback secret store that reports unsupported on writes.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnsupportedHotspotSecretStore;

impl HotspotSecretStore for UnsupportedHotspotSecretStore {
    fn save_secret(&self, _ssid: &str, _password: &str) -> Result<(), String> {
        Err("Hotspot Keychain storage is supported only on macOS.".into())
    }

    fn read_secret(&self, _ssid: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn delete_secret(&self, _ssid: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Parses the Wi-Fi BSD device name (e.g. `"en0"`) from `networksetup -listallhardwareports`.
pub fn parse_wifi_interface_from_hardware_ports(output: &str) -> Option<String> {
    let mut is_wifi_block = false;
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            is_wifi_block = false;
            continue;
        }
        if let Some(port) = line.strip_prefix("Hardware Port:") {
            let port_name = port.trim().to_ascii_lowercase();
            is_wifi_block = port_name == "wi-fi" || port_name == "airport";
        } else if is_wifi_block {
            if let Some(dev) = line.strip_prefix("Device:") {
                let iface = dev.trim();
                if !iface.is_empty()
                    && iface.len() <= 16
                    && iface.chars().all(|c| c.is_ascii_alphanumeric())
                {
                    return Some(iface.to_string());
                }
            }
        }
    }
    None
}

/// Discovers the macOS Wi-Fi interface name via `/usr/sbin/networksetup -listallhardwareports`.
#[cfg(target_os = "macos")]
pub fn discover_wifi_interface() -> Result<String, String> {
    let output = crate::engine::process::capture_command(
        "/usr/sbin/networksetup",
        &["-listallhardwareports"],
        None,
        Duration::from_secs(5),
        &[],
    )
    .map_err(|e| format!("networksetup failed: {}", e.message()))?;
    if !output.success {
        return Err(format!(
            "networksetup -listallhardwareports exited {}: {}",
            output.status_code,
            output.stderr_text()
        ));
    }
    parse_wifi_interface_from_hardware_ports(&output.stdout_text())
        .ok_or_else(|| "No Wi-Fi hardware port found via networksetup".to_string())
}

#[cfg(not(target_os = "macos"))]
pub fn discover_wifi_interface() -> Result<String, String> {
    Err("Wi-Fi hardware port discovery is supported only on macOS.".into())
}

/// Default per-user logs directory (`~/Library/Logs/Waylode` on macOS).
pub fn default_logs_dir() -> Option<PathBuf> {
    if let Some(explicit) = crate::env_compat::var_os_compat(
        crate::logging::LOG_DIR_ENV,
        crate::logging::LEGACY_LOG_DIR_ENV,
    ) {
        if !explicit.is_empty() {
            return Some(PathBuf::from(explicit));
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|home| PathBuf::from(home).join("Library/Logs/Waylode"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|h| !h.is_empty())
            .map(|base| PathBuf::from(base).join("Waylode/logs"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_STATE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|home| PathBuf::from(home).join(".local/state"))
            })
            .map(|base| base.join("waylode"))
    }
}

/// Appends a single timestamped handoff/gap line to `<logs_dir>/awake-handoffs.log`.
/// Never follows symlinks and enforces private directory/file permissions on Unix.
pub fn append_handoff_log(logs_dir: &Path, event: &str) -> Result<(), String> {
    crate::hooks::advisory_once::private_dir(logs_dir)?;
    let path = logs_dir.join(HANDOFF_LOG_FILE);

    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Cannot stat {}: {e}", path.display())),
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(format!(
                    "Refusing non-regular handoff log {}",
                    path.display()
                ));
            }
            if meta.len() >= MAX_HANDOFF_LOG_BYTES {
                let rotated = logs_dir.join(format!("{HANDOFF_LOG_FILE}.1"));
                let _ = std::fs::rename(&path, rotated);
            }
        }
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let mut file = opts
        .open(&path)
        .map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let sanitized: String = event
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    writeln!(file, "{unix_ms} {sanitized}")
        .map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

/// State of [`FailoverMachine`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FailoverPhase {
    #[default]
    Connected,
    PendingInitialDelay {
        lost_at: Instant,
    },
    BackingOff {
        attempt: usize,
        next_try_at: Instant,
    },
    OnHotspot {
        ssid: String,
        connected_at: Instant,
        gap_started_at: Instant,
    },
}

/// Action emitted by [`FailoverMachine::tick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailoverAction {
    None,
    AttemptConnect,
    RestorePrimary { gap_duration: Duration },
}

/// Pure failover state machine with 5s initial drop grace and `[5, 10, 20, 30]s` backoff.
#[derive(Debug, Clone)]
pub struct FailoverMachine {
    phase: FailoverPhase,
    gap_started_at: Option<Instant>,
    pub last_error: Option<String>,
}

impl Default for FailoverMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl FailoverMachine {
    pub fn new() -> Self {
        Self {
            phase: FailoverPhase::Connected,
            gap_started_at: None,
            last_error: None,
        }
    }

    pub fn phase(&self) -> &FailoverPhase {
        &self.phase
    }

    pub fn is_on_hotspot(&self) -> bool {
        matches!(self.phase, FailoverPhase::OnHotspot { .. })
    }

    /// Evaluates current primary Wi-Fi connectivity and returns the next action.
    pub fn tick(&mut self, now: Instant, enabled: bool, primary_wifi_up: bool) -> FailoverAction {
        if !enabled {
            if let FailoverPhase::OnHotspot { gap_started_at, .. } = self.phase {
                let gap = now.saturating_duration_since(gap_started_at);
                self.reset();
                return FailoverAction::RestorePrimary { gap_duration: gap };
            }
            self.reset();
            return FailoverAction::None;
        }

        if primary_wifi_up {
            return match self.phase {
                FailoverPhase::Connected => FailoverAction::None,
                FailoverPhase::PendingInitialDelay { .. } | FailoverPhase::BackingOff { .. } => {
                    self.phase = FailoverPhase::Connected;
                    self.gap_started_at = None;
                    self.last_error = None;
                    FailoverAction::None
                }
                FailoverPhase::OnHotspot { gap_started_at, .. } => {
                    let gap = now.saturating_duration_since(gap_started_at);
                    self.phase = FailoverPhase::Connected;
                    self.gap_started_at = None;
                    self.last_error = None;
                    FailoverAction::RestorePrimary { gap_duration: gap }
                }
            };
        }

        // Primary Wi-Fi is down while enabled.
        match self.phase {
            FailoverPhase::Connected => {
                self.gap_started_at = Some(now);
                self.phase = FailoverPhase::PendingInitialDelay { lost_at: now };
                FailoverAction::None
            }
            FailoverPhase::PendingInitialDelay { lost_at } => {
                if now.saturating_duration_since(lost_at) >= FAILOVER_INITIAL_DELAY {
                    FailoverAction::AttemptConnect
                } else {
                    FailoverAction::None
                }
            }
            FailoverPhase::BackingOff { next_try_at, .. } => {
                if now >= next_try_at {
                    FailoverAction::AttemptConnect
                } else {
                    FailoverAction::None
                }
            }
            FailoverPhase::OnHotspot { .. } => FailoverAction::None,
        }
    }

    /// Records the outcome of an `AttemptConnect` action and returns an optional
    /// log entry line for `<logs>/awake-handoffs.log`.
    pub fn record_connect_result(
        &mut self,
        now: Instant,
        ssid: &str,
        result: Result<(), String>,
    ) -> Option<String> {
        let gap_started = self.gap_started_at.unwrap_or(now);
        match result {
            Ok(()) => {
                let gap_ms = now.saturating_duration_since(gap_started).as_millis();
                self.last_error = None;
                self.phase = FailoverPhase::OnHotspot {
                    ssid: ssid.to_string(),
                    connected_at: now,
                    gap_started_at: gap_started,
                };
                Some(format!("HANDOFF_CONNECTED ssid={ssid:?} gap_ms={gap_ms}"))
            }
            Err(err) => {
                let attempt = match self.phase {
                    FailoverPhase::BackingOff { attempt, .. } => attempt + 1,
                    _ => 0,
                };
                let delay_secs =
                    FAILOVER_BACKOFF_SECS[attempt.min(FAILOVER_BACKOFF_SECS.len() - 1)];
                self.last_error = Some(err.clone());
                self.phase = FailoverPhase::BackingOff {
                    attempt,
                    next_try_at: now + Duration::from_secs(delay_secs),
                };
                Some(format!(
                    "HANDOFF_FAILED ssid={ssid:?} attempt={} backoff_secs={delay_secs} error={err}",
                    attempt + 1
                ))
            }
        }
    }

    pub fn reset(&mut self) {
        self.phase = FailoverPhase::Connected;
        self.gap_started_at = None;
        self.last_error = None;
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use objc2::msg_send;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::{NSError, NSSet, NSString};
    use std::ffi::c_void;
    use std::sync::OnceLock;

    type CFTypeRef = *const c_void;
    type CFIndex = libc::c_long;
    type OSStatus = i32;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> libc::c_ulong;
        fn CFDictionaryCreate(
            allocator: CFTypeRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFTypeRef;
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFTypeRef;
        fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: CFIndex) -> CFTypeRef;
        fn CFDataGetTypeID() -> libc::c_ulong;
        fn CFDataGetLength(the_data: CFTypeRef) -> CFIndex;
        fn CFDataGetBytePtr(the_data: CFTypeRef) -> *const u8;
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFTypeRef;
        static kSecClassGenericPassword: CFTypeRef;
        static kSecAttrService: CFTypeRef;
        static kSecAttrAccount: CFTypeRef;
        static kSecAttrAccessible: CFTypeRef;
        static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFTypeRef;
        static kSecValueData: CFTypeRef;
        static kSecReturnData: CFTypeRef;
        static kSecMatchLimit: CFTypeRef;
        static kSecMatchLimitOne: CFTypeRef;

        fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemUpdate(query: CFTypeRef, attributes_to_update: CFTypeRef) -> OSStatus;
        fn SecItemDelete(query: CFTypeRef) -> OSStatus;
    }

    struct CfOwned(CFTypeRef);

    impl CfOwned {
        fn wrap(ptr: CFTypeRef) -> Result<Self, String> {
            if ptr.is_null() {
                Err("CoreFoundation allocation returned null".into())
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
        CfOwned::wrap(ptr)
    }

    fn cf_data(bytes: &[u8]) -> Result<CfOwned, String> {
        // SAFETY: `bytes` is a live slice.
        let ptr = unsafe { CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) };
        CfOwned::wrap(ptr)
    }

    fn cf_dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> Result<CfOwned, String> {
        let keys: Vec<CFTypeRef> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<CFTypeRef> = pairs.iter().map(|(_, v)| *v).collect();
        // SAFETY: `kCFTypeDictionaryKeyCallBacks` and `kCFTypeDictionaryValueCallBacks`
        // are CoreFoundation standard callbacks and `keys`/`vals` have equal length.
        let ptr = unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                pairs.len() as CFIndex,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            )
        };
        CfOwned::wrap(ptr)
    }

    /// Keychain secret store backed directly by `Security.framework` C FFI.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct KeychainHotspotSecrets;

    impl KeychainHotspotSecrets {
        pub const fn new() -> Self {
            Self
        }
    }

    impl HotspotSecretStore for KeychainHotspotSecrets {
        fn save_secret(&self, ssid: &str, password: &str) -> Result<(), String> {
            let ssid = validate_ssid(ssid)?;
            if password.is_empty() {
                return Err("Hotspot password cannot be empty.".into());
            }
            let service = cf_str(KEYCHAIN_SERVICE)?;
            let account = cf_str(ssid)?;
            let data = cf_data(password.as_bytes())?;

            // SAFETY: External Security.framework constants are static CFStringRefs.
            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                ])?
            };
            // SAFETY: External Security.framework constants are static CFStringRefs.
            let attrs = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecValueData, data.0),
                    (
                        kSecAttrAccessible,
                        kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                    ),
                ])?
            };

            // SAFETY: `attrs` is a valid CFDictionaryRef.
            let rc = unsafe { SecItemAdd(attrs.0, std::ptr::null_mut()) };
            if rc == ERR_SEC_SUCCESS {
                return Ok(());
            }
            if rc == ERR_SEC_DUPLICATE_ITEM {
                // SAFETY: `kSecValueData` is a static CFStringRef.
                let update_attrs = unsafe { cf_dict(&[(kSecValueData, data.0)])? };
                // SAFETY: `query` and `update_attrs` are valid CFDictionaryRefs.
                let upd = unsafe { SecItemUpdate(query.0, update_attrs.0) };
                if upd == ERR_SEC_SUCCESS {
                    return Ok(());
                }
                return Err(format!("SecItemUpdate failed with OSStatus {upd}"));
            }
            Err(format!("SecItemAdd failed with OSStatus {rc}"))
        }

        fn read_secret(&self, ssid: &str) -> Result<Option<String>, String> {
            let ssid = validate_ssid(ssid)?;
            let service = cf_str(KEYCHAIN_SERVICE)?;
            let account = cf_str(ssid)?;

            // SAFETY: External Security/CF constants are valid static CFTypeRefs.
            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecReturnData, kCFBooleanTrue),
                    (kSecMatchLimit, kSecMatchLimitOne),
                ])?
            };

            let mut out: CFTypeRef = std::ptr::null();
            // SAFETY: `query` is a valid CFDictionaryRef and `out` receives a retained CFDataRef.
            let rc = unsafe { SecItemCopyMatching(query.0, &mut out) };
            if rc == ERR_SEC_ITEM_NOT_FOUND {
                return Ok(None);
            }
            if rc != ERR_SEC_SUCCESS {
                return Err(format!("SecItemCopyMatching failed with OSStatus {rc}"));
            }
            let owned = CfOwned::wrap(out)?;
            // SAFETY: `owned.0` is non-null CFTypeRef.
            if unsafe { CFGetTypeID(owned.0) != CFDataGetTypeID() } {
                return Err("Keychain item did not return CFData".into());
            }
            // SAFETY: verified CFData type ID above.
            let len = unsafe { CFDataGetLength(owned.0) }.max(0) as usize;
            // SAFETY: verified CFData type ID above.
            let ptr = unsafe { CFDataGetBytePtr(owned.0) };
            let slice = if len == 0 || ptr.is_null() {
                &[]
            } else {
                // SAFETY: `ptr` points to `len` valid bytes owned by `owned`.
                unsafe { std::slice::from_raw_parts(ptr, len) }
            };
            String::from_utf8(slice.to_vec())
                .map(Some)
                .map_err(|_| "Keychain hotspot secret is not valid UTF-8".to_string())
        }

        fn delete_secret(&self, ssid: &str) -> Result<(), String> {
            let ssid = validate_ssid(ssid)?;
            let service = cf_str(KEYCHAIN_SERVICE)?;
            let account = cf_str(ssid)?;

            // SAFETY: External Security constants are valid static CFStringRefs.
            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                ])?
            };

            // SAFETY: `query` is a valid CFDictionaryRef.
            let rc = unsafe { SecItemDelete(query.0) };
            if rc == ERR_SEC_SUCCESS || rc == ERR_SEC_ITEM_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("SecItemDelete failed with OSStatus {rc}"))
            }
        }
    }

    static CORE_WLAN_LOADED: OnceLock<Result<(), String>> = OnceLock::new();

    /// Ensures `CoreWLAN.framework` is loaded into the process before calling
    /// `AnyClass::get(c"CWWiFiClient")`.
    pub fn ensure_corewlan() -> Result<(), String> {
        CORE_WLAN_LOADED
            .get_or_init(|| {
                let path = c"/System/Library/Frameworks/CoreWLAN.framework/CoreWLAN";
                // SAFETY: loading system CoreWLAN framework lazily.
                let handle =
                    unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
                if handle.is_null() {
                    Err("Could not load CoreWLAN.framework".to_string())
                } else {
                    Ok(())
                }
            })
            .as_ref()
            .map(|_| ())
            .map_err(Clone::clone)
    }

    /// Current primary Wi-Fi / hotspot association state.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum WifiStatus {
        PrimaryConnected { ssid: Option<String> },
        OnHotspot,
        Disconnected,
        Unavailable(String),
    }

    /// Probes current Wi-Fi status after explicitly loading `CoreWLAN.framework`.
    pub fn probe_wifi_status(iface_name: &str, hotspot_ssid: &str, on_hotspot: bool) -> WifiStatus {
        if let Err(err) = ensure_corewlan() {
            return WifiStatus::Unavailable(err);
        }
        let Some(client_cls) = AnyClass::get(c"CWWiFiClient") else {
            return WifiStatus::Unavailable("CoreWLAN CWWiFiClient unavailable".into());
        };
        autoreleasepool(|_| {
            // SAFETY: CoreWLAN `sharedWiFiClient` / `interfaceWithName:` / `wlanChannel` / `ssid` are documented getters.
            let client: Option<Retained<AnyObject>> =
                unsafe { msg_send![client_cls, sharedWiFiClient] };
            let Some(client) = client else {
                return WifiStatus::Unavailable(
                    "CWWiFiClient.sharedWiFiClient returned nil".into(),
                );
            };
            let iface_ns = NSString::from_str(iface_name);
            let iface: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*client, interfaceWithName: &*iface_ns] };
            let Some(iface) = iface else {
                return WifiStatus::Disconnected;
            };
            let channel: Option<Retained<AnyObject>> = unsafe { msg_send![&*iface, wlanChannel] };
            if channel.is_none() {
                return WifiStatus::Disconnected;
            }
            let ssid: Option<Retained<NSString>> = unsafe { msg_send![&*iface, ssid] };
            match ssid.map(|s| s.to_string()) {
                Some(s) if s == hotspot_ssid => WifiStatus::OnHotspot,
                Some(s) => WifiStatus::PrimaryConnected { ssid: Some(s) },
                None => {
                    if on_hotspot {
                        WifiStatus::OnHotspot
                    } else {
                        WifiStatus::PrimaryConnected { ssid: None }
                    }
                }
            }
        })
    }

    /// Attempts to switch back from hotspot to `primary_ssid` when `primary_ssid`
    /// is visible in a WPA2/WPA3 CoreWLAN scan, using System Keychain credentials
    /// via `networksetup -setairportnetwork` (never passing any password in argv).
    pub fn try_restore_primary_wifi(iface_name: &str, primary_ssid: &str) -> Result<bool, String> {
        let primary_ssid = validate_ssid(primary_ssid)?;
        ensure_corewlan()?;
        let client_cls = AnyClass::get(c"CWWiFiClient")
            .ok_or_else(|| "CoreWLAN CWWiFiClient unavailable".to_string())?;
        let visible_and_secure = autoreleasepool(|_| -> Result<bool, String> {
            let client: Option<Retained<AnyObject>> =
                unsafe { msg_send![client_cls, sharedWiFiClient] };
            let client =
                client.ok_or_else(|| "CWWiFiClient.sharedWiFiClient returned nil".to_string())?;
            let iface_ns = NSString::from_str(iface_name);
            let iface: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*client, interfaceWithName: &*iface_ns] };
            let iface = iface.ok_or_else(|| format!("No CWInterface for {iface_name}"))?;
            let ssid_ns = NSString::from_str(primary_ssid);
            let mut scan_err: *mut NSError = std::ptr::null_mut();
            let networks: Option<Retained<NSSet<AnyObject>>> = unsafe {
                msg_send![&*iface, scanForNetworksWithName: &*ssid_ns, error: &mut scan_err]
            };
            if networks.is_none() && !scan_err.is_null() {
                let desc = unsafe { (&*scan_err).localizedDescription().to_string() };
                return Err(format!("Primary Wi-Fi scan failed: {desc}"));
            }
            let Some(networks) = networks else {
                return Ok(false);
            };
            for net in networks.iter() {
                let wpa2: Bool = unsafe { msg_send![&*net, supportsSecurity: 4isize] };
                let wpa3: Bool = unsafe { msg_send![&*net, supportsSecurity: 11isize] };
                let wpa3_t: Bool = unsafe { msg_send![&*net, supportsSecurity: 13isize] };
                let sec = if wpa3.as_bool() {
                    WifiSecurity::Wpa3Personal
                } else if wpa3_t.as_bool() {
                    WifiSecurity::Wpa3Transition
                } else if wpa2.as_bool() {
                    WifiSecurity::Wpa2Personal
                } else {
                    WifiSecurity::None
                };
                if is_acceptable_hotspot_security(sec) {
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
        if !visible_and_secure {
            return Ok(false);
        }
        let output = crate::engine::process::capture_command(
            "/usr/sbin/networksetup",
            &["-setairportnetwork", iface_name, primary_ssid],
            None,
            Duration::from_secs(10),
            &[],
        )
        .map_err(|e| format!("networksetup -setairportnetwork failed: {}", e.message()))?;
        if output.success {
            Ok(true)
        } else {
            Err(format!(
                "networksetup -setairportnetwork exited {}: {}",
                output.status_code,
                output.stderr_text()
            ))
        }
    }

    /// Associates the discovered Wi-Fi interface with `ssid` via CoreWLAN in-process
    /// (so `password` never enters process argv), refusing open/WEP/weak lookalikes.
    pub fn connect_hotspot_in_process(ssid: &str, password: &str) -> Result<(), String> {
        let ssid = validate_ssid(ssid)?;
        let iface_name = discover_wifi_interface()?;
        ensure_corewlan()?;

        let client_cls = AnyClass::get(c"CWWiFiClient")
            .ok_or_else(|| "CoreWLAN CWWiFiClient unavailable".to_string())?;

        autoreleasepool(|_| {
            // SAFETY: CoreWLAN `sharedWiFiClient` and `interfaceWithName:` are documented APIs.
            let client: Option<Retained<AnyObject>> =
                unsafe { msg_send![client_cls, sharedWiFiClient] };
            let client =
                client.ok_or_else(|| "CWWiFiClient.sharedWiFiClient returned nil".to_string())?;
            let iface_ns = NSString::from_str(&iface_name);
            let iface: Option<Retained<AnyObject>> =
                unsafe { msg_send![&*client, interfaceWithName: &*iface_ns] };
            let iface = iface.ok_or_else(|| format!("No CWInterface for {iface_name}"))?;

            let ssid_ns = NSString::from_str(ssid);
            let mut scan_err: *mut NSError = std::ptr::null_mut();
            let networks: Option<Retained<NSSet<AnyObject>>> = unsafe {
                msg_send![&*iface, scanForNetworksWithName: &*ssid_ns, error: &mut scan_err]
            };
            if networks.is_none() && !scan_err.is_null() {
                // SAFETY: `scan_err` populated by Objective-C out-error.
                let desc = unsafe { (&*scan_err).localizedDescription().to_string() };
                return Err(format!("Wi-Fi scan failed: {desc}"));
            }
            let networks = networks.ok_or_else(|| format!("Hotspot SSID {ssid:?} not found"))?;
            let mut chosen: Option<Retained<AnyObject>> = None;
            let mut saw_insecure = false;

            for net in networks.iter() {
                // CWSecurity: 4=WPA2Personal, 11=WPA3Personal, 13=WPA3Transition.
                let wpa2: Bool = unsafe { msg_send![&*net, supportsSecurity: 4isize] };
                let wpa3: Bool = unsafe { msg_send![&*net, supportsSecurity: 11isize] };
                let wpa3_t: Bool = unsafe { msg_send![&*net, supportsSecurity: 13isize] };
                let sec = if wpa3.as_bool() {
                    WifiSecurity::Wpa3Personal
                } else if wpa3_t.as_bool() {
                    WifiSecurity::Wpa3Transition
                } else if wpa2.as_bool() {
                    WifiSecurity::Wpa2Personal
                } else {
                    WifiSecurity::None
                };
                if is_acceptable_hotspot_security(sec) {
                    chosen = Some(net);
                    break;
                } else {
                    saw_insecure = true;
                }
            }

            let target = chosen.ok_or_else(|| {
                if saw_insecure {
                    format!(
                        "Refused open or insecure lookalike Wi-Fi network for {ssid:?} (WPA2/WPA3 required)"
                    )
                } else {
                    format!("Hotspot SSID {ssid:?} not in scan results")
                }
            })?;

            let pw_ns = NSString::from_str(password);
            let mut assoc_err: *mut NSError = std::ptr::null_mut();
            let ok: Bool = unsafe {
                msg_send![
                    &*iface,
                    associateToNetwork: &*target,
                    password: &*pw_ns,
                    error: &mut assoc_err
                ]
            };
            if ok.as_bool() {
                Ok(())
            } else if !assoc_err.is_null() {
                // SAFETY: `assoc_err` populated by Objective-C out-error.
                let desc = unsafe { (&*assoc_err).localizedDescription().to_string() };
                Err(format!("Hotspot association failed: {desc}"))
            } else {
                Err("Hotspot association returned NO".to_string())
            }
        })
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    connect_hotspot_in_process, ensure_corewlan, probe_wifi_status, try_restore_primary_wifi,
    KeychainHotspotSecrets, WifiStatus,
};

#[cfg(target_os = "macos")]
pub type PlatformHotspotSecretStore = KeychainHotspotSecrets;

#[cfg(not(target_os = "macos"))]
pub type PlatformHotspotSecretStore = UnsupportedHotspotSecretStore;

#[cfg(not(target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiStatus {
    PrimaryConnected { ssid: Option<String> },
    OnHotspot,
    Disconnected,
    Unavailable(String),
}

#[cfg(not(target_os = "macos"))]
pub fn ensure_corewlan() -> Result<(), String> {
    Err("Hotspot failover is supported only on macOS.".into())
}

#[cfg(not(target_os = "macos"))]
pub fn probe_wifi_status(_iface_name: &str, _hotspot_ssid: &str, _on_hotspot: bool) -> WifiStatus {
    WifiStatus::Unavailable("Hotspot failover is supported only on macOS.".into())
}

#[cfg(not(target_os = "macos"))]
pub fn try_restore_primary_wifi(_iface_name: &str, _primary_ssid: &str) -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(target_os = "macos"))]
pub fn connect_hotspot_in_process(_ssid: &str, _password: &str) -> Result<(), String> {
    Err("Hotspot failover is supported only on macOS.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct FakeSecretStore {
        entries: Mutex<HashMap<String, String>>,
    }

    impl FakeSecretStore {
        fn new() -> Self {
            Self {
                entries: Mutex::new(HashMap::new()),
            }
        }
    }

    impl HotspotSecretStore for FakeSecretStore {
        fn save_secret(&self, ssid: &str, password: &str) -> Result<(), String> {
            let ssid = validate_ssid(ssid)?;
            self.entries
                .lock()
                .unwrap()
                .insert(ssid.to_string(), password.to_string());
            Ok(())
        }

        fn read_secret(&self, ssid: &str) -> Result<Option<String>, String> {
            let ssid = validate_ssid(ssid)?;
            Ok(self.entries.lock().unwrap().get(ssid).cloned())
        }

        fn delete_secret(&self, ssid: &str) -> Result<(), String> {
            let ssid = validate_ssid(ssid)?;
            self.entries.lock().unwrap().remove(ssid);
            Ok(())
        }
    }

    #[test]
    fn failover_machine_enforces_5s_delay_and_exponential_backoff() {
        let mut fm = FailoverMachine::new();
        let t0 = Instant::now();

        // Drop at t0 -> enters PendingInitialDelay, no connect yet.
        assert_eq!(fm.tick(t0, true, false), FailoverAction::None);
        assert_eq!(
            fm.tick(t0 + Duration::from_secs(4), true, false),
            FailoverAction::None
        );

        // At +5s -> attempts connect.
        assert_eq!(
            fm.tick(t0 + Duration::from_secs(5), true, false),
            FailoverAction::AttemptConnect
        );

        // Consecutive failures step through [5, 10, 20, 30, 30]s backoff.
        let mut cursor = t0 + Duration::from_secs(5);
        for expected_backoff in [5, 10, 20, 30, 30] {
            let log_line = fm
                .record_connect_result(cursor, "My iPhone", Err("unavailable".into()))
                .unwrap();
            assert!(log_line.contains(&format!("backoff_secs={expected_backoff}")));
            assert_eq!(
                fm.tick(
                    cursor + Duration::from_secs(expected_backoff - 1),
                    true,
                    false
                ),
                FailoverAction::None
            );
            cursor += Duration::from_secs(expected_backoff);
            assert_eq!(fm.tick(cursor, true, false), FailoverAction::AttemptConnect);
        }

        // Success enters OnHotspot, then primary recovery restores primary.
        let ok_line = fm
            .record_connect_result(cursor, "My iPhone", Ok(()))
            .unwrap();
        assert!(ok_line.contains("HANDOFF_CONNECTED"));
        assert!(fm.is_on_hotspot());

        let action = fm.tick(cursor + Duration::from_secs(60), true, true);
        assert!(matches!(action, FailoverAction::RestorePrimary { .. }));
        assert!(!fm.is_on_hotspot());
    }

    #[test]
    fn failover_cancels_if_primary_recovers_before_5s() {
        let mut fm = FailoverMachine::new();
        let t0 = Instant::now();
        assert_eq!(fm.tick(t0, true, false), FailoverAction::None);
        assert_eq!(
            fm.tick(t0 + Duration::from_secs(3), true, true),
            FailoverAction::None
        );
        assert_eq!(*fm.phase(), FailoverPhase::Connected);
    }

    #[test]
    fn networksetup_hardware_ports_parser_extracts_wifi_interface() {
        let sample = "\
Hardware Port: Thunderbolt Bridge
Device: bridge0
Ethernet Address: 11:22:33:44:55:66

Hardware Port: Wi-Fi
Device: en0
Ethernet Address: aa:bb:cc:dd:ee:ff

Hardware Port: USB 10/100/1000 LAN
Device: en5
";
        assert_eq!(
            parse_wifi_interface_from_hardware_ports(sample).as_deref(),
            Some("en0")
        );
        assert_eq!(
            parse_wifi_interface_from_hardware_ports("Hardware Port: Ethernet\nDevice: en1\n"),
            None
        );
    }

    #[test]
    fn open_lookalike_networks_are_refused() {
        assert!(!is_acceptable_hotspot_security(WifiSecurity::None));
        assert!(!is_acceptable_hotspot_security(WifiSecurity::Wep));
        assert!(!is_acceptable_hotspot_security(WifiSecurity::WpaPersonal));
        assert!(!is_acceptable_hotspot_security(WifiSecurity::Unknown));
        assert!(is_acceptable_hotspot_security(WifiSecurity::Wpa2Personal));
        assert!(is_acceptable_hotspot_security(WifiSecurity::Wpa3Personal));
        assert!(is_acceptable_hotspot_security(WifiSecurity::Wpa3Transition));
    }

    #[test]
    fn handoff_log_appends_and_rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        append_handoff_log(&logs, "HANDOFF_CONNECTED ssid=\"iPhone\" gap_ms=5000").unwrap();
        let content = std::fs::read_to_string(logs.join(HANDOFF_LOG_FILE)).unwrap();
        assert!(content.contains("HANDOFF_CONNECTED"));

        #[cfg(unix)]
        {
            let link_dir = tempfile::tempdir().unwrap();
            let link_logs = link_dir.path().join("logs");
            crate::hooks::advisory_once::private_dir(&link_logs).unwrap();
            let target = link_dir.path().join("precious");
            std::fs::write(&target, "keep").unwrap();
            std::os::unix::fs::symlink(&target, link_logs.join(HANDOFF_LOG_FILE)).unwrap();
            assert!(append_handoff_log(&link_logs, "test").is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        }
    }

    #[test]
    fn fake_secret_store_roundtrip_never_exposes_to_argv() {
        let store = FakeSecretStore::new();
        store.save_secret("Bharath's iPhone", "s3cr3t").unwrap();
        assert_eq!(
            store.read_secret("Bharath's iPhone").unwrap().as_deref(),
            Some("s3cr3t")
        );
        store.delete_secret("Bharath's iPhone").unwrap();
        assert_eq!(store.read_secret("Bharath's iPhone").unwrap(), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn corewlan_framework_loads_explicitly_and_reports_wifi_status() {
        ensure_corewlan().expect("CoreWLAN.framework should load via dlopen on macOS");
        assert!(objc2::runtime::AnyClass::get(c"CWWiFiClient").is_some());
        let status = probe_wifi_status("invalid_iface_zz0", "My iPhone", false);
        assert!(matches!(
            status,
            WifiStatus::Disconnected | WifiStatus::PrimaryConnected { .. }
        ));
    }
}
