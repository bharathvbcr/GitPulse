//! Display dimming and keyboard backlight control for Keep Awake.
//!
//! Safety boundaries:
//! - `DisplayServices.framework` private APIs are loaded dynamically ONLY on
//!   measured macOS major versions (`[14, 15, 26, 27]`) and fail closed with a
//!   safe refusal string on any other version.
//! - `CoreBrightness.framework` (`KeyboardBrightnessClient`) is loaded
//!   dynamically and its Objective-C method type encodings are verified BEFORE
//!   instantiation (`alloc`/`init`), accepting both arm64 (`B@:Q` / `B@:fQ`)
//!   and Intel (`c@:Q` / `c@:fQ`) encodings for `BOOL`-returning methods.
//! - Display sleep / wake uses `IODisplayWrangler` (`IORequestIdle`) and
//!   `IOPMAssertionDeclareUserActivity`.
//! - Non-macOS targets compile cleanly with `Noop`/`Unsupported` fallbacks.

use std::time::{Duration, Instant};

/// macOS major versions where `DisplayServicesGetBrightness` / `SetBrightness`
/// have been measured and verified.
pub const MEASURED_MACOS_MAJORS: [u32; 4] = [14, 15, 26, 27];

/// Interval for sampling open-lid display/keyboard brightness as a fallback baseline.
pub const OPEN_LID_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

/// Delay after lid-open wake before re-asserting restored brightness levels.
pub const POST_WAKE_REASSERT_DELAY: Duration = Duration::from_secs(2);

/// Parses the leading major version component from `kern.osproductversion` (e.g. `"27.2.1"` -> `Some(27)`).
pub fn parse_macos_major(version: &str) -> Option<u32> {
    let head = version.trim().split('.').next()?.trim();
    if head.is_empty() {
        return None;
    }
    head.parse::<u32>().ok()
}

/// Checks whether `major` is in [`MEASURED_MACOS_MAJORS`].
pub fn is_measured_macos_major(major: u32) -> bool {
    MEASURED_MACOS_MAJORS.contains(&major)
}

/// Refuses `DisplayServices.framework` calls on unmeasured macOS major versions.
pub fn check_measured_macos_major(major: u32) -> Result<(), String> {
    if is_measured_macos_major(major) {
        Ok(())
    } else {
        Err(format!(
            "DisplayServices brightness control refused on unmeasured macOS major version {major} (measured: {:?})",
            MEASURED_MACOS_MAJORS
        ))
    }
}

/// Strips Objective-C stack-frame offset digits from `method_getTypeEncoding`
/// (e.g. `"B24@0:8Q16"` -> `"B@:Q"`, `"c28@0:8f16Q20"` -> `"c@:fQ"`).
pub fn normalize_objc_type_encoding(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// Verifies Objective-C method type encodings for `KeyboardBrightnessClient`
/// before instantiating it, accepting both arm64 (`B`) and Intel (`c`) `BOOL`.
pub fn validate_keyboard_client_encodings(methods: &[(&str, &str)]) -> Result<(), String> {
    let find_norm = |sel_name: &str| -> Result<String, String> {
        methods
            .iter()
            .find(|(name, _)| *name == sel_name)
            .map(|(_, enc)| normalize_objc_type_encoding(enc))
            .ok_or_else(|| format!("KeyboardBrightnessClient missing expected selector {sel_name}"))
    };

    let brightness_enc = find_norm("brightnessForKeyboard:")?;
    if brightness_enc != "f@:Q" {
        return Err(format!(
            "KeyboardBrightnessClient brightnessForKeyboard: has unexpected encoding {brightness_enc:?} (expected \"f@:Q\")"
        ));
    }

    let set_enc = find_norm("setBrightness:forKeyboard:")?;
    if set_enc != "B@:fQ" && set_enc != "c@:fQ" {
        return Err(format!(
            "KeyboardBrightnessClient setBrightness:forKeyboard: has unexpected encoding {set_enc:?} (expected \"B@:fQ\" or \"c@:fQ\")"
        ));
    }

    let auto_enc = find_norm("isAutoBrightnessEnabledForKeyboard:")?;
    if auto_enc != "B@:Q" && auto_enc != "c@:Q" {
        return Err(format!(
            "KeyboardBrightnessClient isAutoBrightnessEnabledForKeyboard: has unexpected encoding {auto_enc:?} (expected \"B@:Q\" or \"c@:Q\")"
        ));
    }

    let builtin_enc = find_norm("isKeyboardBuiltIn:")?;
    if builtin_enc != "B@:Q" && builtin_enc != "c@:Q" {
        return Err(format!(
            "KeyboardBrightnessClient isKeyboardBuiltIn: has unexpected encoding {builtin_enc:?} (expected \"B@:Q\" or \"c@:Q\")"
        ));
    }

    Ok(())
}

/// Abstraction over built-in display brightness and display sleep/wake.
pub trait DisplayDimming: Send + Sync {
    fn is_supported(&self) -> bool;
    /// Whether an online built-in panel is currently present.
    fn has_builtin_display(&self) -> bool {
        self.is_supported()
    }
    fn get_brightness(&self) -> Result<f32, String>;
    fn set_brightness(&self, level: f32) -> Result<(), String>;
    fn request_display_sleep(&self) -> Result<(), String>;
    fn wake_display(&self) -> Result<(), String>;
}

/// Abstraction over built-in keyboard backlighting.
pub trait KeyboardBacklighting: Send + Sync {
    fn is_supported(&self) -> bool;
    /// Returns `Ok(None)` when the hardware has no keyboard backlight.
    fn get_brightness(&self) -> Result<Option<f32>, String>;
    fn set_brightness(&self, level: f32) -> Result<(), String>;
}

/// No-op display dimmer for tests and unsupported platforms.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopDisplayDimmer;

impl DisplayDimming for NoopDisplayDimmer {
    fn is_supported(&self) -> bool {
        false
    }

    fn get_brightness(&self) -> Result<f32, String> {
        Err("Display brightness control is unavailable on this platform.".into())
    }

    fn set_brightness(&self, _level: f32) -> Result<(), String> {
        Ok(())
    }

    fn request_display_sleep(&self) -> Result<(), String> {
        Ok(())
    }

    fn wake_display(&self) -> Result<(), String> {
        Ok(())
    }
}

/// No-op keyboard backlight controller for tests and unsupported platforms.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopKeyboardBacklight;

impl KeyboardBacklighting for NoopKeyboardBacklight {
    fn is_supported(&self) -> bool {
        false
    }

    fn get_brightness(&self) -> Result<Option<f32>, String> {
        Ok(None)
    }

    fn set_brightness(&self, _level: f32) -> Result<(), String> {
        Ok(())
    }
}

/// Result of dimming display & keyboard on lid close.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DimOutcome {
    pub saved_display_brightness: Option<f32>,
    pub saved_keyboard_brightness: Option<f32>,
    pub warnings: Vec<String>,
}

