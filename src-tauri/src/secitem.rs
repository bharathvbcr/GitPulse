// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
    /// Puts `secret` in place of whatever is there. By deleting and creating,
    /// never updating, unless the store has no access list to get rid of.
    fn replace(&self, service: &str, account: &str, secret: &[u8]) -> Result<(), String> {
        self.delete(service, account)?;
        self.add(service, account, secret)
    }
    /// What a message calls this store.
    fn store_name(&self) -> &'static str {
        "Keychain"
    }
    /// Whether the `claude setup-token` tokens may be kept here too, and not
    /// only the API key.
    fn keeps_setup_tokens(&self) -> bool {
        true
    }
}

/// An in-memory [`GenericPasswords`] that keeps its items and a log of every
/// call, so tests of its callers can assert order and absence without the
/// login Keychain.
#[cfg(all(test, unix))]
#[derive(Default)]
pub(crate) struct MemGenericPasswords {
    items: Mutex<HashMap<(String, String), Vec<u8>>>,
    ops: Mutex<Vec<String>>,
    /// `add` reports an error.
    pub(crate) fail_add: AtomicBool,
    /// `add` reports success but keeps nothing.
    pub(crate) drop_add: AtomicBool,
}

#[cfg(all(test, unix))]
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

#[cfg(all(test, unix))]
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

// For MemGenericPasswords, whose callers' tests are Unix-only.
#[cfg(all(test, unix))]
use std::collections::HashMap;
#[cfg(all(test, unix))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(all(test, unix))]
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
    /// `kSecCSSigningInformation`
    const SIGNING_INFORMATION: u32 = 1 << 1;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        fn CFRelease(cf: CFTypeRef);
        fn CFGetTypeID(cf: CFTypeRef) -> libc::c_ulong;
        fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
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
        static kSecCodeInfoTeamIdentifier: CFTypeRef;

        fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFTypeRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemUpdate(query: CFTypeRef, attributes_to_update: CFTypeRef) -> OSStatus;
        fn SecItemDelete(query: CFTypeRef) -> OSStatus;
        fn SecKeychainSetUserInteractionAllowed(state: u8) -> OSStatus;
        fn SecCodeCopySelf(flags: u32, code: *mut CFTypeRef) -> OSStatus;
        fn SecCodeCopySigningInformation(
            code: CFTypeRef,
            flags: u32,
            information: *mut CFTypeRef,
        ) -> OSStatus;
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

    /// Whether this process's program is signed by a team, as Developer ID and
    /// Apple Development builds are and ad-hoc ones are not.
    fn signed_by_a_team() -> Result<bool, String> {
        let mut code: CFTypeRef = std::ptr::null();
        // SAFETY: `code` receives a retained SecCodeRef on success.
        let rc = unsafe { SecCodeCopySelf(0, &mut code) };
        if rc != ERR_SEC_SUCCESS {
            return Err(format!("SecCodeCopySelf failed with OSStatus {rc}"));
        }
        let code = CfOwned::wrap(code)?;
        let mut information: CFTypeRef = std::ptr::null();
        // SAFETY: `code` is a live SecCodeRef, which this call accepts for a
        // SecStaticCodeRef; `information` receives a retained CFDictionaryRef.
        let rc =
            unsafe { SecCodeCopySigningInformation(code.0, SIGNING_INFORMATION, &mut information) };
        if rc != ERR_SEC_SUCCESS {
            return Err(format!(
                "SecCodeCopySigningInformation failed with OSStatus {rc}"
            ));
        }
        let information = CfOwned::wrap(information)?;
        // SAFETY: `information` is a live CFDictionaryRef and the key a static
        // CFStringRef; the value is borrowed and only compared with null.
        Ok(!unsafe { CFDictionaryGetValue(information.0, kSecCodeInfoTeamIdentifier) }.is_null())
    }

    impl SecItems {
        /// The keychain for a process no one is there to answer a prompt from.
        ///
        /// Turns keychain prompts off for the whole process, for good: what would
        /// have asked fails instead. So this is for a program that never means
        /// to ask, not for the app. Refused to a build with no signing team: an
        /// item trusts the build that made it, which without a team is that exact
        /// binary, so the next build could not read it.
        pub(crate) fn without_prompts() -> Result<Self, String> {
            if !signed_by_a_team()? {
                return Err(
                    "this build has no signing team, so a later one could not read the item"
                        .to_owned(),
                );
            }
            // SAFETY: takes a Boolean by value and has no other precondition.
            let rc = unsafe { SecKeychainSetUserInteractionAllowed(0) };
            if rc != ERR_SEC_SUCCESS {
                return Err(format!(
                    "keychain prompts could not be turned off (OSStatus {rc})"
                ));
            }
            Ok(Self)
        }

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

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Test binaries are ad-hoc signed, as local builds are. Decided from the
        /// signature alone: no keychain is asked.
        #[test]
        fn a_build_with_no_signing_team_is_refused_a_keychain_it_would_lose() {
            assert_eq!(signed_by_a_team(), Ok(false));
            let why = SecItems::without_prompts().unwrap_err();
            assert!(why.contains("no signing team"), "{why}");
        }
    }
}
