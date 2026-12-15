# `experiments/gpui-terminal` (Stage 1 Isolated Workspace)

Standalone Cargo workspace for Waylode's Stage 1 GPUI terminal spike.

## Isolation Contract

- **Separate Cargo workspace and lockfile:** This directory declares its own
  `[workspace]` in `Cargo.toml` and owns its own `Cargo.lock`. It is never
  referenced by `src-tauri/Cargo.toml`.
- **No `gpui` in `src-tauri`:** `scripts/gpui-isolation-contract.test.ts` fails
  CI if any `gpui` / `gpui_*` / `gpui-*` crate appears in `src-tauri/Cargo.toml`
  or `src-tauri/Cargo.lock` before Stage 1 owner sign-off.
- **Toolchain scoping:** The repository root `rust-toolchain.toml` remains
  pinned to `1.100.0` for `src-tauri`. If a GPUI revision requires a newer
  stable toolchain, scope it locally in
  `experiments/gpui-terminal/rust-toolchain.toml` rather than changing the root
  toolchain file.
- **Stage-gate scope:** Stay strictly within Stage 1 (terminal rendering and
  benchmarking on top of `waylode-vt` + `waylode-ptyd`). Stage 2 and Stage 3
  remain blocked pending owner sign-off in `docs/GPUI_TRADEOFF_LEDGER.md`.

## Reuse Boundaries

- **Terminal state core:** Linked by local path from
  `../../src-tauri/crates/waylode-vt` (`waylode_vt::VtCore`).
- **PTY host daemon:** Communicates with `waylode-ptyd`
  (`src-tauri/src/bin/waylode-ptyd.rs`) over its existing Unix-domain
  `SOCK_STREAM` framing protocol (`src-tauri/src/terminal/host/proto.rs`,
  `PROTOCOL = 6`).

## Build & Test

```bash
cargo test --manifest-path experiments/gpui-terminal/Cargo.toml --locked
```

To probe a running `waylode-ptyd` Unix socket (Unix only):

```bash
cargo run --manifest-path experiments/gpui-terminal/Cargo.toml -- --socket /path/to/host.sock
```
