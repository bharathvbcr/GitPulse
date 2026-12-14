//! In-process access to generic-password Keychain items.
//!
//! Waylode's own secrets (the Claude API key, hotspot passphrases) are written
//! and read through `Security.framework` from inside the app, not through
//! `/usr/bin/security`. An item created by the `security` tool carries an
//! access list that trusts `/usr/bin/security`, and any process of the same
//! user, a sandboxed agent lane included, can run that tool and read the item
//! without a prompt. An item created in-process trusts the creating app only,
//! so another process asking for it meets the Keychain's own prompt.
//!
//! Callers that must never mutate an item they did not create (one made by
//! `security`, whose access list an update would keep) use [`GenericPasswords::delete`]
//! then [`GenericPasswords::add`]; only [`SecItems::upsert`], for items this app
//! has always owned, updates in place.

use std::fmt;
use std::sync::Arc;

/// Structured status returned when no OS secret store daemon or backend is
/// available on the current host (for example, headless Linux without an active
/// Secret Service daemon or macOS with a locked/unavailable login Keychain).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SecretStoreUnavailable {
    pub code: &'static str,
    pub message: String,
}

impl SecretStoreUnavailable {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for SecretStoreUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The generic-password operations Waylode needs, keyed by service and
/// account. A seam so callers are testable without the login Keychain.
pub(crate) trait GenericPasswords: Send + Sync {
    /// The item's secret, or `None` when there is no such item.
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String>;
    /// Whether the item exists, decided from its attributes: the secret is not
    /// requested, so this neither decrypts it nor can raise an access prompt.
    fn exists(&self, service: &str, account: &str) -> Result<bool, String>;
    /// Creates the item; an item already there is an error, never an update.
    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String>;
    /// Removes the item. Removing one that is not there succeeds.
    fn delete(&self, service: &str, account: &str) -> Result<(), String>;
}

/// Returns the active native OS secret store for this platform, or a structured
/// [`SecretStoreUnavailable`] when no OS keyring daemon is available.
pub(crate) fn system_store() -> Result<Arc<dyn GenericPasswords>, SecretStoreUnavailable> {
    #[cfg(target_os = "macos")]
    {
        if let Some(why) = crate::harness::login_keychain::refusal() {
            return Err(SecretStoreUnavailable::new("keychain_unavailable", why));
        }
        Ok(Arc::new(macos::SecItems))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::LinuxSecretService::detect()
            .map(|store| Arc::new(store) as Arc<dyn GenericPasswords>)
    }
    #[cfg(windows)]
    {
        Ok(Arc::new(windows::WindowsCredentials))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(SecretStoreUnavailable::new(
            "unsupported_platform",
            "OS secret store is not supported on this platform.",
        ))
    }
}

/// An in-memory [`GenericPasswords`] that keeps its items and a log of every
/// call, so tests of its callers can assert order and absence without the
/// login Keychain.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemGenericPasswords {
    items: Mutex<HashMap<(String, String), Vec<u8>>>,
    ops: Mutex<Vec<String>>,
    /// `add` reports an error.
    pub(crate) fail_add: AtomicBool,
    /// `add` reports success but keeps nothing.
    pub(crate) drop_add: AtomicBool,
}

#[cfg(test)]
impl MemGenericPasswords {
    pub(crate) fn put(&self, service: &str, account: &str, value: &str) {
        self.items.lock().unwrap().insert(
            (service.to_string(), account.to_string()),
            value.as_bytes().to_vec(),
        );
    }
    pub(crate) fn get(&self, service: &str, account: &str) -> Option<String> {
        self.items
            .lock()
            .unwrap()
            .get(&(service.to_string(), account.to_string()))
            .map(|v| String::from_utf8(v.clone()).unwrap())
    }
    pub(crate) fn ops(&self) -> Vec<String> {
        self.ops.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl GenericPasswords for MemGenericPasswords {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        self.ops.lock().unwrap().push(format!("read {service}"));
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(&(service.to_string(), account.to_string()))
            .cloned())
    }
    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        self.ops.lock().unwrap().push(format!("exists {service}"));
        Ok(self
            .items
            .lock()
            .unwrap()
            .contains_key(&(service.to_string(), account.to_string())))
    }
    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        self.ops.lock().unwrap().push(format!("add {service}"));
        if self.fail_add.load(Ordering::SeqCst) {
            return Err("add refused".into());
        }
        let mut items = self.items.lock().unwrap();
        let id = (service.to_string(), account.to_string());
        if items.contains_key(&id) {
            return Err("duplicate item".into());
        }
        if !self.drop_add.load(Ordering::SeqCst) {
            items.insert(id, secret.to_vec());
        }
        Ok(())
    }
    fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        self.ops.lock().unwrap().push(format!("delete {service}"));
        self.items
            .lock()
            .unwrap()
            .remove(&(service.to_string(), account.to_string()));
        Ok(())
    }
}

