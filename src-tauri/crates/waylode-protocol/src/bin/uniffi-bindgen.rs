//! Pinned in-crate UniFFI bindgen CLI for `waylode-protocol`.
//!
//! Invoked by `apps/mobile/scripts/build-rust-ffi.sh` to generate Swift and Kotlin
//! bindings directly from the compiled `waylode_protocol` library using the exact
//! `uniffi` version pinned in `Cargo.lock`.

fn main() {
    uniffi::uniffi_bindgen_main();
}
