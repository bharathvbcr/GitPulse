//! Shared runtime primitives for Waylode binaries and domain crates.
//!
//! This crate intentionally carries no GUI, database, Git, or network
//! dependencies so every Waylode binary (`waylode`, `wayloded`, `waylode-mcp`,
//! `waylode-hook`, `waylode-ptyd`, `waylode-worktree`) can depend on it
//! directly without pulling unrelated subsystems into its dependency graph.

pub mod deadline;
pub mod env_compat;
pub mod limits;
pub mod lru_map;
pub mod ndjson;
pub mod output;
pub mod singleflight;
pub mod supervisor;

#[cfg(test)]
pub(crate) mod test_util {
    use std::ffi::OsString;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;

    pub(crate) fn coverage_relaxed(d: Duration) -> Duration {
        if std::env::var_os("LLVM_PROFILE_FILE").is_some()
            || std::env::var_os("CARGO_LLVM_COV").is_some()
        {
            d * 4
        } else {
            d
        }
    }

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) fn env_serial() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) struct EnvGuard {
        saved: Vec<(String, Option<OsString>)>,
    }

    pub(crate) fn bind_env(_serial: &MutexGuard<'static, ()>) -> EnvGuard {
        EnvGuard { saved: Vec::new() }
    }

    impl EnvGuard {
        pub(crate) fn set(mut self, key: &str, value: &str) -> Self {
            self.remember(key);
            std::env::set_var(key, value);
            self
        }

        pub(crate) fn remove(mut self, key: &str) -> Self {
            self.remember(key);
            std::env::remove_var(key);
            self
        }

        fn remember(&mut self, key: &str) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), std::env::var_os(key)));
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.iter().rev() {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
