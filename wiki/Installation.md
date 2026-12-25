# Installation

The maintained installation guide lives in
[docs/INSTALLATION.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/INSTALLATION.md) (and see [docs/ONBOARDING.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/ONBOARDING.md) for the 9-step walkthrough and Privacy & Permissions panel).
It covers platform packages, signing and quarantine, App Translocation, optional tools, updates,
and building from source.

<!-- BEGIN GENERATED: gitpulse-wiki-release-status -->
The latest published GitHub pre-release is [`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) (macos only). `v0.2.0-beta.2` (adding macos, windows, linux installers) is not yet published on GitHub Releases; see [Releases](https://github.com/bharathvbcr/GitPulse/releases) for current downloads.
<!-- END GENERATED: gitpulse-wiki-release-status -->

From beta.2 there are macOS, Windows and Linux installers; the Windows installers are not code-signed, and Windows and Linux have had no person-driven testing (one scripted Windows 11 x64 run; see the install guide). Betas are tagged `vX.Y.Z-beta.N` and stable releases `vX.Y.Z`; see
[versions and channels](https://github.com/bharathvbcr/GitPulse/blob/main/docs/INSTALLATION.md#versions-and-channels).
Use the selected release's assets and notes for availability and signing status.
A version in a repository checkout is not proof of a published release.

On macOS, drag `Waylode.app` into `/Applications` before launching so macOS does not run it from temporary App Translocation (which breaks TCC permission persistence and blocks CLI agent linking); for ad-hoc signed beta builds you choose to trust, run `xattr -dr com.apple.quarantine /Applications/Waylode.app`. After launching, complete the 9-step walkthrough (**Help → Guided Walkthrough…**), inspect permissions (**Help → Privacy & Permissions…**), and connect Claude Code or Codex from **Settings → Agents → Connect your agent**; see [[MCP and Agents]]. `bun run mcp:install` is only for a source checkout. DevMap (code map) currently builds from source and needs a Rust toolchain; Manvi builds from source with Go.

After installation, continue with [[Getting Started]]. For developer prerequisites,
see [[Development]].
