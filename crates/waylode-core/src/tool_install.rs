#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalTool {
    Devmap,
}

pub mod release {
    use std::path::PathBuf;

    pub fn app_bin_dir() -> Result<PathBuf, String> {
        if let Some(h) = crate::host::devmap_host_hooks() {
            return (h.app_bin_dir)();
        }
        Err("app_bin_dir not configured in standalone core".into())
    }
}
