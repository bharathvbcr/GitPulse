//! Core extension integration points for composing edition overlays onto `waylode_lib`.
//!
//! Keeps Primary standalone with zero dependencies on private overlays while
//! allowing downstream edition crates to register additional Tauri commands,
//! remote capabilities, and settings surfaces cleanly.

#[cfg(feature = "remote-relay")]
use crate::remote::config::Tier;
pub use waylode_core_lib::{
    CommandDescriptor, CommandHook, CommandRegistry, CoreEditionExtension, EditionTier,
    PrimaryEditionExtension, RemoteCapabilityDescriptor, RemoteCapabilityHook,
    SettingsSectionDescriptor, SettingsSurfaceDescriptor, SettingsSurfaceHook,
};

/// Maps Primary's `remote::config::Tier` onto `waylode_core_lib::EditionTier`.
#[cfg(feature = "remote-relay")]
pub const fn edition_tier_from_remote(tier: Tier) -> EditionTier {
    match tier {
        Tier::Free => EditionTier::Free,
        Tier::Pro => EditionTier::Pro,
        Tier::Team => EditionTier::Team,
        Tier::Enterprise => EditionTier::Enterprise,
    }
}

/// GUI-only desktop hook allowing an overlay crate to attach additional Tauri
/// state, plugins, or commands to the shared Waylode desktop builder.
#[cfg(feature = "gui")]
pub trait DesktopExtensionHook: CoreEditionExtension {
    fn configure_builder<R: tauri::Runtime>(
        &self,
        builder: tauri::Builder<R>,
    ) -> tauri::Builder<R> {
        builder
    }
}

/// Standalone Primary desktop extension (no-op builder hook).
#[cfg(feature = "gui")]
impl DesktopExtensionHook for PrimaryEditionExtension {}

#[cfg(all(test, feature = "remote-relay"))]
mod tests {
    use super::*;

    #[test]
    fn maps_all_remote_tiers_to_core_edition_tiers() {
        assert_eq!(edition_tier_from_remote(Tier::Free), EditionTier::Free);
        assert_eq!(edition_tier_from_remote(Tier::Pro), EditionTier::Pro);
        assert_eq!(edition_tier_from_remote(Tier::Team), EditionTier::Team);
        assert_eq!(
            edition_tier_from_remote(Tier::Enterprise),
            EditionTier::Enterprise
        );
    }
}
