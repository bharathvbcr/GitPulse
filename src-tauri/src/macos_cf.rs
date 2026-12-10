//! Shared CoreFoundation FFI bindings, RAII ownership guard, and helpers for macOS.
//!
//! Centralizes all `CoreFoundation.framework` `extern "C"` declarations into a
//! single audited block so ABI types (`CFIndex`, `CFTypeID`) cannot drift across
//! modules and every retained object is released through [`OwnedCf`].

use std::ffi::{c_void, CStr};

/// Opaque reference to any CoreFoundation object (`CFTypeRef`).
pub(crate) type CFTypeRef = *const c_void;
/// Signed count / index type (`CFIndex` = `signed long`).
pub(crate) type CFIndex = libc::c_long;
/// Runtime type identifier (`CFTypeID` = `unsigned long`).
pub(crate) type CFTypeID = libc::c_ulong;
/// Opaque reference to a CoreFoundation run loop (`CFRunLoopRef`).
pub(crate) type CFRunLoopRef = *mut c_void;
/// Opaque reference to a CoreFoundation run loop source (`CFRunLoopSourceRef`).
pub(crate) type CFRunLoopSourceRef = *const c_void;

/// `kCFStringEncodingUTF8` (`0x0800_0100`).
pub(crate) const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
/// `kCFNumberSInt32Type` (`3`).
pub(crate) const K_CF_NUMBER_SINT32_TYPE: CFIndex = 3;
/// `kCFNumberSInt64Type` (`4`).
pub(crate) const K_CF_NUMBER_SINT64_TYPE: CFIndex = 4;
/// `kCFNumberFloat64Type` (`6`).
pub(crate) const K_CF_NUMBER_FLOAT64_TYPE: CFIndex = 6;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub(crate) static kCFBooleanTrue: CFTypeRef;
    pub(crate) static kCFBooleanFalse: CFTypeRef;
    pub(crate) static kCFRunLoopDefaultMode: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;

    pub(crate) fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    pub(crate) fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;

    pub(crate) fn CFBooleanGetTypeID() -> CFTypeID;
    pub(crate) fn CFBooleanGetValue(boolean: CFTypeRef) -> bool;

    fn CFStringCreateWithBytes(
        alloc: CFTypeRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFTypeRef;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFStringGetLength(the_string: CFTypeRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        the_string: CFTypeRef,
        buffer: *mut libc::c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;

    fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: CFIndex) -> CFTypeRef;
    pub(crate) fn CFDataGetTypeID() -> CFTypeID;
    pub(crate) fn CFDataGetLength(the_data: CFTypeRef) -> CFIndex;
    pub(crate) fn CFDataGetBytePtr(the_data: CFTypeRef) -> *const u8;

    pub(crate) fn CFDictionaryGetTypeID() -> CFTypeID;
    pub(crate) fn CFDictionaryGetValue(the_dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFDictionaryCreate(
        allocator: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFTypeRef;

    pub(crate) fn CFNumberGetTypeID() -> CFTypeID;
    pub(crate) fn CFNumberGetValue(
        number: CFTypeRef,
        the_type: CFIndex,
        value_ptr: *mut c_void,
    ) -> u8;
    fn CFNumberCreate(
        allocator: CFTypeRef,
        the_type: CFIndex,
        value_ptr: *const c_void,
    ) -> CFTypeRef;

    pub(crate) fn CFArrayGetTypeID() -> CFTypeID;
    pub(crate) fn CFArrayGetCount(the_array: CFTypeRef) -> CFIndex;
    pub(crate) fn CFArrayGetValueAtIndex(the_array: CFTypeRef, idx: CFIndex) -> CFTypeRef;

    pub(crate) fn CFPreferencesCopyAppValue(key: CFTypeRef, application_id: CFTypeRef)
        -> CFTypeRef;
    pub(crate) fn CFPreferencesSetAppValue(
        key: CFTypeRef,
        value: CFTypeRef,
        application_id: CFTypeRef,
    );
    pub(crate) fn CFPreferencesAppSynchronize(application_id: CFTypeRef) -> u8;

    pub(crate) fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    pub(crate) fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFTypeRef);
    pub(crate) fn CFRunLoopRun();
    pub(crate) fn CFRunLoopStop(rl: CFRunLoopRef);
}

/// RAII owner for a CoreFoundation object with a +1 retain count.
///
/// Wrapping a null pointer is permitted and treated as a no-op on drop.
pub(crate) struct OwnedCf(CFTypeRef);

impl OwnedCf {
    /// Takes ownership of a nullable CoreFoundation object pointer.
    pub(crate) fn new(ptr: CFTypeRef) -> Self {
        Self(ptr)
    }

    /// Takes ownership of a non-null CoreFoundation object pointer, returning
    /// `Err(on_null())` when `ptr` is null.
    pub(crate) fn try_new<E>(ptr: CFTypeRef, on_null: impl FnOnce() -> E) -> Result<Self, E> {
        if ptr.is_null() {
            Err(on_null())
        } else {
            Ok(Self(ptr))
        }
    }

    /// Returns the underlying raw `CFTypeRef`.
    pub(crate) fn as_ptr(&self) -> CFTypeRef {
        self.0
    }

    /// Returns `true` if the wrapped pointer is null.
    pub(crate) fn is_null(&self) -> bool {
        self.0.is_null()
    }
}

impl Drop for OwnedCf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned CoreFoundation object with +1 retain.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Allocates a UTF-8 `CFString`, returning a nullable [`OwnedCf`].
pub(crate) fn cf_string(s: &str) -> OwnedCf {
    // SAFETY: `s.as_ptr()` is valid UTF-8 for `s.len()` bytes.
    let ptr = unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    OwnedCf::new(ptr)
}

/// Allocates a UTF-8 `CFString`, returning `Err(on_null())` if allocation fails.
pub(crate) fn cf_string_try<E>(s: &str, on_null: impl FnOnce() -> E) -> Result<OwnedCf, E> {
    let owned = cf_string(s);
    if owned.is_null() {
        Err(on_null())
    } else {
        Ok(owned)
    }
}

/// Allocates a `CFData` copying `bytes`, returning `Err(on_null())` if allocation fails.
pub(crate) fn cf_data_try<E>(bytes: &[u8], on_null: impl FnOnce() -> E) -> Result<OwnedCf, E> {
    // SAFETY: `bytes` is a live slice for `bytes.len()` bytes.
    let ptr = unsafe { CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex) };
    OwnedCf::try_new(ptr, on_null)
}

