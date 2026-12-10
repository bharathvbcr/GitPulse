//! Standalone integration-test crate for headless Waylode binaries.
//!
//! `src-tauri/Cargo.toml` declares desktop crates (`tauri`, `tao`, `wry`, and
//! Linux `gtk`) in `[dev-dependencies]`, which Cargo always resolves during
//! `cargo test` even with `--no-default-features`. Running the headless process
//! integration tests from this standalone crate keeps the dependency graph free
//! of GUI, GTK3, and WebKit2GTK packages while sharing the exact test sources
//! with desktop test runs.
