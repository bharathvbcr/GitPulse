// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lid clamshell state, external display detection, 2 s debounce state machine,
//! and explicit closed-lid system sleep (`IOPMSleepSystem`).

pub use super::model::LidReading;
use std::time::{Duration, Instant};

/// Standard debounce window before committing a lid or display-loss transition.
pub const LID_DEBOUNCE: Duration = Duration::from_secs(2);

/// CoreGraphics sentinel for unknown/virtual/headless display vendors (`'unkn'`).
pub const K_DISPLAY_VENDOR_ID_UNKNOWN: u32 = 0x756e_6b6e;

/// Debounced state transition emitted by [`LidStateMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidTransition {
    /// Clamshell closed (`at_desk = true` when an external display is connected).
    Closed { at_desk: bool },
    /// Clamshell closed while CoreGraphics could not enumerate displays.
    ClosedDisplaysUnknown,
    /// Lid remained closed while external display(s) were disconnected (`ClosedAtDesk -> Closed`).
    ClosedByDisplayLoss,
    /// External display was connected while lid remained closed (`Closed -> ClosedAtDesk`).
    DockedWhileClosed,
    /// Clamshell opened.
    Opened,
}

/// Pure classification of raw IOKit clamshell bit + external display count.
pub fn classify_lid_reading(
    clamshell_closed: bool,
    online_external_displays: Option<usize>,
) -> LidReading {
    if !clamshell_closed {
        return LidReading::Open;
    }
    match online_external_displays {
        Some(0) => LidReading::Closed,
        Some(_) => LidReading::ClosedAtDesk,
        None => LidReading::ClosedDisplaysUnknown,
    }
}

/// Pure debounced lid/docking state machine.
#[derive(Debug, Clone)]
pub struct LidStateMachine {
    debounce: Duration,
    stable: LidReading,
    pending: Option<(LidReading, Instant)>,
    at_desk_since_open: bool,
    closed_by_display_loss: bool,
}

impl Default for LidStateMachine {
    fn default() -> Self {
        Self::new(LidReading::Open, LID_DEBOUNCE)
    }
}

impl LidStateMachine {
    pub fn new(initial: LidReading, debounce: Duration) -> Self {
        Self {
            debounce,
            stable: initial,
            pending: None,
            at_desk_since_open: initial == LidReading::ClosedAtDesk,
            closed_by_display_loss: false,
        }
    }

    pub fn stable(&self) -> LidReading {
        self.stable
    }

    pub fn at_desk_since_open(&self) -> bool {
        self.at_desk_since_open
    }

    pub fn closed_by_display_loss(&self) -> bool {
        self.closed_by_display_loss
    }

    /// Observes a raw [`LidReading`] at `now`. Returns `Some(transition)` only
    /// after `reading` remains stable across the `debounce` window.
    pub fn observe(&mut self, now: Instant, reading: LidReading) -> Option<LidTransition> {
        if reading == self.stable {
            self.pending = None;
            return None;
        }
        match self.pending {
            Some((pending_reading, since)) if pending_reading == reading => {
                if now.saturating_duration_since(since) < self.debounce {
                    return None;
                }
            }
            _ => {
                self.pending = Some((reading, now));
                if !self.debounce.is_zero() {
                    return None;
                }
            }
        }

        let prev = self.stable;
        self.stable = reading;
        self.pending = None;

        let transition = match (prev, reading) {
            (_, LidReading::Open) => {
                self.at_desk_since_open = false;
                self.closed_by_display_loss = false;
                LidTransition::Opened
            }
            (LidReading::Open, LidReading::ClosedAtDesk) => {
                self.at_desk_since_open = true;
                self.closed_by_display_loss = false;
                LidTransition::Closed { at_desk: true }
            }
            (LidReading::Open, LidReading::Closed) => {
                self.at_desk_since_open = false;
                self.closed_by_display_loss = false;
                LidTransition::Closed { at_desk: false }
            }
            (LidReading::Open, LidReading::ClosedDisplaysUnknown) => {
                self.closed_by_display_loss = false;
                LidTransition::ClosedDisplaysUnknown
            }
            (LidReading::ClosedAtDesk, LidReading::Closed)
            | (LidReading::ClosedDisplaysUnknown, LidReading::Closed) => {
                self.closed_by_display_loss = true;
                LidTransition::ClosedByDisplayLoss
            }
            (LidReading::Closed, LidReading::ClosedAtDesk)
            | (LidReading::ClosedDisplaysUnknown, LidReading::ClosedAtDesk) => {
                self.at_desk_since_open = true;
                self.closed_by_display_loss = false;
                LidTransition::DockedWhileClosed
            }
            (LidReading::Closed | LidReading::ClosedAtDesk, LidReading::ClosedDisplaysUnknown) => {
                LidTransition::ClosedDisplaysUnknown
            }
            // Same-state cases handled above.
            (LidReading::Closed, LidReading::Closed)
            | (LidReading::ClosedAtDesk, LidReading::ClosedAtDesk)
            | (LidReading::ClosedDisplaysUnknown, LidReading::ClosedDisplaysUnknown) => {
                return None;
            }
        };
        Some(transition)
    }
}