/// Allocates an immutable `CFDictionary` with standard CF type callbacks.
///
/// Every key and value in `pairs` must be a valid `CFTypeRef` retained by the caller
/// for the duration of this call.
pub(crate) fn cf_dictionary(pairs: &[(CFTypeRef, CFTypeRef)]) -> OwnedCf {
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
    OwnedCf::new(ptr)
}

/// Allocates an immutable `CFDictionary`, returning `Err(on_null())` if allocation fails.
pub(crate) fn cf_dictionary_try<E>(
    pairs: &[(CFTypeRef, CFTypeRef)],
    on_null: impl FnOnce() -> E,
) -> Result<OwnedCf, E> {
    let owned = cf_dictionary(pairs);
    if owned.is_null() {
        Err(on_null())
    } else {
        Ok(owned)
    }
}

/// Allocates a `CFNumber` holding a signed 32-bit integer.
pub(crate) fn cf_number_i32(v: i32) -> OwnedCf {
    // SAFETY: `v` is a live `i32` matching `K_CF_NUMBER_SINT32_TYPE`.
    let ptr = unsafe {
        CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            (&raw const v).cast(),
        )
    };
    OwnedCf::new(ptr)
}

/// Allocates a `CFNumber` holding a signed 64-bit integer.
pub(crate) fn cf_number_i64(v: i64) -> OwnedCf {
    // SAFETY: `v` is a live `i64` matching `K_CF_NUMBER_SINT64_TYPE`.
    let ptr = unsafe {
        CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT64_TYPE,
            (&raw const v).cast(),
        )
    };
    OwnedCf::new(ptr)
}

/// Decodes a `CFStringRef` to a Rust `String` using `CFStringGetMaximumSizeForEncoding`
/// without an artificial length cap.
pub(crate) fn cf_string_to_rust(cf: CFTypeRef) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: `cf` is a non-null CFStringRef.
    let len = unsafe { CFStringGetLength(cf) };
    if len <= 0 {
        return Some(String::new());
    }
    // SAFETY: `CFStringGetMaximumSizeForEncoding` is pure.
    let max = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) }.max(0)
        as usize
        + 1;
    let mut buf = vec![0u8; max];
    // SAFETY: `buf` has capacity `max`.
    let ok = unsafe {
        CFStringGetCString(
            cf,
            buf.as_mut_ptr().cast(),
            max as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..nul]).into_owned())
}

/// Verifies `s` is a `CFString` whose UTF-16 length does not exceed `max_utf16_units`
/// and decodes it to a Rust `String`.
pub(crate) fn cf_string_to_rust_capped(s: CFTypeRef, max_utf16_units: CFIndex) -> Option<String> {
    if s.is_null() || unsafe { CFGetTypeID(s) != CFStringGetTypeID() } {
        return None;
    }
    // SAFETY: `s` was verified to be a non-null CFStringRef above.
    let len = unsafe { CFStringGetLength(s) };
    if !(0..=max_utf16_units).contains(&len) {
        return None;
    }
    let mut buf = vec![0u8; (len as usize) * 4 + 1];
    // SAFETY: `s` is a CFStringRef and `buf` is sized for UTF-8 + NUL.
    let ok = unsafe {
        CFStringGetCString(
            s,
            buf.as_mut_ptr().cast(),
            buf.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let text = CStr::from_bytes_until_nul(&buf).ok()?;
    Some(text.to_string_lossy().into_owned())
}
