// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CoreAudio output muting and device-reconnect restoration for Keep Awake.
//!
//! When the MacBook lid closes, Waylode mutes the active audio output(s) and
//! records their prior volume/mute state in `SavedAudioOutput` (persisted in
//! `session.json`). If a Bluetooth or USB audio device disconnects while the
//! lid is closed, its restoration stays pending (`WaitingAudioDevice`) and is
//! re-applied automatically when `kAudioHardwarePropertyDevices` fires on
//! reconnect, or can be dismissed by the user.

use super::model::{SavedAudioOutput, WaitingAudioDevice};
use std::collections::HashSet;

/// Snapshot of a CoreAudio output device's state.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDeviceDescriptor {
    pub device_uid: String,
    pub name: String,
    pub volume: Option<f32>,
    pub muted: Option<bool>,
    pub is_default_output: bool,
}

/// Guard that keeps a `kAudioHardwarePropertyDevices` listener active until dropped.
pub struct AudioListenerGuard {
    cleanup: Option<Box<dyn FnOnce() + Send>>,
}

impl AudioListenerGuard {
    pub fn noop() -> Self {
        Self { cleanup: None }
    }

    pub fn with_cleanup(cleanup: impl FnOnce() + Send + 'static) -> Self {
        Self {
            cleanup: Some(Box::new(cleanup)),
        }
    }
}

impl Drop for AudioListenerGuard {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup();
        }
    }
}

/// Abstraction over CoreAudio output inspection, muting, and device listening.
pub trait AudioControlling: Send + Sync {
    fn is_supported(&self) -> bool;
    fn list_output_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, String>;
    fn default_output_device_uid(&self) -> Result<Option<String>, String>;
    fn read_output_state(&self, device_uid: &str) -> Result<Option<AudioDeviceDescriptor>, String>;
    fn set_mute(&self, device_uid: &str, muted: bool) -> Result<(), String>;
    fn set_volume(&self, device_uid: &str, volume: f32) -> Result<(), String>;
    fn start_device_listener(
        &self,
        on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Result<AudioListenerGuard, String>;
}

/// No-op fallback for unsupported platforms and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopAudioControl;

impl AudioControlling for NoopAudioControl {
    fn is_supported(&self) -> bool {
        false
    }

    fn list_output_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, String> {
        Ok(Vec::new())
    }

    fn default_output_device_uid(&self) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn read_output_state(
        &self,
        _device_uid: &str,
    ) -> Result<Option<AudioDeviceDescriptor>, String> {
        Ok(None)
    }