/// Bounded retry loop for explicit closed-lid system sleep, aborting cleanly if
/// `is_cancelled` turns true (for example if the user reopens the lid).
pub fn sleep_closed_lid_with_cancel(
    attempts: usize,
    delay: Duration,
    mut is_cancelled: impl FnMut() -> bool,
    mut try_sleep: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let attempts = attempts.max(1);
    let mut last_err = String::new();
    for idx in 0..attempts {
        if is_cancelled() {
            return Ok(());
        }
        match try_sleep() {
            Ok(()) => return Ok(()),
            Err(err) => {
                log::warn!(
                    target: "awake",
                    "closed-lid sleep attempt {}/{attempts} failed: {err}",
                    idx + 1
                );
                last_err = err;
                if idx + 1 < attempts && !delay.is_zero() {
                    let step = Duration::from_millis(100);
                    let mut remaining = delay;
                    while !remaining.is_zero() {
                        if is_cancelled() {
                            return Ok(());
                        }
                        let chunk = remaining.min(step);
                        std::thread::sleep(chunk);
                        remaining = remaining.saturating_sub(chunk);
                    }
                }
            }
        }
    }
    if is_cancelled() {
        return Ok(());
    }
    Err(format!(
        "closed-lid sleep failed after {attempts} attempt(s): {last_err}"
    ))
}

/// Bounded retry loop for explicit closed-lid system sleep.
pub fn sleep_closed_lid_with(
    attempts: usize,
    delay: Duration,
    try_sleep: impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    sleep_closed_lid_with_cancel(attempts, delay, || false, try_sleep)
}

/// Live macOS clamshell + CoreGraphics display sensor and `IOPMSleepSystem` trigger.
#[cfg(target_os = "macos")]
pub mod mac {
    use super::*;
    use std::ffi::c_void;
    use std::sync::Arc;

