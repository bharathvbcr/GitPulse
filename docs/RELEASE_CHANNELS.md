# Release channels

Waylode ships on four channels (`stable`, `labs`, `beta`, and `nightly`). An installed app follows one of them, and the
updater (`src-tauri/src/desktop/updater.rs`) reads that channel's manifest to learn whether a
newer signed build exists. Legacy `"preview"` channel preferences in
`channel.json` in Waylode's settings folder are normalized to `"labs-stable"` on load without failing. This page is the maintainer's reference for how the
channels are produced, how the signing key is kept, and how to cut a nightly by
hand. The workflows are `release.yml`, `nightly.yml`, `build-installers.yml`,
`sign-installers.yml` and `channel-manifests.yml`; the scripts are
`scripts/check-release-version.mjs` (the version grammar),
`scripts/sign-updater-assets.mjs`, `scripts/publish-channel-manifests.mjs`,
`scripts/nightly-plan.mjs` and `scripts/nightly-release.mjs`.

## The channels

| Channel | Version | Git tag | Made by | Reaches |
|---|---|---|---|---|
| stable | `X.Y.Z` | `vX.Y.Z` | a person, from a verified draft | `stable.json`, `beta.json`, `labs.json`, `nightly.json` |
| beta | `X.Y.Z-beta.N` | `vX.Y.Z-beta.N` | a person, from a verified draft | `beta.json`, `labs.json`, `nightly.json` |
| labs | `X.Y.Z-labs.N` | `labs-X.Y.Z-labs.N` | a person, from a verified draft | `labs.json`, `nightly.json` |
| nightly | `X.Y.Z-nightly.YYYYMMDD` | `nightly-YYYYMMDD` | `nightly.yml`, daily | `nightly.json` |

SemVer orders them `X.Y.Z-beta.N` < `X.Y.Z-labs.N` < `X.Y.Z-nightly.D` < `X.Y.Z`, so a nightly
or labs user moves onto the newer stable that passes them and a stable user is never
offered a pre-release. The grammar (and the ordered examples) lives in one file,
`scripts/fixtures/release-versions.json`, which the Rust, TypeScript and script
tests all read. A nightly's version is built on the app version on `main`: a
pre-release `X.Y.Z-pre` becomes `X.Y.Z-nightly.D`, a stable `X.Y.Z` becomes
`X.Y.(Z+1)-nightly.D`.

The manifests are assets of one rolling release, `update-channels`:
`https://github.com/bharathvbcr/WayLode/releases/download/update-channels/<channel>.json`.
Every write recomputes the four channel heads from the published, signature-valid,
non-withdrawn releases, and a channel never moves to a lower version than the file
(or its staged `<channel>.json.next`) already holds: a rerun, a late older release
or a wrong tag cannot roll a channel back. Only `withdraw` may lower one.

**Labs builds are offered only from a private repository.** Before it writes anything,
the publisher asks GitHub whether the target repository is private. Unless it is, a
Labs build (a `labs-*` release, or any whose signed metadata names an edition other than
`oss`) cannot be published, resumed or widened there, and is never picked as a
channel's head when another release is published. If GitHub does not answer, the run
fails without writing. `halt` and `withdraw` are allowed everywhere; `halt` does not ask,
so it is the one to use when GitHub cannot say. A repository that is made public while a
channel holds a Labs build refuses to publish until that build is withdrawn. A nightly built from this repository is not a Labs build and is unaffected.

**A channel file can be briefly absent.** A write stages `<channel>.json.next`,
deletes the old asset, renames the staged one into place and reads it back, so a
client that fetches in that window gets a 404. A client must treat a 404 on a
channel file as "no update", not as an error, and try again at its next check. A
write that was interrupted between the delete and the rename is healed by dispatching
`publish` again; the `.next` file is kept as a floor until then.

## What each manifest names

