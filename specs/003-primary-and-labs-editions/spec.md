# Feature: 003 - Waylode Primary (Free) & Waylode Labs Editions

> **Status (2026-11-27)**: Edition boundary specification (`feat/ade-highlight-docs` / `main`). Canonical owner: **Waylode** (`/Users/bharath/Code/devtools/GitPulse`), defining open-core **Waylode Primary** (`MIT OR Apache-2.0`) vs. hosted/team **Waylode Labs** (`GitPulse-labs` + `gitpulse-relay`, `FCL-1.0-MIT`) across Waylode, DevCouncil, and Manvi.

## 1. Problem Statement & Motivation

Developer tools routinely erode user trust when local capabilities—such as SSH remote runners, `cloud_vms`, multi-forge Git/PR clients, local LLM spend counters, or local policy export—get put behind a sign-in screen or artificial local paywall. Conversely, multi-device encrypted sync, Space-level collision radar, private-repo GitHub Checks apps, and enterprise policy distribution require real relay and object-storage infrastructure that cannot run locally for free.

This specification draws an enforceable, cross-repo edition boundary between **Waylode Primary** (100% free, open-source, zero-sign-in local software and BYOK compute) and **Waylode Labs** (one unified paid subscription for hosted/team infrastructure over `gitpulse-relay`), ensuring zero local paywalls and clean separation between public `bharathvbcr/GitPulse` and private Labs repositories.

## 2. Canonical Ownership & Non-Overlap Boundary

| Boundary | Surfaces & Responsibilities | Source of Truth |
| --- | --- | --- |
| **Owns** | Normative edition split and feature gating rules (`requires_sign_in: false` for all local + BYOK features including BYOK SSH, `cloud_vms`, multi-forge clients, and solo spend tracking; `requires_sign_in: true` + Ed25519 device signing for `gitpulse-relay` routes); tier wire IDs (`free`, `pro` = Labs Geek, `team` = Labs Geek Squad, `enterprise` = Enterprise); E2EE crypto-audit gate (`device_sync`, `secrets_vault`, `team_killswitch`, `markdev-sync`); public vs private repo boundary (`bharathvbcr/GitPulse` vs `GitPulse-labs` / `gitpulse-relay`). | `/Users/bharath/Code/devtools/GitPulse/specs/003-primary-and-labs-editions/` (`contracts/edition-boundary.schema.json`) |
| **Delegates To** | Local DevCouncil tools + public OSS `DevCouncil PR Gate` (`Primary`) vs hosted private-repo PR Gate, R2 `devmap cache`, and `devmap federate` (`Labs`) → **DevCouncil** (`specs/003-stack-boundaries-and-non-overlap`). Zero-billing local harness/policy/audit/solo-spend (`Primary`) vs external host-seam policy bundles, mobile command approval, and Space spend rollups (`Labs`) → **Manvi** (`specs/001`, `specs/002`). | `DevCouncil/specs/003-stack-boundaries-and-non-overlap`, `Manvi/specs/001`–`002` |
| **Non-Goals / Forbidden Overlaps** | Never add sign-in prompts, subscription checks, or billing logic to local Waylode, DevCouncil, or Manvi engines; never paywall **BYOK** SSH runners, `cloud_vms`, multi-forge clients (`GitHub`/`GitLab`/`Forgejo`), user model keys, local `policy_bundles`, local JSON `audit_export`, or solo AI spend / runaway circuit breakers; never store user SSH/cloud/model keys on Waylode servers; never merge `labs/**` into public `origin` or link private Labs files from public docs/specs. | `contracts/edition-boundary.schema.json` |

### Verified Overlap & Drift Ledger

| Item | Verified Stack Reality | Classification | Resolution / Status |
| --- | --- | --- | --- |
| **Zero-billing invariant in DevCouncil & Manvi** | DevCouncil (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, `dc-glob`, Go `policy`/`gate`/`grants`) and Manvi (`manvi serve`, local turn loop, Gusset enforcement, local audit export, `CostNanoUSD`/`StallCost`) contain zero account, sign-in, or billing logic. | Clean separation | All Labs billing/entitlements live strictly in `gitpulse-relay` and private `GitPulse-labs`. |
| **BYOK compute, multi-forge & solo spend vs hosted Labs infra** | BYOK SSH runners, `cloud_vms`, multi-forge integrations, solo AI spend tracking, and user model keys/plans run entirely on user-paid infrastructure without touching `gitpulse-relay`. | Explicit Primary classification | `requires_sign_in: false` and `paywalled: false` mandated for all BYOK, multi-forge, and solo spend paths. |
| **E2EE crypto-review hold** | `device_sync`, `secrets_vault`, `team_killswitch`, and `markdev-sync` carry E2EE custody risk if shipped before independent cryptographic review. | Safety gate | Hard-gated on external E2EE crypto sign-off before handling real customer data. |
| **Wire ID stability (`free`, `pro`, `team`, `enterprise`)** | Relay entitlements and feature manifests key off `free`, `pro`, `team`, and `enterprise` while user-facing Labs branding uses *Labs Geek*, *Labs Geek Squad*, and *Enterprise*. | Canonical mapping | Both marketing names and exact wire IDs pinned in `contracts/edition-boundary.schema.json`. |

## 3. User Stories & Acceptance Scenarios

