#[path = "../../../../src-tauri/src/terminal/host/proto.rs"]
pub mod proto;

pub use proto::PROTOCOL;

pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

pub fn lock_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.lock")
}

pub mod client {
    use std::path::Path;

    pub fn try_retire_idle_socket(path: &Path) -> bool {
        super::super::RETIRE_IDLE_SOCKET_HOOK
            .get()
            .is_some_and(|hook| hook(path))
    }
}
