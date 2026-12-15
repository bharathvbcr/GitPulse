# Waylode Release Channels, Signing, and Launch-Health Rollback

Waylode publishes two unified release channels:

| Channel | Manifest | Eligibility | Versions |
| --- | --- | --- | --- |
| `stable` | `latest-stable.json` | All Waylode builds (default) | `X.Y.Z` |
| `labs` | `latest-labs.json` | Eligible Waylode Labs builds (core falls back to `stable`) | `X.Y.Z` and `X.Y.Z-beta.N` |

> **Legacy channel migration:** Older configurations specifying `beta` or `preview` are accepted as read-only migration inputs and automatically mapped to `labs` with a deprecation warning. New manifests never emit `beta`, `preview`, or `nightly`.

## Cryptographic Verification & Anti-Downgrade

Every in-app update is verified end-to-end in Rust (`src-tauri/src/desktop/updater.rs`) before `tauri-plugin-updater` replaces the installed bundle:

1. **Minisign Public Key:** Loaded from `src-tauri/tauri.conf.json` (`plugins.updater.pubkey`).
2. **Detached Signature & Trusted Comment Binding:** Verifies `.sig` (supporting `"Ed"` and `"ED"` BLAKE2b-512 prehashed signatures) and requires the signed trusted comment to bind `file:<asset>` and `version:<version>`.
3. **Signed Metadata (`waylode.meta` + `waylode.meta_sig`):** Verifies `channels`, `min_supported`, `critical`, `notes_sha256`, and per-platform SHA-256 digests.
4. **Strict SemVer Anti-Downgrade:** Refuses any candidate version `<= CURRENT_VERSION` or `<= highest_verified_version` (`UpdaterError::DowngradeRefused`), even when validly signed.
5. **Kill Switch & Deterministic Staged Rollouts:** Enforces `waylode.halted` and `waylode.rollout.percent` using a local 256-bit random seed stored in `~/.config/waylode/updater-state.json` (`0600`, `O_NOFOLLOW`) that never leaves the device.
6. **HTTPS Origin Pinning:** Download URLs must be strict `https://` pinned to `https://github.com/bharathvbcr/GitPulse/releases/download/` (or an enterprise `custom_update_base_url` configured in `policy.json`).

## Signed Delta Updates

When a channel manifest includes a signed delta descriptor (`platforms.<target>.delta` or `waylode.deltas`), Waylode verifies the delta's Minisign `.sig`, applies the patch (NSIS differential patches on Windows; signed `WLDP1` binary/block deltas on macOS and Linux AppImage), and verifies the reconstructed full installer's SHA-256 digest. On any signature failure, patch error, or SHA-256 mismatch, the updater automatically falls back to the full signed installer payload.

## Launch-Health & Automatic Rollback

Before installing an update:
1. Waylode snapshots the known-good bundle and writes pending-update state atomically (`0600`, `O_NOFOLLOW`) to `~/.config/waylode/updater-state.json`.
2. On startup, the supervisor increments the consecutive failed-launch counter for any pending update.
3. A new version is promoted to healthy only after `cmd_main_ready` fires and the process stays alive past the stability threshold (default `15s`, configurable via `WAYLODE_UPDATER_STABILITY_SECS`). On healthy launch, the backup snapshot and pending state are cleared.
4. After **2 consecutive failed launches**, the supervisor automatically restores the backed-up known-good bundle, adds the broken version to the local skip list, and records a structured non-PII recovery event surfaced in Settings.

## Package-Manager & Translocated Installs

In-app replacement is enabled for `macos_app`, `windows_installer`, and `linux_appimage`. For `linux_deb`, `linux_rpm`, and `macos_translocated` installs, Waylode displays manual upgrade and SHA-256 verification instructions instead.
