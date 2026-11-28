# Quickstart: 005 - Feature Enablement, Finer Visibility & Mods

Validate the spec:

```sh
devcouncil spec validate 005 --strict --project-root /Users/bharath/Code/devtools/GitPulse
```

Phase 1 checks, on `feat/feature-enablement`:

```sh
bunx vitest run src/lib/features src/lib/views src/lib/desktop src/lib/palette src/lib/components/SettingsModal.test.ts
CARGO_BUILD_JOBS=2 cargo test --manifest-path src-tauri/Cargo.toml --lib features -- --test-threads=2
cargo test --manifest-path src-tauri/Cargo.toml --test acl_contract
bun run check:ipc
```
