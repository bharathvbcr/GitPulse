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

/// The generic-password operations Waylode needs, keyed by service and
/// account. A seam so callers are testable without the login Keychain.
pub trait GenericPasswords: Send + Sync {
    /// The item's secret, or `None` when there is no such item.
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String>;
    /// Whether the item exists, decided from its attributes: the secret is not
    /// requested, so this neither decrypts it nor can raise an access prompt.
    fn exists(&self, service: &str, account: &str) -> Result<bool, String>;
    /// Creates the item; an item already there is an error, never an update.
    fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String>;
    /// Creates or atomically replaces the item without deleting the previous
    /// secret before the replacement is persisted when the backend supports it.
    fn upsert(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        self.delete(service, account)?;
        self.add(service, account, secret)
    }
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
    pub(crate) fn put_bytes(&self, service: &str, account: &str, value: &[u8]) {
        self.items
            .lock()
            .unwrap()
            .insert((service.to_string(), account.to_string()), value.to_vec());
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
    fn upsert(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        self.ops.lock().unwrap().push(format!("upsert {service}"));
        if self.fail_add.load(Ordering::SeqCst) {
            return Err("add refused".into());
        }
        if !self.drop_add.load(Ordering::SeqCst) {
            self.items
                .lock()
                .unwrap()
                .insert((service.to_string(), account.to_string()), secret.to_vec());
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

#[cfg(target_os = "linux")]
pub(crate) use linux::{probe_keychain_status, SecItems};

#[cfg(target_os = "windows")]
pub(crate) use windows::{probe_keychain_status, SecItems};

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

        fn upsert(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            SecItems::upsert(self, service, account, secret)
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

#[cfg(target_os = "linux")]
mod linux {
    use super::GenericPasswords;
    use crate::remote::config::KeychainStatus;
    use std::collections::HashMap;
    use zbus::blocking::Connection;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const BUS_NAME: &str = "org.freedesktop.secrets";
    const SERVICE_PATH: &str = "/org/freedesktop/secrets";
    const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION_DEFAULT_PATH: &str = "/org/freedesktop/secrets/aliases/default";
    const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
    const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
    const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
    const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
    const CONTENT_TYPE: &str = "application/octet-stream";

    struct SecretSession<'a> {
        conn: &'a Connection,
        path: OwnedObjectPath,
    }

    impl<'a> SecretSession<'a> {
        fn open(conn: &'a Connection) -> Result<Self, String> {
            let reply = conn
                .call_method(
                    Some(BUS_NAME),
                    SERVICE_PATH,
                    Some(SERVICE_IFACE),
                    "OpenSession",
                    &("plain", Value::from("")),
                )
                .map_err(|e| format!("Linux Secret Service OpenSession failed: {e}"))?;
            let (_output, path): (OwnedValue, OwnedObjectPath) = reply
                .body()
                .deserialize()
                .map_err(|e| format!("Linux Secret Service OpenSession decode failed: {e}"))?;
            Ok(Self { conn, path })
        }
    }

    impl Drop for SecretSession<'_> {
        fn drop(&mut self) {
            let _ = self.conn.call_method(
                Some(BUS_NAME),
                self.path.as_str(),
                Some(SESSION_IFACE),
                "Close",
                &(),
            );
        }
    }

    fn default_collection_locked(conn: &Connection) -> Result<bool, String> {
        let reply = conn
            .call_method(
                Some(BUS_NAME),
                COLLECTION_DEFAULT_PATH,
                Some(DBUS_PROPS_IFACE),
                "Get",
                &(COLLECTION_IFACE, "Locked"),
            )
            .map_err(|e| format!("Linux Secret Service collection probe failed: {e}"))?;
        let val: OwnedValue = reply
            .body()
            .deserialize()
            .map_err(|e| format!("Linux Secret Service Locked property decode failed: {e}"))?;
        bool::try_from(&val)
            .map_err(|e| format!("Linux Secret Service Locked property was not bool: {e}"))
    }

    fn connect_unlocked() -> Result<Connection, String> {
        let conn =
            Connection::session().map_err(|e| format!("Linux D-Bus session unavailable: {e}"))?;
        if default_collection_locked(&conn)? {
            return Err(
                "keychain_locked: Linux Secret Service default collection is locked".into(),
            );
        }
        Ok(conn)
    }

    fn item_attributes<'a>(service: &'a str, account: &'a str) -> HashMap<&'a str, &'a str> {
        let mut attrs = HashMap::with_capacity(3);
        attrs.insert("application", "waylode");
        attrs.insert("service", service);
        attrs.insert("account", account);
        attrs
    }

    fn search_items(
        conn: &Connection,
        service: &str,
        account: &str,
    ) -> Result<(Vec<OwnedObjectPath>, Vec<OwnedObjectPath>), String> {
        let attrs = item_attributes(service, account);
        let reply = conn
            .call_method(
                Some(BUS_NAME),
                SERVICE_PATH,
                Some(SERVICE_IFACE),
                "SearchItems",
                &(attrs,),
            )
            .map_err(|e| format!("Linux Secret Service SearchItems failed: {e}"))?;
        reply
            .body()
            .deserialize()
            .map_err(|e| format!("Linux Secret Service SearchItems decode failed: {e}"))
    }

    /// Non-blocking D-Bus probe of the Linux Secret Service default collection.
    /// Never triggers an interactive unlock prompt.
    pub(crate) fn probe_keychain_status(access_group: &str) -> KeychainStatus {
        let conn = match Connection::session() {
            Ok(c) => c,
            Err(err) => {
                return KeychainStatus::Unavailable {
                    reason: format!("Linux D-Bus session bus unavailable: {err}"),
                };
            }
        };
        match default_collection_locked(&conn) {
            Ok(false) => KeychainStatus::Unlocked {
                access_group: access_group.to_string(),
            },
            Ok(true) => KeychainStatus::KeychainLocked {
                reason: "Linux Secret Service default collection is locked".into(),
            },
            Err(reason) => KeychainStatus::Unavailable { reason },
        }
    }

    /// Generic passwords in the Linux FreeDesktop Secret Service (`org.freedesktop.secrets`)
    /// accessed in-process over D-Bus via `zbus`.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

    impl SecItems {
        fn create_item(
            &self,
            conn: &Connection,
            service: &str,
            account: &str,
            secret: &[u8],
            replace: bool,
        ) -> Result<(), String> {
            let session = SecretSession::open(conn)?;
            let label = format!("Waylode ({service}/{account})");
            let attrs = item_attributes(service, account);
            let mut props: HashMap<&str, Value<'_>> = HashMap::with_capacity(2);
            props.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
            props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));
            let secret_tuple = (
                session.path.clone(),
                Vec::<u8>::new(),
                secret.to_vec(),
                CONTENT_TYPE.to_string(),
            );
            let reply = conn
                .call_method(
                    Some(BUS_NAME),
                    COLLECTION_DEFAULT_PATH,
                    Some(COLLECTION_IFACE),
                    "CreateItem",
                    &(props, secret_tuple, replace),
                )
                .map_err(|e| format!("Linux Secret Service CreateItem failed: {e}"))?;
            let (item_path, prompt_path): (OwnedObjectPath, OwnedObjectPath) = reply
                .body()
                .deserialize()
                .map_err(|e| format!("Linux Secret Service CreateItem decode failed: {e}"))?;
            if prompt_path.as_str() != "/" || item_path.as_str() == "/" {
                return Err(
                    "keychain_locked: Linux Secret Service requires interactive unlock to store item"
                        .into(),
                );
            }
            Ok(())
        }

        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            let conn = connect_unlocked()?;
            self.create_item(&conn, service, account, secret, true)
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let conn = connect_unlocked()?;
            let (unlocked, locked) = search_items(&conn, service, account)?;
            if let Some(item_path) = unlocked.first() {
                let session = SecretSession::open(&conn)?;
                let reply = conn
                    .call_method(
                        Some(BUS_NAME),
                        item_path.as_str(),
                        Some(ITEM_IFACE),
                        "GetSecret",
                        &(session.path.as_ref(),),
                    )
                    .map_err(|e| format!("Linux Secret Service GetSecret failed: {e}"))?;
                let (_sess, _params, value, _content_type): (
                    OwnedObjectPath,
                    Vec<u8>,
                    Vec<u8>,
                    String,
                ) = reply
                    .body()
                    .deserialize()
                    .map_err(|e| format!("Linux Secret Service GetSecret decode failed: {e}"))?;
                return Ok(Some(value));
            }
            if !locked.is_empty() {
                return Err("keychain_locked: Linux Secret Service item is locked".into());
            }
            Ok(None)
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let conn = connect_unlocked()?;
            let (unlocked, locked) = search_items(&conn, service, account)?;
            if !unlocked.is_empty() {
                return Ok(true);
            }
            if !locked.is_empty() {
                return Err("keychain_locked: Linux Secret Service item is locked".into());
            }
            Ok(false)
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let conn = connect_unlocked()?;
            let (unlocked, locked) = search_items(&conn, service, account)?;
            if !unlocked.is_empty() || !locked.is_empty() {
                return Err("duplicate item".into());
            }
            self.create_item(&conn, service, account, secret, false)
        }

