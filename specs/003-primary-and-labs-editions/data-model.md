# Data Model: 003 - Waylode Primary (Free) & Waylode Labs Editions

## 1. Edition & Entitlement Model

- **Edition**: `Primary` (`MIT OR Apache-2.0`, local + multi-forge + solo spend + BYOK, `requires_sign_in: false`, `paywalled: false`) | `Labs` (`gitpulse-relay` `FCL-1.0-MIT` + private `GitPulse-labs`, `requires_sign_in: true`).
- **Tier Wire Identifiers**:
  - `free`: Signed-in `gitpulse-relay` share-receiving inbox (all local + BYOK + multi-forge + solo spend features remain sign-in-free outside the relay).
  - `pro` (*Labs Geek*, individual): `device_sync`, `settings_sync`, limited `task_sharing` (`5` recipients, `7d` TTL, `50/mo`), personal remote `devmap` R2 cache, MarkDev E2EE vault & agent-config sync, mobile/web companion steering, hosted private-repo `DevCouncil PR Gate` (`3–5` repos).
  - `team` (*Labs Geek Squad*, Space/Org billed): inherits `pro` + `team_killswitch`, `team_presence`, full Space `task_sharing`, cross-machine Team Collision Radar (`/v1/spaces`), unlimited private-repo `DevCouncil PR Gate`, shared cross-repo `devmap` cache, team AI spend rollups.
  - `enterprise` (*Enterprise*, organization): inherits `team` + relay-distributed org-signed `policy_bundles` (enforced via `manvi serve` / Gusset), centralized immutable `audit_export` / SIEM / SOC 2, OIDC/SSO/SCIM, BYOC air-gapped relay (`Docker` / `Helm` / `CloudFormation`), signed/notarized MDM builds.

## 2. Security & Auth Invariants

- **Device Authentication**: Every `gitpulse-relay` route enforces `requires_sign_in: true`; sync and Space coordination routes additionally enforce Ed25519 device signatures.
- **Pre-Audit Crypto Gate**: `device_sync`, `secrets_vault`, `team_killswitch`, and `markdev-sync` remain locked until external E2EE cryptographic review sign-off.
- **BYOK Isolation**: User SSH keys, `cloud_vms` configs, forge tokens, and AI provider credentials remain local and are never transmitted to `gitpulse-relay`.
