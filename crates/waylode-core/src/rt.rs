//! The one place `waylode-core` meets an async runtime.
//!
//! `waylode-core` uses a plain tokio runtime built by `pools::build_async_runtime`.
//! The desktop shell (`src-tauri`) hands the same sized runtime to `tauri::async_runtime::set`.

/// A bounded channel. `tauri::async_runtime::channel` is a re-export of this
/// function, so callers see the same type.
pub use tokio::sync::mpsc::channel;

/// Runs `future` to completion on a lazily built plain tokio runtime, sized the
/// same way the desktop app sizes its runtime.
#[cfg(test)]
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::sync::OnceLock;
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            crate::pools::build_async_runtime(crate::pools::logical_cpus())
                .expect("headless async runtime")
        })
        .block_on(future)
}