        fn upsert(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            SecItems::upsert(self, service, account, secret)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let conn = connect_unlocked()?;
            let (unlocked, locked) = search_items(&conn, service, account)?;
            if !locked.is_empty() {
                return Err("keychain_locked: Linux Secret Service item is locked".into());
            }
            for item_path in unlocked {
                let reply = conn
                    .call_method(
                        Some(BUS_NAME),
                        item_path.as_str(),
                        Some(ITEM_IFACE),
                        "Delete",
                        &(),
                    )
                    .map_err(|e| format!("Linux Secret Service Delete failed: {e}"))?;
                let prompt_path: OwnedObjectPath = reply
                    .body()
                    .deserialize()
                    .map_err(|e| format!("Linux Secret Service Delete decode failed: {e}"))?;
                if prompt_path.as_str() != "/" {
                    return Err(
                        "keychain_locked: Linux Secret Service requires interactive unlock to delete item"
                            .into(),
                    );
                }
            }
            Ok(())
        }
    }
}

/// Case-preserving Windows Credential Manager target name.
///
/// Windows Credential Manager compares `TargetName` case-insensitively, so
/// distinct case-sensitive `service`/`account` pairs (e.g. access groups
/// `prod` vs `Prod`) must include a case-sensitive SHA-256 disambiguator so
/// provisioning and lookup never collide across groups.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_target_name(service: &str, account: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"waylode-win-cred-target/v1\0");
    hasher.update(service.as_bytes());
    hasher.update(b"\0");
    hasher.update(account.as_bytes());
    let digest = hasher.finalize();
    let mut tag = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut tag, "{b:02x}");
    }
    format!("waylode:{service}:{account}:{tag}")
}

