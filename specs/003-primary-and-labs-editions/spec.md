# Feature: 003 - Waylode Primary (Free) & Waylode Labs Editions

> **Status (2026-11-28)**: The edition boundary is implemented in the Waylode host (`src-tauri/src/remote/config.rs`, `src-tauri/src/commands/labs.rs`) and pinned by `contracts/edition-boundary.schema.json`. The hosted side (`gitpulse-relay`, `GitPulse-labs`) lives in private repositories that this checkout does not contain, so claims about it are recorded as unverified in `research.md`. The Primary bring-your-own-key surfaces in this repository (SSH and cloud runners in `src-tauri/src/runner/`, multi-forge clients in `src-tauri/src/github/forge/`, external task sources in `src-tauri/src/task_source/`, solo spend in `src-tauri/src/insights/spend.rs`) are classified here as Primary and never consult the relay gates. Canonical owner: **Waylode** (this repository).

## 1. Problem Statement & Motivation

Waylode ships as one desktop app with two editions. **Waylode Primary** is free and open source (`MIT OR Apache-2.0`, see `LICENSE-MIT` and `LICENSE-APACHE`) and works with no account and no network beyond Git and the tools the user connects. **Waylode Labs** is a paid, signed-in subscription served by the separately licensed `gitpulse-relay` (tier IDs `free`, `pro`, `team`, `enterprise`).

Without an enforced boundary, three failures are likely: a local feature quietly gains a sign-in or paywall, the Primary app opens a socket or Keychain prompt before the user has opted in to Labs, or a Labs capability that depends on unreviewed end-to-end encryption (E2EE) runs against real customer data. This spec records the boundary as it exists in code, and the open work needed to make the contract and the code verifiably agree.

## 2. Canonical Ownership & Non-Overlap Boundary

| Boundary | Surfaces & Responsibilities | Source of Truth |
| --- | --- | --- |
| **Owns** | The edition contract (`specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json`, schema version 2); host-side tier and capability gating (`Tier`, `RelayCapability`, `evaluate_capability_gate`, `evaluate_metered_compute_consent_gate`, `is_primary_offline` in `src-tauri/src/remote/config.rs`); the `wayloded --relay` refusal path (`src-tauri/src/remote/mod.rs`); the `cmd_labs_*` / `cmd_space_*` / `cmd_team_*` commands (`src-tauri/src/commands/labs.rs`); the `waylode_team_*` MCP surface (`src-tauri/src/mcp/team.rs`); the user-facing disclosures `PRIVACY.md` and `TELEMETRY.md` (defining the three trust boundaries: Primary local/BYOK, Labs E2EE relay, and Opt-In Metered Labs Compute); the Primary classification of every local and BYOK feature: SSH and BYOK `cloud_vms` runners (`src-tauri/src/runner/`), multi-forge clients for GitHub, GitLab and Bitbucket (`src-tauri/src/github/forge/`), external task sources (`src-tauri/src/task_source/`) and solo AI spend with runaway circuit breakers (`src-tauri/src/insights/spend.rs`). | this repository |
| **Delegates To** | Server-side entitlement resolution, billing, R2 storage, relay routes, metered **AWS Bedrock** inference proxy (`metered_bedrock_inference`), Labs-managed **hosted sandboxed VMs** (`hosted_sandboxed_vms`), and the Manvi-locked **credit / bounty ledger** (`labs_credit_bounty_ledger`) → private `gitpulse-relay` (`internal/entitlements`). Labs feature registry, fail-closed metered compute consent gate, and the `labs/**` modules → private `GitPulse-labs`. Policy evaluation inside an org-signed bundle → **Manvi**; Manvi's local harness, policy, audit export and spend accounting stay Primary. Local DevCouncil tools and the public `DevCouncil PR Gate` stay Primary, while the hosted private-repo PR Gate, the R2 `devmap` cache and `devmap federate` are Labs → **DevCouncil** (`specs/003-stack-boundaries-and-non-overlap`). | `gitpulse-relay`, `GitPulse-labs`, `Manvi`, `DevCouncil/specs/003-stack-boundaries-and-non-overlap` |
| **Non-Goals / Forbidden Overlaps** | Never add `requires_sign_in` or a paywall to a local or bring-your-own-key (BYOK) feature, including SSH and BYOK `cloud_vms` runners (distinct from Labs-managed `hosted_sandboxed_vms`), multi-forge clients, user model keys and plans, local policy bundles, local JSON audit export, and solo AI spend tracking and runaway circuit breakers; never open a socket or touch the Keychain while Primary is offline; never ship `labs/**` code or links into the public build; never store or proxy the user's SSH, cloud or provider credentials (`primary_byok_never_proxied`); never dispatch metered Bedrock inference or hosted sandboxed VMs without explicit opt-in consent (`metered_compute_explicit_consent_required`) and hard spend caps (`metered_compute_hard_spend_cap_required`); never describe metered Bedrock prompts or hosted VM execution as end-to-end encrypted; never carry billing logic into DevCouncil or Manvi. | `plan.md`, `src-tauri/src/remote/config.rs`, `docs/SUBSCRIPTION_IMPLEMENTATION_PLAN.md` |

