# Verification Plan: 005 - Feature Enablement, Finer Visibility & Mods

## Deterministic Gates

1. **Specification validation:** `devcouncil spec validate 005 --strict --json --project-root /Users/bharath/Code/devtools/GitPulse`
2. **Phase 1, Rust:**
   - `cargo test --manifest-path src-tauri/Cargo.toml --lib tool_config`
   - `cargo test --manifest-path src-tauri/Cargo.toml --lib ci_watch`
   - `cargo test --manifest-path src-tauri/Cargo.toml --lib verification_driver`
   - `cargo test --manifest-path src-tauri/Cargo.toml --lib devmap::live`
   - `cargo test --manifest-path src-tauri/Cargo.toml --test acl_contract --test hermetic_contract --test supervised_threads`
3. **Phase 1, frontend:**
   - `bunx vitest run src/lib/features src/lib/views src/lib/desktop src/lib/palette src/lib/repos src/lib/components/SettingsModal.test.ts`
   - `bunx vitest run scripts/documented-counts-contract.test.ts scripts/enum-variant-contract.test.ts scripts/check-ipc-contract.test.ts`
   - `bun run check`
   - `bun run check:ipc`
4. **Before merge to main:** the full gate in `CONTRIBUTING.md`: fmt, clippy `-D warnings`, nextest, full vitest, `bun run build`, and browser `--all`.

## Evidence Rules

- **Counted tests:** a test filter counts only when the run reports at least one test executed.
- **Pre-fix failure:** each enforcement test fails against the snapshot base (`d6551f333`) and passes on the lane.
- **Under host load:** a check that could not run is reported as not run, never as passed.

## Manual Review

- **No widening:** no code path lets enablement open a socket, touch the Keychain, or grant an edition capability.
- **No silent fallback:** every door refusal is visible.
- **No overwrite:** an unreadable block is never overwritten.

## Not Covered Here

- Phases 2-4.
- The live app check (disable a view, quit, relaunch). It runs after the app is rebuilt from the landed branch.
