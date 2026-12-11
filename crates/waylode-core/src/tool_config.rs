pub use crate::paths::{
    default_cache_dir, default_config_dir, legacy_config_dir, LEGACY_TOOL_CONFIG_ENV,
    TOOL_CONFIG_ENV,
};

use crate::tool_install::ExternalTool;

pub struct TurnCheckpointSettings {
    pub enabled: bool,
}

pub fn saved_binary(_tool: ExternalTool) -> Option<String> {
    crate::host::devmap_host_hooks().and_then(|h| (h.saved_binary)())
}

pub fn is_disabled(_tool: ExternalTool) -> bool {
    crate::host::devmap_host_hooks().is_some_and(|h| (h.is_disabled)())
}

pub fn feature_enabled(name: &str) -> bool {
    crate::host::devmap_host_hooks().map_or(true, |h| (h.feature_enabled)(name))
}

pub fn turn_checkpoint_settings() -> TurnCheckpointSettings {
    let enabled =
        crate::host::devmap_host_hooks().map_or(true, |h| (h.turn_checkpoint_enabled)());
    TurnCheckpointSettings { enabled }
}