#[cfg(test)]
use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::Mutex;

#[cfg(target_os = "macos")]
pub(crate) use macos::SecItems;

#[cfg(target_os = "macos")]
mod macos {
    use super::GenericPasswords;
    use std::ffi::c_void;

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
        static kSecReturnAttributes: CFTypeRef;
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

    /// The query that names one item: class, service and account.
    fn item_query(service: &CfOwned, account: &CfOwned) -> Result<CfOwned, String> {
        // SAFETY: External Security.framework constants are static CFStringRefs.
        unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
            ])
        }
    }

    /// Generic passwords in the default Keychain, through `Security.framework`.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

    impl SecItems {
        /// Creates the item, or replaces the secret of one already there. For
        /// items this app has always created itself (hotspot passphrases). An
        /// update keeps the access list of the existing item, so never use it on
        /// an item another program made.
        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            match self.add_status(service, account, secret)? {
                ERR_SEC_SUCCESS => Ok(()),
                ERR_SEC_DUPLICATE_ITEM => {
                    let service = cf_str(service)?;
                    let account = cf_str(account)?;
                    let data = cf_data(secret)?;
                    let query = item_query(&service, &account)?;
                    // SAFETY: `kSecValueData` is a static CFStringRef.
                    let update_attrs = unsafe { cf_dict(&[(kSecValueData, data.0)])? };
                    // SAFETY: `query` and `update_attrs` are valid CFDictionaryRefs.
                    let upd = unsafe { SecItemUpdate(query.0, update_attrs.0) };
                    if upd == ERR_SEC_SUCCESS {
                        Ok(())
                    } else {
                        Err(format!("SecItemUpdate failed with OSStatus {upd}"))
                    }
                }
                rc => Err(format!("SecItemAdd failed with OSStatus {rc}")),
            }
        }

        fn add_status(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<OSStatus, String> {
            let service = cf_str(service)?;
            let account = cf_str(account)?;
            let data = cf_data(secret)?;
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
            Ok(unsafe { SecItemAdd(attrs.0, std::ptr::null_mut()) })
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let service = cf_str(service)?;
            let account = cf_str(account)?;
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
            Ok(Some(slice.to_vec()))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let service = cf_str(service)?;
            let account = cf_str(account)?;
            // Attributes only: asking for the data would check the item's access list.
            // SAFETY: External Security/CF constants are valid static CFTypeRefs.
            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecReturnAttributes, kCFBooleanTrue),
                    (kSecMatchLimit, kSecMatchLimitOne),
                ])?
            };
            let mut out: CFTypeRef = std::ptr::null();
            // SAFETY: `query` is a valid CFDictionaryRef and `out` receives a retained CFDictionaryRef.
            let rc = unsafe { SecItemCopyMatching(query.0, &mut out) };
            if !out.is_null() {
                drop(CfOwned(out));
            }
            match rc {
                ERR_SEC_SUCCESS => Ok(true),
                ERR_SEC_ITEM_NOT_FOUND => Ok(false),
                _ => Err(format!("SecItemCopyMatching failed with OSStatus {rc}")),
            }
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            match self.add_status(service, account, secret)? {
                ERR_SEC_SUCCESS => Ok(()),
                rc => Err(format!("SecItemAdd failed with OSStatus {rc}")),
            }
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let service = cf_str(service)?;
            let account = cf_str(account)?;
            let query = item_query(&service, &account)?;
            // SAFETY: `query` is a valid CFDictionaryRef.
            let rc = unsafe { SecItemDelete(query.0) };
            if rc == ERR_SEC_SUCCESS || rc == ERR_SEC_ITEM_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("SecItemDelete failed with OSStatus {rc}"))
            }
        }
    }
}

