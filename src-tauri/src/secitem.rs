//! In-process access to generic-password OS Keychain items across macOS, Linux,
//! and Windows.
//!
//! Waylode's own secrets (the Claude API key, hotspot passphrases, remote-control
//! trust anchors, and local vault key-sealing keys) are written and read through
//! the platform's native credential store from inside the app:
//!
//! - **macOS**: `Security.framework` (`SecItemCopyMatching`, `SecItemAdd`,
//!   `SecItemUpdate`, `SecItemDelete`). Items created in-process trust Waylode
//!   alone, never `/usr/bin/security`.
//! - **Linux**: FreeDesktop Secret Service (`org.freedesktop.secrets` over the
//!   D-Bus session bus via `zbus::blocking`). Never invokes `Unlock` or `Prompt`
//!   — if the default collection or item is locked, operations fail closed with
//!   `keychain_locked: ...`.
//! - **Windows**: Windows Credential Manager (`CredReadW`, `CredWriteW`,
//!   `CredDeleteW`, `CredFree` via `windows-sys` with `CRED_TYPE_GENERIC` and
//!   `CRED_PERSIST_LOCAL_MACHINE`).
//!
//! # Security Invariant
//!
//! There is **never** a plaintext `0600` file fallback when the OS keychain is
//! locked or unavailable. All backends fail closed and wipe intermediate secret
//! buffers with `zeroize`.
//!
//! Callers that must never mutate an item they did not create (one made by
//! `security`, whose access list an update would keep) use [`GenericPasswords::delete`]
//! then [`GenericPasswords::add`]; only [`SecItems::upsert`], for items this app
//! has always owned, updates in place.

/// Non-blocking result of probing whether the OS keychain is reachable and
/// unlocked without triggering any interactive GUI prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeychainProbeState {
    /// OS keychain is reachable and unlocked.
    Unlocked,
    /// OS keychain exists but is currently locked (fail closed; never prompt).
    Locked(String),
    /// OS keychain service is absent or unreachable on this host.
    Unavailable(String),
}

/// The generic-password operations Waylode needs, keyed by service and
/// account. A seam so callers are testable without the OS keychain.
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

/// Non-blocking OS keychain probe. Never opens an interactive unlock prompt.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn probe_status() -> KeychainProbeState {
    #[cfg(target_os = "macos")]
    {
        macos::probe_status()
    }
    #[cfg(target_os = "linux")]
    {
        linux::probe_status()
    }
    #[cfg(target_os = "windows")]
    {
        windows::probe_status()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        KeychainProbeState::Unavailable("OS keychain is not supported on this platform".to_string())
    }
}

/// An in-memory [`GenericPasswords`] that keeps its items and a log of every
/// call, so tests of its callers can assert order, absence, and fail-closed
/// behavior without touching the host OS keychain.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemGenericPasswords {
    items: Mutex<HashMap<(String, String), Zeroizing<Vec<u8>>>>,
    ops: Mutex<Vec<String>>,
    /// `add` reports an error.
    pub(crate) fail_add: AtomicBool,
    /// `add` reports success but keeps nothing.
    pub(crate) drop_add: AtomicBool,
    /// Simulates a locked OS keychain (all operations fail closed).
    pub(crate) locked: AtomicBool,
    /// Simulates an unavailable OS keychain (all operations fail closed).
    pub(crate) unavailable: AtomicBool,
}

#[cfg(test)]
impl MemGenericPasswords {
    pub(crate) fn put(&self, service: &str, account: &str, value: &str) {
        self.items.lock().unwrap().insert(
            (service.to_string(), account.to_string()),
            Zeroizing::new(value.as_bytes().to_vec()),
        );
    }

    #[allow(dead_code)]
    pub(crate) fn put_bytes(&self, service: &str, account: &str, value: &[u8]) {
        self.items.lock().unwrap().insert(
            (service.to_string(), account.to_string()),
            Zeroizing::new(value.to_vec()),
        );
    }