    type CFTypeRef = *const c_void;
    type CFIndex = libc::c_long;
    type CFTypeID = libc::c_ulong;
    type CGDirectDisplayID = u32;
    type IONotificationPortRef = *mut c_void;
    type CFRunLoopRef = *mut c_void;
    type CFRunLoopSourceRef = *const c_void;
    type CGDisplayReconfigurationCallBack =
        unsafe extern "C" fn(display: CGDirectDisplayID, flags: u32, user_info: *mut c_void);
    type IOServiceInterestCallback = unsafe extern "C" fn(
        refcon: *mut c_void,
        service: u32,
        message_type: u32,
        message_argument: *mut c_void,
    );

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const libc::c_char) -> *mut c_void;
        fn IOServiceGetMatchingServices(
            main_port: libc::mach_port_t,
            matching: *const c_void,
            existing: *mut u32,
        ) -> libc::kern_return_t;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IORegistryEntryCreateCFProperty(
            entry: u32,
            key: CFTypeRef,
            allocator: CFTypeRef,
            options: u32,
        ) -> CFTypeRef;
        fn IOObjectRelease(object: u32) -> libc::kern_return_t;
        fn IOPMFindPowerManagement(master_port: libc::mach_port_t) -> u32;
        fn IOPMSleepSystem(connect: u32) -> libc::kern_return_t;
        fn IOServiceClose(connect: u32) -> libc::kern_return_t;
        fn IONotificationPortCreate(main_port: libc::mach_port_t) -> IONotificationPortRef;
        fn IONotificationPortDestroy(notify: IONotificationPortRef);
        fn IONotificationPortGetRunLoopSource(notify: IONotificationPortRef) -> CFRunLoopSourceRef;
        fn IOServiceAddInterestNotification(
            notify_port: IONotificationPortRef,
            service: u32,
            interest_type: *const libc::c_char,
            callback: IOServiceInterestCallback,
            ref_con: *mut c_void,
            notification: *mut u32,
        ) -> libc::kern_return_t;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: CFTypeRef;
        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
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
        fn CFRunLoopGetCurrent() -> CFRunLoopRef;
        fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFTypeRef);
        fn CFRunLoopRun();
        fn CFRunLoopStop(rl: CFRunLoopRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetOnlineDisplayList(
            max_displays: u32,
            online_displays: *mut CGDirectDisplayID,
            display_count: *mut u32,
        ) -> i32;
        fn CGDisplayIsBuiltin(display: CGDirectDisplayID) -> u32;
        fn CGDisplayVendorNumber(display: CGDirectDisplayID) -> u32;
        fn CGDisplayRegisterReconfigurationCallback(
            callback: CGDisplayReconfigurationCallBack,
            user_info: *mut c_void,
        ) -> i32;
        fn CGDisplayRemoveReconfigurationCallback(
            callback: CGDisplayReconfigurationCallBack,
            user_info: *mut c_void,
        ) -> i32;
    }

    struct OwnedCf(CFTypeRef);
    impl Drop for OwnedCf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    struct OwnedIo(u32);
    impl Drop for OwnedIo {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe { IOObjectRelease(self.0) };
            }
        }
    }

    /// Reads `IOPMrootDomain`'s `AppleClamshellState`.
    pub fn read_clamshell_closed() -> Option<bool> {
        let matching = unsafe { IOServiceMatching(c"IOPMrootDomain".as_ptr()) };
        if matching.is_null() {
            return None;
        }
        let mut raw_iter: u32 = 0;
        let kr = unsafe { IOServiceGetMatchingServices(0, matching.cast(), &mut raw_iter) };
        if kr != libc::KERN_SUCCESS {
            return None;
        }
        let iter = OwnedIo(raw_iter);
        let entry_raw = unsafe { IOIteratorNext(iter.0) };
        if entry_raw == 0 {
            return None;
        }
        let entry = OwnedIo(entry_raw);
        let key = OwnedCf(unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                b"AppleClamshellState".as_ptr(),
                "AppleClamshellState".len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        });
        if key.0.is_null() {
            return None;
        }
        let prop = OwnedCf(unsafe {
            IORegistryEntryCreateCFProperty(entry.0, key.0, std::ptr::null(), 0)
        });
        if prop.0.is_null() || unsafe { CFGetTypeID(prop.0) != CFBooleanGetTypeID() } {
            return None;
        }
        Some(unsafe { CFBooleanGetValue(prop.0) })
    }

    /// Counts online non-builtin displays, excluding unknown/virtual vendor
    /// `kDisplayVendorIDUnknown` (`0x756e6b6e`).
    pub fn count_online_external_displays() -> Option<usize> {
        let mut ids = [0u32; 32];
        let mut count: u32 = 0;
        let rc = unsafe { CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if rc != 0 {
            return None;
        }
        let used = (count as usize).min(ids.len());
        let external = ids[..used]
            .iter()
            .copied()
            .filter(|&id| {
                let builtin = unsafe { CGDisplayIsBuiltin(id) } != 0;
                let vendor = unsafe { CGDisplayVendorNumber(id) };
                !builtin && vendor != K_DISPLAY_VENDOR_ID_UNKNOWN
            })
            .count();
        Some(external)
    }

    /// Samples current [`LidReading`] from IOKit + CoreGraphics.
    pub fn read_lid_state() -> Option<LidReading> {
        let closed = read_clamshell_closed()?;
        let external = count_online_external_displays();
        Some(classify_lid_reading(closed, external))
    }

    /// Triggers explicit closed-lid system sleep via `IOPMFindPowerManagement` +
    /// `IOPMSleepSystem`.
    pub struct ClosedLidSleep;

    impl ClosedLidSleep {
        pub fn sleep_once() -> Result<(), String> {
            let conn = unsafe { IOPMFindPowerManagement(0) };
            if conn == 0 {
                return Err("IOPMFindPowerManagement returned null connection".into());
            }
            let kr = unsafe { IOPMSleepSystem(conn) };
            let _ = unsafe { IOServiceClose(conn) };
            if kr == libc::KERN_SUCCESS {
                Ok(())
            } else {
                Err(format!("IOPMSleepSystem failed: kr={kr}"))
            }
        }

        pub fn sleep_with_retry() -> Result<(), String> {
            sleep_closed_lid_with_cancel(
                3,
                Duration::from_secs(3),
                || read_clamshell_closed() == Some(false),
                Self::sleep_once,
            )
        }
    }

    unsafe extern "C" fn on_root_domain_interest(
        refcon: *mut c_void,
        _service: u32,
        _message_type: u32,
        _message_argument: *mut c_void,
    ) {
        if refcon.is_null() {
            return;
        }
        let cb = &*(refcon as *const Arc<dyn Fn() + Send + Sync>);
        cb();
    }

    /// RAII IOKit interest notification watcher on `IOPMrootDomain` (`IOGeneralInterest`)
    /// so lid/clamshell changes wake the monitor loop without waiting for the next 2 s poll.
    pub struct RootDomainInterestWatcher {
        run_loop_raw: usize,
        thread: Option<std::thread::JoinHandle<()>>,
        ctx: *mut Arc<dyn Fn() + Send + Sync>,
    }

    // SAFETY: `run_loop_raw` stores a CFRetain'd `CFRunLoopRef` stopped & released in `Drop`;
    // `ctx` is read on the watcher thread and only freed after `thread.join()`.
    unsafe impl Send for RootDomainInterestWatcher {}

    impl RootDomainInterestWatcher {
        pub fn register(on_change: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
            let matching = unsafe { IOServiceMatching(c"IOPMrootDomain".as_ptr()) };
            if matching.is_null() {
                return Err("IOServiceMatching(IOPMrootDomain) returned null".into());
            }
            let mut raw_iter: u32 = 0;
            let kr = unsafe { IOServiceGetMatchingServices(0, matching.cast(), &mut raw_iter) };
            if kr != libc::KERN_SUCCESS {
                return Err(format!("IOPMrootDomain lookup failed: {kr}"));
            }
            let iter = OwnedIo(raw_iter);
            let service_raw = unsafe { IOIteratorNext(iter.0) };
            if service_raw == 0 {
                return Err("IOPMrootDomain service not found".into());
            }

            let ctx = Box::into_raw(Box::new(on_change));
            let ctx_addr = ctx as usize;
            let (tx, rx) = std::sync::mpsc::sync_channel::<Result<usize, String>>(1);

            // Supervised: a panic is recorded in Diagnostics instead of lost;
            // the dropped sender then reports the watcher as gone below.
            let thread = crate::supervisor::spawn_once(
                "waylode-awake-lid-io",
                "Keep Awake lid watcher",
                move || {
                    let service = OwnedIo(service_raw);
                    let port = unsafe { IONotificationPortCreate(0) };
                    if port.is_null() {
                        let _ = tx.send(Err("IONotificationPortCreate returned null".into()));
                        return;
                    }
                    let mut notif_raw: u32 = 0;
                    let kr = unsafe {
                        IOServiceAddInterestNotification(
                            port,
                            service.0,
                            c"IOGeneralInterest".as_ptr(),
                            on_root_domain_interest,
                            ctx_addr as *mut c_void,
                            &mut notif_raw,
                        )
                    };
                    if kr != libc::KERN_SUCCESS {
                        unsafe { IONotificationPortDestroy(port) };
                        let _ = tx.send(Err(format!(
                            "IOServiceAddInterestNotification failed: {kr}"
                        )));
                        return;
                    }
                    let _notif = OwnedIo(notif_raw);
                    let source = unsafe { IONotificationPortGetRunLoopSource(port) };
                    let rl = unsafe { CFRunLoopGetCurrent() };
                    if source.is_null() || rl.is_null() {
                        unsafe { IONotificationPortDestroy(port) };
                        let _ = tx.send(Err("CFRunLoop/IONotification source unavailable".into()));
                        return;
                    }
                    unsafe {
                        CFRetain(rl.cast());
                        CFRunLoopAddSource(rl, source, kCFRunLoopDefaultMode);
                    }
                    let _ = tx.send(Ok(rl as usize));
                    unsafe {
                        CFRunLoopRun();
                        IONotificationPortDestroy(port);
                    }
                },
            )
            .map_err(|e| {
                unsafe {
                    let _ = IOObjectRelease(service_raw);
                    drop(Box::from_raw(ctx));
                }
                format!("spawn lid interest thread: {e}")
            })?;

            match rx.recv() {
                Ok(Ok(run_loop_raw)) => Ok(Self {
                    run_loop_raw,
                    thread: Some(thread),
                    ctx,
                }),
                Ok(Err(err)) => {
                    let _ = thread.join();
                    unsafe { drop(Box::from_raw(ctx)) };
                    Err(err)
                }
                Err(_) => {
                    let _ = thread.join();
                    unsafe { drop(Box::from_raw(ctx)) };
                    Err("lid interest watcher thread exited unexpectedly".into())
                }
            }
        }
    }

    impl Drop for RootDomainInterestWatcher {
        fn drop(&mut self) {
            if self.run_loop_raw != 0 {
                let rl = self.run_loop_raw as CFRunLoopRef;
                unsafe { CFRunLoopStop(rl) };
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            if self.run_loop_raw != 0 {
                unsafe { CFRelease((self.run_loop_raw as CFTypeRef).cast()) };
            }
            unsafe {
                drop(Box::from_raw(self.ctx));
            }
        }
    }

    /// RAII CoreGraphics display reconfiguration callback registration.
    pub struct DisplayReconfigWatcher {
        ctx: *mut Arc<dyn Fn() + Send + Sync>,
    }

    // SAFETY: `ctx` is an owned heap pointer unregistered in `Drop`.
    unsafe impl Send for DisplayReconfigWatcher {}

    unsafe extern "C" fn on_reconfig(
        _display: CGDirectDisplayID,
        _flags: u32,
        user_info: *mut c_void,
    ) {
        if user_info.is_null() {
            return;
        }
        let cb = &*(user_info as *const Arc<dyn Fn() + Send + Sync>);
        cb();
    }

    impl DisplayReconfigWatcher {
        pub fn register(on_change: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
            let ctx = Box::into_raw(Box::new(on_change));
            let rc = unsafe { CGDisplayRegisterReconfigurationCallback(on_reconfig, ctx.cast()) };
            if rc != 0 {
                unsafe { drop(Box::from_raw(ctx)) };
                return Err(format!(
                    "CGDisplayRegisterReconfigurationCallback failed: {rc}"
                ));
            }
            Ok(Self { ctx })
        }
    }

    impl Drop for DisplayReconfigWatcher {
        fn drop(&mut self) {
            unsafe {
                let _ = CGDisplayRemoveReconfigurationCallback(on_reconfig, self.ctx.cast());
                drop(Box::from_raw(self.ctx));
            }
        }
    }
}

/// Non-macOS clean fallback for reading lid state.
#[cfg(not(target_os = "macos"))]
pub fn read_lid_state() -> Option<LidReading> {
    None
}

/// Non-macOS clean fallback for closed-lid sleep.
#[cfg(not(target_os = "macos"))]
pub struct ClosedLidSleep;

#[cfg(not(target_os = "macos"))]
impl ClosedLidSleep {
    pub fn sleep_with_retry() -> Result<(), String> {
        Err("closed-lid sleep is unsupported on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_lid_reading_distinguishes_open_desk_closed_and_unknown() {
        assert_eq!(classify_lid_reading(false, Some(0)), LidReading::Open);
        assert_eq!(classify_lid_reading(false, Some(2)), LidReading::Open);
        assert_eq!(
            classify_lid_reading(true, Some(1)),
            LidReading::ClosedAtDesk
        );
        assert_eq!(classify_lid_reading(true, Some(0)), LidReading::Closed);
        assert_eq!(
            classify_lid_reading(true, None),
            LidReading::ClosedDisplaysUnknown
        );
        assert_eq!(K_DISPLAY_VENDOR_ID_UNKNOWN, 0x756e6b6e);
    }

    #[test]
    fn state_machine_debounces_2s_and_tracks_desk_display_loss_and_docking_while_closed() {
        let t0 = Instant::now();
        let mut sm = LidStateMachine::new(LidReading::Open, Duration::from_secs(2));

        // Transient spike under 2s must not emit a transition.
        assert_eq!(sm.observe(t0, LidReading::Closed), None);
        assert_eq!(
            sm.observe(t0 + Duration::from_millis(1999), LidReading::Closed),
            None
        );
        // Bouncing back to Open clears pending.
        assert_eq!(
            sm.observe(t0 + Duration::from_millis(2100), LidReading::Open),
            None
        );
        assert_eq!(sm.stable(), LidReading::Open);

        // Close at desk (external display attached) -> Closed { at_desk: true }.
        let t1 = t0 + Duration::from_secs(3);
        assert_eq!(sm.observe(t1, LidReading::ClosedAtDesk), None);
        assert_eq!(
            sm.observe(t1 + Duration::from_secs(2), LidReading::ClosedAtDesk),
            Some(LidTransition::Closed { at_desk: true })
        );
        assert!(sm.at_desk_since_open());
        assert!(!sm.closed_by_display_loss());

        // Unplug external display while closed -> ClosedByDisplayLoss.
        let t2 = t1 + Duration::from_secs(5);
        assert_eq!(sm.observe(t2, LidReading::Closed), None);
        assert_eq!(
            sm.observe(t2 + Duration::from_secs(2), LidReading::Closed),
            Some(LidTransition::ClosedByDisplayLoss)
        );
        assert!(sm.closed_by_display_loss());

        // Plug external display back in while still closed -> DockedWhileClosed.
        let t3 = t2 + Duration::from_secs(5);
        assert_eq!(sm.observe(t3, LidReading::ClosedAtDesk), None);
        assert_eq!(
            sm.observe(t3 + Duration::from_secs(2), LidReading::ClosedAtDesk),
            Some(LidTransition::DockedWhileClosed)
        );
        assert!(sm.at_desk_since_open());
        assert!(!sm.closed_by_display_loss());

        // Open lid resets flags.
        let t4 = t3 + Duration::from_secs(5);
        assert_eq!(sm.observe(t4, LidReading::Open), None);
        assert_eq!(
            sm.observe(t4 + Duration::from_secs(2), LidReading::Open),
            Some(LidTransition::Opened)
        );
        assert!(!sm.at_desk_since_open());
        assert!(!sm.closed_by_display_loss());
    }

    #[test]
    fn sleep_closed_lid_with_retries_bounded_and_surfaces_warning() {
        let mut calls = 0usize;
        let res = sleep_closed_lid_with(3, Duration::ZERO, || {
            calls += 1;
            if calls < 3 {
                Err("busy".into())
            } else {
                Ok(())
            }
        });
        assert!(res.is_ok());
        assert_eq!(calls, 3);

        let mut fail_calls = 0usize;
        let err = sleep_closed_lid_with(2, Duration::ZERO, || {
            fail_calls += 1;
            Err("kIOReturnError".into())
        })
        .unwrap_err();
        assert_eq!(fail_calls, 2);
        assert!(err.contains("2 attempt(s)"));

        // Abort immediately if the lid opens during retry delay.
        let cancel_calls = std::cell::Cell::new(0usize);
        let aborted = sleep_closed_lid_with_cancel(
            3,
            Duration::from_secs(5),
            || cancel_calls.get() >= 1,
            || {
                cancel_calls.set(cancel_calls.get() + 1);
                Err("busy".into())
            },
        );
        assert!(aborted.is_ok());
        assert_eq!(cancel_calls.get(), 1);
    }
}
