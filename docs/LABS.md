# Waylode Labs

> **Status:** Waylode Labs features are currently in active development and testing. Rollout may take a while, and plans, tiers, and features are subject to change.

**Waylode Primary** (`MIT OR Apache-2.0`, public `bharathvbcr/GitPulse`) is 100% free, local-first, and works with zero sign-in and zero telemetry. **Waylode Labs** is the optional, signed-in hosted tier—served by the separate `gitpulse-relay` and `GitPulse-labs` repositories—for cloud-backed DevMap indexes, cross-machine team collaboration, device sync, mobile steering, private PR gates, and enterprise governance.

See [Edition boundary spec](../specs/003-primary-and-labs-editions/spec.md) for the host-enforced contract.

## Tiers at a Glance

| Tier | Capabilities |
| --- | --- |
| **Free Inbox** (signed-in) | Receive shared tasks without a paid plan. |
| **Labs Geek** (`pro`) | End-to-end encrypted device sync, task sharing (up to 5 recipients), cloud-backed DevMap cache, mobile/web steering, private PR gates, and (for opted-in cohort testers) **Opt-In Metered Labs Compute** (`metered_bedrock_inference`, `hosted_sandboxed_vms`, `labs_credit_bounty_ledger`). |
| **Labs Geek Squad** (`team`) | Everything in *Labs Geek* plus Spaces & live team presence, cross-machine Space Radar, cross-repo Team Blast, Cloud A2A coordination, team kill switch, unlimited private PR gates, and team spend rollups. |
| **Enterprise** (`enterprise`) | Everything in *Labs Geek Squad* plus org-signed policy bundles, SIEM/SOC 2 audit export, OIDC/SCIM provisioning, bring-your-own-cloud (BYOC) relay, and signed MDM builds. |

## Capabilities

### Opt-In Metered Labs Compute (50-User Cohort Preview)

Separate from **Primary BYOK compute** (`remote_runners` over your own SSH hosts and `cloud_vms` on your own cloud account) and **Labs E2EE Relay**, Opt-In Metered Labs Compute provides hosted compute managed by Waylode for opted-in Labs cohort testers:

- **Metered AWS Bedrock Inference (`metered_bedrock_inference`)**: Proxied inference routed to **AWS Bedrock** (subprocessor) using Waylode-issued grants ($20 Bedrock credit cap per cohort seat). Prompts and context are **not end-to-end encrypted** because the proxy and AWS Bedrock must process them for inference and token metering.
- **Hosted Sandboxed Agent VMs (`hosted_sandboxed_vms`)**: Ephemeral, sandboxed VMs operated by Waylode ($20 agent VM credit cap per cohort seat) with restricted egress and automatic teardown. Distinct from Primary BYOK `cloud_vms`, which run directly on the user's own cloud account with zero Waylode proxying.
- **Manvi-Only Credit Locks & Credit / Bounty Ledger (`labs_credit_bounty_ledger`)**: Metered credits are locked strictly to the Manvi harness and sandboxed agent VMs with hard spend caps. Token counts, VM runtime seconds, and credit/bounty ledger entries are retained for 90 days after cohort grant close or account deletion (unless required longer for accounting or abuse resolution).
- **Fail-Closed Consent Gate**: Metered compute stays disabled until the user signs in and records explicit opt-in consent for the active disclosure version (`X-Waylode-Metered-Compute-Consent`), revocable anytime from **Settings**.

### DevMap on Cloud

- **Cloud DevMap Cache**: Cloudflare R2-backed storage for DevMap AST/CSR index snapshots, enabling fast cross-machine warm-up without rebuilding from scratch on every device.
- **Team Blast**: cross-repository and team-wide blast-radius queries across an organization's indexed repositories.

### Team Collaboration

- **Spaces & Live Presence**: shared team Spaces showing live teammate and agent session presence alongside cross-machine **Space Radar** collision detection.
- **Task Sharing**: share task cards across teammates (up to 5 recipients on *Labs Geek*, team-wide on *Labs Geek Squad*), with a free signed-in receiving inbox.
- **Cloud A2A**: cross-machine agent-to-agent coordination over the hosted relay.
- **Team Spend Rollups & Team Kill Switch**: Space-level AI spend rollups and a team-wide emergency kill switch.

### Device Sync & Mobile Steering

- **Encrypted Device Sync**: end-to-end encrypted cross-device sync for Waylode settings, MarkDev vaults, and agent configurations.
- **Mobile / Web Steering**: away-from-desk approvals, diff inspection, and session steering via `wayloded --relay`.

### Private PR Gates & Enterprise Governance

- **Private PR Gates**: hosted DevCouncil PR Gate checks on private repositories (public OSS repos remain free on Primary).
- **Org-Signed Policy Bundles**: Ed25519-signed Manvi policy bundles verified against a pinned organization key and expiration window.
- **Compliance & Deployment**: centralized SIEM/SOC 2 audit export, OIDC/SCIM identity provisioning, bring-your-own-cloud or air-gapped relay deployment, and signed MDM builds.

## Edition & Safety Boundaries

- **Primary Offline Guarantee**: Waylode Primary never opens a relay socket or touches the Keychain unless you explicitly sign in and opt in.
- **Primary BYOK vs. Labs Metered Compute**: Primary BYOK `remote_runners` (SSH) and `cloud_vms` connect directly to your own hosts and cloud accounts with zero Waylode credential proxying; Labs-managed sandboxed VMs and metered AWS Bedrock proxies are opt-in Labs capabilities with hard spend caps and Manvi-only credit locks.
- **Crypto-Audit Gate**: end-to-end encrypted capabilities (device sync, Space Radar, live team presence, Team Blast, Cloud A2A, and the team kill switch) fail closed in the host until an external cryptographic review is recorded.
- **Metered Compute Consent Gate**: metered AWS Bedrock inference, hosted sandboxed VMs, and credit/bounty ledger dispatch fail closed until the user signs in and records explicit opt-in consent for the active non-E2EE disclosure version.
- **Zero Local Paywalls**: local Waylode, DevCouncil, Manvi, MarkDev, and BYOK workflows never require a Labs account.