/// Generation-scoped Windows Credential Manager chunk target name so replacing
/// a chunked secret writes the new generation before retiring the old one.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_chunk_target_name(
    service: &str,
    account: &str,
    generation: u64,
    idx: u32,
) -> String {
    format!(
        "{}#g:{generation:016x}:c:{idx}",
        windows_target_name(service, account)
    )
}

#[cfg(target_os = "windows")]
mod windows {
    use super::{windows_chunk_target_name, windows_target_name, GenericPasswords};
    use crate::remote::config::KeychainStatus;
    use sha2::{Digest, Sha256};
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_LOGON_FAILURE, ERROR_NOT_FOUND, ERROR_NO_SUCH_LOGON_SESSION, FILETIME,
    };
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };
    use zeroize::Zeroize;

    /// Windows `CredWriteW` enforces `CRED_MAX_CREDENTIAL_BLOB_SIZE = 5 * 512` (2560 bytes).
    /// Payloads larger than `SINGLE_BLOB_LIMIT` are split transparently across indexed chunks
    /// so workspace `.env` payloads up to 256 KiB fit cleanly in Credential Manager.
    const SINGLE_BLOB_LIMIT: usize = 2048;
    const CHUNK_MAGIC_V2: &[u8; 8] = b"WLCHKV2\0";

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
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn map_win_err(op: &str, code: u32) -> String {
        if code == ERROR_NO_SUCH_LOGON_SESSION || code == ERROR_LOGON_FAILURE {
            format!("keychain_locked: Windows Credential Manager unavailable ({op}, error {code})")
        } else {
            format!("Windows Credential Manager {op} failed with Win32 error {code}")
        }
    }

    fn read_raw(target: &str) -> Result<Option<Vec<u8>>, String> {
        let wide_target = encode_wide(target);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `wide_target` is null-terminated UTF-16 and `ptr` is a valid out-pointer.
        let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok == 0 {
            // SAFETY: `GetLastError` reads the calling thread's last-error code.
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(map_win_err("CredReadW", code));
        }
        let _guard = CredGuard(ptr);
        if ptr.is_null() {
            return Ok(None);
        }
        // SAFETY: `ptr` is non-null and owned by `_guard`.
        let cred = unsafe { &*ptr };
        let len = cred.CredentialBlobSize as usize;
        if len == 0 || cred.CredentialBlob.is_null() {
            return Ok(Some(Vec::new()));
        }
        // SAFETY: `CredentialBlob` points to `len` readable bytes owned by `_guard`.
        let slice = unsafe { std::slice::from_raw_parts(cred.CredentialBlob, len) };
        Ok(Some(slice.to_vec()))
    }

    fn write_raw(target: &str, account: &str, bytes: &[u8]) -> Result<(), String> {
        let mut wide_target = encode_wide(target);
        let mut wide_user = encode_wide(account);
        let mut blob = bytes.to_vec();
        let blob_len = u32::try_from(blob.len())
            .map_err(|_| "Windows Credential Manager blob length overflow".to_string())?;
        let cred = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: wide_target.as_mut_ptr(),
            Comment: std::ptr::null_mut(),
            LastWritten: FILETIME {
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
            UserName: wide_user.as_mut_ptr(),
        };
        // SAFETY: `cred` and its pointed-to buffers stay alive for the duration of `CredWriteW`.
        let ok = unsafe { CredWriteW(&cred, 0) };
        blob.zeroize();
        if ok == 0 {
            // SAFETY: `GetLastError` reads the calling thread's last-error code.
            let code = unsafe { GetLastError() };
            return Err(map_win_err("CredWriteW", code));
        }
        Ok(())
    }

    fn delete_raw(target: &str) -> Result<(), String> {
        let wide_target = encode_wide(target);
        // SAFETY: `wide_target` is null-terminated UTF-16.
        let ok = unsafe { CredDeleteW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            // SAFETY: `GetLastError` reads the calling thread's last-error code.
            let code = unsafe { GetLastError() };
            if code == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(map_win_err("CredDeleteW", code));
        }
        Ok(())
    }

    fn parse_chunk_header(raw: &[u8]) -> Option<(u64, u32)> {
        if raw.len() == 20 && &raw[..8] == CHUNK_MAGIC_V2 {
            let gen_tag = u64::from_be_bytes([
                raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
            ]);
            let count = u32::from_be_bytes([raw[16], raw[17], raw[18], raw[19]]);
            Some((gen_tag, count))
        } else {
            None
        }
    }

    fn next_generation(service: &str, account: &str, secret: &[u8], previous: Option<u64>) -> u64 {
        let mut hasher = Sha256::new();
        hasher.update(b"waylode-win-cred-gen/v2\0");
        hasher.update(service.as_bytes());
        hasher.update(b"\0");
        hasher.update(account.as_bytes());
        hasher.update(b"\0");
        hasher.update(secret);
        let digest = hasher.finalize();
        let candidate = u64::from_be_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]);
        match previous {
            Some(prev) if prev == candidate => prev.wrapping_add(1),
            _ => candidate,
        }
    }

    /// Non-blocking probe of Windows Credential Manager availability.
    pub(crate) fn probe_keychain_status(access_group: &str) -> KeychainStatus {
        let probe_target = windows_target_name("probe", access_group);
        let wide_target = encode_wide(&probe_target);
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `wide_target` is null-terminated UTF-16 and `ptr` is a valid out-pointer.
        let ok = unsafe { CredReadW(wide_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok != 0 {
            drop(CredGuard(ptr));
            return KeychainStatus::Unlocked {
                access_group: access_group.to_string(),
            };
        }
        // SAFETY: `GetLastError` reads the calling thread's last-error code.
        let code = unsafe { GetLastError() };
        if code == ERROR_NOT_FOUND {
            KeychainStatus::Unlocked {
                access_group: access_group.to_string(),
            }
        } else if code == ERROR_NO_SUCH_LOGON_SESSION || code == ERROR_LOGON_FAILURE {
            KeychainStatus::KeychainLocked {
                reason: format!("Windows Credential Manager logon session locked (Win32 {code})"),
            }
        } else {
            KeychainStatus::Unavailable {
                reason: format!("Windows Credential Manager probe failed (Win32 {code})"),
            }
        }
    }

    /// Generic passwords in Windows Credential Manager via `windows-sys`
    /// (`CredReadW` / `CredWriteW` / `CredDeleteW`).
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

    impl SecItems {
        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            let primary = windows_target_name(service, account);
            let prev_chunks = match read_raw(&primary)? {
                Some(mut raw) => {
                    let parsed = parse_chunk_header(&raw);
                    raw.zeroize();
                    parsed
                }
                None => None,
            };

            if secret.len() <= SINGLE_BLOB_LIMIT && parse_chunk_header(secret).is_none() {
                // Atomic replacement via `CredWriteW`: never delete the current
                // credential before the replacement is persisted.
                write_raw(&primary, account, secret)?;
                if let Some((old_gen, old_count)) = prev_chunks {
                    for idx in 0..old_count {
                        let target = windows_chunk_target_name(service, account, old_gen, idx);
                        let _ = delete_raw(&target);
                    }
                }
                return Ok(());
            }

            let chunks: Vec<&[u8]> = secret.chunks(SINGLE_BLOB_LIMIT).collect();
            let count = u32::try_from(chunks.len())
                .map_err(|_| "secret chunk count overflow".to_string())?;
            let generation = next_generation(service, account, secret, prev_chunks.map(|(g, _)| g));
            let mut written_targets = Vec::with_capacity(chunks.len());
            for (idx, chunk) in chunks.iter().enumerate() {
                let target = windows_chunk_target_name(service, account, generation, idx as u32);
                if let Err(err) = write_raw(&target, account, chunk) {
                    for written in &written_targets {
                        let _ = delete_raw(written);
                    }
                    return Err(err);
                }
                written_targets.push(target);
            }
            let mut header = [0u8; 20];
            header[..8].copy_from_slice(CHUNK_MAGIC_V2);
            header[8..16].copy_from_slice(&generation.to_be_bytes());
            header[16..20].copy_from_slice(&count.to_be_bytes());
            if let Err(err) = write_raw(&primary, account, &header) {
                for written in &written_targets {
                    let _ = delete_raw(written);
                }
                return Err(err);
            }
            if let Some((old_gen, old_count)) = prev_chunks {
                for idx in 0..old_count {
                    let target = windows_chunk_target_name(service, account, old_gen, idx);
                    let _ = delete_raw(&target);
                }
            }
            Ok(())
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let primary = windows_target_name(service, account);
            let Some(raw) = read_raw(&primary)? else {
                return Ok(None);
            };
            if let Some((generation, count)) = parse_chunk_header(&raw) {
                let mut assembled = Vec::new();
                for idx in 0..count {
                    let target = windows_chunk_target_name(service, account, generation, idx);
                    let Some(mut part) = read_raw(&target)? else {
                        assembled.zeroize();
                        return Err(format!(
                            "Windows Credential Manager missing chunk {idx}/{count}"
                        ));
                    };
                    assembled.extend_from_slice(&part);
                    part.zeroize();
                }
                return Ok(Some(assembled));
            }
            Ok(Some(raw))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let primary = windows_target_name(service, account);
            match read_raw(&primary)? {
                Some(mut raw) => {
                    raw.zeroize();
                    Ok(true)
                }
                None => Ok(false),
            }
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if self.exists(service, account)? {
                return Err("duplicate item".into());
            }
            SecItems::upsert(self, service, account, secret)
        }

        fn upsert(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            SecItems::upsert(self, service, account, secret)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let primary = windows_target_name(service, account);
            if let Some(mut raw) = read_raw(&primary)? {
                let chunk_info = parse_chunk_header(&raw);
                raw.zeroize();
                if let Some((generation, count)) = chunk_info {
                    for idx in 0..count {
                        let target = windows_chunk_target_name(service, account, generation, idx);
                        // Propagate chunk deletion failures while keeping `primary`
                        // intact so retries can still discover and remove remaining chunks.
                        delete_raw(&target)?;
                    }
                }
            }
            delete_raw(&primary)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_generic_passwords_roundtrip_duplicate_and_delete() {
        let store = MemGenericPasswords::default();
        assert!(!store.exists("svc", "acct").unwrap());
        assert_eq!(store.read("svc", "acct").unwrap(), None);

        store.add("svc", "acct", b"top-secret").unwrap();
        assert!(store.exists("svc", "acct").unwrap());
        assert_eq!(
            store.read("svc", "acct").unwrap(),
            Some(b"top-secret".to_vec())
        );

        let dup = store.add("svc", "acct", b"other");
        assert!(dup.is_err(), "add must reject duplicate items");

        store.delete("svc", "acct").unwrap();
        assert!(!store.exists("svc", "acct").unwrap());
        // Deleting a missing item succeeds idempotently.
        store.delete("svc", "acct").unwrap();
    }

    #[test]
    fn windows_target_name_preserves_case_across_distinct_trust_groups() {
        let prod = windows_target_name("com.gitpulse.remote.signing.prod", "identity_pub");
        let prod_upper = windows_target_name("com.gitpulse.remote.signing.Prod", "identity_pub");
        assert_ne!(
            prod.to_ascii_lowercase(),
            prod_upper.to_ascii_lowercase(),
            "case-distinct trust groups must map to case-insensitively distinct Windows targets"
        );
        // Same inputs produce deterministic targets for provisioning and lookup.
        assert_eq!(
            prod,
            windows_target_name("com.gitpulse.remote.signing.prod", "identity_pub")
        );
        // Distinct generations produce distinct chunk targets for atomic replacement.
        let gen1 = windows_chunk_target_name("svc", "acct", 1, 0);
        let gen2 = windows_chunk_target_name("svc", "acct", 2, 0);
        assert_ne!(gen1.to_ascii_lowercase(), gen2.to_ascii_lowercase());
    }

    #[test]
    fn upsert_preserves_previous_secret_when_write_fails() {
        let store = MemGenericPasswords::default();
        store.add("svc", "acct", b"original-value").unwrap();
        store.fail_add.store(true, Ordering::SeqCst);
        assert!(store.upsert("svc", "acct", b"replacement").is_err());
        assert_eq!(
            store.read("svc", "acct").unwrap(),
            Some(b"original-value".to_vec())
        );
    }
}