/// Builds the Windows Credential Manager `TargetName` for `(service, account)`.
#[cfg(any(windows, test))]
pub(crate) fn windows_target_name(service: &str, account: &str) -> String {
    format!("{service}/{account}")
}

/// Encodes a Rust string as a NUL-terminated UTF-16 buffer for Win32 `*W` APIs.
#[cfg(any(windows, test))]
pub(crate) fn encode_utf16_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
mod windows {
    use super::{encode_utf16_nul, windows_target_name, GenericPasswords};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };
    use zeroize::Zeroizing;

    /// Generic passwords in Windows Credential Manager via `windows-sys`.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct WindowsCredentials;

    impl GenericPasswords for WindowsCredentials {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let target = encode_utf16_nul(&windows_target_name(service, account));
            let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated UTF-16 and `cred_ptr` receives an OS-allocated
            // `CREDENTIALW` freed via `CredFree` below.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` is thread-local and safe immediately after a Win32 failure.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(format!("CredReadW failed with Win32 error {err}"));
            }
            if cred_ptr.is_null() {
                return Ok(None);
            }
            // SAFETY: `cred_ptr` is non-null and owned until `CredFree`.
            let bytes = unsafe {
                let cred = &*cred_ptr;
                let len = cred.CredentialBlobSize as usize;
                let result = if len == 0 || cred.CredentialBlob.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(cred.CredentialBlob, len).to_vec()
                };
                CredFree(cred_ptr.cast());
                result
            };
            Ok(Some(bytes))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let target = encode_utf16_nul(&windows_target_name(service, account));
            let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated UTF-16; the returned buffer is freed immediately
            // without copying the credential blob.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` is thread-local and safe immediately after a Win32 failure.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(false);
                }
                return Err(format!("CredReadW failed with Win32 error {err}"));
            }
            if !cred_ptr.is_null() {
                // SAFETY: `cred_ptr` was allocated by `CredReadW`.
                unsafe { CredFree(cred_ptr.cast()) };
            }
            Ok(true)
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if self.exists(service, account)? {
                return Err("duplicate item".into());
            }
            let blob_len = u32::try_from(secret.len())
                .map_err(|_| "Secret exceeds Windows Credential Manager size limit".to_string())?;
            let mut target = encode_utf16_nul(&windows_target_name(service, account));
            let mut user = encode_utf16_nul(account);
            let mut blob = Zeroizing::new(secret.to_vec());
            // SAFETY: `CREDENTIALW` is a plain C struct; zero-initialization sets unused
            // pointers/counts to null/0 before populating the required fields.
            let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
            cred.Type = CRED_TYPE_GENERIC;
            cred.TargetName = target.as_mut_ptr();
            cred.UserName = user.as_mut_ptr();
            cred.CredentialBlobSize = blob_len;
            cred.CredentialBlob = if blob.is_empty() {
                std::ptr::null_mut()
            } else {
                blob.as_mut_ptr()
            };
            cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
            // SAFETY: all pointers inside `cred` remain valid for the duration of `CredWriteW`.
            let ok = unsafe { CredWriteW(&cred, 0) };
            if ok == 0 {
                // SAFETY: `GetLastError` is thread-local and safe immediately after a Win32 failure.
                let err = unsafe { GetLastError() };
                return Err(format!("CredWriteW failed with Win32 error {err}"));
            }
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let target = encode_utf16_nul(&windows_target_name(service, account));
            // SAFETY: `target` is NUL-terminated UTF-16.
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok != 0 {
                return Ok(());
            }
            // SAFETY: `GetLastError` is thread-local and safe immediately after a Win32 failure.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("CredDeleteW failed with Win32 error {err}"))
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) mod linux {
    use super::{GenericPasswords, SecretStoreUnavailable};
    use crate::engine::process::{build_capture_command, find_external_tool, run_bounded_capped};
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use zeroize::Zeroize;

    const SECRET_TOOL_TIMEOUT: Duration = Duration::from_secs(10);
    const MAX_SECRET_BYTES: usize = 16 * 1024;

    /// Generic passwords in the Linux Secret Service (D-Bus `org.freedesktop.secrets`)
    /// through `secret-tool`.
    #[derive(Debug, Clone)]
    pub(crate) struct LinuxSecretService {
        program: PathBuf,
    }

    pub(crate) fn has_active_dbus_session() -> bool {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty()) {
            return true;
        }
        std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| Path::new(&dir).join("bus").exists())
    }

    pub(crate) fn is_secret_service_daemon_error(stderr: &str) -> bool {
        let lower = stderr.to_ascii_lowercase();
        lower.contains("cannot autolaunch d-bus")
            || lower.contains("org.freedesktop.secrets")
            || lower.contains("org.freedesktop.dbus")
            || lower.contains("no such interface")
            || lower.contains("serviceunknown")
            || lower.contains("failed to unlock")
            || lower.contains("locked collection")
            || lower.contains("cannot create an item in a locked")
            || lower.contains("couldn't connect to session bus")
            || lower.contains("could not connect")
    }

    impl LinuxSecretService {
        pub(crate) fn detect() -> Result<Self, SecretStoreUnavailable> {
            let Some(tool) = find_external_tool("secret-tool") else {
                return Err(SecretStoreUnavailable::new(
                    "secret_service_unavailable",
                    "Linux Secret Service (`secret-tool`) is not installed or not on PATH.",
                ));
            };
            if !has_active_dbus_session() {
                return Err(SecretStoreUnavailable::new(
                    "secret_service_unavailable",
                    "No active Linux Secret Service (D-Bus session) daemon is running.",
                ));
            }
            Ok(Self {
                program: PathBuf::from(tool),
            })
        }

        #[cfg(test)]
        pub(crate) fn with_program(program: PathBuf) -> Self {
            Self { program }
        }

        fn run(
            &self,
            args: &[&str],
            stdin: Option<&[u8]>,
        ) -> Result<crate::engine::process::BoundedRun, String> {
            let program = self.program.to_string_lossy();
            let cmd = build_capture_command(&program, args, None, &[], None, None);
            run_bounded_capped(
                cmd,
                "secret-tool",
                SECRET_TOOL_TIMEOUT,
                stdin,
                MAX_SECRET_BYTES,
            )
            .map_err(|e| format!("Secret service command failed: {}", e.into_message()))
        }
    }

    impl GenericPasswords for LinuxSecretService {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let mut run = self.run(&["lookup", "service", service, "account", account], None)?;
            if !run.success {
                let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
                run.stdout.zeroize();
                if is_secret_service_daemon_error(&stderr) {
                    return Err(format!("Linux Secret Service unavailable: {stderr}"));
                }
                return Ok(None);
            }
            let mut end = run.stdout.len();
            while end > 0 && matches!(run.stdout[end - 1], b'\r' | b'\n') {
                end -= 1;
            }
            let out = if end == 0 {
                None
            } else {
                Some(run.stdout[..end].to_vec())
            };
            run.stdout.zeroize();
            Ok(out)
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            // `secret-tool search` inspects unencrypted item attributes without
            // requesting or decrypting the secret payload.
            let run = self.run(&["search", "service", service, "account", account], None)?;
            let stderr = String::from_utf8_lossy(&run.stderr);
            if is_secret_service_daemon_error(&stderr) {
                return Err(format!(
                    "Linux Secret Service unavailable: {}",
                    stderr.trim()
                ));
            }
            if !run.success {
                return Ok(false);
            }
            let stdout = String::from_utf8_lossy(&run.stdout);
            let combined = format!("{stdout}\n{stderr}");
            let has_match = combined.contains(&format!("attribute.service = {service}"))
                || combined.contains("/org/freedesktop/secrets/")
                || combined.lines().any(|line| {
                    let trimmed = line.trim();
                    trimmed.starts_with('[') && trimmed.ends_with(']')
                });
            Ok(has_match)
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if self.exists(service, account)? {
                return Err("duplicate item".into());
            }
            let label = format!("--label=Waylode ({service})");
            let run = self.run(
                &["store", &label, "service", service, "account", account],
                Some(secret),
            )?;
            if run.success {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
                if stderr.is_empty() {
                    Err(format!(
                        "secret-tool store exited with status {}",
                        run.status_code
                    ))
                } else {
                    Err(format!("secret-tool store failed: {stderr}"))
                }
            }
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let run = self.run(&["clear", "service", service, "account", account], None)?;
            if run.success {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
            if is_secret_service_daemon_error(&stderr) {
                return Err(format!("Linux Secret Service unavailable: {stderr}"));
            }
            // `secret-tool clear` may exit non-zero when no matching item exists.
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_target_name_and_utf16_encoding_are_deterministic() {
        assert_eq!(
            windows_target_name("dev.vbcr.waylode.anthropic-api-key.app", "manvi"),
            "dev.vbcr.waylode.anthropic-api-key.app/manvi"
        );
        let wide = encode_utf16_nul("abc");
        assert_eq!(wide, vec![b'a' as u16, b'b' as u16, b'c' as u16, 0]);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_secret_service_round_trip_uses_search_for_exists_and_stdin_for_store() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let store_file = dir.path().join("secret");
        let argv_log = dir.path().join("argv.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{argv}'
cmd="$1"
shift
case "$cmd" in
  store)
    cat > '{store}'
    exit 0
    ;;
  lookup)
    [ -f '{store}' ] || exit 1
    cat '{store}'
    printf '\n'
    exit 0
    ;;
  search)
    [ -f '{store}' ] || exit 0
    echo '[/org/freedesktop/secrets/collection/login/1]'
    echo 'attribute.service = dev.vbcr.waylode.test'
    echo 'attribute.account = manvi'
    exit 0
    ;;
  clear)
    rm -f '{store}'
    exit 0
    ;;