## 3. User Stories & Acceptance Scenarios

### US1: Primary Works Offline With No Account (Priority: P1)
As a developer who has never signed in,
I want every local Waylode feature to work with no account, no paywall and no relay traffic,
So that the free edition is complete on its own and I am never prompted for a Keychain item I did not ask for.

**Acceptance Scenarios**:
- **Scenario 1: Default configuration is offline**
  - **Given** a default `RemoteControlConfig` (`tier = free`, `signed_in = false`, `remote_control_enabled = false`)
  - **When** `is_primary_offline` is evaluated and a relay capability gate or `RelayClient::list_spaces` is attempted
  - **Then** the gate returns `RelayGateError::FreeOrDisabled`, the client returns `RelayTransportError::PrimaryOffline`, and the mock transport records zero requests.
- **Scenario 2: `wayloded --relay` refuses before opening anything**
  - **Given** a `free` tier or `remote_control_enabled = false`
  - **When** `evaluate_relay_gate` runs
  - **Then** it fails with exit code `4` (`EXIT_CODE_FREE_OR_DISABLED`) before any Unix socket or network connection is opened.
- **Scenario 3: BYOK runners, multi-forge clients and solo spend need no account**
  - **Given** a default `RemoteControlConfig` (signed out, `free`, remote control disabled)
  - **When** the user adds an SSH host or a `cloud_vms` runner on their own AWS account, connects a GitLab or Bitbucket remote, imports issues from an external tracker, or reads solo AI spend and its circuit breakers
  - **Then** each works with no sign-in prompt and no paywall, no relay gate is consulted, and the user's SSH keys, cloud credentials, forge tokens and provider keys are never sent to `gitpulse-relay` or any Waylode-operated server. The one credential that leaves the Mac is the opt-in Claude sign-in token, which goes only to a runner host the user approved (see *Remote Runners: The Mac Sign-In Token* in `docs/SECURITY.md`).

### US2: Tier Gates Map Capabilities To Wire Tiers (Priority: P1)
As a Waylode Labs subscriber,
I want each hosted capability available only at its documented tier,
So that `free`, `pro` (Labs Geek), `team` (Labs Geek Squad) and `enterprise` behave exactly as the edition contract says.

**Acceptance Scenarios**:
- **Scenario 1: Signed-in free tier gets the share-receiving inbox only**
  - **Given** `tier = free`, `signed_in = true`, `remote_control_enabled = true`
  - **When** capability gates are evaluated
  - **Then** `ShareReceivingInbox` is allowed, and `MobileSteering` and `SpaceRadar` are refused with `FreeOrDisabled`.
- **Scenario 2: Pro allows personal capabilities but not Space capabilities**
  - **Given** `tier = pro`, signed in, `allow_unreviewed_crypto = true`
  - **When** `R2DevmapCache` and `TeamBlast` are evaluated
  - **Then** `R2DevmapCache` is allowed and `TeamBlast` is refused because `allows_space_labs` is false below `team`.

### US3: Unreviewed E2EE Capabilities Fail Closed (Priority: P1)
As a security reviewer,
I want device sync, Space presence, team blast, cloud A2A and the team kill switch to stay disabled until the external cryptographic review is recorded,
So that no real customer payload flows through unreviewed encryption.

**Acceptance Scenarios**:
- **Scenario 1: Team tier without the audit flag is refused**
  - **Given** `tier = team`, signed in, remote control enabled, `allow_unreviewed_crypto = false`
  - **When** a capability for which `requires_crypto_audit_gate` is true is evaluated
  - **Then** the gate returns `RelayGateError::CryptoAuditGateActive` (exit code `4`) and no relay call is made.

### US4: Enterprise Policy Bundles Are Signature-Verified (Priority: P2)
As an organization administrator,
I want a policy bundle to take effect only when it carries a valid Ed25519 signature from the pinned organization key inside its time window,
So that a forged, expired or wrong-tier bundle cannot change how agents are approved.

