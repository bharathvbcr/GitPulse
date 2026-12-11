//! The one place the library meets an async runtime.
//!
//! With `gui` the runtime is `tauri::async_runtime`, which is tokio underneath:
//! `run()` hands it the sized runtime from `pools` and every caller shares that
//! one. Without `gui` there is no Tauri, so the same calls go to a plain tokio
//! runtime built by `pools::build_async_runtime`. Either way there is exactly one
//! runtime in the process; this module only decides which owner holds it.

use std::sync::OnceLock;

/// A bounded channel. `tauri::async_runtime::channel` is a re-export of this
/// function, so a caller sees the same type with or without `gui`.
pub(crate) use tokio::sync::mpsc::channel;

static INSTALLED: OnceLock<tokio::runtime::Handle> = OnceLock::new();
static FALLBACK_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// Gives Tauri the sized runtime. It must run before any other
/// `tauri::async_runtime` use in the process, because the first use builds a
/// default one and a later `set` panics (see `pools::install_async_runtime`).
#[cfg(feature = "gui")]
pub(crate) fn set(handle: tokio::runtime::Handle) {
    let _ = INSTALLED.set(handle.clone());
    tauri::async_runtime::set(handle);
}

/// Returns a handle to the process's shared Tokio runtime.
///
/// Prefers the currently entered runtime, then the runtime installed by
/// `pools::install_async_runtime` (`rt::set`), and finally a lazily-created
/// shared runtime sized by `pools::build_async_runtime` (used in unit tests
/// and headless binaries that never call `run()`).
pub(crate) fn handle() -> tokio::runtime::Handle {
    if let Ok(current) = tokio::runtime::Handle::try_current() {
        return current;
    }
    if let Some(installed) = INSTALLED.get() {
        return installed.clone();
    }
    FALLBACK_RUNTIME
        .get_or_init(|| {
            crate::pools::build_async_runtime(
                std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get),
            )
            .expect("shared async runtime")
        })
        .handle()
        .clone()
}

/// Spawns an async task onto the shared Tokio runtime.
pub(crate) fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle().spawn(future)
}

/// Runs a blocking closure on the shared Tokio runtime's blocking pool so
/// Tokio worker threads and Tauri command threads are never stalled.
pub(crate) fn spawn_blocking<F, R>(f: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    handle().spawn_blocking(f)
}

/// Runs `future` to completion on the process runtime, from a thread that is
/// not already inside it.
#[cfg(all(test, feature = "gui"))]
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tauri::async_runtime::block_on(future)
}

/// The headless counterpart: a lazily built plain tokio runtime, sized the same
/// way `run()` sizes the app's.
#[cfg(all(test, not(feature = "gui")))]
pub(crate) fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::sync::OnceLock;
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            crate::pools::build_async_runtime(
                std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get),
            )
            .expect("headless async runtime")
        })
        .block_on(future)
}
