# Waylode Release Signing Architecture

Waylode ships release signing in two deliberate phases so cryptographic updater trust is enforced immediately without blocking on OS vendor certificate enrollment.

## Phase 1 — Signed Updater Manifests & Checksums (Active)

1. **Ed25519 Minisign Updater Public Keys (`src-tauri/tauri.conf.json`)**
   - Real Ed25519 minisign public keys are already committed in `src-tauri/tauri.conf.json`: active `plugins.updater.pubkey` (key ID `134CAE792A6B5409`) and staged rotation `plugins.updater.nextPubkey` (key ID `6B37F0E13B68AD97`), never the synthetic `WAYLODE1` / `5741594C4F444531` placeholder.
   - `plugins.updater.endpoints` points to the HTTPS release-channel manifests (`https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/{oss,labs}-{stable,beta}.json`).
   - Private keys (`TAURI_SIGNING_PRIVATE_KEY` and optional `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`) are **never** committed to Git; provision them exclusively in the protected `release-signing` GitHub Environment.
   - To rotate the updater key, stage the new public key in `plugins.updater.nextPubkey` so shipped installs trust both keys, cut a release, then promote it to `plugins.updater.pubkey` and update `TAURI_SIGNING_PRIVATE_KEY` in `release-signing`.

2. **GPG Checksums Signing Key (`docs/security/WAYLODE_RELEASE_GPG.asc`)**
   - The Waylode Release Signing GPG public key is already committed at `docs/security/WAYLODE_RELEASE_GPG.asc`.
   - `Waylode_<v>_SHA256SUMS.txt` is signed with `GPG_PRIVATE_KEY` (and optional `GPG_PASSPHRASE`) from the `release-signing` GitHub Environment inside an ephemeral `GNUPGHOME` (`chmod 700`, wiped on exit) to produce `Waylode_<v>_SHA256SUMS.txt.asc`.
   - To rotate the GPG key, replace `docs/security/WAYLODE_RELEASE_GPG.asc` with the new ASCII-armored public key and update `GPG_PRIVATE_KEY` (and `GPG_PASSPHRASE`, if set) in the `release-signing` GitHub Environment before cutting the next signed release.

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

## Helper downloads

Waylode uses two helper programs, `devmap` (from DevCouncil) and `manvi`. It can
download them ready-made, but only after checking a signature. A key pair does that:

- The **private key** signs the list of downloads, `waylode-sidecar-manifest.json`,
  whenever DevCouncil or Manvi publishes a release. Whoever has it can sign programs
  that Waylode installs.
- The **public key** is built into Waylode and checks that signature. It is not secret.

The updater and GPG keys above have nothing to do with it.

### What a release does without the key

It is built and published as usual. The release run shows a warning, and that version
of Waylode cannot check signed downloads, so it does not offer them. Setup, Settings
and `waylode doctor` say so. Helpers can still be built from a local checkout or named with
`WAYLODE_DEVMAP_BIN` and `WAYLODE_MANVI_BIN`. A key made later works from the next
release on; it does not reach versions that are already out.

If the variable is set but cannot be read, the release stops before anything is built.

DevCouncil and Manvi are stricter: their release workflows stop when the private key is
missing.

### Make the key pair

The owner does this in a terminal on their own Mac. Do not paste the private key into a
chat, an issue or a file in a repository, and do not let an agent run these commands.

The `openssl` that comes with macOS (LibreSSL) cannot make this kind of key, and the
files `ssh-keygen` writes are not accepted. Use OpenSSL 3 from Homebrew
(`brew install openssl@3`). Do all steps but step 6 in one terminal window.

1. Make the private key in a new folder that only you can read:

   ```sh
   OPENSSL="$(brew --prefix openssl@3)/bin/openssl"
   umask 077
   cd "$(mktemp -d)"
   "$OPENSSL" genpkey -algorithm ED25519 -out helper-key.pem
   ```

