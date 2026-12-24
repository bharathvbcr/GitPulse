# Waylode Release Signing Architecture

Waylode ships release signing in two deliberate phases so cryptographic updater trust is enforced immediately without blocking on OS vendor certificate enrollment.

## Phase 1 — Signed Updater Manifests & Checksums (Active)

1. **Ed25519 Minisign Updater Public Key (`src-tauri/tauri.conf.json`)**
   - `plugins.updater.pubkey` carries a real base64-encoded Ed25519 minisign public key (never the synthetic `WAYLODE1` / `5741594C4F444531` placeholder).
   - `plugins.updater.endpoints` points to the HTTPS release-channel manifest (`https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/stable.json`).
   - Private keys (`TAURI_SIGNING_PRIVATE_KEY` and optional `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) are **never** committed to Git; they live exclusively in the protected `release-signing` GitHub Environment.

2. **GPG Checksums Signing Key (`docs/security/WAYLODE_RELEASE_GPG.asc`)**
   - `Waylode_<v>_SHA256SUMS.txt` is signed with `GPG_PRIVATE_KEY` (and optional `GPG_PASSPHRASE`) inside an ephemeral `GNUPGHOME` (`chmod 700`, wiped on exit) to produce `Waylode_<v>_SHA256SUMS.txt.asc`.
   - Before cutting the first signed release, the repository owner must replace the committed public keys (`plugins.updater.pubkey` in `src-tauri/tauri.conf.json` and `docs/security/WAYLODE_RELEASE_GPG.asc`) with their offline/HSM-backed release public keys and populate the `release-signing` GitHub Environment secrets.

3. **Isolated `sign-manifests` CI Job (`.github/workflows/release.yml`)**
   - Runs under `environment: release-signing`, whose deployment rules the owner sets in repository settings.
   - One of exactly two jobs that read the updater key. The other is `sign` in `.github/workflows/sign-installers.yml`, which signs the update payloads and their metadata under the same environment and permission. `scripts/channel-workflows.test.ts` fails on a third.
   - Holds `permissions: { contents: read }` only — it cannot mutate tags or releases.
   - Disables dependency caching (`no-cache: true`) and never runs in untrusted build/test jobs.
   - Generates and signs `Waylode_<v>_update-meta.json` (`tauri signer sign --app-version <v>` -> `.sig`) and signs `Waylode_<v>_SHA256SUMS.txt` (`gpg --detach-sign --armor` -> `.asc`).
   - The `verify` job independently verifies both `.sig` (via `scripts/sign-manifest.mjs --verify`) and `.asc` (via `gpg --verify` against `docs/security/WAYLODE_RELEASE_GPG.asc`) before `release-state.mjs finalize` is allowed to proceed.

4. **Fail-Closed Client Verification (`src-tauri/src/updates/mod.rs`)**
   - Fetches channel manifests over HTTPS only (`reqwest` + `rustls` with `https_only(true)`).
   - Verifies the Ed25519 / minisign signature against the embedded `plugins.updater.pubkey`, rejecting synthetic placeholder keys, unsigned or tampered manifests, and SemVer downgrades (`UpdaterError::DowngradeRefused`).
   - In `GitPulse-labs`, enterprise `policy.json` (`updates_disabled`, `pinned_channel`, `custom_update_base_url`, and fail-closed `PolicyLoadOutcome::Rejected`) is enforced before any outbound network activity.

## Phase 2: OS code signing and notarization

`.github/workflows/sign-installers.yml` signs the installers with the secrets of the `release-signing` environment. A missing or partial set stops the release.

- **macOS:** signs the app and DMG with a Developer ID, has Apple notarize them and the `.pkg`, and staples the tickets.
  - Signing: `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY` and, for the `.pkg`, `APPLE_INSTALLER_IDENTITY`. If the installer identity is in its own `.p12`, also `APPLE_INSTALLER_CERTIFICATE` and `APPLE_INSTALLER_CERTIFICATE_PASSWORD`.
  - Notarization: `APPLE_API_KEY` (the `.p8` text), `APPLE_API_KEY_ID` and `APPLE_API_ISSUER`; or, when none of those is set, `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID`. A partial API key set fails and never falls back.
- **Windows:** the variable `WINDOWS_AUTHENTICODE` picks the mode, for releases and nightlies alike.
  - Unset: signs with `WINDOWS_SIGNING_CERT_BASE64` and `WINDOWS_SIGNING_CERT_PASSWORD`, and requires a signature on every installer.
  - `unsigned`: ships without a signature, checks that no installer carries even a partial one, and adds a SmartScreen notice to the release notes.
  - Any other value fails.
