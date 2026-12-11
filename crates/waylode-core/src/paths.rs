//! Per-user config and cache directory resolution for Waylode.

use std::path::PathBuf;

pub const TOOL_CONFIG_ENV: &str = "WAYLODE_TOOL_CONFIG";
pub const LEGACY_TOOL_CONFIG_ENV: &str = "GITPULSE_TOOL_CONFIG";

fn platform_config_dir(app_name: &str, linux_name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let _ = linux_name;
        crate::env_compat::absolute_base(std::env::var_os("HOME"))
            .map(|home| home.join("Library").join("Application Support").join(app_name))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = linux_name;
        crate::env_compat::absolute_base(std::env::var_os("APPDATA"))
            .map(|base| base.join(app_name))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app_name;
        crate::env_compat::xdg_base(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
            ".config",
        )
        .map(|base| base.join(linux_name))
    }
}

/// Where the platform keeps application support / config for Waylode.
pub fn default_config_dir() -> Option<PathBuf> {
    platform_config_dir("Waylode", "waylode")
}

/// Where GitPulse kept its application support / config before the Waylode rename.
pub fn legacy_config_dir() -> Option<PathBuf> {
    platform_config_dir("GitPulse", "gitpulse")
}

/// Where the platform keeps Waylode state that can be rebuilt at any time.
pub fn default_cache_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::env_compat::absolute_base(std::env::var_os("HOME"))
            .map(|home| home.join("Library").join("Caches").join("Waylode"))
    }
    #[cfg(target_os = "windows")]
    {
        crate::env_compat::absolute_base(std::env::var_os("LOCALAPPDATA"))
            .map(|base| base.join("Waylode").join("Cache"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        crate::env_compat::xdg_base(
            std::env::var_os("XDG_CACHE_HOME"),
            std::env::var_os("HOME"),
            ".cache",
        )
        .map(|base| base.join("waylode"))
    }
}