**Acceptance Scenarios**:
- **Scenario 1: Invalid bundles are rejected**
  - **Given** an organization bundle with `tier = enterprise` and `sig_ed25519_b64`, a pinned verifying key, and a TTL of at most `MAX_ORG_BUNDLE_TTL_SECS`
  - **When** the bundle is verified
  - **Then** a missing or bad signature, a non-enterprise tier, or an expired or too-long window yields `RelayGateError::InvalidEnterpriseBundle` (exit code `1`).

### US5: The Contract And The Code Cannot Silently Drift (Priority: P2)
As a Waylode maintainer,
I want a test that compares `contracts/edition-boundary.schema.json` with the `Tier` and `RelayCapability` definitions,
So that renaming a capability or flipping a tier's `requires_sign_in` fails a gate instead of shipping.

**Acceptance Scenarios**:
- **Scenario 1: Parity check between schema example and Rust**
  - **Given** the `examples[0]` document in the schema and `RelayCapability::as_str`, `RelayCapability::minimum_tier` and `Tier::edition`
  - **When** the parity test runs
  - **Then** every capability string in the example is produced by a Rust capability at the same tier and edition, and every Rust capability appears in the example or in a documented exception list.

## 4. Success Metrics & Testability Criteria

- **SC-001**: `cargo test --manifest-path src-tauri/Cargo.toml free_tier_and_disabled_opt_in_refuse_with_exit_4` passes, pinning the exit-code `4` refusal before any socket opens.
- **SC-002**: `cargo test --manifest-path src-tauri/Cargo.toml primary_offline_and_tier_crypto_gates_enforce_zero_calls` passes, asserting `request_count() == 0` in Primary offline mode and the free, pro and team capability matrix.
- **SC-003**: `cargo test --manifest-path src-tauri/Cargo.toml pro_team_and_enterprise_byoc_bundle_validation` passes, covering organization bundle validation.
- **SC-004**: `bun run vitest run scripts/update-privacy-contract.test.ts` passes, covering the disclosed network paths in `PRIVACY.md` and `TELEMETRY.md`.
- **SC-005**: `devcouncil spec validate 003 --strict --project-root "$PWD"` returns `"valid": true` with no blocking findings.
- **SC-006**: After `[T-08]` lands, the edition-contract parity test fails when a capability string, its minimum tier or its edition differs between the schema and `src-tauri/src/remote/config.rs`.
- **SC-007**: `rg -n "RelayCapability|is_primary_offline|evaluate_capability_gate|RemoteControlConfig" src-tauri/src/runner src-tauri/src/github/forge src-tauri/src/task_source src-tauri/src/insights/spend.rs` finds no match: the Primary BYOK surfaces never consult a Labs gate. `[T-12]` turns this into a test.

## 5. Edge Cases, Exclusions & Open Questions

- **Edge Case - Free inbox needs sign-in**: The contract sets `requires_sign_in: true` for the `free` wire tier because the inbox is a relay route. In code this is `EffectiveRelayConfig::allows_capability`, which refuses a `free` tier that is not `signed_in`. Local features are unaffected.
- **Edge Case - Contract is narrower than code**: `RelayCapability` includes `team_presence`, `team_blast` and `cloud_a2a`, which the schema example does not list. `[T-09]` decides whether the schema gains them or the parity test lists them as documented exceptions.
- **Exclusion - Hosted side**: Stripe billing, R2 offload, the `gitpulse-relay` route table and the `labs/**` modules are not in this checkout. This spec does not assert their behavior.
- **Exclusion - Unreviewed E2EE**: The external cryptographic review is a scheduled item in `docs/SUBSCRIPTION_IMPLEMENTATION_PLAN.md`. It is not complete, so the crypto-audit gate stays active.
- **Exclusion - Capabilities with no host code**: `unlimited_private_pr_gates`, `team_spend_rollups`, `siem_soc2_audit_export`, `oidc_scim` and `mdm` appear in the contract but have no host-side gate in `src-tauri/src/remote/config.rs`.
- **Edge Case - Offline or air-gapped Enterprise**: An Enterprise bring-your-own-cloud relay is meant to run `gitpulse-relay` inside the customer's perimeter without reaching Waylode-hosted servers. Only the host-side `ByocRelay` gate is in this checkout; the relay packaging is not.
- **Exclusion - Private internal metadata**: Internal account numbers, private ruleset IDs, private Labs repository internals and work-in-progress branch hashes stay out of this public specification and are tracked in the private Labs repositories.