    fn set_mute(&self, _device_uid: &str, _muted: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_volume(&self, _device_uid: &str, _volume: f32) -> Result<(), String> {
        Ok(())
    }

    fn start_device_listener(
        &self,
        _on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Result<AudioListenerGuard, String> {
        Ok(AudioListenerGuard::noop())
    }
}

/// Mutes the active default output device (and records its prior volume/mute)
/// without duplicating entries already saved for the same `device_uid`.
pub fn mute_default_output(
    audio: &dyn AudioControlling,
    saved: &mut Vec<SavedAudioOutput>,
    next_save_id: &mut u64,
) -> Result<Vec<String>, String> {
    if !audio.is_supported() {
        return Ok(Vec::new());
    }
    let Some(default_uid) = audio.default_output_device_uid()? else {
        return Ok(Vec::new());
    };
    let Some(desc) = audio.read_output_state(&default_uid)? else {
        return Ok(Vec::new());
    };
    let mut warnings = Vec::new();
    let muted_ok = match audio.set_mute(&desc.device_uid, true) {
        Ok(()) => true,
        Err(err) => {
            // Some devices lack kAudioDevicePropertyMute; fall back to setting VirtualMainVolume to 0.
            match audio.set_volume(&desc.device_uid, 0.0) {
                Ok(()) => true,
                Err(vol_err) => {
                    warnings.push(format!(
                        "Could not mute audio device {}: {err}; volume fallback failed: {vol_err}",
                        desc.name
                    ));
                    false
                }
            }
        }
    };

    if muted_ok && !saved.iter().any(|item| item.device_uid == desc.device_uid) {
        *next_save_id = next_save_id.saturating_add(1).max(1);
        saved.push(SavedAudioOutput {
            device_uid: desc.device_uid,
            name: desc.name,
            volume: desc.volume,
            muted: desc.muted,
            save_id: *next_save_id,
        });
    }
    Ok(warnings)
}

/// Restores all currently connected `saved` audio devices and removes restored
/// entries from `saved`. Devices that are currently disconnected remain in `saved`
/// so they can be restored upon reconnect or dismissed by the user.
pub fn restore_connected_outputs(
    audio: &dyn AudioControlling,
    saved: &mut Vec<SavedAudioOutput>,
) -> Result<Vec<String>, String> {
    if saved.is_empty() || !audio.is_supported() {
        return Ok(Vec::new());
    }
    let connected: HashSet<String> = audio
        .list_output_devices()?
        .into_iter()
        .map(|d| d.device_uid)
        .collect();

    let mut remaining = Vec::with_capacity(saved.len());
    let mut warnings = Vec::new();

    for entry in saved.drain(..) {
        if !connected.contains(&entry.device_uid) {
            remaining.push(entry);
            continue;
        }
        let mut restored_ok = true;
        if let Some(prev_vol) = entry.volume {
            if let Err(err) = audio.set_volume(&entry.device_uid, prev_vol) {
                warnings.push(format!(
                    "Could not restore volume for {}: {err}",
                    entry.name
                ));
                restored_ok = false;
            }
        }
        if let Some(prev_muted) = entry.muted {
            if let Err(err) = audio.set_mute(&entry.device_uid, prev_muted) {
                warnings.push(format!(
                    "Could not restore mute state for {}: {err}",
                    entry.name
                ));
                restored_ok = false;
            }
        }
        if !restored_ok {
            // Keep failed-to-restore entry only if device disappeared mid-restore.
            let still_present = audio
                .read_output_state(&entry.device_uid)
                .ok()
                .flatten()
                .is_some();
            if !still_present {
                remaining.push(entry);
            }
        }
    }

    *saved = remaining;
    Ok(warnings)
}

/// Converts pending `SavedAudioOutput` records into frontend DTOs.
pub fn waiting_devices_dto(saved: &[SavedAudioOutput]) -> Vec<WaitingAudioDevice> {
    saved
        .iter()
        .map(|entry| WaitingAudioDevice {
            save_id: entry.save_id,
            device_uid: entry.device_uid.clone(),
            name: entry.name.clone(),
        })
        .collect()
}

/// Removes a pending waiting audio device by `save_id`, returning true if removed.
pub fn dismiss_waiting_device(saved: &mut Vec<SavedAudioOutput>, save_id: u64) -> bool {
    let before = saved.len();
    saved.retain(|entry| entry.save_id != save_id);
    saved.len() != before
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};

    type AudioObjectID = u32;
    type AudioObjectPropertySelector = u32;
    type AudioObjectPropertyScope = u32;
    type AudioObjectPropertyElement = u32;
    type OSStatus = i32;
    type CFTypeRef = *const c_void;
    type CFIndex = libc::c_long;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioObjectPropertyAddress {
        m_selector: AudioObjectPropertySelector,
        m_scope: AudioObjectPropertyScope,
        m_element: AudioObjectPropertyElement,
    }

    const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
    const K_AUDIO_OBJECT_UNKNOWN: AudioObjectID = 0;
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: AudioObjectPropertyScope =
        u32::from_be_bytes(*b"glob");
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: AudioObjectPropertyScope =
        u32::from_be_bytes(*b"outp");
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: AudioObjectPropertyElement = 0;

    const K_AUDIO_HARDWARE_PROPERTY_DEVICES: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"dev#");
    const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"dOut");
    const K_AUDIO_HARDWARE_PROPERTY_TRANSLATE_UID_TO_DEVICE: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"uidd");
    const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"uid ");
    const K_AUDIO_OBJECT_PROPERTY_NAME: AudioObjectPropertySelector = u32::from_be_bytes(*b"lnam");
    const K_AUDIO_DEVICE_PROPERTY_MUTE: AudioObjectPropertySelector = u32::from_be_bytes(*b"mute");
    const K_AUDIO_HARDWARE_SERVICE_VIRTUAL_MAIN_VOLUME: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"vmvc");
    const K_AUDIO_DEVICE_PROPERTY_STREAMS: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"stm#");

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    type AudioObjectPropertyListenerProc = unsafe extern "C" fn(
        in_object_id: AudioObjectID,
        in_number_addresses: u32,
        in_addresses: *const AudioObjectPropertyAddress,
        in_client_data: *mut c_void,
    ) -> OSStatus;

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectHasProperty(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
        ) -> u8;
        fn AudioObjectIsPropertySettable(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            out_is_settable: *mut u8,
        ) -> OSStatus;
        fn AudioObjectGetPropertyDataSize(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> OSStatus;
        fn AudioObjectGetPropertyData(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> OSStatus;
        fn AudioObjectSetPropertyData(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            in_data_size: u32,
            in_data: *const c_void,
        ) -> OSStatus;
        fn AudioObjectAddPropertyListener(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_listener: AudioObjectPropertyListenerProc,
            in_client_data: *mut c_void,
        ) -> OSStatus;
        fn AudioObjectRemovePropertyListener(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_listener: AudioObjectPropertyListenerProc,
            in_client_data: *mut c_void,
        ) -> OSStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFTypeRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFTypeRef;
        fn CFStringGetLength(the_string: CFTypeRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFTypeRef,
            buffer: *mut libc::c_char,
            buffer_size: CFIndex,
            encoding: u32,
        ) -> u8;
    }

    fn cf_string_to_rust(cf: CFTypeRef) -> Option<String> {
        if cf.is_null() {
            return None;
        }
        // SAFETY: `cf` is a non-null CFStringRef.
        let len = unsafe { CFStringGetLength(cf) };
        if len <= 0 {
            return Some(String::new());
        }
        // SAFETY: `CFStringGetMaximumSizeForEncoding` is pure.
        let max = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) }
            .max(0) as usize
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

    fn rust_to_cf_string(s: &str) -> CFTypeRef {
        // SAFETY: `s` is valid UTF-8.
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

    fn get_cfstring_prop(
        object_id: AudioObjectID,
        addr: &AudioObjectPropertyAddress,
    ) -> Result<String, String> {
        let mut cf_str: CFTypeRef = std::ptr::null();
        let mut size = std::mem::size_of::<CFTypeRef>() as u32;
        // SAFETY: `cf_str` receives a retained CFStringRef from CoreAudio.
        let rc = unsafe {
            AudioObjectGetPropertyData(
                object_id,
                addr,
                0,
                std::ptr::null(),
                &mut size,
                (&mut cf_str as *mut CFTypeRef).cast(),
            )
        };
        if rc != 0 {
            return Err(format!("CoreAudio get CFString property failed: {rc}"));
        }
        let out = cf_string_to_rust(cf_str).unwrap_or_default();
        if !cf_str.is_null() {
            // SAFETY: CoreAudio transferred ownership of `cf_str`.
            unsafe { CFRelease(cf_str) };
        }
        Ok(out)
    }

    fn translate_uid_to_device(uid: &str) -> Result<Option<AudioObjectID>, String> {
        let cf_uid = rust_to_cf_string(uid);
        if cf_uid.is_null() {
            return Err("Could not allocate CFString for device UID".into());
        }
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_PROPERTY_TRANSLATE_UID_TO_DEVICE,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut dev_id: AudioObjectID = K_AUDIO_OBJECT_UNKNOWN;
        let mut out_size = std::mem::size_of::<AudioObjectID>() as u32;
        // SAFETY: qualifier is a CFStringRef (`sizeof(CFStringRef)` bytes).
        let rc = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                std::mem::size_of::<CFTypeRef>() as u32,
                (&cf_uid as *const CFTypeRef).cast(),
                &mut out_size,
                (&mut dev_id as *mut AudioObjectID).cast(),
            )
        };
        // SAFETY: `cf_uid` was created locally.
        unsafe { CFRelease(cf_uid) };
        if rc != 0 {
            return Err(format!(
                "kAudioHardwarePropertyTranslateUIDToDevice failed: {rc}"
            ));
        }
        if dev_id == K_AUDIO_OBJECT_UNKNOWN {
            Ok(None)
        } else {
            Ok(Some(dev_id))
        }
    }

    fn device_has_output_streams(dev_id: AudioObjectID) -> bool {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_STREAMS,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut size: u32 = 0;
        // SAFETY: querying property size with null qualifier.
        let rc = unsafe {
            AudioObjectGetPropertyDataSize(dev_id, &addr, 0, std::ptr::null(), &mut size)
        };
        rc == 0 && size > 0
    }

    fn read_volume(dev_id: AudioObjectID) -> Option<f32> {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_SERVICE_VIRTUAL_MAIN_VOLUME,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        // SAFETY: plain property existence check.
        if unsafe { AudioObjectHasProperty(dev_id, &addr) } == 0 {
            return None;
        }
        let mut vol: f32 = 0.0;
        let mut size = std::mem::size_of::<f32>() as u32;
        // SAFETY: `vol` is a valid f32 buffer.
        let rc = unsafe {
            AudioObjectGetPropertyData(
                dev_id,
                &addr,
                0,
                std::ptr::null(),
                &mut size,
                (&mut vol as *mut f32).cast(),
            )
        };
        (rc == 0 && vol.is_finite()).then_some(vol.clamp(0.0, 1.0))
    }

    fn read_mute(dev_id: AudioObjectID) -> Option<bool> {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_MUTE,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        // SAFETY: plain property existence check.
        if unsafe { AudioObjectHasProperty(dev_id, &addr) } == 0 {
            return None;
        }
        let mut muted: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: `muted` is a valid u32 buffer.
        let rc = unsafe {
            AudioObjectGetPropertyData(
                dev_id,
                &addr,
                0,
                std::ptr::null(),
                &mut size,
                (&mut muted as *mut u32).cast(),
            )
        };
        (rc == 0).then_some(muted != 0)
    }

    fn describe_device(
        dev_id: AudioObjectID,
        default_id: Option<AudioObjectID>,
    ) -> Result<AudioDeviceDescriptor, String> {
        let uid_addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_DEVICE_UID,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let name_addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_OBJECT_PROPERTY_NAME,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let device_uid = get_cfstring_prop(dev_id, &uid_addr)?;
        let name = get_cfstring_prop(dev_id, &name_addr).unwrap_or_else(|_| device_uid.clone());
        Ok(AudioDeviceDescriptor {
            device_uid,
            name,
            volume: read_volume(dev_id),
            muted: read_mute(dev_id),
            is_default_output: default_id == Some(dev_id),
        })
    }

    type ListenerMap = Mutex<HashMap<usize, Arc<dyn Fn() + Send + Sync>>>;
    static LISTENERS: OnceLock<ListenerMap> = OnceLock::new();
    static NEXT_LISTENER_ID: AtomicUsize = AtomicUsize::new(1);

    unsafe extern "C" fn devices_listener_proc(
        _in_object_id: AudioObjectID,
        _in_number_addresses: u32,
        _in_addresses: *const AudioObjectPropertyAddress,
        in_client_data: *mut c_void,
    ) -> OSStatus {
        let token = in_client_data as usize;
        let cb = LISTENERS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .ok()
            .and_then(|map| map.get(&token).cloned());
        if let Some(cb) = cb {
            cb();
        }
        0
    }

    /// Live macOS CoreAudio controller.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CoreAudioControl;

    impl CoreAudioControl {
        pub const fn new() -> Self {
            Self
        }

        fn default_output_id() -> Result<Option<AudioObjectID>, String> {
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            let mut dev_id: AudioObjectID = K_AUDIO_OBJECT_UNKNOWN;
            let mut size = std::mem::size_of::<AudioObjectID>() as u32;
            // SAFETY: `dev_id` receives an AudioObjectID.
            let rc = unsafe {
                AudioObjectGetPropertyData(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &addr,
                    0,
                    std::ptr::null(),
                    &mut size,
                    (&mut dev_id as *mut AudioObjectID).cast(),
                )
            };
            if rc != 0 {
                return Err(format!(
                    "kAudioHardwarePropertyDefaultOutputDevice failed: {rc}"
                ));
            }
            Ok((dev_id != K_AUDIO_OBJECT_UNKNOWN).then_some(dev_id))
        }
    }

    impl AudioControlling for CoreAudioControl {
        fn is_supported(&self) -> bool {
            true
        }

        fn list_output_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, String> {
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            let mut size: u32 = 0;
            // SAFETY: queries byte size of AudioObjectID array.
            let rc = unsafe {
                AudioObjectGetPropertyDataSize(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &addr,
                    0,
                    std::ptr::null(),
                    &mut size,
                )
            };
            if rc != 0 {
                return Err(format!("kAudioHardwarePropertyDevices size failed: {rc}"));
            }
            let count = (size as usize) / std::mem::size_of::<AudioObjectID>();
            if count == 0 {
                return Ok(Vec::new());
            }
            let mut ids = vec![0u32; count];
            // SAFETY: `ids` has `size` bytes capacity.
            let rc = unsafe {
                AudioObjectGetPropertyData(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &addr,
                    0,
                    std::ptr::null(),
                    &mut size,
                    ids.as_mut_ptr().cast(),
                )
            };
            if rc != 0 {
                return Err(format!("kAudioHardwarePropertyDevices read failed: {rc}"));
            }
            let default_id = Self::default_output_id().ok().flatten();
            let mut out = Vec::new();
            for dev_id in ids {
                if device_has_output_streams(dev_id) {
                    if let Ok(desc) = describe_device(dev_id, default_id) {
                        out.push(desc);
                    }
                }
            }
            Ok(out)
        }

        fn default_output_device_uid(&self) -> Result<Option<String>, String> {
            let Some(dev_id) = Self::default_output_id()? else {
                return Ok(None);
            };
            let uid_addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_DEVICE_PROPERTY_DEVICE_UID,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            get_cfstring_prop(dev_id, &uid_addr).map(Some)
        }

        fn read_output_state(
            &self,
            device_uid: &str,
        ) -> Result<Option<AudioDeviceDescriptor>, String> {
            let Some(dev_id) = translate_uid_to_device(device_uid)? else {
                return Ok(None);
            };
            let default_id = Self::default_output_id().ok().flatten();
            describe_device(dev_id, default_id).map(Some)
        }

        fn set_mute(&self, device_uid: &str, muted: bool) -> Result<(), String> {
            let Some(dev_id) = translate_uid_to_device(device_uid)? else {
                return Err(format!("Audio device {device_uid} is not connected"));
            };
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_DEVICE_PROPERTY_MUTE,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
                m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            if unsafe { AudioObjectHasProperty(dev_id, &addr) } == 0 {
                return Err("Device has no Mute property".into());
            }
            let mut settable: u8 = 0;
            let rc = unsafe { AudioObjectIsPropertySettable(dev_id, &addr, &mut settable) };
            if rc != 0 || settable == 0 {
                return Err("Device Mute property is not settable".into());
            }
            let val: u32 = u32::from(muted);
            let rc = unsafe {
                AudioObjectSetPropertyData(
                    dev_id,
                    &addr,
                    0,
                    std::ptr::null(),
                    std::mem::size_of::<u32>() as u32,
                    (&val as *const u32).cast(),
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("AudioObjectSetPropertyData(Mute) failed: {rc}"))
            }
        }

        fn set_volume(&self, device_uid: &str, volume: f32) -> Result<(), String> {
            let Some(dev_id) = translate_uid_to_device(device_uid)? else {
                return Err(format!("Audio device {device_uid} is not connected"));
            };
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_HARDWARE_SERVICE_VIRTUAL_MAIN_VOLUME,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
                m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            if unsafe { AudioObjectHasProperty(dev_id, &addr) } == 0 {
                return Err("Device has no VirtualMainVolume property".into());
            }
            let mut settable: u8 = 0;
            let rc = unsafe { AudioObjectIsPropertySettable(dev_id, &addr, &mut settable) };
            if rc != 0 || settable == 0 {
                return Err("Device VirtualMainVolume property is not settable".into());
            }
            let clamped = volume.clamp(0.0, 1.0);
            let rc = unsafe {
                AudioObjectSetPropertyData(
                    dev_id,
                    &addr,
                    0,
                    std::ptr::null(),
                    std::mem::size_of::<f32>() as u32,
                    (&clamped as *const f32).cast(),
                )
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(format!(
                    "AudioObjectSetPropertyData(VirtualMainVolume) failed: {rc}"
                ))
            }
        }

        fn start_device_listener(
            &self,
            on_change: Box<dyn Fn() + Send + Sync>,
        ) -> Result<AudioListenerGuard, String> {
            let token = NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed);
            {
                let mut map = LISTENERS
                    .get_or_init(|| Mutex::new(HashMap::new()))
                    .lock()
                    .map_err(|_| "Audio listener registry poisoned".to_string())?;
                map.insert(token, Arc::from(on_change));
            }
            let addr = AudioObjectPropertyAddress {
                m_selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
                m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
            };
            // SAFETY: `token` is an opaque integer key; `devices_listener_proc` looks it up
            // safely in `LISTENERS` without dereferencing any raw pointer.
            let rc = unsafe {
                AudioObjectAddPropertyListener(
                    K_AUDIO_OBJECT_SYSTEM_OBJECT,
                    &addr,
                    devices_listener_proc,
                    token as *mut c_void,
                )
            };
            if rc != 0 {
                if let Ok(mut map) = LISTENERS.get_or_init(|| Mutex::new(HashMap::new())).lock() {
                    map.remove(&token);
                }
                return Err(format!(
                    "AudioObjectAddPropertyListener(kAudioHardwarePropertyDevices) failed: {rc}"
                ));
            }
            Ok(AudioListenerGuard::with_cleanup(move || {
                let addr = AudioObjectPropertyAddress {
                    m_selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
                    m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
                    m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
                };
                // SAFETY: matches the registration above.
                unsafe {
                    AudioObjectRemovePropertyListener(
                        K_AUDIO_OBJECT_SYSTEM_OBJECT,
                        &addr,
                        devices_listener_proc,
                        token as *mut c_void,
                    );
                }
                if let Ok(mut map) = LISTENERS.get_or_init(|| Mutex::new(HashMap::new())).lock() {
                    map.remove(&token);
                }
            }))
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::CoreAudioControl;

#[cfg(target_os = "macos")]
pub type PlatformAudioControl = CoreAudioControl;

#[cfg(not(target_os = "macos"))]
pub type PlatformAudioControl = NoopAudioControl;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct FakeAudio {
        devices: Mutex<BTreeMap<String, AudioDeviceDescriptor>>,
        default_uid: Mutex<Option<String>>,
    }

    impl FakeAudio {
        fn new(uid: &str, name: &str, vol: f32, muted: bool) -> Self {
            let mut map = BTreeMap::new();
            map.insert(
                uid.to_string(),
                AudioDeviceDescriptor {
                    device_uid: uid.to_string(),
                    name: name.to_string(),
                    volume: Some(vol),
                    muted: Some(muted),
                    is_default_output: true,
                },
            );
            Self {
                devices: Mutex::new(map),
                default_uid: Mutex::new(Some(uid.to_string())),
            }
        }
    }

    impl AudioControlling for FakeAudio {
        fn is_supported(&self) -> bool {
            true
        }

        fn list_output_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, String> {
            Ok(self.devices.lock().unwrap().values().cloned().collect())
        }

        fn default_output_device_uid(&self) -> Result<Option<String>, String> {
            Ok(self.default_uid.lock().unwrap().clone())
        }

        fn read_output_state(
            &self,
            device_uid: &str,
        ) -> Result<Option<AudioDeviceDescriptor>, String> {
            Ok(self.devices.lock().unwrap().get(device_uid).cloned())
        }

        fn set_mute(&self, device_uid: &str, muted: bool) -> Result<(), String> {
            let mut map = self.devices.lock().unwrap();
            let dev = map
                .get_mut(device_uid)
                .ok_or_else(|| "disconnected".to_string())?;
            dev.muted = Some(muted);
            Ok(())
        }

        fn set_volume(&self, device_uid: &str, volume: f32) -> Result<(), String> {
            let mut map = self.devices.lock().unwrap();
            let dev = map
                .get_mut(device_uid)
                .ok_or_else(|| "disconnected".to_string())?;
            dev.volume = Some(volume);
            Ok(())
        }

        fn start_device_listener(
            &self,
            _on_change: Box<dyn Fn() + Send + Sync>,
        ) -> Result<AudioListenerGuard, String> {
            Ok(AudioListenerGuard::noop())
        }
    }

    #[test]
    fn mute_and_restore_roundtrip_handles_disconnected_devices() {
        let audio = FakeAudio::new("bt-airpods", "AirPods Pro", 0.65, false);
        let mut saved = Vec::new();
        let mut next_id = 0;

        let warnings = mute_default_output(&audio, &mut saved, &mut next_id).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].save_id, 1);
        assert_eq!(
            audio
                .read_output_state("bt-airpods")
                .unwrap()
                .unwrap()
                .muted,
            Some(true)
        );

        // Device disconnects before restore.
        let removed = audio.devices.lock().unwrap().remove("bt-airpods").unwrap();
        let w1 = restore_connected_outputs(&audio, &mut saved).unwrap();
        assert!(w1.is_empty());
        assert_eq!(saved.len(), 1);
        let waiting = waiting_devices_dto(&saved);
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].device_uid, "bt-airpods");

        // Reconnect: restore applies saved volume & mute and clears saved list.
        audio
            .devices
            .lock()
            .unwrap()
            .insert("bt-airpods".to_string(), removed);
        let w2 = restore_connected_outputs(&audio, &mut saved).unwrap();
        assert!(w2.is_empty());
        assert!(saved.is_empty());
        let after = audio.read_output_state("bt-airpods").unwrap().unwrap();
        assert_eq!(after.muted, Some(false));
        assert_eq!(after.volume, Some(0.65));
    }

    #[test]
    fn dismiss_waiting_device_removes_only_matching_save_id() {
        let mut saved = vec![
            SavedAudioOutput {
                device_uid: "a".into(),
                name: "A".into(),
                volume: Some(0.5),
                muted: Some(false),
                save_id: 10,
            },
            SavedAudioOutput {
                device_uid: "b".into(),
                name: "B".into(),
                volume: Some(0.3),
                muted: Some(false),
                save_id: 20,
            },
        ];
        assert!(dismiss_waiting_device(&mut saved, 10));
        assert!(!dismiss_waiting_device(&mut saved, 999));
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].save_id, 20);
    }

    #[test]
    fn mute_failure_does_not_record_waiting_device() {
        struct FailingAudio;
        impl AudioControlling for FailingAudio {
            fn is_supported(&self) -> bool {
                true
            }
            fn list_output_devices(&self) -> Result<Vec<AudioDeviceDescriptor>, String> {
                Ok(vec![])
            }
            fn default_output_device_uid(&self) -> Result<Option<String>, String> {
                Ok(Some("dev-1".into()))
            }
            fn read_output_state(
                &self,
                device_uid: &str,
            ) -> Result<Option<AudioDeviceDescriptor>, String> {
                Ok(Some(AudioDeviceDescriptor {
                    device_uid: device_uid.into(),
                    name: "HDMI".into(),
                    volume: None,
                    muted: None,
                    is_default_output: true,
                }))
            }
            fn set_mute(&self, _device_uid: &str, _muted: bool) -> Result<(), String> {
                Err("not settable".into())
            }
            fn set_volume(&self, _device_uid: &str, _volume: f32) -> Result<(), String> {
                Err("not settable".into())
            }
            fn start_device_listener(
                &self,
                _on_change: Box<dyn Fn() + Send + Sync>,
            ) -> Result<AudioListenerGuard, String> {
                Ok(AudioListenerGuard::noop())
            }
        }
        let mut saved = Vec::new();
        let mut next_id = 0;
        let warnings = mute_default_output(&FailingAudio, &mut saved, &mut next_id).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(saved.is_empty());
        assert_eq!(next_id, 0);
    }
}
