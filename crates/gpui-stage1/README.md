# Waylode GPUI Stage 1 Parity Gate Workspace

This is a **strictly isolated** Cargo workspace (`edition = "2024"`, exact-pinned
`gpui = "=0.3.0"` from crates.io) created to evaluate GPUI for a standalone
Stage 1 terminal pane without touching the shipping Tauri application
(`src-tauri/Cargo.toml`, `rust-toolchain.toml`, `src-tauri/deny.toml`).

See [docs/GPUI_STAGE1_PARITY_GATE.md](../../docs/GPUI_STAGE1_PARITY_GATE.md)
for the complete Stage 1 gate report, strengths/weaknesses analysis, `cargo-deny`
audit results, and owner sign-off checklist.

## Commands

```bash
# Build the isolated Stage 1 workspace (locked)
cargo check --manifest-path crates/gpui-stage1/Cargo.toml --locked

# Run unit tests + headless #[gpui::test] EntityInputHandler & A11ySubtreeBuilder checks
cargo test --manifest-path crates/gpui-stage1/Cargo.toml

# Run lints and formatting
cargo fmt --manifest-path crates/gpui-stage1/Cargo.toml --check
cargo clippy --manifest-path crates/gpui-stage1/Cargo.toml --all-targets -- -D warnings

# Run the repeatable Stage 1 parity checklist & waylode-vt microbenchmarks
cargo run --manifest-path crates/gpui-stage1/Cargo.toml --release -- --check-parity

# Emit machine-readable JSON
cargo run --manifest-path crates/gpui-stage1/Cargo.toml --release -- --check-parity --json

# Probe a running waylode-ptyd Unix socket (Protocol 6)
cargo run --manifest-path crates/gpui-stage1/Cargo.toml -- --connect-ptyd /path/to/waylode-ptyd.sock

# Run the standalone cargo-deny audit against all 6 desktop targets
cargo deny --manifest-path crates/gpui-stage1/Cargo.toml check
```

## Guardrails

- **Stage 1 only**: Do not start Stage 2 (`wry` webview hosting) or Stage 3
  (Svelte view replacement) in this workspace.
- **No shipping build drift**: Never add `gpui` to `src-tauri/Cargo.toml` or
  alter the `gui` feature gated by `scripts/headless-build-contract.test.ts`.
- **No silent waivers**: Keep failing upstream accessibility and IME checks
  explicitly recorded with their `zed-industries/gpui` issue links.