Platform keys carry the installer suffix that tauri-plugin-updater tries first
(`{os}-{arch}-{installer}`; checked against `Installer::name()` and
`get_urls` in the plugin's `updater.rs`):

| Key | Payload |
|---|---|
| `darwin-aarch64-app` | `Waylode_<v>_aarch64.app.tar.gz` |
| `windows-x86_64-nsis`, `windows-aarch64-nsis` | `Waylode_<v>_x64-setup.exe`, `Waylode_<v>_arm64-setup.exe` |
| `windows-x86_64-msi`, `windows-aarch64-msi` (stable only) | `Waylode_<v>_x64_en-US.msi`, `Waylode_<v>_arm64_en-US.msi` |
| `linux-x86_64-appimage`, `linux-aarch64-appimage` | `Waylode_<v>_amd64.AppImage`, `Waylode_<v>_aarch64.AppImage` |

There is no bare `{os}-{arch}` key and no deb or rpm key: the installed bundle
picks its own payload, and a package manager owns deb and rpm installs. Every signed
installer has a key, ARM included: a machine whose installer has no key gets
TargetsNotFound from the plugin. Every URL is a download of
this repository's releases, and a manifest with any installer or signature
missing is refused, because the plugin validates the whole file.

### The `waylode` block

Every extension lives under ONE manifest key, `waylode`, because the plugin ignores
unknown fields and a top-level name, url or signature would be read as the
plugin's own. The manifest never carries those three at top level. The block is
`{schema: 1, channel, halted, halt_reason, rollout: {percent}, notes_url, meta, meta_sig}`
(percent 0 to 100). `meta` is the base64 of the signed
`Waylode_<v>_update-meta.json` and `meta_sig` its `.sig`.

The signed meta is `{schema: 1, version, channels, min_supported, critical, notes_sha256, platforms: {key: {file, sha256}}}`.
It is produced and signed in the sign job with the same key as the installers, so
`halted`, `rollout` and `notes` (which a manifest writer can change) are advisory,
while `channels`, `min_supported`, `critical`, the notes hash and the installer
hashes are authenticated. Top-level `notes` is the CHANGELOG section for the
version, else the release body (a stable release with neither is refused), as plain
text capped at 8 KB on a character boundary; its sha256 is `notes_sha256`.

The inputs come from the tag's annotation, read by `scripts/release-inputs.mjs`
(unknown, repeated or malformed `Waylode-*` lines fail the release):

```
Waylode-Min-Supported: 1.4.0     # installs older than this are told to update
Waylode-Critical: true           # this release fixes something urgent
Waylode-Rollout: 25              # stable's starting rollout percent (default 100)
```

A lightweight tag, and every nightly, gets the defaults: no minimum, not critical,
100 percent.

A nightly ships the dmg, app archive, NSIS installer and AppImage; no .msi (WiX
takes only numeric versions), no .rpm, no .deb.

## How a release is signed

The build matrix has no secret in reach. Signing happens in the `sign` job of
`sign-installers.yml`, which installs the pinned Tauri CLI with `--ignore-scripts`
(setup-bun `no-cache: true`, so no cache a lower-trust job wrote is restored next
to the key). It downloads each build artifact BY EXACT NAME
(`.github/actions/download-release-assets`; the names come from
`releaseArtifactNames()` in `scripts/check-release-assets.mjs`, the single owner of
the expected set), and `sign-updater-assets.mjs` refuses to sign unless the
staging directory holds exactly the expected installers, no extra and no missing
file. It runs `tauri signer sign --app-version <version>` over the app archive, the
NSIS installers, the AppImages and (stable only) the MSIs, verifies each result,
then writes and signs `Waylode_<version>_update-meta.json`. The `.sig` files and the
meta are uploaded as the `release-signatures` artifact.

The key is **environment-only**, and exactly two jobs read it: `sign` in
`sign-installers.yml`, and `sign-manifests` in `release.yml`, which signs the
release's updater manifest (see [RELEASE_SIGNING.md](RELEASE_SIGNING.md)). Each
declares `environment: release-signing`, holds only `contents: read`, and reads
`secrets.TAURI_SIGNING_PRIVATE_KEY` and `secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
itself, in one step. GitHub gives a called workflow an environment secret only
when its caller passes that name; an unpassed one is empty, with no error. So the
`sign` jobs of `release.yml` and `nightly.yml` pass `sign-installers.yml` each
secret it reads, by name and never with `secrets: inherit`, which would hand over
every repository secret as well. The calling job runs in no environment: the
value comes from the environment of the job that declares it. A test
(`scripts/channel-workflows.test.ts`) refuses any other name, caller or value,
and fails if `TAURI_SIGNING_*` appears in any other job or step. The password is
optional: GitHub refuses to store an empty secret, so an unencrypted key has no
password secret, and tauri-cli assumes an empty password when it is unset and
stdin is not a terminal.

`--app-version` puts the version into the signed trusted comment, so an updater
that requires a signed version rejects a manifest that pairs another version with
this payload.

### Owner's checklist (repository settings; a workflow cannot do these)

1. **Create the environment** `release-signing` (Settings, Environments) and set
   Deployment branches and tags to selected patterns with one entry, the tag
   pattern `v*`. That is how it is set. A run from any other ref is refused before
   the job starts, so a workflow edited on a branch cannot read the keys. It also
   means **nightlies cannot sign**: they only run on `main`, and the environment
   admits only `v*` tags. That stays so until the owner decides otherwise. Never
   add `main` as a routine step: it would open the keys to every workflow that runs
   on `main`.
2. **Add the signing secrets to that environment.** Always needed:
   `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`,
   `GPG_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY` (the key's content, not a
   path). For notarization one whole set: `APPLE_API_KEY`, `APPLE_API_KEY_ID`
   and `APPLE_API_ISSUER`, or `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID`.
   For stable and beta, which build a `.pkg`: `APPLE_INSTALLER_IDENTITY`. For
   signed Windows installers: `WINDOWS_SIGNING_CERT_BASE64` and
   `WINDOWS_SIGNING_CERT_PASSWORD` (step 5 says how to declare them unsigned).
   Only when they apply: `GPG_PASSPHRASE` and
   `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` for an encrypted key, and
   `APPLE_INSTALLER_CERTIFICATE` with `APPLE_INSTALLER_CERTIFICATE_PASSWORD`
   when the installer identity is in a `.p12` of its own.
3. **Delete any repository-level copies** of any of the signing names. A repository
   secret is readable by a workflow on any branch; only the environment copy is gated.
4. **Restrict who can create `v*` tags** (Settings, Rules, Rulesets, target tags).
   **Recommended, and not done:** the ruleset there today stops `v*` tags from
   being moved or deleted, not created. The environment admits any `v*` tag, so
   anyone who can push a new one can run the signing job on a workflow of their
   choosing.
5. Keep the Apple secrets in the environment: the Developer ID certificate, and an App Store Connect API key for notarization (see [Release signing](RELEASE_SIGNING.md)). `WINDOWS_AUTHENTICODE=unsigned` declares that the Windows installers ship without a signature.

*Unverified:* the signing jobs have not run here with real secrets. GitHub
[documents](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows#passing-inputs-and-secrets-to-a-reusable-workflow)
that a secret passed by name takes its value from the called job's environment;
check the first real run.

### Homebrew cask

This repository is the tap. When a `v*` release is published, `publish-homebrew.yml`
refuses a DMG that is not notarized, then `scripts/homebrew-cask.mjs` writes
`Casks/waylode.rb` and the workflow opens a pull request. Homebrew users get the version
when you merge it. GitHub starts no checks for a pull request opened by a workflow, so
close and reopen it to run them. It needs no secret.

To run it again for a release: `gh workflow run publish-homebrew.yml -f tag=vX.Y.Z`.

## Signing key custody and rotation

The public key is compiled into every install (`plugins.updater.pubkey` in
`src-tauri/tauri.conf.json`). An installed app trusts that key and no other.

The key after it is in `nextPubkey`. After signing,
`sign-updater-assets.mjs` verifies every `.sig` and the meta's against that key with
node:crypto, and the publisher repeats the check before ANY write
(`verifyUpdaterSignature`): the key id, the global signature over the signature
and trusted comment, `file:<exact asset name for that platform key>` and
`version:<manifest version>`. A signing secret that does not match the key every
install trusts fails the release instead of shipping an update no app accepts, and
a foreign or mismatched `.sig` is refused rather than published. The publisher
checks the signatures without downloading installers; the signed meta pins each
installer's sha256, and a GitHub asset `digest`, when present, must agree with it.

- **Losing the private key strands every install.** Nothing signed afterwards is
  accepted by an app that already exists, and an app cannot be told to trust a new
  key by anything except an update the old key signed. Recovery is a manual
  reinstall from a release page by every user. Keep the key, and its password, in
  at least two places the owner controls, one offline.
- **Who holds it:** the repository owner. Anyone who can edit the environment's
  secrets, or run a workflow in it, can sign as Waylode; treat that access as a
  signing key.
- **Rotating** (planned): ship a release signed with the OLD key that carries the
  NEW public key in its config. Once enough installs are on it, sign with the new
  key. Keep the old key until the old versions are gone. The one-key design means
  there is no overlap window: do not switch before the carrying release has
  propagated. *Unverified:* this relies on the updater reading the key from the
  running binary's config; it has not been exercised against a real install.
- **Suspected leak:** delete both environment secrets at once, then rotate as above.
  A leaked key alone does not reach users; the attacker also needs to write a
  manifest or a release asset, which needs repository write access.

## Controlling a release

All of these are `channel-manifests.yml` dispatches, in the one concurrency group
every manifest write shares. Inputs: `action` (publish, halt, resume, set-rollout,
withdraw), `channel`, `tag`, `reason`, `rollout_percent`. Every action verifies the
signatures of what it writes first and refuses on any failure. `halt`, `resume` and
`set-rollout` rewrite one channel at its CURRENT version only, and only when the
platforms and the signed meta stay byte-identical; they cannot change which build
a channel serves.

**Halt a bad release** (clients stop being offered it automatically):

```sh
gh workflow run channel-manifests.yml -f action=halt -f channel=stable -f reason="crash on launch, see #123"
gh workflow run channel-manifests.yml -f action=resume -f channel=stable   # when it is fixed or was a false alarm
```

**Withdraw a release** (it must not be served at all, and the channel must fall back).
`withdraw` appends the tag to `withdrawn.json` on `update-channels`, then recomputes
every channel as the highest published, valid, non-withdrawn release eligible for
it. It is the only action that may lower a channel; a channel with nothing eligible
left loses its file. Publishing a withdrawn tag is refused, so a re-dispatch cannot
bring it back.

```sh
gh workflow run channel-manifests.yml -f action=withdraw -f tag=vX.Y.Z -f reason="data loss on upgrade"
```

Withdrawing does not uninstall anything: installs already on it keep it, and a halt
or a higher version is what moves them. Ship a fixed higher version.

**Staged rollout** (10, 25, 50, 100). A stable release starts at its
`Waylode-Rollout` annotation (default 100). Step it up as the crash reports allow:

```sh
for p in 10 25 50 100; do   # one step at a time, with time between
  gh workflow run channel-manifests.yml -f action=set-rollout -f channel=stable -f rollout_percent=$p
done
```

`rollout_percent` must be an integer from 0 to 100; anything else is refused.

**Mark a release critical, or raise the supported floor.** These are signed, so they
are set when the release is cut, in the tag annotation, not by a dispatch:

```sh
git tag -a vX.Y.Z -m "Waylode X.Y.Z" -m "Waylode-Critical: true" -m "Waylode-Min-Supported: X.Y.0"
```

Add the lines to the annotation of the tag before the release is published
(`-m` paragraphs become separate lines when each holds one line; check with
`git cat-file -p vX.Y.Z`). A mistake is fixed by a new release, not by editing the
manifest: only the signed meta is trusted for these two fields.

### Client contract

What the app does with the `waylode` block (the client lane implements it; this is
the contract the pipeline guarantees):

- `halted` and an out-of-bucket `rollout` suppress only AUTOMATIC offers. A user
  who clicks "Check for updates" is still offered the release.
- The rollout bucket is `sha256(local install id || version) % 100`; the install id
  is local, random, and never sent anywhere. The install is offered the release
  when its bucket is below `rollout.percent`.
- `critical` and `min_supported` are honoured only when read from `meta`, after
  `meta_sig` verifies against the compiled-in public key and the meta's
  `version` equals the manifest's. The unsigned top-level fields never decide.
- The channel is bound from the signed meta: the client requires the channel it
  follows to appear in `meta.channels`, so a signed build cannot be replayed onto a
  channel it was never published to.
- A 404 on a channel file is "no update", never an error (see above).

## Cutting a nightly by hand

A nightly is cut by the workflow; there is no step to run locally.

```sh
gh workflow run nightly.yml                 # as the schedule would: the newest commit of main with a green CI run, if newer than the last nightly
gh workflow run nightly.yml -f force=true   # even though main has not moved since the last nightly
```

`nightly.yml` runs only on `main`: dispatched from any other ref (`--ref` with a
branch or a tag) it fails at its first step, and its `sign` job carries the same
condition. Nightlies cannot sign today: the environment admits only `v*` tags. It
never commits to `main`: the version bump exists only in a detached
commit that the tag `nightly-YYYYMMDD` points at. To see exactly what it will do
without running it:

```sh
node scripts/nightly-plan.mjs --repo bharathvbcr/WayLode    # decision only; writes nothing
node scripts/bump-release-version.mjs --nightly 20261202 --dry-run --json
```

The tag is pushed before the build, so a failed run would leave a tag that
shipped nothing. The plan counts only a nightly tag that has a PUBLISHED
prerelease, and an `if: always()` cleanup job deletes this run's exact tag and
draft after a failure or cancellation (never a published release). If that cleanup
also failed, the next plan stops with an error naming the orphan tag rather than
skipping green; remove it by hand:

```sh
gh release delete nightly-YYYYMMDD --cleanup-tag --yes   # or: node scripts/nightly-release.mjs cleanup --tag nightly-YYYYMMDD
```

The last seven nightly releases and tags are kept; `nightly-release.mjs prune`
deletes only prereleases named exactly `nightly-YYYYMMDD`, plus orphan
`nightly-YYYYMMDD` tags and drafts with no published release that are older than
the newest published nightly.

If a manifest write was dropped (GitHub keeps one pending run per concurrency
group), publish it again for its tag; the publisher is idempotent and never
writes an older version over a newer one. `nightly-plan` also fails, rather than
skipping green, when the version it would cut is not above the one `nightly.json`
already holds (bump the app version on `main`):

```sh
gh workflow run channel-manifests.yml -f action=publish -f tag=vX.Y.Z
gh workflow run channel-manifests.yml -f action=publish -f tag=nightly-YYYYMMDD -f version=X.Y.Z-nightly.YYYYMMDD
```
