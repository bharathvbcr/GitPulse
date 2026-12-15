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

/// Whether this target compiles in a native OS credential store backend.
#[allow(dead_code)]
pub(crate) const SUPPORTED: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux"
));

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

#[cfg(target_os = "linux")]
pub(crate) use linux::LinuxSecretService;
#[cfg(target_os = "macos")]
pub(crate) use macos::SecItems;
#[cfg(target_os = "windows")]
pub(crate) use windows::WindowsCredStore;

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

#[cfg(target_os = "windows")]
mod windows {
    use super::GenericPasswords;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    /// Generic passwords in Windows Credential Manager (per-user, local machine).
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct WindowsCredStore;

    struct CredGuard(*mut CREDENTIALW);

    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `CredReadW`.
                unsafe { CredFree(self.0.cast()) };
            }
        }
    }

    fn encode_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        encode_wide(&format!("{service}/{account}"))
    }

    impl GenericPasswords for WindowsCredStore {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let target = target_name(service, account);
            let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is null-terminated UTF-16 and `ptr` receives a Windows-allocated struct.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                return Err(format!(
                    "Windows Credential Manager CredReadW failed (error {err})"
                ));
            }
            let guard = CredGuard(ptr);
            // SAFETY: `CredReadW` succeeded so `guard.0` points to a valid `CREDENTIALW`.
            let cred = unsafe { &*guard.0 };
            let len = cred.CredentialBlobSize as usize;
            let bytes = if len == 0 || cred.CredentialBlob.is_null() {
                Vec::new()
            } else {
                // SAFETY: `CredentialBlob` is valid for `CredentialBlobSize` bytes until `CredFree`.
                unsafe { std::slice::from_raw_parts(cred.CredentialBlob, len) }.to_vec()
            };
            Ok(Some(bytes))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let target = target_name(service, account);
            let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is null-terminated UTF-16.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(false);
                }
                return Err(format!(
                    "Windows Credential Manager CredReadW failed (error {err})"
                ));
            }
            let _guard = CredGuard(ptr);
            Ok(true)
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if self.exists(service, account)? {
                return Err("credential already exists in Windows Credential Manager".into());
            }
            let mut target = target_name(service, account);
            let mut user = encode_wide(account);
            let mut blob = secret.to_vec();
            let blob_len = u32::try_from(blob.len())
                .map_err(|_| "secret is too large for Windows Credential Manager".to_string())?;
            let cred = CREDENTIALW {
                Flags: 0,
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                Comment: std::ptr::null_mut(),
                LastWritten: windows_sys::Win32::Foundation::FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                CredentialBlobSize: blob_len,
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
            // SAFETY: all pointers in `cred` stay valid for the duration of `CredWriteW`.
            let ok = unsafe { CredWriteW(&cred, 0) };
            // Wipe our temporary copy of the secret bytes before returning.
            for b in &mut blob {
                *b = 0;
            }
            if ok == 0 {
                let err = unsafe { GetLastError() };
                return Err(format!(
                    "Windows Credential Manager CredWriteW failed (error {err})"
                ));
            }
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let target = target_name(service, account);
            // SAFETY: `target` is null-terminated UTF-16.
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(());
                }
                return Err(format!(
                    "Windows Credential Manager CredDeleteW failed (error {err})"
                ));
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::GenericPasswords;
    use std::collections::HashMap;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const SERVICE_BUS: &str = "org.freedesktop.secrets";
    const SERVICE_PATH: &str = "/org/freedesktop/secrets";
    const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
    const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
    const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
    const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";

    /// Generic passwords in the Linux Secret Service (`org.freedesktop.secrets`)
    /// over the session D-Bus. Fails closed whenever the bus or keyring is
    /// unavailable or locked; never falls back to plaintext files.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct LinuxSecretService;

    fn item_attributes(service: &str, account: &str) -> HashMap<String, String> {
        let mut attrs = HashMap::new();
        attrs.insert("application".to_string(), "waylode".to_string());
        attrs.insert("service".to_string(), service.to_string());
        attrs.insert("account".to_string(), account.to_string());
        attrs
    }

    async fn connect_service() -> Result<zbus::Connection, String> {
        zbus::Connection::session().await.map_err(|e| {
            format!("Linux Secret Service is unavailable (could not connect to session D-Bus): {e}")
        })
    }

    async fn open_plain_session(conn: &zbus::Connection) -> Result<OwnedObjectPath, String> {
        let proxy = zbus::Proxy::new(conn, SERVICE_BUS, SERVICE_PATH, SERVICE_IFACE)
            .await
            .map_err(|e| format!("Linux Secret Service proxy failed: {e}"))?;
        let (_output, session_path): (OwnedValue, OwnedObjectPath) = proxy
            .call("OpenSession", &("plain", Value::from("")))
            .await
            .map_err(|e| {
                format!("Linux Secret Service is unavailable (OpenSession failed): {e}")
            })?;
        Ok(session_path)
    }

    async fn close_session(conn: &zbus::Connection, session_path: &OwnedObjectPath) {
        if let Ok(proxy) =
            zbus::Proxy::new(conn, SERVICE_BUS, session_path.as_str(), SESSION_IFACE).await
        {
            let _: Result<(), _> = proxy.call("Close", &()).await;
        }
    }

    async fn ensure_default_collection_unlocked(conn: &zbus::Connection) -> Result<(), String> {
        let proxy = zbus::Proxy::new(conn, SERVICE_BUS, COLLECTION_PATH, COLLECTION_IFACE)
            .await
            .map_err(|e| format!("Linux Secret Service default collection unavailable: {e}"))?;
        let locked: bool = proxy
            .get_property("Locked")
            .await
            .map_err(|e| format!("Linux Secret Service default collection is unavailable: {e}"))?;
        if locked {
            return Err(
                "The Linux Secret Service keyring is locked; unlock it to use saved keys.".into(),
            );
        }
        Ok(())
    }

    async fn search_items(
        conn: &zbus::Connection,
        service: &str,
        account: &str,
    ) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), String> {
        let proxy = zbus::Proxy::new(conn, SERVICE_BUS, SERVICE_PATH, SERVICE_IFACE)
            .await
            .map_err(|e| format!("Linux Secret Service proxy failed: {e}"))?;
        let attrs = item_attributes(service, account);
        proxy
            .call("SearchItems", &(attrs,))
            .await
            .map_err(|e| format!("Linux Secret Service SearchItems failed: {e}"))
    }

    fn run_async<T: Send + 'static>(
        future: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
    ) -> Result<T, String> {
        let handle = std::thread::Builder::new()
            .name("secret-service".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("Linux Secret Service runtime failed: {e}"))?;
                rt.block_on(future)
            })
            .map_err(|e| format!("Linux Secret Service thread spawn failed: {e}"))?;
        handle
            .join()
            .map_err(|_| "Linux Secret Service thread panicked".to_string())?
    }

    impl GenericPasswords for LinuxSecretService {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let service = service.to_string();
            let account = account.to_string();
            run_async(async move {
                let conn = connect_service().await?;
                ensure_default_collection_unlocked(&conn).await?;
                let (unlocked, locked) = search_items(&conn, &service, &account).await?;
                let Some(item_path) = unlocked.into_iter().next() else {
                    if !locked.is_empty() {
                        return Err(
                            "The matching Linux Secret Service item is locked; unlock your keyring."
                                .into(),
                        );
                    }
                    return Ok(None);
                };
                let session = open_plain_session(&conn).await?;
                let item_proxy =
                    zbus::Proxy::new(&conn, SERVICE_BUS, item_path.as_str(), ITEM_IFACE)
                        .await
                        .map_err(|e| format!("Linux Secret Service item proxy failed: {e}"))?;
                let res: Result<(OwnedObjectPath, Vec<u8>, Vec<u8>, String), _> =
                    item_proxy.call("GetSecret", &(&session,)).await;
                close_session(&conn, &session).await;
                let (_sess, _params, secret, _content_type) =
                    res.map_err(|e| format!("Linux Secret Service GetSecret failed: {e}"))?;
                Ok(Some(secret))
            })
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let service = service.to_string();
            let account = account.to_string();
            run_async(async move {
                let conn = connect_service().await?;
                ensure_default_collection_unlocked(&conn).await?;
                let (unlocked, locked) = search_items(&conn, &service, &account).await?;
                Ok(!unlocked.is_empty() || !locked.is_empty())
            })
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let service = service.to_string();
            let account = account.to_string();
            let secret = secret.to_vec();
            run_async(async move {
                let conn = connect_service().await?;
                ensure_default_collection_unlocked(&conn).await?;
                let (unlocked, locked) = search_items(&conn, &service, &account).await?;
                if !unlocked.is_empty() || !locked.is_empty() {
                    return Err("credential already exists in Linux Secret Service".into());
                }
                let session = open_plain_session(&conn).await?;
                let collection =
                    zbus::Proxy::new(&conn, SERVICE_BUS, COLLECTION_PATH, COLLECTION_IFACE)
                        .await
                        .map_err(|e| {
                            format!("Linux Secret Service collection proxy failed: {e}")
                        })?;
                let attrs = item_attributes(&service, &account);
                let label = format!("Waylode ({service}/{account})");
                let mut properties: HashMap<&str, Value<'_>> = HashMap::new();
                properties.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
                properties.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));
                let secret_struct = (
                    &session,
                    Vec::<u8>::new(),
                    secret,
                    "text/plain; charset=utf8",
                );
                let res: Result<(OwnedObjectPath, OwnedObjectPath), _> = collection
                    .call("CreateItem", &(properties, secret_struct, false))
                    .await;
                close_session(&conn, &session).await;
                let (item, prompt) =
                    res.map_err(|e| format!("Linux Secret Service CreateItem failed: {e}"))?;
                if item.as_str() == "/" && prompt.as_str() != "/" {
                    return Err(
                        "Linux Secret Service requires an interactive unlock prompt to save keys."
                            .into(),
                    );
                }
                Ok(())
            })
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let service = service.to_string();
            let account = account.to_string();
            run_async(async move {
                let conn = connect_service().await?;
                ensure_default_collection_unlocked(&conn).await?;
                let (unlocked, locked) = search_items(&conn, &service, &account).await?;
                if unlocked.is_empty() && !locked.is_empty() {
                    return Err(
                        "The matching Linux Secret Service item is locked; unlock your keyring to remove it."
                            .into(),
                    );
                }
                for item_path in unlocked {
                    let item_proxy =
                        zbus::Proxy::new(&conn, SERVICE_BUS, item_path.as_str(), ITEM_IFACE)
                            .await
                            .map_err(|e| format!("Linux Secret Service item proxy failed: {e}"))?;
                    let _prompt: OwnedObjectPath = item_proxy
                        .call("Delete", &())
                        .await
                        .map_err(|e| format!("Linux Secret Service Delete failed: {e}"))?;
                }
                Ok(())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_flag_is_true_on_macos_windows_and_linux() {
        assert_eq!(
            SUPPORTED,
            cfg!(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "linux"
            ))
        );
    }

    #[test]
    fn mem_generic_passwords_enforces_add_duplicate_and_delete_idempotency() {
        let store = MemGenericPasswords::default();
        assert_eq!(store.exists("svc", "acct"), Ok(false));
        assert_eq!(store.read("svc", "acct"), Ok(None));
        store.add("svc", "acct", b"secret-1").unwrap();
        assert_eq!(store.exists("svc", "acct"), Ok(true));
        assert_eq!(store.read("svc", "acct"), Ok(Some(b"secret-1".to_vec())));
        assert!(store.add("svc", "acct", b"secret-2").is_err());
        store.delete("svc", "acct").unwrap();
        assert_eq!(store.exists("svc", "acct"), Ok(false));
        store.delete("svc", "acct").unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_secret_service_fails_closed_without_session_bus() {
        // Without a live org.freedesktop.secrets daemon, LinuxSecretService
        // must return an error rather than falling back to plaintext storage.
        let prev = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/waylode-test-bus",
        );
        let res = LinuxSecretService.exists("dev.vbcr.waylode.test", "acct");
        match prev {
            Some(v) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", v),
            None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
        }
        assert!(
            res.is_err(),
            "LinuxSecretService must fail closed when D-Bus is unreachable, got {res:?}"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_cred_store_round_trips_generic_password() {
        let store = WindowsCredStore;
        let service = format!("dev.vbcr.waylode.test.{}", std::process::id());
        let account = "unit-test";
        let _ = store.delete(&service, account);
        assert_eq!(store.exists(&service, account), Ok(false));
        assert_eq!(store.read(&service, account), Ok(None));
        store
            .add(&service, account, b"sk-ant-test-value-123456")
            .unwrap();
        assert_eq!(store.exists(&service, account), Ok(true));
        assert_eq!(
            store.read(&service, account),
            Ok(Some(b"sk-ant-test-value-123456".to_vec()))
        );
        assert!(
            store.add(&service, account, b"duplicate").is_err(),
            "add must fail on duplicate item"
        );
        store.delete(&service, account).unwrap();
        assert_eq!(store.exists(&service, account), Ok(false));
        store.delete(&service, account).unwrap();
    }
}