### US1: Zero-Sign-In Waylode Primary, BYOK Compute, Multi-Forge & Solo Spend (Priority: P1)
As a solo developer or OSS maintainer using Waylode Primary,
I want the entire desktop ADE, Git client, multi-forge integrations, worktrees, Mavi, `waylode-mcp`, `waylode-ptyd`, load governor, local DevCouncil tools, local Manvi policy/turn-loop, solo spend / circuit breakers, and BYOK SSH/`cloud_vms` runners to work offline or against my own infrastructure with zero sign-in and zero paywalls,
So that Waylode remains permanently free and self-contained for local and self-hosted workflows.

**Acceptance Scenarios**:
- **Scenario 1: Offline Local, Multi-Forge, Solo Spend & BYOK Execution**
  - **Given** a fresh Waylode Primary installation with zero relay account (`requires_sign_in: false`, `paywalled: false`)
  - **When** the developer opens repositories, spawns agents in worktrees, connects multi-forge remotes/CLIs (`GitHub`, `GitLab`, `Forgejo`), runs `devmap` / `dcverify`, enforces local `manvi serve` policy, exports local JSON audit logs, tracks solo AI spend (`CostNanoUSD` / runaway breakers), or targets BYOK SSH / `cloud_vms`
  - **Then** every local, multi-forge, solo-spend, and BYOK workflow executes normally without prompting for sign-in, transmitting provider/SSH keys, or querying `gitpulse-relay`.

### US2: Waylode Labs Unified Tiers & Server-Cost Rule (Priority: P1)
As a developer or engineering team adopting Waylode Labs (`Labs Geek` / `pro`, `Labs Geek Squad` / `team`, `Enterprise` / `enterprise`),
I want one unified subscription over `gitpulse-relay` covering hosted sync, private-repo `DevCouncil PR Gate`, remote `devmap` R2 caches, Space collision radar, and org governance,
So that paid capabilities map cleanly to ongoing server/team/enterprise infrastructure without duplicating billing across DevCouncil, Manvi, MarkDev, or Graft.

**Acceptance Scenarios**:
- **Scenario 1: Tier Entitlement & Auth Separation**
  - **Given** `contracts/edition-boundary.schema.json` defining `free`, `pro` (`Labs Geek`), `team` (`Labs Geek Squad`), and `enterprise` (`Enterprise`)
  - **When** a client accesses `gitpulse-relay` (including the free share-receiving inbox) vs local Primary workflows
  - **Then** every relay route enforces `requires_sign_in: true` (plus Ed25519 device signing on sync/space routes), free inbox recipients can receive task shares without upgrading, `pro` unlocks individual sync/mobile steering/`3–5` private PR gates, `team` adds Space collision radar/unlimited private PR gates/team spend rollups, and `enterprise` adds org-signed `policy_bundles` via `manvi serve`, immutable `audit_export`/SIEM/SOC 2, OIDC/SSO/SCIM, BYOC relay, and signed/notarized MDM builds.

### US3: External E2EE Crypto-Review & Public-Repo Separation (Priority: P1)
As a security-conscious user and open-source contributor,
I want E2EE sync/vault/kill-switch features held behind an external cryptography audit and all Labs-only code/infrastructure kept in private repositories off public `origin`,
So that unreviewed cryptographic payloads never hold live customer data and public `bharathvbcr/GitPulse` docs/builds stay self-contained and clean.

**Acceptance Scenarios**:
- **Scenario 1: Pre-Audit Hold & Public/Private Hygiene**
  - **Given** public repository `bharathvbcr/GitPulse` (`MIT OR Apache-2.0`) and private `GitPulse-labs` + `gitpulse-relay` (`FCL-1.0-MIT`)
  - **When** validating documentation links and release boundaries on public `main`
  - **Then** `device_sync`, `secrets_vault`, `team_killswitch`, and `markdev-sync` stay gated until external crypto sign-off, `labs/**` never lands on public `origin`, and tracked public docs/specs contain zero relative links to gitignored/private planning documents or internal AWS/ruleset secrets.

## 4. Success Metrics & Testability Criteria

- **SC-001**: `contracts/edition-boundary.schema.json` enumerates `100%` of Primary vs Labs (`free`, `pro`, `team`, `enterprise`) capabilities with zero `requires_sign_in: true` on local, multi-forge, solo-spend, or BYOK Primary entries.
- **SC-002**: Public docs and specs across `GitPulse`, `DevCouncil`, and `Manvi` agree 1:1 on edition boundaries with zero links to private/gitignored Labs documents.
- **SC-003**: Zero billing, sign-in, or paywall gates exist inside `DevCouncil` or `Manvi` engines.
- **SC-004**: `devcouncil spec validate 003 --strict --project-root /Users/bharath/Code/devtools/GitPulse` passes with zero blocking or advisory findings.

## 5. Edge Cases, Exclusions & Open Questions

- **Edge Case — Receiving Shared Tasks on `free` Tier**: Receiving shared tasks uses `gitpulse-relay` and therefore requires sign-in (`requires_sign_in: true` on the relay route) while remaining free (`free` wire tier) so collaborators can inspect shared tasks without purchasing `pro`.
- **Edge Case — Offline / Air-Gapped Enterprise**: Enterprise BYOC relay packs (`Docker` / `Helm` / `CloudFormation`) self-host `gitpulse-relay` inside the customer's perimeter without phoning home to Waylode-hosted servers.
- **Exclusion — Private Internal Metadata**: Internal AWS account numbers, private GitHub ruleset IDs, and internal WIP branch hashes are excluded from this public specification and tracked only in private Labs planning outside `bharathvbcr/GitPulse`.
