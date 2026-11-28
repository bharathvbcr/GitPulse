# Quickstart: 004 - Remote Agents From The Dock & Session Posture

Validate the spec:

```sh
devcouncil spec validate 004 --strict --project-root /Users/bharath/Code/devtools/GitPulse
```

Phase 0 checks, on a lane cut from `main`:

```sh
bun run vitest run src/lib/terminal/commandBlocks.test.ts src/lib/terminal/copyActions.test.ts
CARGO_BUILD_JOBS=2 cargo test --manifest-path src-tauri/Cargo.toml --lib osc7_with_a_foreign_host_is_ignored -- --test-threads=2
```

Phase 1 checks, on a lane cut from `train/2026-11-28-primary`:

```sh
CARGO_BUILD_JOBS=2 cargo test --manifest-path src-tauri/Cargo.toml --lib runner:: -- --test-threads=2
```

Phase 3 check, on the gate-proxy crate:

```sh
cargo test --manifest-path crates/waylode-gate-proxy/Cargo.toml
```
