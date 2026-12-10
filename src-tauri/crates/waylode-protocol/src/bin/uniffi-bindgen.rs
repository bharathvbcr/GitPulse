//! UniFFI binding generator CLI for `waylode-protocol` (Swift + Kotlin).
//!
//! Invoked by `apps/mobile/scripts/build-rust-ffi.sh` via:
//! `cargo run --manifest-path src-tauri/crates/waylode-protocol/Cargo.toml --features uniffi-cli --bin uniffi-bindgen -- generate ...`

fn main() {
    uniffi::uniffi_bindgen_main();
}
