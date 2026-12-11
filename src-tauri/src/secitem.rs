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

/// Outcome of a non-blocking OS keychain availability probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeychainProbeOutcome {
    Unlocked,
    Locked(String),
    Unavailable(String),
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
pub(crate) use linux::SecItems;
#[cfg(target_os = "macos")]
pub(crate) use macos::SecItems;
#[cfg(target_os = "windows")]
pub(crate) use windows::SecItems;

/// Non-blocking probe of the native OS keychain backend on Linux and Windows.
/// (macOS uses `remote::config::macos_keychain_probe` directly.)
#[cfg(target_os = "linux")]
pub(crate) fn probe_os_keychain_status() -> KeychainProbeOutcome {
    linux::probe_status()
}

/// Non-blocking probe of the native OS keychain backend on Windows.
#[cfg(target_os = "windows")]
pub(crate) fn probe_os_keychain_status() -> KeychainProbeOutcome {
    windows::probe_status()
}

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

#[cfg(target_os = "linux")]
mod linux {
    use super::{GenericPasswords, KeychainProbeOutcome};
    use std::collections::HashMap;
    use zbus::blocking::{Connection, Proxy};
    use zbus::names::BusName;
    use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
    use zeroize::Zeroize;

    const SECRET_SERVICE_BUS: &str = "org.freedesktop.secrets";
    const SECRET_SERVICE_PATH: &str = "/org/freedesktop/secrets";
    const SECRET_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
    const DEFAULT_COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";
    const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
    const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
    const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";

    /// Generic passwords in the Linux Secret Service (`org.freedesktop.secrets`)
    /// accessed over D-Bus via `zbus`.
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

