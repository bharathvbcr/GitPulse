# Verification Plan: 004 - Remote Agents From The Dock & Session Posture

## Deterministic Gates

1. **Specification validation:** `devcouncil spec validate 004 --strict --json --project-root /Users/bharath/Code/devtools/GitPulse`
2. **Phase 0, terminal layer:**
   - `bun run vitest run src/lib/terminal/commandBlocks.test.ts`
   - `bun run vitest run src/lib/terminal/copyActions.test.ts`
   - `cargo test --manifest-path src-tauri/Cargo.toml --lib osc7_with_a_foreign_host_is_ignored`
3. **Phase 1, runner (train base):** `cargo test --manifest-path src-tauri/Cargo.toml --lib runner::`, which must include `registry_tolerates_unknown_launcher_per_session`, `tmux_permission_denied_is_not_no_sessions`, `batch_argv_carries_keepalive_and_short_persist` and `remote_dir_quoting_accepts_real_folders`.
4. **Phase 3, gate proxy:** `cargo test --manifest-path crates/waylode-gate-proxy/Cargo.toml`
5. **Phase 4, parity:** `bun run vitest run scripts/check-schema-parity.test.ts`

## Evidence Rules

- **Counted tests:** a test filter counts only when the run reports at least one test executed.
- **Pre-fix failure:** each fix's new test is shown failing on the pre-fix code (its output is recorded in the lane report).
- **Under host load:** a test that could not run is reported as not run, never as passed.

## Manual Review

- **One display source:** no surface states "gated" or "trusted" for a remote user host.
- **No new ssh builders:** none appears outside `runner::ssh`. Check with `rg -n 'Command::new\("ssh"\)|"/usr/bin/ssh"' src-tauri/src` and review every hit.
- **Contract alignment:** `contracts/session-identity.schema.json` matches the Rust types once `[T-14]` lands.

## Not Covered Here

Isolation-lane evidence producers, the Manvi policy rule for `[T-23]`, and any live-host SSH behaviour are outside this repository's automated gates.
