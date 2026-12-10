# Verification Plan: 003 - Waylode Primary (Free) & Waylode Labs Editions

## Deterministic Gates

1. **Specification validation**
   - `devcouncil spec validate 003 --strict --json --project-root "$PWD"`
2. **Host edition gates** (Rust)
   - `cargo test --manifest-path src-tauri/Cargo.toml free_tier_and_disabled_opt_in_refuse_with_exit_4`
   - `cargo test --manifest-path src-tauri/Cargo.toml primary_offline_and_tier_crypto_gates_enforce_zero_calls`
   - `cargo test --manifest-path src-tauri/Cargo.toml pro_team_and_enterprise_byoc_bundle_validation`
   - `cargo test --manifest-path src-tauri/Cargo.toml remote`
3. **Disclosure contract**
   - `bun run vitest run scripts/update-privacy-contract.test.ts`
4. **Contract parity** (after `[T-08]` and `[T-09]` land)
   - `cargo test --manifest-path src-tauri/Cargo.toml edition_contract`
5. **Primary BYOK separation** (SC-007; a test after `[T-12]` lands)
   - `rg -n "RelayCapability|is_primary_offline|evaluate_capability_gate|RemoteControlConfig" src-tauri/src/runner src-tauri/src/github/forge src-tauri/src/github/forge/trackers.rs src-tauri/src/insights/spend.rs` prints nothing
6. **Public hygiene**
   - `devmap doc-drift --json` (no findings, and no link to a private or ignored Labs document)
   - `bun run vitest run scripts/owner-home-path-contract.test.ts scripts/brand-rename-contract.test.ts scripts/architecture-docs-contract.test.ts scripts/documented-counts-contract.test.ts scripts/archive-separation-contract.test.ts`
   - Cross-check `contracts/edition-boundary.schema.json` against the sibling `DevCouncil/specs/003-stack-boundaries-and-non-overlap/contracts/ownership-matrix.json` and Manvi `specs/001`-`002` when those checkouts are present.

## Manual Review

- Confirm `git diff -- specs/003-primary-and-labs-editions/contracts/` is intentional whenever a capability or tier changes, and that the same change appears in `src-tauri/src/remote/config.rs`.
- Confirm no Labs-only file or link is added to the public tree; `labs/**` stays in the private `GitPulse-labs` repository.

## Not Covered Here

Relay server behavior, billing, R2 storage and the external E2EE review are outside this repository and are listed under "Unverified" in `research.md`.