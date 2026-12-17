# Waylode Pricing & Editions

[Documentation index](README.md) · [Waylode Labs](LABS.md) · [Why Waylode](WHY_WAYLODE.md) · [Installation](INSTALLATION.md)

**Waylode Primary** is 100% free and open source (`MIT OR Apache-2.0`). Everything that runs on your own machine or on compute you bring yourself (BYOK) requires **zero sign-in** and has **zero local paywalls**.

**Waylode Labs** is an optional, hosted subscription served by the separate `gitpulse-relay` service (licensed under `FCL-1.0-MIT`) for cloud-backed DevMap indexes, cross-device encrypted sync, team collaboration, private PR gates, and enterprise governance.

## Plan comparison

| Plan | Price | Billing | Who it is for | Included capabilities |
| --- | --- | --- | --- | --- |
| **Waylode Primary** (`MIT OR Apache-2.0`) | **$0** (forever) | No account required | Individual developers & OSS teams | Full native desktop Git client, multi-agent launchers, worktrees & APFS CoW caches, local DevCouncil engines (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi policy enforcement, local MarkDev, `waylode-mcp` (86 tools), and BYOK SSH hosts & model keys. |
| **Labs Free Inbox** (`free`) | **$0** | Signed-in account | Collaborators receiving shared tasks | Receive and acknowledge shared task cards sent by Labs subscribers over the hosted relay. |
| **Labs Geek** (`pro`) | **$8 / month** *(or $79 / year)* | Per user | Individual developers across multiple machines | End-to-end encrypted device & settings sync, personal remote DevMap R2 cache, task sharing (up to 5 recipients per share), mobile/web steering (`wayloded --relay`), and DevCouncil PR Gate on up to 5 private repositories. |
| **Labs Geek Squad** (`team`) | **$24 / seat / month** | Per seat (Space/Org) | Engineering teams running parallel agents | Everything in **Labs Geek** plus team Spaces & live presence, cross-machine Space Radar collision detection, cross-repo Team Blast, Cloud A2A coordination, team kill switch, unlimited private PR gates, and team AI spend rollups. |
| **Enterprise** (`enterprise`) | **From $49 / seat / month** *(or custom annual)* | Per seat / annual contract | Security-conscious & regulated organizations | Everything in **Labs Geek Squad** plus relay-distributed org-signed Manvi policy bundles, centralized immutable SIEM/SOC 2 audit export, OIDC/SSO/SCIM provisioning, bring-your-own-cloud (BYOC) / air-gapped relay deployment, and notarized MDM packages with SLA. |

## Pricing principles

1. **Zero local paywalls:** Local Git workflows, local DevMap code graphs, local Manvi policy checks, local JSON audit export, and BYOK compute never require a paid plan or sign-in.
2. **Hosted infrastructure only:** Paid tiers fund ongoing relay servers, Cloudflare R2 index caching, private CI PR gates, third-party security/cryptographic audits, OS code-signing/notarization infrastructure, and enterprise support.
3. **Clear license boundary:** Public desktop and local engine repositories (`bharathvbcr/GitPulse`, `DevCouncil`, `Manvi`, `MarkDev`) are dual-licensed `MIT OR Apache-2.0`. The hosted `gitpulse-relay` service lives in a separate repository under `FCL-1.0-MIT` (Functional Source License / MIT conversion).
4. **Crypto-audit gate:** End-to-end encrypted relay features (device sync, Space Radar, live presence, Team Blast, Cloud A2A, and team kill switch) remain fail-closed until an external cryptographic audit is published.

## Platform & installer availability

| Platform | Architectures | Packages | Signing & verification |
| --- | --- | --- | --- |
| **macOS** | Universal (`arm64` + `x86_64`) | `.dmg`, `.app.tar.gz`, Homebrew Cask (`brew install --cask waylode`) | Apple Developer ID signed, `notarytool` notarized, stapled, and SHA-256 verified |
| **Windows** | `x64`, `arm64` | `-setup.exe` (NSIS), `.msi` (WiX), Winget (`winget install vbcr.Waylode`) | Authenticode signed, CI install/uninstall smoke-tested, and SHA-256 verified |
| **Linux** | `x86_64`, `aarch64` (Ubuntu 22.04+ / glibc 2.35+) | `.deb`, `.AppImage` (`.rpm` on stable `X.Y.Z` releases) | SHA-256 verified with SPDX & CycloneDX SBOMs |

See [Installation](INSTALLATION.md) for download, package manager, and signature verification instructions, and [Edition boundary spec](../specs/003-primary-and-labs-editions/spec.md) for the host-enforced Primary vs. Labs contract.