2. Make the offline copy. It asks for a new passphrase twice:

   ```sh
   "$OPENSSL" pkcs8 -topk8 -in helper-key.pem -out helper-key.backup.pem
   ```

   Put `helper-key.backup.pem` on a USB stick or in a password manager, and the
   passphrase somewhere else.

3. Get the public key, and check that the copy gives the same one (it asks for the
   passphrase). Both lines must be equal, 44 characters long, and end in `=`:

   ```sh
   PUBLIC="$("$OPENSSL" pkey -in helper-key.pem -pubout -outform DER | tail -c 32 | "$OPENSSL" base64)"
   echo "$PUBLIC"
   "$OPENSSL" pkey -in helper-key.backup.pem -pubout -outform DER | tail -c 32 | "$OPENSSL" base64
   ```

4. Store the private key as a GitHub Actions **secret** in both repositories that sign:

   ```sh
   gh secret set WAYLODE_RELEASE_MANIFEST_SIGNING_KEY --repo bharathvbcr/DevCouncil < helper-key.pem
   gh secret set WAYLODE_RELEASE_MANIFEST_SIGNING_KEY --repo bharathvbcr/Manvi < helper-key.pem
   ```

5. Store the public key as a repository **variable** here. `2027-a` is a name you
   choose, so that you can tell keys apart later:

   ```sh
   gh variable set WAYLODE_SIDECAR_VERIFYING_KEYS --repo bharathvbcr/GitPulse --body "2027-a=$PUBLIC"
   ```

   Never put the private key into a variable: GitHub shows variables in build logs, and
   those are public. A bare 32-byte private key looks exactly like a public one, so no
   check here can notice the mistake. That is why step 1 keeps it as a PEM file.

   If it happened anyway, even for a moment, stop: treat that private key as leaked.
   Delete the variable, start again at step 1 with a new key pair, and store the new
   private key over the old one in both repositories.

   ```sh
   gh variable delete WAYLODE_SIDECAR_VERIFYING_KEYS --repo bharathvbcr/GitPulse
   ```

6. In a second window, check the variable from a checkout of this repository. It should
   name one key:

   ```sh
   WAYLODE_SIDECAR_VERIFYING_KEYS="$(gh variable get WAYLODE_SIDECAR_VERIFYING_KEYS --repo bharathvbcr/GitPulse)" node scripts/sidecar-verifying-keys.mjs
   ```

7. Once the offline copy is stored, delete both files in the first window and close it:

   ```sh
   rm helper-key.pem helper-key.backup.pem
   ```

That the two halves belong together is proven by the first DevCouncil or Manvi release
made with the key: `sync-release-train.yml` checks its signature and stops if it does
not match.

### Change the key

A list of downloads carries one signature, so Waylode has to know the new key before
anything is signed with it.

1. Make a new pair (steps 1 to 3) and add its public key beside the old one. This
   replaces the whole variable, so name both:

   ```sh
   gh variable set WAYLODE_SIDECAR_VERIFYING_KEYS --repo bharathvbcr/GitPulse --body "2027-a=<old public key>,2027-b=$PUBLIC"
   ```

2. Publish a Waylode release, and give people time to update to it.
3. Replace the secret in DevCouncil and Manvi (step 4).
4. Later, remove the old public key from the variable.

A Waylode from before step 2 refuses downloads signed with the new key, says that the
signature check failed, and suggests updating Waylode first. Helpers that are already
installed keep working.

### If the private key leaks, or is lost

- **Leaked:** delete the secret in both repositories. Make a new pair and replace the
  whole variable, so that the old public key is gone. Publish a Waylode release, then
  store the new secret. Until people update, their Waylode still trusts the leaked key;
  it cannot be withdrawn from a version that is out. To misuse it, someone must also be
  able to change a DevCouncil or Manvi release, so check who has write access there.
- **Lost:** restore it from the offline copy with
  `"$OPENSSL" pkey -in helper-key.backup.pem -out helper-key.pem`. Without a copy,
  change the key as above; GitHub does not show a stored secret again.