    struct SessionGuard<'a> {
        conn: &'a Connection,
        path: OwnedObjectPath,
    }

    impl Drop for SessionGuard<'_> {
        fn drop(&mut self) {
            if let Ok(proxy) = Proxy::new(
                self.conn,
                SECRET_SERVICE_BUS,
                self.path.as_str(),
                SESSION_IFACE,
            ) {
                let _: Result<(), _> = proxy.call("Close", &());
            }
        }
    }

    fn connect_session() -> Result<Connection, String> {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
            && std::env::var_os("XDG_RUNTIME_DIR").is_none()
        {
            return Err(
                "Linux Secret Service unavailable: no D-Bus session bus (DBUS_SESSION_BUS_ADDRESS is unset)"
                    .into(),
            );
        }
        let conn = Connection::session().map_err(|e| {
            format!("Linux Secret Service unavailable: could not connect to D-Bus session bus: {e}")
        })?;
        let dbus = zbus::blocking::fdo::DBusProxy::new(&conn)
            .map_err(|e| format!("Linux Secret Service unavailable: D-Bus proxy error: {e}"))?;
        let bus_name = BusName::try_from(SECRET_SERVICE_BUS)
            .map_err(|e| format!("invalid Secret Service bus name: {e}"))?;
        let has_owner = dbus.name_has_owner(bus_name).map_err(|e| {
            format!(
                "Linux Secret Service unavailable: could not query org.freedesktop.secrets: {e}"
            )
        })?;
        if !has_owner {
            return Err(
                "Linux Secret Service unavailable: no org.freedesktop.secrets daemon is running (install gnome-keyring or kwallet)"
                    .into(),
            );
        }
        Ok(conn)
    }

    fn default_collection<'a>(conn: &'a Connection) -> Result<Proxy<'a>, String> {
        Proxy::new(
            conn,
            SECRET_SERVICE_BUS,
            DEFAULT_COLLECTION_PATH,
            COLLECTION_IFACE,
        )
        .map_err(|e| {
            format!("Linux Secret Service unavailable: default collection proxy error: {e}")
        })
    }

    fn check_collection_unlocked(collection: &Proxy<'_>) -> Result<(), String> {
        let locked: bool = collection.get_property("Locked").map_err(|e| {
            format!(
                "Linux Secret Service unavailable: default keyring collection could not be inspected: {e}"
            )
        })?;
        if locked {
            return Err(
                "Linux Secret Service keyring is locked; unlock your login keyring to access secrets"
                    .into(),
            );
        }
        Ok(())
    }

    fn open_plain_session<'a>(conn: &'a Connection) -> Result<SessionGuard<'a>, String> {
        let service = Proxy::new(
            conn,
            SECRET_SERVICE_BUS,
            SECRET_SERVICE_PATH,
            SECRET_SERVICE_IFACE,
        )
        .map_err(|e| format!("Linux Secret Service unavailable: service proxy error: {e}"))?;
        let (_output, session_path): (OwnedValue, OwnedObjectPath) = service
            .call("OpenSession", &("plain", Value::from("")))
            .map_err(|e| format!("Linux Secret Service OpenSession failed: {e}"))?;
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

    fn search_items(
        collection: &Proxy<'_>,
        service: &str,
        account: &str,
    ) -> Result<Vec<OwnedObjectPath>, String> {
        let attrs = item_attributes(service, account);
        collection
            .call("SearchItems", &(&attrs,))
            .map_err(|e| format!("Linux Secret Service SearchItems failed: {e}"))
    }

    fn create_item(
        collection: &Proxy<'_>,
        session_path: &ObjectPath<'_>,
        service: &str,
        account: &str,
        secret: &[u8],
        replace: bool,
    ) -> Result<(), String> {
        let label = format!("Waylode ({service}:{account})");
        let mut owned_attrs: HashMap<String, String> = HashMap::with_capacity(3);
        owned_attrs.insert("application".into(), "waylode".into());
        owned_attrs.insert("service".into(), service.into());
        owned_attrs.insert("account".into(), account.into());

        let mut props: HashMap<&str, Value<'_>> = HashMap::with_capacity(2);
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
        props.insert(
            "org.freedesktop.Secret.Item.Attributes",
            Value::from(owned_attrs),
        );

        let mut secret_bytes = secret.to_vec();
        let secret_struct: (&ObjectPath<'_>, Vec<u8>, Vec<u8>, &str) = (
            session_path,
            Vec::new(),
            secret_bytes.clone(),
            "application/octet-stream",
        );
        secret_bytes.zeroize();

        let (item_path, prompt_path): (OwnedObjectPath, OwnedObjectPath) = collection
            .call("CreateItem", &(props, secret_struct, replace))
            .map_err(|e| format!("Linux Secret Service CreateItem failed: {e}"))?;

        if item_path.as_str() == "/" && prompt_path.as_str() != "/" {
            return Err(
                "Linux Secret Service keyring is locked; interactive unlock prompt required".into(),
            );
        }
        Ok(())
    }

    pub(super) fn probe_status() -> KeychainProbeOutcome {
        let conn = match connect_session() {
            Ok(c) => c,
            Err(reason) => return KeychainProbeOutcome::Unavailable(reason),
        };
        let collection = match default_collection(&conn) {
            Ok(c) => c,
            Err(reason) => return KeychainProbeOutcome::Unavailable(reason),
        };
        match collection.get_property::<bool>("Locked") {
            Ok(true) => KeychainProbeOutcome::Locked(
                "Linux Secret Service default keyring is locked".into(),
            ),
            Ok(false) => KeychainProbeOutcome::Unlocked,
            Err(e) => KeychainProbeOutcome::Unavailable(format!(
                "Linux Secret Service default collection unavailable: {e}"
            )),
        }
    }

    impl SecItems {
        /// Creates the item, or replaces the secret of one already there.
        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            let conn = connect_session()?;
            let collection = default_collection(&conn)?;
            check_collection_unlocked(&collection)?;
            let session = open_plain_session(&conn)?;
            create_item(
                &collection,
                &session.path.as_ref(),
                service,
                account,
                secret,
                true,
            )
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let conn = connect_session()?;
            let collection = default_collection(&conn)?;
            check_collection_unlocked(&collection)?;
            let paths = search_items(&collection, service, account)?;
            let Some(item_path) = paths.first() else {
                return Ok(None);
            };
            let item = Proxy::new(&conn, SECRET_SERVICE_BUS, item_path.as_str(), ITEM_IFACE)
                .map_err(|e| format!("Linux Secret Service item proxy error: {e}"))?;
            let item_locked: bool = item
                .get_property("Locked")
                .map_err(|e| format!("Linux Secret Service item Locked check failed: {e}"))?;
            if item_locked {
                return Err(
                    "Linux Secret Service item is locked; unlock your login keyring to read it"
                        .into(),
                );
            }
            let session = open_plain_session(&conn)?;
            let (_session_out, _params, value, _content_type): (
                OwnedObjectPath,
                Vec<u8>,
                Vec<u8>,
                String,
            ) = item
                .call("GetSecret", &(session.path.as_ref(),))
                .map_err(|e| format!("Linux Secret Service GetSecret failed: {e}"))?;
            Ok(Some(value))
        }

        fn exists(&self, service: &str, account: &str) -> Result<bool, String> {
            let conn = connect_session()?;
            let collection = default_collection(&conn)?;
            check_collection_unlocked(&collection)?;
            let paths = search_items(&collection, service, account)?;
            Ok(!paths.is_empty())
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            let conn = connect_session()?;
            let collection = default_collection(&conn)?;
            check_collection_unlocked(&collection)?;
            let existing = search_items(&collection, service, account)?;
            if !existing.is_empty() {
                return Err("duplicate item".into());
            }
            let session = open_plain_session(&conn)?;
            create_item(
                &collection,
                &session.path.as_ref(),
                service,
                account,
                secret,
                false,
            )
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let conn = connect_session()?;
            let collection = default_collection(&conn)?;
            check_collection_unlocked(&collection)?;
            let paths = search_items(&collection, service, account)?;
            for item_path in paths {
                let item = Proxy::new(&conn, SECRET_SERVICE_BUS, item_path.as_str(), ITEM_IFACE)
                    .map_err(|e| format!("Linux Secret Service item proxy error: {e}"))?;
                let _prompt: OwnedObjectPath = item
                    .call("Delete", &())
                    .map_err(|e| format!("Linux Secret Service Delete failed: {e}"))?;
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use super::{GenericPasswords, KeychainProbeOutcome};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };
    use zeroize::Zeroize;

    /// Windows Credential Manager generic credential blob limit (`5 * 512` bytes).
    const CRED_MAX_CREDENTIAL_BLOB_SIZE: usize = 2560;

    /// Generic passwords in Windows Credential Manager via `windows-sys`
    /// (`CredReadW`, `CredWriteW`, `CredDeleteW`).
    #[derive(Debug, Default, Clone, Copy)]
    pub(crate) struct SecItems;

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
        encode_wide(&format!("waylode/{service}/{account}"))
    }

    fn write_credential(service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE {
            return Err(format!(
                "Windows Credential Manager secret exceeds {CRED_MAX_CREDENTIAL_BLOB_SIZE} bytes"
            ));
        }
        let mut target = target_name(service, account);
        let mut user = encode_wide(account);
        let mut blob = secret.to_vec();

        // SAFETY: `CREDENTIALW` is a plain C struct; all pointer fields are initialized below.
        let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
        cred.Type = CRED_TYPE_GENERIC;
        cred.TargetName = target.as_mut_ptr();
        cred.UserName = user.as_mut_ptr();
        cred.CredentialBlobSize = blob.len() as u32;
        cred.CredentialBlob = if blob.is_empty() {
            std::ptr::null_mut()
        } else {
            blob.as_mut_ptr()
        };
        cred.Persist = CRED_PERSIST_LOCAL_MACHINE;

        // SAFETY: `cred` and its backing UTF-16/byte buffers remain alive across `CredWriteW`.
        let ok = unsafe { CredWriteW(&cred, 0) };
        blob.zeroize();
        if ok != 0 {
            Ok(())
        } else {
            // SAFETY: `GetLastError` reads thread-local Win32 error state.
            let err = unsafe { GetLastError() };
            if err == ERROR_ACCESS_DENIED {
                Err(format!(
                    "Windows Credential Manager is locked or access denied (Win32 error {err})"
                ))
            } else {
                Err(format!("CredWriteW failed with Win32 error {err}"))
            }
        }
    }

    pub(super) fn probe_status() -> KeychainProbeOutcome {
        let target = encode_wide("waylode/__probe__/status");
        let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated UTF-16 and `ptr` is a valid out-pointer.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
        if ok != 0 {
            let _guard = CredGuard(ptr);
            return KeychainProbeOutcome::Unlocked;
        }
        // SAFETY: `GetLastError` reads thread-local Win32 error state.
        let err = unsafe { GetLastError() };
        if err == ERROR_NOT_FOUND {
            KeychainProbeOutcome::Unlocked
        } else if err == ERROR_ACCESS_DENIED {
            KeychainProbeOutcome::Locked(format!(
                "Windows Credential Manager access denied (Win32 error {err})"
            ))
        } else {
            KeychainProbeOutcome::Unavailable(format!(
                "Windows Credential Manager unavailable (Win32 error {err})"
            ))
        }
    }

    impl SecItems {
        /// Creates the item, or replaces the secret of one already there.
        pub(crate) fn upsert(
            &self,
            service: &str,
            account: &str,
            secret: &[u8],
        ) -> Result<(), String> {
            write_credential(service, account, secret)
        }
    }

    impl GenericPasswords for SecItems {
        fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String> {
            let target = target_name(service, account);
            let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated UTF-16 and `ptr` is a valid out-pointer.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
            if ok == 0 {
                // SAFETY: `GetLastError` reads thread-local Win32 error state.
                let err = unsafe { GetLastError() };
                if err == ERROR_NOT_FOUND {
                    return Ok(None);
                }
                if err == ERROR_ACCESS_DENIED {
                    return Err(format!(
                        "Windows Credential Manager is locked or access denied (Win32 error {err})"
                    ));
                }
                return Err(format!("CredReadW failed with Win32 error {err}"));
            }
            let guard = CredGuard(ptr);
            // SAFETY: `CredReadW` succeeded so `guard.0` points to a valid `CREDENTIALW`.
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
            let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `target` is NUL-terminated UTF-16 and `ptr` is a valid out-pointer.
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) };
            if ok != 0 {
                let _guard = CredGuard(ptr);
                return Ok(true);
            }
            // SAFETY: `GetLastError` reads thread-local Win32 error state.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                Ok(false)
            } else if err == ERROR_ACCESS_DENIED {
                Err(format!(
                    "Windows Credential Manager is locked or access denied (Win32 error {err})"
                ))
            } else {
                Err(format!("CredReadW failed with Win32 error {err}"))
            }
        }

        fn add(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
            if self.exists(service, account)? {
                return Err("duplicate item".into());
            }
            write_credential(service, account, secret)
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let target = target_name(service, account);
            // SAFETY: `target` is NUL-terminated UTF-16.
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok != 0 {
                return Ok(());
            }
            // SAFETY: `GetLastError` reads thread-local Win32 error state.
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("CredDeleteW failed with Win32 error {err}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_generic_passwords_enforces_add_duplicate_exists_read_delete_contract() {
        let store = MemGenericPasswords::default();
        assert_eq!(store.exists("svc", "acct"), Ok(false));
        assert_eq!(store.read("svc", "acct"), Ok(None));

        store.add("svc", "acct", b"secret-1").unwrap();
        assert_eq!(store.exists("svc", "acct"), Ok(true));
        assert_eq!(store.read("svc", "acct"), Ok(Some(b"secret-1".to_vec())));
        assert!(
            store.add("svc", "acct", b"secret-2").is_err(),
            "add must refuse duplicate items"
        );

        store.delete("svc", "acct").unwrap();
        assert_eq!(store.exists("svc", "acct"), Ok(false));
        // Deleting a missing item succeeds.
        store.delete("svc", "acct").unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_secitems_reports_clear_diagnostic_when_secret_service_absent() {
        // In a headless environment without org.freedesktop.secrets, SecItems
        // and probe_os_keychain_status fail closed with an actionable message
        // (or succeed cleanly if a real unlocked keyring is present).
        match probe_os_keychain_status() {
            KeychainProbeOutcome::Unavailable(reason) => {
                assert!(
                    reason.contains("Secret Service") || reason.contains("D-Bus"),
                    "expected clear Secret Service diagnostic, got: {reason}"
                );
                let err = SecItems
                    .read("dev.vbcr.waylode.test-probe", "probe")
                    .unwrap_err();
                assert!(
                    err.contains("Secret Service") || err.contains("D-Bus"),
                    "expected clear Secret Service error, got: {err}"
                );
            }
            KeychainProbeOutcome::Locked(reason) => {
                assert!(reason.to_ascii_lowercase().contains("locked"), "{reason}");
            }
            KeychainProbeOutcome::Unlocked => {
                // Live unlocked keyring available: verify full round-trip with unique account.
                let svc = "dev.vbcr.waylode.secitem.integration-test";
                let acct = format!("pid-{}", std::process::id());
                let _ = SecItems.delete(svc, &acct);
                assert_eq!(SecItems.exists(svc, &acct), Ok(false));
                SecItems.add(svc, &acct, b"linux-secret-value").unwrap();
                assert_eq!(SecItems.exists(svc, &acct), Ok(true));
                assert_eq!(
                    SecItems.read(svc, &acct),
                    Ok(Some(b"linux-secret-value".to_vec()))
                );
                assert!(SecItems.add(svc, &acct, b"dup").is_err());
                SecItems
                    .upsert(svc, &acct, b"linux-secret-updated")
                    .unwrap();
                assert_eq!(
                    SecItems.read(svc, &acct),
                    Ok(Some(b"linux-secret-updated".to_vec()))
                );
                SecItems.delete(svc, &acct).unwrap();
                assert_eq!(SecItems.exists(svc, &acct), Ok(false));
            }
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_secitems_roundtrip_and_probe() {
        let outcome = probe_os_keychain_status();
        assert!(
            matches!(outcome, KeychainProbeOutcome::Unlocked),
            "expected Windows Credential Manager to be available: {outcome:?}"
        );
        let svc = "dev.vbcr.waylode.secitem.integration-test";
        let acct = format!("pid-{}", std::process::id());
        let _ = SecItems.delete(svc, &acct);
        assert_eq!(SecItems.exists(svc, &acct), Ok(false));
        SecItems.add(svc, &acct, b"win-secret-value").unwrap();
        assert_eq!(SecItems.exists(svc, &acct), Ok(true));
        assert_eq!(
            SecItems.read(svc, &acct),
            Ok(Some(b"win-secret-value".to_vec()))
        );
        assert!(SecItems.add(svc, &acct, b"dup").is_err());
        SecItems.upsert(svc, &acct, b"win-secret-updated").unwrap();
        assert_eq!(
            SecItems.read(svc, &acct),
            Ok(Some(b"win-secret-updated".to_vec()))
        );
        SecItems.delete(svc, &acct).unwrap();
        assert_eq!(SecItems.exists(svc, &acct), Ok(false));
    }
}