    pub(crate) fn get(&self, service: &str, account: &str) -> Option<String> {
        self.items
            .lock()
            .unwrap()
            .get(&(service.to_string(), account.to_string()))
            .map(|v| String::from_utf8(v.to_vec()).unwrap())
    }

    pub(crate) fn ops(&self) -> Vec<String> {
        self.ops.lock().unwrap().clone()
    }

    fn check_available(&self) -> Result<(), String> {
        if self.locked.load(Ordering::SeqCst) {
            return Err("keychain_locked: simulated locked keychain".into());
        }
        if self.unavailable.load(Ordering::SeqCst) {
            return Err("keychain_unavailable: simulated unavailable keychain".into());
        }
        Ok(())
    }
}

#[cfg(test)]
impl GenericPasswords for MemGenericPasswords {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
        self.ops.lock().unwrap().push(format!("read {service}"));
        self.check_available()?;
        Ok(self
            .items
            .lock()
            .unwrap()
            .get(&(service.to_string(), account.to_string()))
            .map(|v| v.to_vec()))
    }

    fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
        self.ops.lock().unwrap().push(format!("exists {service}"));
        self.check_available()?;
        Ok(self
            .items
            .lock()
            .unwrap()
            .contains_key(&(service.to_string(), account.to_string())))
    }

    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        self.ops.lock().unwrap().push(format!("add {service}"));
        self.check_available()?;
        if self.fail_add.load(Ordering::SeqCst) {
            return Err("add refused".into());
        }
        let mut items = self.items.lock().unwrap();
        let id = (service.to_string(), account.to_string());
        if items.contains_key(&id) {
            return Err("duplicate item".into());
        }
        if !self.drop_add.load(Ordering::SeqCst) {
            items.insert(id, Zeroizing::new(secret.to_vec()));
        }
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), String> {
        self.ops.lock().unwrap().push(format!("delete {service}"));
        self.check_available()?;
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
#[cfg(test)]
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
pub(crate) use linux::SecItems;
#[cfg(target_os = "macos")]
pub(crate) use macos::SecItems;
#[cfg(target_os = "windows")]
pub(crate) use windows::SecItems;

// ---------------------------------------------------------------------------
// macOS Security.framework backend
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos {
    use super::{GenericPasswords, KeychainProbeState};
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type SecKeychainRef = *mut c_void;
    type CFIndex = libc::c_long;
    type OSStatus = i32;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const K_SEC_UNLOCK_STATE_STATUS: u32 = 1;
    const K_SEC_READ_PERM_STATUS: u32 = 2;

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
        fn SecKeychainCopyDefault(keychain: *mut SecKeychainRef) -> OSStatus;
        fn SecKeychainGetStatus(keychain: SecKeychainRef, keychain_status: *mut u32) -> OSStatus;
    }

    pub(super) fn probe_status() -> KeychainProbeState {
        let mut kc: SecKeychainRef = std::ptr::null_mut();
        // SAFETY: `kc` is a valid out-pointer; retained by Security.framework on rc == 0.
        let copy_rc = unsafe { SecKeychainCopyDefault(&mut kc) };
        if copy_rc != 0 || kc.is_null() {
            return KeychainProbeState::Unavailable(format!(
                "no default macOS Keychain available (OSStatus {copy_rc})"
            ));
        }
        let mut status: u32 = 0;
        // SAFETY: `kc` is a valid retained SecKeychainRef and `status` is an initialized out-pointer.
        let status_rc = unsafe { SecKeychainGetStatus(kc, &mut status) };
        // SAFETY: `kc` was retained by SecKeychainCopyDefault and is non-null.
        unsafe { CFRelease(kc as CFTypeRef) };

        if status_rc != 0 {
            return KeychainProbeState::Unavailable(format!(
                "macOS Keychain status unreadable (OSStatus {status_rc})"
            ));
        }
        if (status & K_SEC_UNLOCK_STATE_STATUS) == 0 {
            return KeychainProbeState::Locked(
                "macOS Keychain is locked; waiting for unlock or Data Protection handoff"
                    .to_string(),
            );
        }
        if (status & K_SEC_READ_PERM_STATUS) == 0 {
            return KeychainProbeState::Locked(
                "macOS Keychain is not readable without user unlock".to_string(),
            );
        }
        KeychainProbeState::Unlocked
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

// ---------------------------------------------------------------------------
// Linux FreeDesktop Secret Service backend (org.freedesktop.secrets via zbus)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux {
    use super::{GenericPasswords, KeychainProbeState};
    use std::collections::HashMap;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
    use zeroize::Zeroize;

    const BUS_NAME: &str = "org.freedesktop.secrets";
    const SERVICE_PATH: &str = "/org/freedesktop/secrets";
    const DEFAULT_COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
    const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
    const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
    const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
    const NO_PROMPT: &str = "/";

    /// RAII guard that closes the Secret Service session on drop.
    struct SessionGuard<'a> {
        conn: &'a Connection,
        path: OwnedObjectPath,
    }

    impl Drop for SessionGuard<'_> {
        fn drop(&mut self) {
            if let Ok(proxy) = Proxy::new(self.conn, BUS_NAME, self.path.as_str(), SESSION_IFACE) {
                let _: Result<(), _> = proxy.call("Close", &());
            }
        }
    }

    fn connect_session() -> Result<Connection, String> {
        Connection::session()
            .map_err(|e| format!("keychain_unavailable: D-Bus session bus unavailable: {e}"))
    }

    fn check_default_collection_unlocked(conn: &Connection) -> Result<(), String> {
        let proxy =
            Proxy::new(conn, BUS_NAME, DEFAULT_COLLECTION_PATH, COLLECTION_IFACE).map_err(|e| {
                format!("keychain_unavailable: Secret Service default collection proxy failed: {e}")
            })?;
        let locked: bool = proxy.get_property("Locked").map_err(|e| {
            format!("keychain_unavailable: Secret Service default collection unreachable: {e}")
        })?;
        if locked {
            return Err(
                "keychain_locked: Linux Secret Service default collection is locked; unlock your login keyring"
                    .to_string(),
            );
        }
        Ok(())
    }

    pub(super) fn probe_status() -> KeychainProbeState {
        let conn = match Connection::session() {
            Ok(c) => c,
            Err(e) => {
                return KeychainProbeState::Unavailable(format!(
                    "D-Bus session bus unavailable: {e}"
                ));
            }
        };
        let proxy = match Proxy::new(&conn, BUS_NAME, DEFAULT_COLLECTION_PATH, COLLECTION_IFACE) {
            Ok(p) => p,
            Err(e) => {
                return KeychainProbeState::Unavailable(format!(
                    "Linux Secret Service proxy unavailable: {e}"
                ));
            }
        };
        match proxy.get_property::<bool>("Locked") {
            Ok(false) => KeychainProbeState::Unlocked,
            Ok(true) => KeychainProbeState::Locked(
                "Linux Secret Service default collection is locked; unlock your login keyring"
                    .to_string(),
            ),
            Err(e) => KeychainProbeState::Unavailable(format!(
                "Linux Secret Service default collection unreachable: {e}"
            )),
        }
    }

    fn open_plain_session(conn: &Connection) -> Result<SessionGuard<'_>, String> {
        let service = Proxy::new(conn, BUS_NAME, SERVICE_PATH, SERVICE_IFACE)
            .map_err(|e| format!("keychain_unavailable: Secret Service proxy failed: {e}"))?;
        let input = Value::from("");
        let (_output, session_path): (OwnedValue, OwnedObjectPath) = service
            .call("OpenSession", &("plain", input))
            .map_err(|e| format!("Secret Service OpenSession failed: {e}"))?;
        Ok(SessionGuard {
            conn,
            path: session_path,
        })
    }

    fn item_attributes<'a>(service: &'a str, account: &'a str) -> HashMap<&'a str, &'a str> {
        let mut attrs = HashMap::with_capacity(3);
        attrs.insert("application", "waylode");
        attrs.insert("service", service);
        attrs.insert("account", account);
        attrs
    }

    fn search_item(
        conn: &Connection,
        service: &str,
        account: &str,
    ) -> Result<Option<OwnedObjectPath>, String> {
        let proxy = Proxy::new(conn, BUS_NAME, SERVICE_PATH, SERVICE_IFACE)
            .map_err(|e| format!("keychain_unavailable: Secret Service proxy failed: {e}"))?;
        let attrs = item_attributes(service, account);
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = proxy
            .call("SearchItems", &(attrs,))
            .map_err(|e| format!("Secret Service SearchItems failed: {e}"))?;
        if let Some(path) = unlocked.into_iter().next() {
            return Ok(Some(path));
        }
        if !locked.is_empty() {
            return Err(
                "keychain_locked: Linux Secret Service item is locked; unlock your login keyring"
                    .to_string(),
            );
        }
        Ok(None)
    }

    fn create_item(
        conn: &Connection,
        service: &str,
        account: &str,
        secret: &[u8],
        replace: bool,
    ) -> Result<(), String> {
        let session = open_plain_session(conn)?;
        let collection = Proxy::new(conn, BUS_NAME, DEFAULT_COLLECTION_PATH, COLLECTION_IFACE)
            .map_err(|e| {
                format!("keychain_unavailable: Secret Service collection proxy failed: {e}")
            })?;

        let label = format!("Waylode ({service})");
        let attrs = item_attributes(service, account);
        let mut props: HashMap<&str, Value<'_>> = HashMap::with_capacity(2);
        props.insert(
            "org.freedesktop.Secret.Item.Label",
            Value::from(label.as_str()),
        );
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));

        let secret_struct: (&OwnedObjectPath, &[u8], &[u8], &str) =
            (&session.path, &[], secret, "application/octet-stream");

        let (_item_path, prompt_path): (OwnedObjectPath, OwnedObjectPath) = collection
            .call("CreateItem", &(props, secret_struct, replace))
            .map_err(|e| format!("Secret Service CreateItem failed: {e}"))?;

        if prompt_path.as_str() != NO_PROMPT {
            return Err(
                "keychain_locked: Linux Secret Service requested an interactive unlock prompt"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Generic passwords in the Linux FreeDesktop Secret Service
    /// (`org.freedesktop.secrets`), over D-Bus via `zbus::blocking`.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

    impl SecItems {
        /// Creates or replaces a Waylode-owned secret in the default unlocked
        /// Secret Service collection. Fails closed if the keyring is locked.
        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            let conn = connect_session()?;
            check_default_collection_unlocked(&conn)?;
            create_item(&conn, service, account, secret, true)
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let conn = connect_session()?;
            check_default_collection_unlocked(&conn)?;
            let Some(item_path) = search_item(&conn, service, account)? else {
                return Ok(None);
            };
            let session = open_plain_session(&conn)?;
            let item = Proxy::new(&conn, BUS_NAME, item_path.as_str(), ITEM_IFACE)
                .map_err(|e| format!("Secret Service item proxy failed: {e}"))?;
            let (_sess, mut params, mut value, _content_type): (
                OwnedObjectPath,
                Vec<u8>,
                Vec<u8>,
                String,
            ) = item
                .call("GetSecret", &(&session.path,))
                .map_err(|e| format!("Secret Service GetSecret failed: {e}"))?;
            params.zeroize();
            let out = value.clone();
            value.zeroize();
            Ok(Some(out))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let conn = connect_session()?;
            check_default_collection_unlocked(&conn)?;
            // `SearchItems` inspects attributes only; secret payload is never fetched.
            Ok(search_item(&conn, service, account)?.is_some())
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let conn = connect_session()?;
            check_default_collection_unlocked(&conn)?;
            if search_item(&conn, service, account)?.is_some() {
                return Err("duplicate item".into());
            }
            create_item(&conn, service, account, secret, false)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let conn = connect_session()?;
            check_default_collection_unlocked(&conn)?;
            let Some(item_path) = search_item(&conn, service, account)? else {
                return Ok(());
            };
            let item = Proxy::new(&conn, BUS_NAME, item_path.as_str(), ITEM_IFACE)
                .map_err(|e| format!("Secret Service item proxy failed: {e}"))?;
            let prompt_path: OwnedObjectPath = item
                .call("Delete", &())
                .map_err(|e| format!("Secret Service Delete failed: {e}"))?;
            if prompt_path.as_str() != NO_PROMPT {
                return Err(
                    "keychain_locked: Linux Secret Service requested an interactive prompt on delete"
                        .to_string(),
                );
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Windows Credential Manager backend (CredReadW / CredWriteW / CredDeleteW)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod windows {
    use super::{GenericPasswords, KeychainProbeState};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_LOGON_FAILURE, ERROR_NOT_FOUND, ERROR_NO_SUCH_LOGON_SESSION,
    };
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };

    const PROBE_TARGET: &str = "waylode:probe:status";

    struct CredGuard(*mut CREDENTIALW);

    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `CredReadW` and has not been freed.
                unsafe { CredFree(self.0.cast()) };
            }
        }
    }

    fn encode_wide_nul(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        encode_wide_nul(&format!("waylode:{service}:{account}"))
    }

    fn classify_win32_error(op: &str, code: u32) -> String {
        if code == ERROR_NO_SUCH_LOGON_SESSION || code == ERROR_LOGON_FAILURE {
            format!("keychain_locked: Windows Credential Manager session unavailable ({op}, error {code})")
        } else {
            format!("{op} failed with Win32 error {code}")
        }
    }

    pub(super) fn probe_status() -> KeychainProbeState {
        let target = encode_wide_nul(PROBE_TARGET);
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated UTF-16 and `cred` is a valid out-pointer.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) };
        if ok != 0 {
            let _guard = CredGuard(cred);
            return KeychainProbeState::Unlocked;
        }
        // SAFETY: `GetLastError` reads thread-local Win32 error from the preceding call.
        let err = unsafe { GetLastError() };
        if err == ERROR_NOT_FOUND {
            KeychainProbeState::Unlocked
        } else if err == ERROR_NO_SUCH_LOGON_SESSION || err == ERROR_LOGON_FAILURE {
            KeychainProbeState::Locked(format!(
                "Windows Credential Manager session is locked or unavailable (Win32 error {err})"
            ))
        } else {
            KeychainProbeState::Unavailable(format!(
                "Windows Credential Manager unreachable (Win32 error {err})"
            ))
        }
    }

    /// Generic credentials in Windows Credential Manager (`CredReadW` / `CredWriteW` / `CredDeleteW`).
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

    impl SecItems {
        /// Creates or replaces a generic credential in Windows Credential Manager.
        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
                return Err(format!(
                    "secret exceeds Windows Credential Manager limit ({} > {} bytes)",
                    secret.len(),
                    CRED_MAX_CREDENTIAL_BLOB_SIZE
                ));
            }
            let mut target = target_name(service, account);
            let mut user = encode_wide_nul(account);
            let mut blob = secret.to_vec();
            let cred = CREDENTIALW {
                Flags: 0,
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                Comment: std::ptr::null_mut(),
                LastWritten: windows_sys::Win32::Foundation::FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: if blob.is_empty() {
                    std::ptr::null_mut()
                } else {
                    blob.as_mut_ptr()
                },
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                AttributeCount: 0,
                Attributes: std::ptr::null_mut(),
                TargetAlias: std::ptr::null_mut(),
                UserName: user.as_mut_ptr(),
            };
            // SAFETY: all pointers inside `cred` remain valid for the duration of `CredWriteW`.
            let ok = unsafe { CredWriteW(&cred, 0) };
            zeroize::Zeroize::zeroize(&mut blob);
            if ok != 0 {
                Ok(())
            } else {
                // SAFETY: `GetLastError` reads thread-local Win32 error from `CredWriteW`.
                let err = unsafe { GetLastError() };
                Err(classify_win32_error("CredWriteW", err))
            }
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let target = target_name(service, account);
            let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated UTF-16 and `cred_ptr` is a valid out-pointer.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` reads thread-local Win32 error from `CredReadW`.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(classify_win32_error("CredReadW", err));
            }
            let guard = CredGuard(cred_ptr);
            // SAFETY: `CredReadW` succeeded so `guard.0` is non-null and valid until `CredFree`.
            let cred = unsafe { &*guard.0 };
            let len = cred.CredentialBlobSize as usize;
            let bytes = if len == 0 || cred.CredentialBlob.is_null() {
                Vec::new()
            } else {
                // SAFETY: `CredentialBlob` points to `len` valid bytes owned by `guard`.
                unsafe { std::slice::from_raw_parts(cred.CredentialBlob, len) }.to_vec()
            };
            Ok(Some(bytes))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let target = target_name(service, account);
            let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated UTF-16 and `cred_ptr` is a valid out-pointer.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok != 0 {
                let _guard = CredGuard(cred_ptr);
                return Ok(true);
            }
            // SAFETY: `GetLastError` reads thread-local Win32 error from `CredReadW`.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                Ok(false)
            } else {
                Err(classify_win32_error("CredReadW", err))
            }
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if self.exists(service, account)? {
                return Err("duplicate item".into());
            }
            self.upsert(service, account, secret)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let target = target_name(service, account);
            // SAFETY: `target` is NUL-terminated UTF-16.
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok != 0 {
                return Ok(());
            }
            // SAFETY: `GetLastError` reads thread-local Win32 error from `CredDeleteW`.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                Ok(())
            } else {
                Err(classify_win32_error("CredDeleteW", err))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_generic_passwords_roundtrip_and_duplicate_rejection() {
        let store = MemGenericPasswords::default();
        assert!(!store.exists("svc", "acct").unwrap());
        assert_eq!(store.read("svc", "acct").unwrap(), None);

        store.add("svc", "acct", b"top-secret").unwrap();
        assert!(store.exists("svc", "acct").unwrap());
        assert_eq!(
            store.read("svc", "acct").unwrap().as_deref(),
            Some(b"top-secret".as_slice())
        );

        let dup = store.add("svc", "acct", b"other").unwrap_err();
        assert!(dup.contains("duplicate"));

        store.delete("svc", "acct").unwrap();
        assert!(!store.exists("svc", "acct").unwrap());
        // Deleting a missing item is idempotent.
        store.delete("svc", "acct").unwrap();
    }

    #[test]
    fn mem_generic_passwords_fails_closed_when_locked_or_unavailable() {
        let store = MemGenericPasswords::default();
        store.put("svc", "acct", "secret");

        store.locked.store(true, Ordering::SeqCst);
        assert!(store
            .read("svc", "acct")
            .unwrap_err()
            .contains("keychain_locked"));
        assert!(store
            .exists("svc", "acct")
            .unwrap_err()
            .contains("keychain_locked"));
        assert!(store
            .add("svc", "acct2", b"x")
            .unwrap_err()
            .contains("keychain_locked"));
        assert!(store
            .delete("svc", "acct")
            .unwrap_err()
            .contains("keychain_locked"));

        store.locked.store(false, Ordering::SeqCst);
        store.unavailable.store(true, Ordering::SeqCst);
        assert!(store
            .read("svc", "acct")
            .unwrap_err()
            .contains("keychain_unavailable"));
        assert!(store
            .exists("svc", "acct")
            .unwrap_err()
            .contains("keychain_unavailable"));
    }

    #[test]
    fn probe_status_is_non_blocking_and_returns_valid_state() {
        // Must never block or panic even in headless/sandbox environments without D-Bus.
        let state = probe_status();
        match state {
            KeychainProbeState::Unlocked
            | KeychainProbeState::Locked(_)
            | KeychainProbeState::Unavailable(_) => {}
        }
    }
}
