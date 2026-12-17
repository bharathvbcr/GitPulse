# Waylode Labs

> **Status:** Waylode Labs features are currently in active development and testing. Rollout may take a while, and plans, tiers, and features are subject to change.

**Waylode Primary** (`MIT OR Apache-2.0`, public `bharathvbcr/GitPulse`) is 100% free, local-first, and works with zero sign-in and zero telemetry. **Waylode Labs** is the optional, signed-in hosted tier—served by the separate `gitpulse-relay` (`FCL-1.0-MIT`) and `GitPulse-labs` repositories—for cloud-backed DevMap indexes, cross-machine team collaboration, device sync, mobile steering, private PR gates, and enterprise governance.

See [Pricing & editions](PRICING.md) for explicit tier pricing and [Edition boundary spec](../specs/003-primary-and-labs-editions/spec.md) for the host-enforced contract.

## Tiers at a Glance

| Tier | Price | Capabilities |
| --- | --- | --- |
| **Free Inbox** (signed-in) | **$0** | Receive shared tasks without a paid plan. |
| **Labs Geek** | **$8/mo** *(or $79/yr)* | End-to-end encrypted device sync, task sharing (up to 5 recipients), cloud-backed DevMap cache, mobile/web steering, and private PR gates (up to 5 private repos). |
| **Labs Geek Squad** | **$24/seat/mo** | Everything in *Labs Geek* plus Spaces & live team presence, cross-machine Space Radar, cross-repo Team Blast, Cloud A2A coordination, team kill switch, unlimited private PR gates, and team spend rollups. |
| **Enterprise** | **From $49/seat/mo** *(or custom annual)* | Everything in *Labs Geek Squad* plus org-signed policy bundles, SIEM/SOC 2 audit export, OIDC/SCIM provisioning, bring-your-own-cloud (BYOC) relay, and signed MDM builds. |

## Capabilities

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
- **Crypto-Audit Gate**: end-to-end encrypted capabilities (device sync, Space Radar, live team presence, Team Blast, Cloud A2A, and the team kill switch) fail closed in the host until an external cryptographic review is recorded.
- **Zero Local Paywalls**: local Waylode, DevCouncil, Manvi, MarkDev, and BYOK workflows never require a Labs account.
