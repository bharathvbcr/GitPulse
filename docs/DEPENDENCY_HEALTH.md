# Dependency health — 2026-09-10

Current follow-up: [2026-09-13 remediation and all 57 candidate references](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/DEPENDENCY_HEALTH_2026-09-13.md).
CI and release hardening, and the latest framework port re-check:
[2026-10-08](#ci-and-release-hardening--2026-10-08).
Lucide is locked at 1.61.0 in the current `bun.lock` (it was 1.45.0 at the 2026-09-13 refresh); the dated results below describe the earlier migration.

The Health panel report of 2026-09-10 (44 CodeQL alerts, three outdated npm
packages, cargo discovery capped at 24 of 754) is resolved in this worktree
as follows. The Rust GTK migration from 2026-09-08 remains in place. Neither
RustSec advisory is ignored or filtered out.

## Code scanning

`.github/codeql/codeql-config.yml` excludes `src-tauri/framework/**`. Attach it
to CodeQL default setup with the `github-codeql-config-file` repository
property (or the CodeQL configuration UI). The custom-properties API 404s on
this personal repository, so the file is in-tree and the attachment is a GitHub
Settings step; until it is attached, the framework alerts are dismissed as
false positives / used-in-tests so they do not return on an unchanged tree.

**Manual, GitHub Settings only (BLOCKED for an agent):** default setup also
analyses `python`, which this repository does not contain (run 37875237672).
Under Settings > Code security > CodeQL analysis, deselect Python so the
languages are `actions`, `javascript-typescript` and `rust`, and attach the
config file above. Neither can be done from a commit: a CodeQL advanced-setup
workflow would conflict with default setup, and the repository properties API
404s here. Until a person does it, treat the config as unattached.

`vendor:check` (the upstream-drift half of `scripts/vendor-crates.mjs`) is not
a CI gate: no upstream checkout exists on a runner, and drift is a refresh
signal, never a failure (see that script's `# Drift` header). The local-edit
half, `check:vendor-edits`, runs in `ci.yml` on every push.

| Alert | Resolution |
| --- | --- |
| [js/incomplete-sanitization](https://github.com/bharathvbcr/GitPulse/security/code-scanning/26) in `ignoreRule` | The gitignore sanitizer now escapes `\` as well as `!*?[]# ` (CodeQL: "This does not escape backslash characters in the input."). Copy-ignore still refuses paths that contain `\` as an ambiguous shape. |
| 40× [rust/access-invalid-pointer](https://github.com/bharathvbcr/GitPulse/security/code-scanning/27) in `libappindicator-sys` | Bindgen `#[test]` offsetof probes (`&(*null).field`) built a reference from a null pointer. Fixed in the port: the layout tests use `::std::mem::offset_of!` (recorded in `changes.patch` and `PATCHES.json`), so the alerts no longer depend on the unattached CodeQL config. |
| 3× [rust/insecure-cookie](https://github.com/bharathvbcr/GitPulse/security/code-scanning/67) in WRY | Cookie builders copy `is_secure()` / `IsSecure` / `isSecure()` from the webview. Forcing `Secure=true` would break HTTP localhost cookies. Excluded with the local framework ports. |

`src-tauri/src` and `src-tauri/vendored` stay in the scan.

## npm toolchain

- `@lucide/svelte` is locked at **1.44.0**.
- `vite` is locked at **8.3.0**.
- `@types/node` is locked at **26.5.1** (not the Node 22 `latest` dist-tag).
- The `@typescript/native-preview` nightly is replaced by stable **TypeScript
  7.0.2**, installed under the `@typescript/native` alias.
- `typescript` resolves to Microsoft's `@typescript/typescript6` **6.0.2**
  compatibility package, which delegates to classic TypeScript **6.0.3**.
  `svelte-check` 4.7.6 and the enum contract tests need that JavaScript API.
- `bun run typecheck` invokes the native package's CLI explicitly
  (`node node_modules/@typescript/native/bin/tsc`) rather than bare `tsc`. When
  tested with npm 11.17.0, the compatibility package's hoisted `@typescript/old`
  could own `node_modules/.bin/tsc`, and bare `tsc` selected 6.0.3; the explicit
  path avoids depending on which package manager laid out `.bin`.

This follows Microsoft's [TypeScript 6/7 compatibility setup](https://devblogs.microsoft.com/typescript/announcing-typescript-7-0/#running-side-by-side-with-typescript-6-0)
and Svelte's [native compiler alias support](https://github.com/sveltejs/language-tools/pull/3073).
An `npm outdated --all` inventory can still list the intentional transitive
TypeScript 6 API. The native CLI and classic compiler API serve different tools.

## Rust migration

| Reported issue | Resolution |
| --- | --- |
| [RUSTSEC-2024-0370](https://rustsec.org/advisories/RUSTSEC-2024-0370.html), `proc-macro-error 1.0.4` | GTK3 macros 0.19 and GLib macros 0.22 remove the dependency. Neither `proc-macro-error` nor its also-unmaintained `proc-macro-error2` replacement is in the lockfile. |
| [RUSTSEC-2024-0429](https://rustsec.org/advisories/RUSTSEC-2024-0429.html), `glib 0.18.5` | The graph contains a single GLib instance, published 0.22.9, which includes the upstream string-iterator soundness fix. |

[GTK3 0.19](https://github.com/gtk-rs/gtk3-rs/blob/0.19.0/CHANGELOG.md)
uses GLib 0.22. A leaf-only update failed because the existing Tauri, WRY, TAO,
Muda and WebKitGTK manifests required GTK/GLib 0.18. The authorized migration
ports those consumers together, including JavaScriptCore and the optional
AppIndicator chain, so all their native `links` dependencies and Rust types agree.
The application continues using GTK3 and WebKitGTK 4.1.

`src-tauri/framework/` contains eight local snapshots (eleven until
2026-12-02, when Tauri 2.13's GTK 0.19 line let the webkit2gtk,
webkit2gtk-sys and libappindicator ports retire; thirteen until 2026-10-08, when
javascriptcore-rs 2.0.0 let its two ports retire), with
upstream revisions/archive checksums, changed-file provenance, licenses and
full file hashes in `PATCHES.json`. `changes.patch` presents the reviewable port
after Tauri's workspace inheritance is resolved: **643 lines added / 128
removed** across the port, within **449** retained framework files. The five
registry archives (wry, tao, muda, libappindicator-sys, notify) were verified
against their crates.io checksums and copied source; the three Tauri snapshots
were rebuilt from the pinned Git objects.

The ported Tauri crates are at the `tauri-v2.13.0` tag,
`9379ff12ec0d87b969bb3e845acc5e34f19f5b31`, on WRY 0.58.2, TAO 0.38.0 and Muda 0.22.0, and
the five unchanged Tauri family crates use the same revision. Registry plugins
and patched crates share one Tauri runtime, and the npm `@tauri-apps/*` packages
stay on the same major/minor as their crates, which `tauri build` requires. The
existing `urlpattern 0.6.0` migration is retained; unmaintained `unic-*`
packages have not returned. Crate versions are not spoofed. See
`src-tauri/framework/README.md` for maintenance and removal criteria.

GLib removed its channel API. TAO's replacement uses `async-channel` 2.5,
already in the dependency graph, with receivers on the owning main context.
It preserves ordered, nonblocking sends, yields after 64 messages, and aborts
receivers when the event loop drops. Tests cover order, thread affinity,
closed-channel errors, pending-message cancellation and fairness under load.

Security impact: the migration removes the reported unsound implementation and
abandoned macro dependency. It preserves application authorization, credentials,
network policy, macOS private-API settings and WebKit sandbox configuration.
The local protocol handler belongs only to the native integration test.

## Uncapped audit scope — verified

The application lockfiles were audited directly, without the Health UI's
artifact-discovery cap, platform filtering or advisory exclusions.

2026-09-08:

- `npm audit --json`: **0 vulnerabilities**, 174 dependencies in its metadata.
- `npm outdated --json`: **{}**, exit **0**, for direct dependencies.
- `cargo audit --file src-tauri/Cargo.lock --deny warnings --json`:
  **544 dependencies**, **0 vulnerabilities**, **0 warnings**, exit **0**.
- RustSec database: `bf25f6575a93a35f30796c65c0ed91bee7fa19fd`, 1,242 advisories,
  updated `2026-09-08T11:58:15+02:00`.

2026-09-10 follow-up (this change): Dependabot **0** open alerts. `cargo audit
--file src-tauri/Cargo.lock --deny warnings` exit **0**. `npm audit` **0**
vulnerabilities. CodeQL alerts **27–66** dismissed as used-in-tests, **67–69**
as false positives. Alert **26** stays open until this branch is scanned.
Direct npm refreshes: `@lucide/svelte` 1.44.0, `vite` 8.3.0, `@types/node`
26.5.1. `npm outdated` still lists `@types/node` only because `latest` is the
Node 22 dist-tag (22.20.2); wanted and current are 26.5.1.

This covers the resolved application dependencies in these lockfiles. It does
not claim coverage of every generated artifact or defects absent from the
advisory databases.

## Verification

2026-09-10 (this change, macOS): `escapeGitignoreLiteral` / `ignoreRule` tests
and the advisory lockfile contract passed (14 tests). Vite **8.3.0** production
build succeeded; entry chunk **683.64 kB** under the 780 kB budget. `npm run
typecheck` and `npm run check:release` passed. `npm run check` (svelte-check)
was not used as evidence: the worktree also has unrelated TaskBoard edits that
fail svelte-check independently of this change. Browser hygiene harness and
`npm run ci:local` were not re-run. GitNexus was stale versus HEAD; DevMap
answered `ignoreRule` with two deterministic callers (`copyIgnore`, the unit
tests) and `walk_incomplete` (index-wide unresolved sites). Source grep agreed.

The GTK migration verification below is unchanged from 2026-09-08.

The new dependency contracts failed against the old versions. The native CLI
selection assertion also failed against bare `tsc`. The framework integrity
regressions failed before the checker was extended, for edited, missing and
unrecorded files, and for an entirely missing framework tree referenced by the
application manifest. All now pass. A clean `npm ci` validated the compiler aliases.

**macOS:** `npm run ci:local` completed with exit **0** after the Rust migration.
Svelte reported zero errors and warnings; TypeScript 7 checking, IPC/types,
release/workflow, vendor integrity/schema checks, formatting and Clippy passed.
All **24 browser regressions**, **393 frontend files / 5,184 tests**, and the
production Vite build passed. One frontend test remains skipped. Rust summaries
reported **2,059 passed / 0 failed / 9 ignored**; coverage was **84.72%**
(52,591/62,078 lines). Frontend coverage was **95.99% lines / 88.59% branches**.
Ignored Rust cases require manual performance, deep fuzzing, network or explicit
real-repository environments.

After the final missing-tree regression and checker fix, the two dependency
contract files passed all **19 tests**, TypeScript checking passed, and the
integrity check verified all **21** sibling/framework crate snapshots.

**Linux:** an ARM64 Ubuntu **22.04** container used Rust **1.98.0**, system GLib
**2.72.4**, GTK **3.24.33**, and WebKitGTK **2.50.4**. `cargo check --locked
--all-targets` passed, as did compilation with `--features tauri/tray-icon`.
Linux `cargo clippy --locked --all-targets -- -D warnings` also passed.
The real native tests ran as an unprivileged user under Xvfb and a session bus:

- Both `gtk_dispatch` regressions passed.
- `gtk_runtime` loaded local HTML through Tauri's custom protocol, executed
  JavaScript in WebKit, received the expected Unicode title, rebuilt menus,
  created a transient child, and observed window destruction and clean exit.
  GLib iterator cases cover empty arrays, UTF-8, both directions, exhaustion
  and oversized skips.
- `native_menu_main_thread` passed all **7** checks.

The same iterator assertion block was also compiled into an isolated probe
against published GLib **0.22.9** and passed with `cargo run --release` on Linux.

The Linux test compile initially exceeded the VM's 2 GB memory limit and was
rerun successfully with an 8 GB VM and a 6 GB container limit. The first WebKit
fixture waited on `about:blank`, which Tauri intentionally does not load; the
corrected fixture serves actual HTML. Neither failure was recorded as a pass.
The temporary container was removed and the VM restored to its original
stopped state and 2 GB memory allocation.

The local runtime emits GTK accelerator warnings during menu rebuilding and
container portal-service diagnostics. Its construction and lifecycle assertions
pass. Physical shortcut activation, a Wayland session, Windows native execution,
Linux x86_64 execution, and distribution packaging/signing were not tested here.
CI supplies Xvfb/session buses for Linux native tests in CI, coverage and release
validation. The complete Rust suite was run on macOS; Linux execution focused on
the migrated native stack, with all targets compiled.

Navigation limitation: this worktree has no queryable DevMap generation; a
build attempt exited 1 without diagnostics. The sibling GitNexus index was used
with source comparison for existing scripts (vendor checker impact LOW). Newly
vendored framework symbols were absent from that index; source callers and
Cargo/compiler checks provided the migration's impact evidence.

## CI and release hardening — 2026-10-08

### Rust advisories and licences in CI

`cargo deny check` runs on `src-tauri` in `.github/workflows/bun-audit.yml`
(job `cargo-deny`) on push and pull request when a Cargo manifest, the lockfile
or `src-tauri/deny.toml` changes, and on the Monday 06:00 UTC cron. The policy
denies vulnerabilities, unsound, unmaintained and yanked crates (the strict
`cargo audit --deny warnings` equivalent) with nothing ignored, allows only the
licences the graph actually uses (MPL-2.0 is the one file-level copyleft, for
cssparser, selectors, dtoa-short and option-ext), and restricts sources to
crates.io plus the pinned Tauri Git revision. Duplicate versions are reported
as warnings (29 today), not gated. Path dependencies — every
`src-tauri/framework` port — are never matched against RustSec; that is a
cargo-deny/cargo-audit property, so a port refresh still needs the manual
advisory check in `src-tauri/framework/README.md`.

Locally, cargo-deny 0.20.2: `cargo deny --manifest-path src-tauri/Cargo.toml
check` → `advisories ok, bans ok, licenses ok, sources ok`, exit 0. Removing
MPL-2.0 from the allow-list made `check licenses` fail with exit 4 and 10
rejections, so the licence gate is live.

### Release SBOMs, checksums, and SLSA provenance

The `attest` job in `release.yml` runs after every platform has uploaded and
before `verify`. It adds six supplement assets, which the exact-asset manifest
(`scripts/check-release-assets.mjs`) requires, and publishes SLSA Build Level 2
provenance via GitHub Artifact Attestations (`actions/attest-build-provenance`):

- `Waylode_<v>_sbom.spdx.json`: Syft (`anchore/sbom-action`) over the checked-out
  tree with installed `node_modules`. Syft's `bun.lock` reader alone produced
  28 npm packages out of 179 locked entries, so the installed-package cataloger
  is enabled. Locally (Syft 1.54.1) that gave 523 Cargo, about 110–120 npm, 41
  GitHub Actions and 11 Go entries.
- `Waylode_<v>_sbom.cargo.cdx.json`: `cargo cyclonedx --target all`
  (CycloneDX 1.5; 550 components locally). The job fails if cargo rewrites
  `Cargo.lock`.
- `Waylode_<v>_SHA256SUMS.txt`: `sha256sum -c` format, one line per installer
  and SBOM. Installer lines are GitHub's own `digest` for the stored bytes; SBOM
  lines are hashed locally and must equal GitHub's digest after upload, or the
  stage fails.
- `Waylode_<v>_SHA256SUMS.txt.sigstore.json`,
  `Waylode_<v>_sbom.spdx.json.sigstore.json`, and
  `Waylode_<v>_sbom.cargo.cdx.json.sigstore.json`: keyless Sigstore Cosign
  bundles signed with GitHub Actions OIDC (`cosign sign-blob --yes --bundle`).
  No long-lived signing key or repository secret is used. A rerun replaces only
  these six files and never touches installers.
- **GitHub Artifact Attestations (SLSA Build Level 2)**: generated with
  `actions/attest-build-provenance` for every release installer,
  `Waylode_<v>_SHA256SUMS.txt`, and both SBOMs.

#### Verifying a release

1. Verify SLSA Build Level 2 provenance for any downloaded installer, SBOM, or
   `Waylode_<v>_SHA256SUMS.txt` using GitHub CLI:

   ```sh
   gh attestation verify <file> \
     --repo bharathvbcr/GitPulse \
     --signer-workflow bharathvbcr/GitPulse/.github/workflows/release.yml \
     --cert-oidc-issuer https://token.actions.githubusercontent.com
   ```

2. Verify the keyless Sigstore Cosign bundle for `Waylode_<v>_SHA256SUMS.txt`
   (or either SBOM) pinned to the exact release tag workflow identity:

   ```sh
   cosign verify-blob \
     --bundle Waylode_<v>_SHA256SUMS.txt.sigstore.json \
     --certificate-identity "https://github.com/bharathvbcr/GitPulse/.github/workflows/release.yml@refs/tags/v<v>" \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     Waylode_<v>_SHA256SUMS.txt
   ```

3. Once the checksum manifest is cryptographically verified, verify downloaded
   files against it:

   ```sh
   sha256sum -c --ignore-missing Waylode_<v>_SHA256SUMS.txt
   ```

### ARM release targets — decided yes

Linux aarch64 (`ubuntu-22.04-arm`, keeping the 22.04 glibc floor) and Windows
arm64 (`windows-11-arm`, native because `libsqlite3-sys` does not cross-build
to MSVC) are in the release matrix. That brings a stable release to twelve installers
(a beta has ten: it ships no `.rpm`, whose version cannot contain the beta's `-`;
see `bundleArgs` in `scripts/check-release-assets.mjs`): the
ARM legs add `Waylode-<v>-1.aarch64.rpm`, `Waylode_<v>_aarch64.AppImage`,
`Waylode_<v>_arm64.deb`, `Waylode_<v>_arm64-setup.exe` and
`Waylode_<v>_arm64_en-US.msi` (the Tauri 2.12.1 bundler's own arch names). A
release would fail on an ARM leg only after every other platform had
uploaded, so `ci.yml` has a dispatch-only `arm-bundle` job that bundles both
legs on their real runners through the same tauri-action and checks the
installer names against the manifest.

Verified on 2026-10-08 by dispatching `ci.yml` on `chore/ci-release-hardening`
([run 37825161381](https://github.com/bharathvbcr/GitPulse/actions/runs/37825161381)).
`ARM Bundle (ubuntu-22.04-arm)` built and bundled `GitPulse-1.4.0-1.aarch64.rpm`,
`GitPulse_1.4.0_aarch64.AppImage` and `GitPulse_1.4.0_arm64.deb`, and
`ARM Bundle (windows-11-arm)` built `GitPulse_1.4.0_arm64-setup.exe` and
`GitPulse_1.4.0_arm64_en-US.msi`. Both name checks printed `OK`. The same
run's Build & Test legs failed on fmt, clippy (`desktop/`), the
`agent_notify_socket` compile error and frontend checks. The Rust failures and
both Vitest failures reproduce on a clean checkout of `0d3e9f77`, before any
of this work; the Svelte and browser failures are in frontend files this work
does not touch. No upload path was exercised: the real `release.yml`
ARM upload and the `attest` stage run first on the next tag.

### Property tests

`proptest` 1.11 (dev-only, default features off) drives
`engine::git_reader::tests::parse_status_records_prop`: round trip over every
porcelain v1 `XY` code including worktree-side rename/copy pairs and arbitrary
NUL-free UTF-8 paths, the prefix property for a stream cut at any byte, and
panic-freedom with well-formed records on arbitrary bytes. Run
`cargo test --manifest-path src-tauri/Cargo.toml parse_status_records_prop`;
`PROPTEST_CASES=100000` widens the search. With the worktree-side copy field
deliberately left unread, two properties failed and shrank to
`" C" 0 -> ¡`-style records, so the properties have teeth. They run in CI as
ordinary unit tests.

### Framework port removal criteria

Re-checked against crates.io and the Tauri tags on 2026-12-02. A port can retire
once its latest upstream release accepts GTK 0.19 / GLib 0.22, or for notify a
release carrying the FSEvents fixes.

| Port | Latest upstream | Upstream requires | Result |
| --- | --- | --- | --- |
| tauri, tauri-runtime, tauri-runtime-wry | 2.13.0 | `gtk ^0.19`, `webkit2gtk ^3` | keep as source snapshots (urlpattern 0.6 line, mock-runtime fix), no GTK port |
| wry | 0.58.2 | `gtk ^0.19`, `soup3 ^0.9` | keep (lint allows, wasm removal), GTK port **retired** |
| tao | 0.38.0 | `gtk ^0.19`, `async-channel ^2` | keep (Linux receiver adapter, macOS lint allow), GTK port and `C-unwind` patch **retired** |
| muda | 0.22.0 | `gtk ^0.19` | **retired** (pristine archive) |
| webkit2gtk, webkit2gtk-sys | 3.1.0 | `gtk ^0.19`, `glib ^0.22` | **retired** |
| libappindicator | 0.10.0 | `gtk ^0.19` | **retired** |
| libappindicator-sys | 0.10.0 | `gtk-sys ^0.19` | keep: still 40 null-pointer layout probes (CodeQL) |
| notify | 8.2.0, our patched version | — | keep: no release carries the fixes |
| javascriptcore-rs, javascriptcore-rs-sys | 2.0.0 (2026-09-22) | `glib ^0.22` | **retired** |

The Tauri 2.13 move retired every GTK 0.18 -> 0.19 port because the upstream
crates adopted that line themselves (tao c89d64c51, wry 86b11273c, muda
9aa867da3, libappindicator-rs 1fef6b3). `Cargo.lock` still holds one GLib
(0.22.9), one GTK (0.19.0), `urlpattern 0.6.0`, and neither `proc-macro-error`
crate. Cargo resolved `webkit2gtk` 3.0.0 in the lock although 3.1.0 is
published; both satisfy `^3`.

javascriptcore-rs 2.0.0 matches the retired port except for regenerated
bindings: its `ContextExt` is no longer sealed, and it uses system-deps 9,
which is already in the graph. The port's other two edits (a public
`builders` module and `TypedArrayData<'_>`) were lint fixes needed only
because path dependencies are not capped by `--cap-lints`; a registry crate
is. WebKitGTK, WebKitGTK-sys and WRY now require `2` instead of `=1.1`/`=1.1.2`,
which is recorded in `PATCHES.json` and `changes.patch`. The graph still holds
one GLib (0.22.9) and one GTK (0.19.0), and neither `proc-macro-error` crate.

### CodeQL configuration

Not attachable from here: the custom-property endpoint still returns 404 for
this personal repository. Default setup is `configured` (weekly, last updated
2026-09-22) and had **0** open alerts on 2026-10-08. A person must attach
`.github/codeql/codeql-config.yml` in Settings → Code security, or record that
they decline to.

