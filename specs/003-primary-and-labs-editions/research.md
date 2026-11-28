# Research & Design Rationale: 003 - Waylode Primary (Free) & Waylode Labs Editions

## 1. Verified Boundary & Pricing Discipline Audit (2026-11-26)

1. **Zero Local Paywall Boundary**:
   - *Evidence*: Public `bharathvbcr/GitPulse` ships all local ADE views, Git sandbox, multi-forge support, worktree orchestration, Mavi, `waylode-mcp`, `waylode-ptyd`, `sysload`, solo spend tracking, and local DevCouncil/Manvi integrations under `MIT OR Apache-2.0` (`src-tauri/Cargo.toml:8`).
   - *Rule*: Any capability executing on the developer's workstation or on user-paid BYOK compute (`SSH runners`, `cloud_vms`, multi-forge clients, user provider keys/plans, local `policy_bundles`, local JSON `audit_export`, solo AI runaway circuit breakers, CLI `devcouncil pr-gate`, and public OSS `DevCouncil PR Gate`) is permanently **Waylode Primary** (`requires_sign_in: false`, `paywalled: false`).

2. **Server-Backed Labs Tier Split (`free`, `pro`, `team`, `enterprise`)**:
   - *Why one unified Labs subscription*: Users adopt Waylode, DevCouncil, Manvi, MarkDev, and Graft as one stack. Billing each tool separately creates subscription sprawl; unifying Labs tiers over `gitpulse-relay` (`FCL-1.0-MIT`) lets solo *Labs Geek* (`pro`), *Labs Geek Squad* (`team` per Space/Org), and *Enterprise* (`enterprise`) cover real server costs (R2 blob offload, Space presence/collision radar, hosted Checks API apps, org policy/SIEM/SSO/MDM).
   - *Crypto & public hygiene*: `device_sync`, `secrets_vault`, `team_killswitch`, and `markdev-sync` stay gated behind an external E2EE crypto review; `labs/**` stays off public `origin`.

3. **Wave A Read-Only Code Drift Audit on `waylode-labs` (`2026-11-26`)**:
   - **`DRIFT-LABS-01`**: `features/registry.rs` (`waylode-labs`) keeps `is_labs: true` (`L501, 524, 547, 570, 593`) on `external_task_sources`, `email_task_sync`, `cloud_vms`, `policy_bundles` (`Local`), and `audit_export` (`Local`) despite marking `paywalled: false, requires_sign_in: false, min_plan: Plan::Free`; `L1369-1376` also retains a dead `"policy_bundles" | "audit_export"` `LockedSignInRequired` match arm behind `check_labs_entitlement(def.id, signed_in)` (which evaluates `Ok` via `L721` only because `requires_sign_in == false`).
   - **`GAP-LABS-01`**: `task_sharing` (`L472-493`) is modeled only as `Pro` (`requires_sign_in: true, paywalled: true`) with no distinct `free` share-receiving inbox feature row, and `policy_bundles` / `audit_export` do not yet split local Primary (`requires_sign_in: false`) vs Enterprise relay/SIEM (`min_plan: Plan::Enterprise, requires_sign_in: true`).
   - **Verified Clean Alignment**: `Plan::label` (`L67-74`) and `src/lib/account/account.ts:335-340` (`TIER_LABELS`) in `waylode-labs` match `contracts/edition-boundary.schema.json` (`free`→`"Free"`, `pro`→`"Labs Geek"`, `team`→`"Labs Geek Squad"`, `enterprise`→`"Enterprise"`).

## 2. Alternatives Considered (EGM)

| Decision | Option A (Chosen) | Option B (Rejected) | Why Option B Was Rejected |
| --- | --- | --- | --- |
| Paywall rule | Charge only for hosted relay, R2 cache, private-repo PR Gate, team Space coordination, and org governance; keep all local + BYOK + multi-forge + solo spend free | Gate SSH runners, `cloud_vms`, local audit export, or local `manvi` features behind `pro` | Artificial local paywalls break local-first developer trust and force sign-in onto offline workflows. |
| Ecosystem billing | Unified Waylode Labs subscription in `gitpulse-relay`, zero billing code in DevCouncil or Manvi | Add separate account/entitlement modules inside DevCouncil and Manvi | Coupling billing into core modules violates single-responsibility ownership and complicates OSS contributors. |
| Public/private repo split | Keep `bharathvbcr/GitPulse` (`MIT OR Apache-2.0`) clean on `origin`; isolate Labs modules in `GitPulse-labs` + `gitpulse-relay` | Mix proprietary server code into `bharathvbcr/GitPulse` under runtime flags | Mixing proprietary sync/billing code into the public repo risks license confusion and accidental secret/config leaks. |
