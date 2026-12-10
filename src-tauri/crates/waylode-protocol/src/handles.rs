//! Thread-safe synchronized handle tables for [`NoiseHandshake`] and [`TunnelSession`].
//!
//! Both the C ABI (`ffi_c`) and Android JNI (`ffi_jni`) store stateful Noise objects here
//! and hand out opaque monotonically increasing `u64` IDs (starting at `1`; `0` is always
//! invalid). Because raw pointers are never dereferenced across FFI, double-free and
//! use-after-free are structurally impossible.

use crate::crypto::{NoiseHandshake, TunnelSession};
use crate::error::{ProtocolError, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);

static HANDSHAKES: LazyLock<Mutex<HashMap<u64, NoiseHandshake>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static TUNNELS: LazyLock<Mutex<HashMap<u64, TunnelSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn alloc_id() -> u64 {
    loop {
        let id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Inserts a [`NoiseHandshake`] into the synchronized table and returns its unique non-zero ID.
pub(crate) fn insert_handshake(handshake: NoiseHandshake) -> Result<u64> {
    let id = alloc_id();
    let mut map = HANDSHAKES
        .lock()
        .map_err(|_| ProtocolError::Noise("handshake table mutex poisoned".to_string()))?;
    map.insert(id, handshake);
    Ok(id)
}

/// Removes and returns a [`NoiseHandshake`] by ID, or `None` if already consumed/freed/invalid.
pub(crate) fn take_handshake(id: u64) -> Result<Option<NoiseHandshake>> {
    if id == 0 {
        return Ok(None);
    }
    let mut map = HANDSHAKES
        .lock()
        .map_err(|_| ProtocolError::Noise("handshake table mutex poisoned".to_string()))?;
    Ok(map.remove(&id))
}

/// Removes and drops a [`NoiseHandshake`] by ID. Safe no-op if `id` is `0` or already freed.
pub(crate) fn free_handshake(id: u64) {
    if id == 0 {
        return;
    }
    if let Ok(mut map) = HANDSHAKES.lock() {
        let _ = map.remove(&id);
    }
}

/// Inserts a [`TunnelSession`] into the synchronized table and returns its unique non-zero ID.
pub(crate) fn insert_tunnel(session: TunnelSession) -> Result<u64> {
    let id = alloc_id();
    let mut map = TUNNELS
        .lock()
        .map_err(|_| ProtocolError::Noise("tunnel table mutex poisoned".to_string()))?;
    map.insert(id, session);
    Ok(id)
}

/// Executes a closure with mutable access to a [`TunnelSession`] by ID.
/// Returns `Ok(None)` if `id` is `0` or does not exist in the table.
pub(crate) fn with_tunnel_mut<T>(
    id: u64,
    f: impl FnOnce(&mut TunnelSession) -> Result<T>,
) -> Result<Option<T>> {
    if id == 0 {
        return Ok(None);
    }
    let mut map = TUNNELS
        .lock()
        .map_err(|_| ProtocolError::Noise("tunnel table mutex poisoned".to_string()))?;
    match map.get_mut(&id) {
        Some(session) => f(session).map(Some),
        None => Ok(None),
    }
}

/// Removes and drops a [`TunnelSession`] by ID. Safe no-op if `id` is `0` or already freed.
pub(crate) fn free_tunnel(id: u64) {
    if id == 0 {
        return;
    }
    if let Ok(mut map) = TUNNELS.lock() {
        let _ = map.remove(&id);
    }
}