esac
exit 2
"#,
            argv = argv_log.display(),
            store = store_file.display(),
        );
        let program = dir.path().join("secret-tool");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let svc = linux::LinuxSecretService::with_program(program);
        assert_eq!(svc.exists("dev.vbcr.waylode.test", "manvi"), Ok(false));
        assert_eq!(svc.read("dev.vbcr.waylode.test", "manvi"), Ok(None));

        svc.add("dev.vbcr.waylode.test", "manvi", b"sk-ant-secret-value")
            .unwrap();
        assert_eq!(svc.exists("dev.vbcr.waylode.test", "manvi"), Ok(true));
        // Duplicate add must fail rather than silently overwrite.
        assert!(svc
            .add("dev.vbcr.waylode.test", "manvi", b"sk-ant-other")
            .is_err());
        assert_eq!(
            svc.read("dev.vbcr.waylode.test", "manvi"),
            Ok(Some(b"sk-ant-secret-value".to_vec()))
        );

        let log = std::fs::read_to_string(&argv_log).unwrap();
        assert!(
            !log.contains("sk-ant-secret-value"),
            "secret must travel on stdin, never in argv: {log}"
        );
        assert!(
            log.contains("search service dev.vbcr.waylode.test account manvi"),
            "exists must use attribute-only search: {log}"
        );

        svc.delete("dev.vbcr.waylode.test", "manvi").unwrap();
        assert_eq!(svc.exists("dev.vbcr.waylode.test", "manvi"), Ok(false));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn linux_secret_service_reports_daemon_unavailable_errors() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let script = "#!/bin/sh\necho 'Cannot autolaunch D-Bus without X11 $DISPLAY' >&2\nexit 1\n";
        let program = dir.path().join("secret-tool");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let svc = linux::LinuxSecretService::with_program(program);
        let err = svc
            .exists("dev.vbcr.waylode.test", "manvi")
            .expect_err("D-Bus daemon error must surface");
        assert!(err.contains("Linux Secret Service unavailable"), "{err}");
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn system_store_returns_structured_unavailable_without_dbus_or_secret_tool() {
        let serial = crate::harness::sidecar::test_serial();
        let empty = tempfile::TempDir::new().unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("PATH", empty.path())
            .remove("DBUS_SESSION_BUS_ADDRESS")
            .remove("XDG_RUNTIME_DIR");
        let err = system_store()
            .err()
            .expect("missing secret-tool and D-Bus must return SecretStoreUnavailable");
        assert_eq!(err.code, "secret_service_unavailable");
        assert!(!err.message.is_empty());
    }
}
