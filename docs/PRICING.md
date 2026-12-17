# Waylode Pricing & Platform Support

[Documentation index](README.md) · [Installation](INSTALLATION.md) · [Waylode Labs](LABS.md) · [Why Waylode](WHY_WAYLODE.md) · [Edition boundary spec](../specs/003-primary-and-labs-editions/spec.md)

Waylode follows a strict **local-first open-core** boundary: everything that runs on your own machine or on compute you bring (BYOK) is free and open source under `MIT OR Apache-2.0`. Optional hosted cloud and team collaboration services (**Waylode Labs**) are served by the separate `gitpulse-relay` server repository under its own `FCL-1.0-MIT` license.

## Plans & Pricing

> **Launch status:** Waylode Labs is currently in **active beta development and testing**. Paid billing is **not yet active**; final public prices for *Labs Geek* and *Labs Geek Squad* will be published on this page before general availability. Waylode Primary is available today at **$0** with no sign-in required.

| Tier | License / Stack | Price & Launch Status | Intended For | Included Capabilities |
| --- | --- | --- | --- | --- |
| **Waylode Primary** | `MIT OR Apache-2.0` (`bharathvbcr/GitPulse`) | **$0 forever** (Available now) | Individual developers & OSS teams | Full native desktop app, Git client, worktrees, local DevCouncil engines (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact`, public OSS PR Gate), local Manvi harness & policy bundles, local JSON audit export, local MarkDev, BYOK SSH/model workflows, zero sign-in, zero local paywalls. |
| **Labs — Free Inbox** | `FCL-1.0-MIT` (`gitpulse-relay`, optional sign-in) | **$0** (Beta / pre-launch) | Recipients of shared tasks | Signed-in receiving inbox to accept and track shared tasks without a paid plan. |
| **Labs Geek** | `FCL-1.0-MIT` (`gitpulse-relay`, optional sign-in) | **Pre-launch beta** (Pricing TBD before GA; not yet billing) | Power users across multiple devices | Everything in Primary + Free Inbox, plus E2EE device sync *(fail-closed pending external crypto review)*, task sharing (up to 5 recipients), Cloudflare R2 DevMap index cache, mobile/web steering via `wayloded --relay`, and private PR gates. |
| **Labs Geek Squad** | `FCL-1.0-MIT` (`gitpulse-relay`, optional sign-in) | **Pre-launch beta** (Pricing TBD before GA; not yet billing) | Engineering teams | Everything in *Labs Geek*, plus Spaces & live team presence, cross-machine Space Radar, cross-repo Team Blast, Cloud A2A coordination, team emergency kill switch, unlimited private PR gates, and team AI spend rollups. |
| **Enterprise** | `FCL-1.0-MIT` (`gitpulse-relay`, custom deployment) | **Custom** (Pre-launch; contact for quote) | Security & compliance-governed orgs | Everything in *Labs Geek Squad*, plus org-signed Ed25519 policy bundles (`manvi serve`), centralized SIEM/SOC 2 audit export, OIDC/SCIM identity provisioning, bring-your-own-cloud (BYOC) / air-gapped relay deployment, and signed MDM builds. |

## Local vs. Enterprise Feature Boundaries

Waylode Primary never paywalls local workflows. Where a feature name appears in both local and Enterprise contexts, the boundary is strictly **local single-user tooling (free in Primary)** vs. **centralized, organization-governed infrastructure (Enterprise)**:

| Capability | Waylode Primary (Free, Local) | Waylode Enterprise (Hosted / Org-Governed) |
| --- | --- | --- |
| **`audit_export`** | Local JSON audit and provenance export from your own machine's WAL event ledger — free, offline, zero sign-in. | Centralized organization-wide SIEM streaming and SOC 2 compliance audit export across team Spaces and relays. |
| **`policy_bundles`** | Local Manvi policy bundles authored and enforced on your own machine — free, offline, zero sign-in. | Organization-signed Ed25519 policy bundles verified against a pinned org key, expiration window, and central distribution. |
| **PR Gates** | Public open-source repository PR Gates via local/public DevCouncil — free. | Hosted private repository PR Gates (quota on *Labs Geek*, unlimited on *Labs Geek Squad* and *Enterprise*). |
| **Remote & Compute** | Bring-your-own-key (BYOK) model APIs, loopback local LLMs, and your own SSH hosts — free. | Hosted `gitpulse-relay` infrastructure, mobile/web steering, and BYOC/air-gapped enterprise relay. |

## Platform Support & Release Availability Matrix

Published installers are distributed on [GitHub Releases](https://github.com/bharathvbcr/GitPulse/releases). Always verify downloads against `Waylode_<version>_SHA256SUMS.txt` (see [Installation](INSTALLATION.md#verifying-downloads)).

| Platform | Architecture | Desktop Installers (Release Workflow) | Package Manager / Script | Signing & Qualification Status |
| --- | --- | --- | --- | --- |
| **macOS** | Universal (`arm64` + `x86_64`) | `Waylode_<version>_universal.dmg`, `Waylode_<version>_universal.app.tar.gz` | Homebrew Cask (`packaging/homebrew/waylode.rb`), `distribution/install.sh` | **Hand-tested on macOS.** Currently **ad-hoc signed** (`signingIdentity: "-"`); not Developer ID signed or notarized yet (Gatekeeper prompt on first launch). |
| **Windows** | `x64`, `arm64` (Windows 10/11) | `Waylode_<version>_x64-setup.exe`, `Waylode_<version>_x64_en-US.msi`, `Waylode_<version>_arm64-setup.exe`, `Waylode_<version>_arm64_en-US.msi` | Winget (`packaging/winget/vbcr.Waylode.installer.yaml`), `distribution/install.ps1` | **CI-built; not hand-tested.** One scripted run on Windows 11 x64 (`-setup.exe`); MSI and `arm64` not installed by hand. Currently **unsigned** (no Authenticode certificate yet; SmartScreen prompt). |
| **Linux (Desktop)** | `x86_64` (`amd64`), `aarch64` (`arm64`) — Ubuntu 22.04 / glibc 2.35+ | `Waylode_<version>_amd64.deb`, `Waylode_<version>_arm64.deb`, `Waylode_<version>_amd64.AppImage`, `Waylode_<version>_aarch64.AppImage` (`.rpm` on stable `vX.Y.Z` only; omitted on `-beta.N`) | `distribution/install.sh` | **CI-built; zero manual testing.** Check [GitHub Releases](https://github.com/bharathvbcr/GitPulse/releases) for which assets are published on a given release tag. |
| **Linux (Headless CLI)** | `x86_64`, `aarch64` | Built from source (`--no-default-features`) — no standalone headless Linux CLI tarball is published | Source build (`cargo build --no-default-features`) | See [Cloud, SSH and Remote Control sessions](CLOUD_SESSIONS.md) for headless build and `waylode-mcp trust` instructions. |

## Licensing Summary

- **Waylode Primary** (`bharathvbcr/GitPulse`): Dual-licensed under the [MIT License](../LICENSE-MIT) or the [Apache License, Version 2.0](../LICENSE-APACHE) (`MIT OR Apache-2.0`), at your option.
- **Waylode Relay (`gitpulse-relay`)**: Separate server repository licensed under **`FCL-1.0-MIT`**.
- **Trademarks**: The Waylode and historical GitPulse names and logos are covered by [TRADEMARKS.md](../TRADEMARKS.md).
- **Legal & Privacy Posture**: See [docs/LEGAL_CHECKLIST.md](LEGAL_CHECKLIST.md), [PRIVACY.md](../PRIVACY.md), and [TELEMETRY.md](../TELEMETRY.md).
