# Data Model: 003 - Waylode Primary (Free) & Waylode Labs Editions

## 1. Wire Tier (`Tier`, `src-tauri/src/remote/config.rs:47`)

| Wire ID | Edition (`Tier::edition`) | Contract display name | Remote control allowed | Space capabilities allowed |
| --- | --- | --- | --- | --- |
| `free` | `primary` | Waylode Primary / Free Inbox | no | no |
| `pro` | `labs` | Labs Geek | yes | no |
| `team` | `labs` | Labs Geek Squad | yes | yes |
| `enterprise` | `labs` | Enterprise | yes | yes |

## 2. Relay Capability (`RelayCapability`, `config.rs`)

| Capability string | Minimum tier | Crypto-audit gate |
| --- | --- | --- |
| `share_receiving_inbox` | `free` | no |
| `device_sync` | `pro` | yes |
| `task_sharing_5`, `r2_devmap_cache`, `mobile_steering`, `private_pr_gates` | `pro` | no |
| `space_radar`, `team_presence`, `team_blast`, `cloud_a2a`, `team_killswitch` | `team` | yes |
| `org_signed_policy_bundles`, `byoc_relay` | `enterprise` | no |

## 3. Persisted And Effective Configuration

- **`RemoteControlConfig`** (file `remote-control.json`, `REMOTE_CONFIG_FILE`): `tier`, `signed_in`, `remote_control_enabled`, `allow_unreviewed_crypto`, `allow_teammate_auto_wake`, `relay_url`, `keychain_access_group`, `space_bindings`. The default is `free`, signed out, disabled.
- **`EffectiveRelayConfig`**: the result of a passed gate, carrying the resolved relay URL, approval policy, `pty_input_entitled`, `org_id` and `workspace_roots`.
- **`SpaceRepoBinding`**: `{ space_id, repo_root, canonical_remote?, opt_in_share }`. `opt_in_share` defaults to false and `repo_root` is never sent to the relay.
- **`RelayGateError`**: `FreeOrDisabled` and `CryptoAuditGateActive` (exit `4`), `InvalidEnterpriseBundle` and `InvalidRelayUrl` (exit `1`).
- **Enterprise bundle**: `{ org_id, tier = enterprise, relay_url?, remote_approval, allow_pty_input, issued_at, expires_at, key_id, sig_ed25519_b64 }`, signed over a `gitpulse-enterprise-policy/v1` domain-separated payload.

## 4. Edition Contract (`contracts/edition-boundary.schema.json` & `contracts/edition-boundary.schema.v2.json`)

- **v1 (`contracts/edition-boundary.schema.json`)**: JSON Schema 2020-12 document with `schema_version = 1`, `primary_edition` (`requires_sign_in = false`, `paywalled = false`, `byok_compute_allowed = true`), exactly four `wire_tiers`, and four `invariants` all fixed to true: `zero_local_paywalls`, `zero_telemetry_in_primary`, `relay_auth_required_for_labs`, `e2ee_audit_required_before_customer_payloads`. Kept unchanged side by side with v2 until downstream parity tasks (`[T-08]`–`[T-10]`) migrate to v2.
- **v2 (`contracts/edition-boundary.schema.v2.json`)**: Additive-breaking side-by-side schema (`schema_version = 2`) preserving all v1 `primary_edition`, `wire_tiers`, and `invariants` constraints, adding `invariants.all_primary_egress_declared = true`, and introducing the unified `opt_in_egress_paths` registry (`release_update_check`, `crash_report`, and `referral_confirmation`) enforced in CI by `scripts/primary-egress-privacy-contract.test.ts`. Each registered Primary egress path enforces `default_enabled = false`, `requires_explicit_user_action = true`, `requires_sign_in = false`, `auto_background_send = false`, `opens_relay_socket = false`, a strict `payload_schema` (`additionalProperties: false`), and explicit `forbidden_data_classes` prohibiting PII, repository paths or hashes, hardware IDs, and automatic background telemetry.

## 5. Primary BYOK Surfaces (no tier)

These run on the user's machine or on infrastructure the user pays for. None has a wire tier, none consults `RemoteControlConfig` or a relay gate, and each is `requires_sign_in: false`, `paywalled: false`.

| Surface | Code | Credentials and where they stay |
| --- | --- | --- |
| SSH runners | `src-tauri/src/runner/` (`ssh.rs`, `registry.rs`, `approval.rs`) | The user's SSH keys stay in `~/.ssh`; host approvals are granted only by a native confirm on the Mac |
| `cloud_vms` runners | `src-tauri/src/runner/cloud.rs` (`gitpulse-cloud` helper) | The user's own AWS credential chain; `cloud-vms.json` stores a profile name, region, owner tag and key path, no key or token |
| Multi-forge clients | `src-tauri/src/github/forge/` (GitHub, GitLab, Bitbucket, Linear, Jira) | Keychain or environment tokens, direct HTTPS, no relay |
| External task sources | `src-tauri/src/task_source/` | As for the forge clients; external text is sanitized and redacted |
| Solo AI spend and runaway circuit breakers | `src-tauri/src/insights/spend.rs` | No credentials; computed from the local ledger |

**BYOK isolation invariant**: the user's SSH keys, `cloud_vms` configuration, forge tokens and AI provider credentials are never transmitted to `gitpulse-relay` or any Waylode-operated server. The opt-in Claude sign-in token is the one credential that leaves the Mac, and only to a runner host the user approved (`src-tauri/src/runner/mac_signin.rs`; `docs/SECURITY.md`, *Remote Runners: The Mac Sign-In Token*).

## 6. Planned Labs Tier Contents (hosted; not verified here)

From the 2026-11-27 edition draft. The hosted side is not in this checkout, so these are plans, not enforced behavior.

- `free`: the signed-in share-receiving inbox only; every local and BYOK feature stays outside the relay.
- `pro` (*Labs Geek*): device and settings sync, limited task sharing, a personal remote `devmap` R2 cache, MarkDev vault and agent-config sync, mobile and web steering, a small number of hosted private-repo `DevCouncil PR Gate` repositories.
- `team` (*Labs Geek Squad*): `pro` plus the team kill switch, team presence, Space task sharing, cross-machine Space collision radar, unlimited private-repo PR gates, a shared cross-repo `devmap` cache and team spend rollups.
- `enterprise`: `team` plus relay-distributed org-signed policy bundles enforced through `manvi serve`, centralized audit export (SIEM, SOC 2), OIDC/SSO/SCIM, a bring-your-own-cloud relay and signed MDM builds.
