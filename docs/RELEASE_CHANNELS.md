# Release channels

Waylode ships on two canonical release channels: **`stable`** and **`labs`**. An
installed app follows one of them, and the native Rust updater
(`src-tauri/src/desktop/updater.rs`, built directly on `reqwest` with
`rustls-no-provider`, `ed25519-dalek`, `sha2`, and `tokio` — zero
`tauri-plugin-updater` dependency) reads that channel's manifest to fetch,
verify, stage, apply, and supervise updates.

The workflows are `release.yml`, `sign-installers.yml`, and
`channel-manifests.yml`; the scripts are `scripts/check-release-version.mjs`,
`scripts/release-inputs.mjs`, `scripts/sign-updater-assets.mjs`, and
`scripts/publish-channel-manifests.mjs`.

## The channels

| Channel | Version | Git tag | Made by | Reaches |
|---|---|---|---|---|
| `stable` | `X.Y.Z` | `vX.Y.Z` | a person, from a verified draft | `stable.json`, `labs.json` |
| `labs` | `X.Y.Z-beta.N` | `vX.Y.Z-beta.N` | a person, from a verified draft | `labs.json` |

SemVer orders `X.Y.Z-beta.N < X.Y.Z`, so a `labs` user automatically moves onto
the `stable` release that follows, and a `stable` user is never offered a
pre-release. Legacy `beta` and `preview` channel strings are accepted **only**
during read-only config migration (`~/.config/waylode/channel.json` and
enterprise `policy.json`) and are rejected in newly generated manifests.

The manifests are assets of one rolling release, `update-channels`:
`https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/<channel>.json`
(`stable.json` and `labs.json`). Every write recomputes both channel heads from
the published, signature-valid, non-withdrawn releases, and a channel never
moves to a lower version than the file (or its staged `<channel>.json.next`)
already holds. Only `withdraw` may lower a channel.

**A channel file can be briefly absent.** A write stages `<channel>.json.next`,
deletes the old asset, renames the staged one into place, and reads it back, so
a client that fetches in that window gets a 404. Clients treat a 404 on a
channel file as "no update" and retry on the next check.

## What each manifest names

Platform keys use `{os}-{arch}-{installer}`:

| Key | Payload |
|---|---|
| `darwin-aarch64-app`, `darwin-x86_64-app` | `Waylode_<v>_universal.app.tar.gz` |
| `windows-x86_64-nsis`, `windows-aarch64-nsis` | `Waylode_<v>_x64-setup.exe`, `Waylode_<v>_arm64-setup.exe` |
| `windows-x86_64-msi`, `windows-aarch64-msi` (stable only) | `Waylode_<v>_x64_en-US.msi`, `Waylode_<v>_arm64_en-US.msi` |
| `linux-x86_64-appimage`, `linux-aarch64-appimage` | `Waylode_<v>_amd64.AppImage`, `Waylode_<v>_aarch64.AppImage` |

Package-manager-owned `.deb` and `.rpm` installations remain manual upgrade
paths and are never mutated in-app.

### The `waylode` block

Every Waylode extension lives under `waylode`:
`{schema: 1, channel, halted, halt_reason, rollout: {percent}, notes_url, meta, meta_sig}`.
`meta` is base64 of the signed `Waylode_<v>_update-meta.json` and `meta_sig` is
its Minisign `.sig`.

The signed meta is
`{schema: 1, version, channels, min_supported, critical, notes_sha256, platforms: {key: {file, sha256}}}`.
It is signed in `sign-installers.yml` with the same Minisign key embedded in
`src-tauri/tauri.conf.json` (`plugins.updater.pubkey`).

Tag annotation lines read by `scripts/release-inputs.mjs`:

```
Waylode-Min-Supported: 1.4.0     # installs older than this are told to update
Waylode-Critical: true           # this release fixes something urgent
Waylode-Rollout: 25              # stable's starting rollout percent (default 100)
```

## Cryptographic verification and rollback

Before staging or applying any update, `src-tauri/src/desktop/updater.rs`:

1. Parses the embedded Minisign Ed25519 public key from `src-tauri/tauri.conf.json`.
2. Verifies `waylode.meta` against `waylode.meta_sig` (supporting both pure `Ed`
   and BLAKE2b-512 prehashed `ED` Minisign signatures, trusted comment
   `file:<name>` and `version:<version>`, and the global signature).
3. Enforces channel membership (`meta.channels` contains the active channel),
   monotonic SemVer anti-downgrade (`manifest.version > CURRENT_VERSION` and
   `> last_healthy_version`), HTTPS + origin-pinned URLs (or enterprise
   `custom_update_base_url`), `waylode.halted`, enterprise `policy.json`, and
   deterministic local rollout bucketing (`waylode.rollout.percent`).
4. Downloads the verified payload (or optional signed `WLDP1` binary delta with
   automatic fallback to the full payload) with streaming SHA-256 verification.
5. Extracts macOS `.app.tar.gz` archives safely (rejecting path traversal and
   escaping symlinks), swaps macOS `.app` or Linux `.AppImage` atomically while
   preserving `.prev` backups, or hands off Windows installers with cached
   previous installer paths.
6. Persists pending-update state atomically (`0600`, `O_NOFOLLOW`, zero PII) in
   `~/.config/waylode/updater-state.json`. Health is confirmed only after
   `cmd_main_ready` and the 15-second startup stability window; two consecutive
   failed launches automatically restore the previous bundle and skip the broken
   version.

## Signing key custody

The build matrix has no secret in reach. Signing runs exclusively in
`sign-installers.yml` under `environment: release-signing`, reading
`secrets.TAURI_SIGNING_PRIVATE_KEY` (and optional
`secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) directly from that environment.
Losing the updater signing key strands installed apps because each trusts only
the embedded public key in its own config.
