//! Native Windows translucency (Mica on Windows 11, Acrylic on Windows 10)
//! with clean degradation to an opaque window with a CSS veil on older builds
//! or when reduced transparency is enabled.

/// Tier of native window material selected for the current Windows host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsMaterialTier {
    /// Windows 11 (build 22000+) Mica backdrop.
    Mica,
    /// Windows 10 1809+ (build 17763+) Acrylic backdrop.
    Acrylic,
    /// Older Windows builds or reduced transparency enabled: opaque window + CSS veil.
    Opaque,
}

/// First Windows 11 release build supporting DWM Mica (`DWMWA_SYSTEMBACKDROP_TYPE`).
pub const WIN11_MICA_MIN_BUILD: u32 = 22000;
/// First Windows 10 build supporting Acrylic blur-behind reliably.
pub const WIN10_ACRYLIC_MIN_BUILD: u32 = 17763;

/// Pure selection rule for Windows native translucency.
///
/// Degrades cleanly to [`WindowsMaterialTier::Opaque`] whenever reduced
/// transparency is active or the OS build predates Acrylic/Mica support.
pub const fn select_windows_material(
    build_number: u32,
    transparency_enabled: bool,
) -> WindowsMaterialTier {
    if !transparency_enabled {
        return WindowsMaterialTier::Opaque;
    }
    if build_number >= WIN11_MICA_MIN_BUILD {
        WindowsMaterialTier::Mica
    } else if build_number >= WIN10_ACRYLIC_MIN_BUILD {
        WindowsMaterialTier::Acrylic
    } else {
        WindowsMaterialTier::Opaque
    }
}

/// Applies the appropriate native Windows translucency effect to `window`,
/// degrading cleanly to an opaque window if the host does not support it or
/// reduced transparency is active.
#[cfg(target_os = "windows")]
pub fn apply_to_window<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) -> WindowsMaterialTier {
    use tauri::window::{Effect, EffectsBuilder};

    let build = windows_build_number().unwrap_or(0);
    let transparency_enabled = windows_transparency_enabled().unwrap_or(false);
    let tier = select_windows_material(build, transparency_enabled);

    let effects = match tier {
        WindowsMaterialTier::Mica => Some(EffectsBuilder::new().effect(Effect::Mica).build()),
        WindowsMaterialTier::Acrylic => Some(EffectsBuilder::new().effect(Effect::Acrylic).build()),
        WindowsMaterialTier::Opaque => None,
    };

    if let Some(config) = effects {
        if let Err(err) = window.set_effects(config) {
            log::warn!(
                target: "desktop",
                "Windows native material ({tier:?}) failed, degrading to opaque CSS veil: {err}"
            );
            let _ = window.set_effects(None);
            return WindowsMaterialTier::Opaque;
        }
    } else {
        let _ = window.set_effects(None);
    }

    tier
}

#[cfg(target_os = "windows")]
fn windows_build_number() -> Option<u32> {
    // Query `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\CurrentBuildNumber`
    // via safe registry read or RtlGetVersion.
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

    let mut buf = [0u16; 32];
    let mut size = (buf.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: `buf` is valid writable memory of `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
        .trim()
        .parse::<u32>()
        .ok()
}

#[cfg(target_os = "windows")]
pub fn windows_transparency_enabled() -> Option<bool> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let mut value: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` is valid writable memory of `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    Some(value != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_with_transparency_selects_mica() {
        assert_eq!(
            select_windows_material(22000, true),
            WindowsMaterialTier::Mica
        );
        assert_eq!(
            select_windows_material(26100, true),
            WindowsMaterialTier::Mica
        );
    }

    #[test]
    fn windows_10_1809_plus_with_transparency_selects_acrylic() {
        assert_eq!(
            select_windows_material(17763, true),
            WindowsMaterialTier::Acrylic
        );
        assert_eq!(
            select_windows_material(19045, true),
            WindowsMaterialTier::Acrylic
        );
    }

    #[test]
    fn older_windows_builds_degrade_to_opaque() {
        assert_eq!(
            select_windows_material(17134, true),
            WindowsMaterialTier::Opaque
        );
        assert_eq!(
            select_windows_material(0, true),
            WindowsMaterialTier::Opaque
        );
    }

    #[test]
    fn reduced_transparency_always_degrades_to_opaque() {
        assert_eq!(
            select_windows_material(26100, false),
            WindowsMaterialTier::Opaque
        );
        assert_eq!(
            select_windows_material(19045, false),
            WindowsMaterialTier::Opaque
        );
    }
}
