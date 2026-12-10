# Bundled Tauri Sidecars

This directory holds target-suffixed companion binaries bundled via Tauri's
`bundle.externalBin` configuration (`devmap`, `dcstore`, `dcverify`, `dcgrep`,
and `manvi` on macOS and Linux).

- Release builds populate this directory via `node scripts/build-sidecars.mjs --target <triple>`
  and enforce non-empty binaries with `WAYLODE_REQUIRE_SIDECARS=1`.
- Local `cargo check` / `cargo test` / `cargo clippy` runs synthesize 0-byte
  placeholders in `src-tauri/build.rs` when `WAYLODE_REQUIRE_SIDECARS` is not
  set. Runtime resolution rejects 0-byte or non-executable files so placeholders
  are never treated as installed tools.