/// Result of restoring display & keyboard on lid open / session end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub display_restored: bool,
    pub display_restore_refused: bool,
    pub keyboard_restored: bool,
    pub keyboard_restore_refused: bool,
    pub warnings: Vec<String>,
}

/// Tracks open-lid brightness baselines, pre-LPM capture, lid-close dimming,
/// post-wake restoration, and the 2-second post-wake brightness re-assertion.
#[derive(Debug, Default)]
pub struct BrightnessSampler {
    last_sample_at: Option<Instant>,
    pub last_open_display: Option<f32>,
    pub last_open_keyboard: Option<f32>,
    pub saved_display: Option<f32>,
    pub saved_keyboard: Option<f32>,
    pub dimmed_by_us: bool,
    pub display_restore_refused: bool,
    pub keyboard_restore_refused: bool,
    post_wake_reassert_at: Option<Instant>,
    reassert_target_display: Option<f32>,
    reassert_target_keyboard: Option<f32>,
}

impl BrightnessSampler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Time remaining until a scheduled post-wake brightness re-assertion, or
    /// `None` when no re-assertion is pending.
    pub fn next_reassert_in(&self, now: Instant) -> Option<Duration> {
        self.post_wake_reassert_at
            .map(|at| at.saturating_duration_since(now))
    }

    /// Samples open-lid display and keyboard brightness at most every 30 seconds.
    /// Does not overwrite baselines while dimmed by us.
    pub fn sample_open_lid(
        &mut self,
        now: Instant,
        lid_open: bool,
        display: &dyn DisplayDimming,
        keyboard: &dyn KeyboardBacklighting,
    ) {
        if !lid_open || self.dimmed_by_us {
            return;
        }
        if let Some(last) = self.last_sample_at {
            if now.saturating_duration_since(last) < OPEN_LID_SAMPLE_INTERVAL {
                return;
            }
        }
        self.last_sample_at = Some(now);
        self.capture_live_levels(display, keyboard);
    }

    /// Captures brightness right before enabling Low Power Mode (while lid is open
    /// and not dimmed by us) so LPM's auto-dimming doesn't pollute the baseline.
    pub fn capture_pre_lpm(
        &mut self,
        lid_open: bool,
        display: &dyn DisplayDimming,
        keyboard: &dyn KeyboardBacklighting,
    ) {
        if !lid_open || self.dimmed_by_us {
            return;
        }
        self.capture_live_levels(display, keyboard);
    }

    fn capture_live_levels(
        &mut self,
        display: &dyn DisplayDimming,
        keyboard: &dyn KeyboardBacklighting,
    ) {
        if display.is_supported() {
            if let Ok(level) = display.get_brightness() {
                if level.is_finite() && (0.0..=1.0).contains(&level) {
                    self.last_open_display = Some(level);
                }
            }
        }
        if keyboard.is_supported() {
            if let Ok(Some(level)) = keyboard.get_brightness() {
                if level.is_finite() && (0.0..=1.0).contains(&level) {
                    self.last_open_keyboard = Some(level);
                }
            }
        }
    }

    /// Saves baseline levels and dims display + keyboard backlight to 0 on lid close.
    pub fn dim_on_lid_close(
        &mut self,
        display: &dyn DisplayDimming,
        keyboard: &dyn KeyboardBacklighting,
    ) -> DimOutcome {
        let mut outcome = DimOutcome::default();
        self.display_restore_refused = false;
        self.keyboard_restore_refused = false;
        self.post_wake_reassert_at = None;

        if display.has_builtin_display() {
            let baseline = display
                .get_brightness()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.01)
                .or(self.last_open_display);
            if self.saved_display.is_none() {
                self.saved_display = baseline;
            }
            outcome.saved_display_brightness = self.saved_display;

            if let Err(err) = display.set_brightness(0.0) {
                outcome
                    .warnings
                    .push(format!("Could not dim built-in display: {err}"));
            }
            if let Err(err) = display.request_display_sleep() {
                outcome
                    .warnings
                    .push(format!("Could not request display idle: {err}"));
            }
        }

        if keyboard.is_supported() {
            let kb_baseline = keyboard
                .get_brightness()
                .ok()
                .flatten()
                .filter(|v| v.is_finite() && *v > 0.005)
                .or(self.last_open_keyboard);
            if self.saved_keyboard.is_none() {
                self.saved_keyboard = kb_baseline;
            }
            outcome.saved_keyboard_brightness = self.saved_keyboard;

            if let Err(err) = keyboard.set_brightness(0.0) {
                outcome
                    .warnings
                    .push(format!("Could not dim keyboard backlight: {err}"));
            }
        }

        self.dimmed_by_us = true;
        outcome
    }

    /// Wakes the display, restores saved display and keyboard levels, records any OS
    /// refusal flags, and schedules the 2-second post-wake re-assertion.
    pub fn restore_on_wake(
        &mut self,
        now: Instant,
        display: &dyn DisplayDimming,
        keyboard: &dyn KeyboardBacklighting,
    ) -> RestoreOutcome {
        let mut outcome = RestoreOutcome::default();
        let target_display = self.saved_display.take();
        let target_keyboard = self.saved_keyboard.take();
        self.dimmed_by_us = false;

        if display.is_supported() {
            if let Err(err) = display.wake_display() {
                outcome
                    .warnings
                    .push(format!("Could not declare display user activity: {err}"));
            }
            if let Some(level) = target_display {
                match display.set_brightness(level) {
                    Ok(()) => {
                        outcome.display_restored = true;
                    }
                    Err(err) => {
                        self.display_restore_refused = true;
                        outcome.display_restore_refused = true;
                        outcome
                            .warnings
                            .push(format!("OS refused display brightness restore: {err}"));
                    }
                }
            }
        }

        if keyboard.is_supported() {
            if let Some(level) = target_keyboard {
                match keyboard.set_brightness(level) {
                    Ok(()) => {
                        outcome.keyboard_restored = true;
                    }
                    Err(err) => {
                        self.keyboard_restore_refused = true;
                        outcome.keyboard_restore_refused = true;
                        outcome
                            .warnings
                            .push(format!("OS refused keyboard backlight restore: {err}"));
                    }
                }
            }
        }

        if (target_display.is_some() && !outcome.display_restore_refused)
            || (target_keyboard.is_some() && !outcome.keyboard_restore_refused)
        {
            self.post_wake_reassert_at = Some(now + POST_WAKE_REASSERT_DELAY);
            self.reassert_target_display = (!outcome.display_restore_refused)
                .then_some(target_display)
                .flatten();
            self.reassert_target_keyboard = (!outcome.keyboard_restore_refused)
                .then_some(target_keyboard)
                .flatten();
        } else {
            self.post_wake_reassert_at = None;
            self.reassert_target_display = None;
            self.reassert_target_keyboard = None;
        }

        outcome
    }

    /// Re-asserts restored brightness once 2 seconds after wake (in case macOS
    /// auto-brightness or WindowServer overwrote the initial restore).
    pub fn reassert_if_due(
        &mut self,
        now: Instant,
        display: &dyn DisplayDimming,
        keyboard: &dyn KeyboardBacklighting,
    ) -> Option<RestoreOutcome> {
        let due = self.post_wake_reassert_at?;
        if now < due {
            return None;
        }
        self.post_wake_reassert_at = None;
        let target_display = self.reassert_target_display.take();
        let target_keyboard = self.reassert_target_keyboard.take();

        let mut outcome = RestoreOutcome::default();
        if let Some(level) = target_display {
            if display.is_supported() {
                match display.set_brightness(level) {
                    Ok(()) => outcome.display_restored = true,
                    Err(err) => {
                        self.display_restore_refused = true;
                        outcome.display_restore_refused = true;
                        outcome.warnings.push(format!(
                            "Post-wake display brightness reassert refused: {err}"
                        ));
                    }
                }
            }
        }
        if let Some(level) = target_keyboard {
            if keyboard.is_supported() {
                match keyboard.set_brightness(level) {
                    Ok(()) => outcome.keyboard_restored = true,
                    Err(err) => {
                        self.keyboard_restore_refused = true;
                        outcome.keyboard_restore_refused = true;
                        outcome.warnings.push(format!(
                            "Post-wake keyboard brightness reassert refused: {err}"
                        ));
                    }
                }
            }
        }
        Some(outcome)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{msg_send, sel};
    use objc2_foundation::{NSArray, NSNumber};
    use std::ffi::{c_void, CStr, CString};
    use std::sync::OnceLock;

    const DISPLAY_SERVICES_PATH: &str =
        "/System/Library/PrivateFrameworks/DisplayServices.framework/Versions/Current/DisplayServices";
    const CORE_BRIGHTNESS_PATH: &str =
        "/System/Library/PrivateFrameworks/CoreBrightness.framework/Versions/Current/CoreBrightness";

    type CFTypeRef = *const c_void;
    type CFIndex = libc::c_long;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_IOPM_USER_ACTIVE_LOCAL: u32 = 0;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFTypeRef;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGDisplayIsBuiltin(display: u32) -> u32;
        fn CGGetOnlineDisplayList(
            max_displays: u32,
            online_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const libc::c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            main_port: libc::mach_port_t,
            matching: *const c_void,
            existing: *mut u32,
        ) -> libc::kern_return_t;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IOObjectRelease(object: u32) -> libc::kern_return_t;
        fn IORegistryEntrySetCFProperty(
            entry: u32,
            property_name: CFTypeRef,
            property: CFTypeRef,
        ) -> libc::kern_return_t;
        fn IOPMAssertionDeclareUserActivity(
            assertion_name: CFTypeRef,
            user_type: u32,
            assertion_id: *mut u32,
        ) -> libc::kern_return_t;
    }

    fn cf_string(s: &str) -> CFTypeRef {
        // SAFETY: `s.as_ptr()` is valid UTF-8 for `s.len()` bytes.
        unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        }
    }

    fn read_macos_product_version() -> Result<String, String> {
        let mut buf = [0u8; 64];
        let mut size = buf.len();
        // SAFETY: `buf` is a live buffer of `size` bytes.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.osproductversion".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return Err(format!(
                "sysctlbyname(kern.osproductversion) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let slice = &buf[..size.min(buf.len())];
        let cstr = CStr::from_bytes_until_nul(slice)
            .map_err(|_| "kern.osproductversion was not NUL-terminated".to_string())?;
        Ok(cstr.to_string_lossy().into_owned())
    }

    #[derive(Clone, Copy)]
    struct DisplayServicesFns {
        get: unsafe extern "C" fn(u32, *mut f32) -> i32,
        set: unsafe extern "C" fn(u32, f32) -> i32,
    }

    // SAFETY: Plain C function pointers resolved from resident system framework.
    unsafe impl Send for DisplayServicesFns {}
    unsafe impl Sync for DisplayServicesFns {}

    static DISPLAY_SERVICES: OnceLock<Result<DisplayServicesFns, String>> = OnceLock::new();

    fn dlerror_string() -> String {
        // SAFETY: `dlerror` returns null or a C error string.
        let err = unsafe { libc::dlerror() };
        if err.is_null() {
            "unknown dlopen/dlsym error".to_string()
        } else {
            // SAFETY: non-null NUL-terminated string.
            unsafe { CStr::from_ptr(err) }
                .to_string_lossy()
                .into_owned()
        }
    }

    fn resolve_display_services() -> Result<DisplayServicesFns, String> {
        let ver = read_macos_product_version()?;
        let major = parse_macos_major(&ver).ok_or_else(|| {
            format!("DisplayServices refused: could not parse macOS major version from {ver:?}")
        })?;
        check_measured_macos_major(major)?;

        let path_c = CString::new(DISPLAY_SERVICES_PATH)
            .map_err(|_| "DisplayServices path contains NUL".to_string())?;
        // SAFETY: loading system framework lazily and keeping it resident.
        let handle = unsafe { libc::dlopen(path_c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!(
                "Could not load DisplayServices.framework: {}",
                dlerror_string()
            ));
        }

        // SAFETY: clear dlerror before dlsym.
        unsafe { libc::dlerror() };
        // SAFETY: `handle` is valid and symbol name is static C string.
        let get_sym = unsafe { libc::dlsym(handle, c"DisplayServicesGetBrightness".as_ptr()) };
        if get_sym.is_null() {
            return Err(format!(
                "DisplayServicesGetBrightness symbol missing: {}",
                dlerror_string()
            ));
        }
        // SAFETY: `handle` is valid and symbol name is static C string.
        let set_sym = unsafe { libc::dlsym(handle, c"DisplayServicesSetBrightness".as_ptr()) };
        if set_sym.is_null() {
            return Err(format!(
                "DisplayServicesSetBrightness symbol missing: {}",
                dlerror_string()
            ));
        }

        // SAFETY: Verified signatures `int DisplayServicesGetBrightness(CGDirectDisplayID, float*)`
        // and `int DisplayServicesSetBrightness(CGDirectDisplayID, float)`.
        let get = unsafe {
            std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn(u32, *mut f32) -> i32>(
                get_sym,
            )
        };
        let set = unsafe {
            std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn(u32, f32) -> i32>(set_sym)
        };
        Ok(DisplayServicesFns { get, set })
    }

    fn builtin_display_id() -> Option<u32> {
        let mut displays = [0u32; 16];
        let mut count: u32 = 0;
        // SAFETY: `displays` has capacity 16.
        let rc = unsafe { CGGetOnlineDisplayList(16, displays.as_mut_ptr(), &mut count) };
        if rc == 0 {
            let n = (count as usize).min(displays.len());
            for &id in &displays[..n] {
                // SAFETY: `id` is an online CGDirectDisplayID.
                if unsafe { CGDisplayIsBuiltin(id) } != 0 {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Live macOS display dimmer backed by `DisplayServices.framework` + IOKit.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct DisplayServicesDimmer;

    impl DisplayServicesDimmer {
        pub const fn new() -> Self {
            Self
        }
    }

    impl DisplayDimming for DisplayServicesDimmer {
        fn is_supported(&self) -> bool {
            read_macos_product_version()
                .ok()
                .and_then(|v| parse_macos_major(&v))
                .is_some_and(is_measured_macos_major)
        }

        fn has_builtin_display(&self) -> bool {
            self.is_supported() && builtin_display_id().is_some()
        }

        fn get_brightness(&self) -> Result<f32, String> {
            let fns = DISPLAY_SERVICES
                .get_or_init(resolve_display_services)
                .as_ref()
                .map_err(Clone::clone)?;
            let id = builtin_display_id()
                .ok_or_else(|| "No online built-in display found".to_string())?;
            let mut value: f32 = 0.0;
            // SAFETY: `value` is a valid mutable f32 pointer.
            let rc = unsafe { (fns.get)(id, &mut value) };
            if rc == 0 {
                Ok(value)
            } else {
                Err(format!(
                    "DisplayServicesGetBrightness failed for display {id} with status {rc}"
                ))
            }
        }

        fn set_brightness(&self, level: f32) -> Result<(), String> {
            let fns = DISPLAY_SERVICES
                .get_or_init(resolve_display_services)
                .as_ref()
                .map_err(Clone::clone)?;
            let id = builtin_display_id()
                .ok_or_else(|| "No online built-in display found".to_string())?;
            let clamped = level.clamp(0.0, 1.0);
            // SAFETY: `fns.set` takes `(CGDirectDisplayID, float)`.
            let rc = unsafe { (fns.set)(id, clamped) };
            if rc == 0 {
                Ok(())
            } else {
                Err(format!(
                    "DisplayServicesSetBrightness({clamped}) failed for display {id} with status {rc}"
                ))
            }
        }

        fn request_display_sleep(&self) -> Result<(), String> {
            // SAFETY: `IOServiceMatching` consumes the C string and returns a CFMutableDictionary
            // consumed by `IOServiceGetMatchingServices`.
            let matching = unsafe { IOServiceMatching(c"IODisplayWrangler".as_ptr()) };
            if matching.is_null() {
                return Err("IOServiceMatching(IODisplayWrangler) returned null".into());
            }
            let mut iter: u32 = 0;
            // SAFETY: `matching` ownership transfers to `IOServiceGetMatchingServices`.
            let rc = unsafe { IOServiceGetMatchingServices(0, matching, &mut iter) };
            if rc != 0 {
                return Err(format!("IODisplayWrangler lookup failed: {rc}"));
            }
            // SAFETY: `iter` is a valid io_iterator_t.
            let entry = unsafe { IOIteratorNext(iter) };
            // SAFETY: release iterator immediately after taking first entry.
            unsafe { IOObjectRelease(iter) };
            if entry == 0 {
                return Err("IODisplayWrangler service not found on this Mac".into());
            }
            let key = cf_string("IORequestIdle");
            if key.is_null() {
                unsafe { IOObjectRelease(entry) };
                return Err("Could not allocate CFString for IORequestIdle".into());
            }
            // SAFETY: `entry`, `key`, and `kCFBooleanTrue` are valid IOKit/CF objects.
            let set_rc = unsafe { IORegistryEntrySetCFProperty(entry, key, kCFBooleanTrue) };
            // SAFETY: `key` and `entry` are owned locally.
            unsafe {
                CFRelease(key);
                IOObjectRelease(entry);
            }
            if set_rc == 0 {
                Ok(())
            } else {
                Err(format!("IORequestIdle failed with kern_return {set_rc}"))
            }
        }

        fn wake_display(&self) -> Result<(), String> {
            let name = cf_string("Waylode Awake display restore");
            if name.is_null() {
                return Err("Could not allocate assertion name CFString".into());
            }
            let mut assertion_id: u32 = 0;
            // SAFETY: `name` is a valid CFStringRef and `assertion_id` is a valid out pointer.
            let rc = unsafe {
                IOPMAssertionDeclareUserActivity(name, K_IOPM_USER_ACTIVE_LOCAL, &mut assertion_id)
            };
            // SAFETY: `name` was created with `CFStringCreateWithBytes`.
            unsafe { CFRelease(name) };
            if rc == 0 {
                Ok(())
            } else {
                Err(format!(
                    "IOPMAssertionDeclareUserActivity failed with kern_return {rc}"
                ))
            }
        }
    }

    static CORE_BRIGHTNESS_READY: OnceLock<Result<(), String>> = OnceLock::new();

    fn ensure_keyboard_brightness_client_verified() -> Result<&'static AnyClass, String> {
        CORE_BRIGHTNESS_READY
            .get_or_init(|| {
                let path_c = CString::new(CORE_BRIGHTNESS_PATH)
                    .map_err(|_| "CoreBrightness path contains NUL".to_string())?;
                // SAFETY: lazy load of CoreBrightness.framework kept resident.
                let handle =
                    unsafe { libc::dlopen(path_c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
                if handle.is_null() {
                    return Err(format!(
                        "Could not load CoreBrightness.framework: {}",
                        dlerror_string()
                    ));
                }
                let cls = AnyClass::get(c"KeyboardBrightnessClient").ok_or_else(|| {
                    "CoreBrightness KeyboardBrightnessClient class is unavailable".to_string()
                })?;

                let check = |sel_name: &'static str,
                             sel: objc2::runtime::Sel|
                 -> Result<(&'static str, String), String> {
                    let method = cls.instance_method(sel).ok_or_else(|| {
                        format!("KeyboardBrightnessClient missing method {sel_name}")
                    })?;
                    // SAFETY: `method` is a valid non-null runtime Method pointer.
                    let raw_enc = unsafe { objc2::ffi::method_getTypeEncoding(method as *const _) };
                    if raw_enc.is_null() {
                        return Err(format!(
                            "KeyboardBrightnessClient {sel_name} returned null type encoding"
                        ));
                    }
                    // SAFETY: `method_getTypeEncoding` returns a NUL-terminated C string.
                    let enc = unsafe { CStr::from_ptr(raw_enc) }.to_str().map_err(|_| {
                        format!("KeyboardBrightnessClient {sel_name} encoding is not UTF-8")
                    })?;
                    Ok((sel_name, enc.to_owned()))
                };

                let pairs = [
                    check("brightnessForKeyboard:", sel!(brightnessForKeyboard:))?,
                    check(
                        "setBrightness:forKeyboard:",
                        sel!(setBrightness:forKeyboard:),
                    )?,
                    check(
                        "isAutoBrightnessEnabledForKeyboard:",
                        sel!(isAutoBrightnessEnabledForKeyboard:),
                    )?,
                    check("isKeyboardBuiltIn:", sel!(isKeyboardBuiltIn:))?,
                ];
                let refs: Vec<(&str, &str)> = pairs.iter().map(|(n, e)| (*n, e.as_str())).collect();
                validate_keyboard_client_encodings(&refs)
            })
            .as_ref()
            .map_err(Clone::clone)?;

        AnyClass::get(c"KeyboardBrightnessClient")
            .ok_or_else(|| "KeyboardBrightnessClient class disappeared".to_string())
    }

    fn with_keyboard_client<T>(
        f: impl FnOnce(&AnyObject, u64) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let cls = ensure_keyboard_brightness_client_verified()?;
        autoreleasepool(|_| {
            // SAFETY: `KeyboardBrightnessClient` method encodings were verified above
            // before calling `alloc`/`init`.
            let client: Option<Retained<AnyObject>> = unsafe {
                let raw: objc2::rc::Allocated<AnyObject> = msg_send![cls, alloc];
                msg_send![raw, init]
            };
            let Some(client) = client else {
                return Err("Could not instantiate KeyboardBrightnessClient".into());
            };
            // Determine built-in keyboard ID if `copyKeyboardBacklightIDs` is available.
            let mut kb_id: u64 = 1;
            let has_copy: Bool =
                unsafe { msg_send![&*client, respondsToSelector: sel!(copyKeyboardBacklightIDs)] };
            if has_copy.as_bool() {
                let ids: Option<Retained<NSArray<NSNumber>>> =
                    unsafe { msg_send![&*client, copyKeyboardBacklightIDs] };
                if let Some(ids) = ids {
                    if ids.is_empty() {
                        return Ok(None);
                    }
                    let mut chosen: Option<u64> = None;
                    for num in ids.iter() {
                        let candidate = num.as_u64();
                        let built_in: Bool =
                            unsafe { msg_send![&*client, isKeyboardBuiltIn: candidate] };
                        if built_in.as_bool() {
                            chosen = Some(candidate);
                            break;
                        }
                    }
                    kb_id = chosen
                        .unwrap_or_else(|| ids.firstObject().map(|n| n.as_u64()).unwrap_or(1));
                }
            }
            f(&client, kb_id).map(Some)
        })
    }

    /// Live macOS keyboard backlight controller backed by `CoreBrightness.framework`.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CoreBrightnessKeyboardBacklight;

    impl CoreBrightnessKeyboardBacklight {
        pub const fn new() -> Self {
            Self
        }
    }

    impl KeyboardBacklighting for CoreBrightnessKeyboardBacklight {
        fn is_supported(&self) -> bool {
            ensure_keyboard_brightness_client_verified().is_ok()
        }

        fn get_brightness(&self) -> Result<Option<f32>, String> {
            with_keyboard_client(|client, kb_id| {
                // SAFETY: `brightnessForKeyboard:` verified as `f@:Q`.
                let val: f32 = unsafe { msg_send![client, brightnessForKeyboard: kb_id] };
                Ok(val)
            })
        }

        fn set_brightness(&self, level: f32) -> Result<(), String> {
            let clamped = level.clamp(0.0, 1.0);
            let res = with_keyboard_client(|client, kb_id| {
                // SAFETY: `setBrightness:forKeyboard:` verified as `B@:fQ` or `c@:fQ`.
                let ok: Bool =
                    unsafe { msg_send![client, setBrightness: clamped, forKeyboard: kb_id] };
                if ok.as_bool() {
                    Ok(())
                } else {
                    Err(format!(
                        "KeyboardBrightnessClient setBrightness:{clamped} forKeyboard:{kb_id} returned NO"
                    ))
                }
            })?;
            match res {
                Some(()) | None => Ok(()),
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{CoreBrightnessKeyboardBacklight, DisplayServicesDimmer};

#[cfg(target_os = "macos")]
pub type PlatformDisplayDimmer = DisplayServicesDimmer;
#[cfg(target_os = "macos")]
pub type PlatformKeyboardBacklight = CoreBrightnessKeyboardBacklight;

#[cfg(not(target_os = "macos"))]
pub type PlatformDisplayDimmer = NoopDisplayDimmer;
#[cfg(not(target_os = "macos"))]
pub type PlatformKeyboardBacklight = NoopKeyboardBacklight;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeDisplay {
        brightness: Mutex<f32>,
        refuse_set: Mutex<bool>,
        sleep_calls: Mutex<usize>,
        wake_calls: Mutex<usize>,
    }

    impl FakeDisplay {
        fn new(level: f32) -> Self {
            Self {
                brightness: Mutex::new(level),
                refuse_set: Mutex::new(false),
                sleep_calls: Mutex::new(0),
                wake_calls: Mutex::new(0),
            }
        }
    }

    impl DisplayDimming for FakeDisplay {
        fn is_supported(&self) -> bool {
            true
        }

        fn get_brightness(&self) -> Result<f32, String> {
            Ok(*self.brightness.lock().unwrap())
        }

        fn set_brightness(&self, level: f32) -> Result<(), String> {
            if *self.refuse_set.lock().unwrap() {
                return Err("WindowServer refused".into());
            }
            *self.brightness.lock().unwrap() = level;
            Ok(())
        }

        fn request_display_sleep(&self) -> Result<(), String> {
            *self.sleep_calls.lock().unwrap() += 1;
            Ok(())
        }

        fn wake_display(&self) -> Result<(), String> {
            *self.wake_calls.lock().unwrap() += 1;
            Ok(())
        }
    }

    struct FakeKeyboard {
        brightness: Mutex<Option<f32>>,
        refuse_set: Mutex<bool>,
    }

    impl FakeKeyboard {
        fn new(level: Option<f32>) -> Self {
            Self {
                brightness: Mutex::new(level),
                refuse_set: Mutex::new(false),
            }
        }
    }

    impl KeyboardBacklighting for FakeKeyboard {
        fn is_supported(&self) -> bool {
            true
        }

        fn get_brightness(&self) -> Result<Option<f32>, String> {
            Ok(*self.brightness.lock().unwrap())
        }

        fn set_brightness(&self, level: f32) -> Result<(), String> {
            if *self.refuse_set.lock().unwrap() {
                return Err("CoreBrightness refused".into());
            }
            *self.brightness.lock().unwrap() = Some(level);
            Ok(())
        }
    }

    #[test]
    fn macos_major_version_gate_allows_only_measured_majors() {
        assert_eq!(parse_macos_major("27.2.1"), Some(27));
        assert_eq!(parse_macos_major("14.6"), Some(14));
        assert_eq!(parse_macos_major("15.0"), Some(15));
        assert_eq!(parse_macos_major(""), None);

        for major in [14, 15, 26, 27] {
            assert!(check_measured_macos_major(major).is_ok());
        }
        for unmeasured in [12, 13, 16, 25, 28] {
            let err = check_measured_macos_major(unmeasured).unwrap_err();
            assert!(err.contains("unmeasured macOS major version"));
        }
    }

    #[test]
    fn objc_type_encoding_gate_accepts_arm64_and_intel_bool_encodings() {
        let arm64 = [
            ("brightnessForKeyboard:", "f24@0:8Q16"),
            ("setBrightness:forKeyboard:", "B28@0:8f16Q20"),
            ("isAutoBrightnessEnabledForKeyboard:", "B24@0:8Q16"),
            ("isKeyboardBuiltIn:", "B24@0:8Q16"),
        ];
        assert!(validate_keyboard_client_encodings(&arm64).is_ok());

        let intel = [
            ("brightnessForKeyboard:", "f24@0:8Q16"),
            ("setBrightness:forKeyboard:", "c28@0:8f16Q20"),
            ("isAutoBrightnessEnabledForKeyboard:", "c24@0:8Q16"),
            ("isKeyboardBuiltIn:", "c24@0:8Q16"),
        ];
        assert!(validate_keyboard_client_encodings(&intel).is_ok());

        let bad_return = [
            ("brightnessForKeyboard:", "d24@0:8Q16"),
            ("setBrightness:forKeyboard:", "B28@0:8f16Q20"),
            ("isAutoBrightnessEnabledForKeyboard:", "B24@0:8Q16"),
            ("isKeyboardBuiltIn:", "B24@0:8Q16"),
        ];
        assert!(validate_keyboard_client_encodings(&bad_return).is_err());

        let bad_bool = [
            ("brightnessForKeyboard:", "f24@0:8Q16"),
            ("setBrightness:forKeyboard:", "B28@0:8f16Q20"),
            ("isAutoBrightnessEnabledForKeyboard:", "v24@0:8Q16"),
            ("isKeyboardBuiltIn:", "B24@0:8Q16"),
        ];
        assert!(validate_keyboard_client_encodings(&bad_bool).is_err());
    }

    #[test]
    fn brightness_sampler_30s_sampling_pre_lpm_dim_restore_and_2s_reassert() {
        let display = FakeDisplay::new(0.75);
        let keyboard = FakeKeyboard::new(Some(0.5));
        let mut sampler = BrightnessSampler::new();
        let t0 = Instant::now();

        sampler.sample_open_lid(t0, true, &display, &keyboard);
        assert_eq!(sampler.last_open_display, Some(0.75));
        assert_eq!(sampler.last_open_keyboard, Some(0.5));

        // Within 30s, sampling is skipped.
        *display.brightness.lock().unwrap() = 0.6;
        sampler.sample_open_lid(t0 + Duration::from_secs(10), true, &display, &keyboard);
        assert_eq!(sampler.last_open_display, Some(0.75));

        // Pre-LPM capture updates immediately while open.
        sampler.capture_pre_lpm(true, &display, &keyboard);
        assert_eq!(sampler.last_open_display, Some(0.6));

        // Lid close dims to 0 and records baseline.
        let dim = sampler.dim_on_lid_close(&display, &keyboard);
        assert_eq!(dim.saved_display_brightness, Some(0.6));
        assert_eq!(dim.saved_keyboard_brightness, Some(0.5));
        assert_eq!(display.get_brightness().unwrap(), 0.0);
        assert_eq!(keyboard.get_brightness().unwrap(), Some(0.0));
        assert_eq!(*display.sleep_calls.lock().unwrap(), 1);

        // Lid open restores and schedules 2s reassert.
        let t_wake = t0 + Duration::from_secs(60);
        let restore = sampler.restore_on_wake(t_wake, &display, &keyboard);
        assert!(restore.display_restored);
        assert!(restore.keyboard_restored);
        assert!(!restore.display_restore_refused);
        assert_eq!(*display.wake_calls.lock().unwrap(), 1);
        assert_eq!(display.get_brightness().unwrap(), 0.6);

        // Simulate macOS overwriting brightness at +1s.
        *display.brightness.lock().unwrap() = 0.3;
        assert!(sampler
            .reassert_if_due(t_wake + Duration::from_secs(1), &display, &keyboard)
            .is_none());

        // At +2s, reassert puts 0.6 back and clears timer.
        let reassert = sampler
            .reassert_if_due(t_wake + Duration::from_secs(2), &display, &keyboard)
            .unwrap();
        assert!(reassert.display_restored);
        assert_eq!(display.get_brightness().unwrap(), 0.6);
        assert!(sampler
            .reassert_if_due(t_wake + Duration::from_secs(5), &display, &keyboard)
            .is_none());
    }

    #[test]
    fn brightness_sampler_records_refused_restore_without_panicking() {
        let display = FakeDisplay::new(0.8);
        let keyboard = FakeKeyboard::new(Some(0.4));
        let mut sampler = BrightnessSampler::new();
        let t0 = Instant::now();

        sampler.dim_on_lid_close(&display, &keyboard);
        *display.refuse_set.lock().unwrap() = true;
        *keyboard.refuse_set.lock().unwrap() = true;

        let restore = sampler.restore_on_wake(t0 + Duration::from_secs(5), &display, &keyboard);
        assert!(restore.display_restore_refused);
        assert!(restore.keyboard_restore_refused);
        assert!(sampler.display_restore_refused);
        assert!(sampler.keyboard_restore_refused);
        assert_eq!(restore.warnings.len(), 2);
    }
}
