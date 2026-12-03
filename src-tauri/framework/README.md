# Framework consumer ports and native lifecycle fixes

Ten of these eleven crates carry the GitPulse port of Tauri's Linux GTK consumers;
the eleventh is the patched `notify`.
The application continues to use GTK3 and WebKitGTK 4.1. GTK, GLib, GDK and
Soup come from published maintained releases; this directory contains their
consumers whose upstream manifests still require GTK 0.18.

`PATCHES.json` records each upstream revision or crate archive SHA-256, the
standalone manifest rewrites, the original and patched hashes of changed files,
and the full snapshot's file hashes. `changes.patch` provides the reviewable
delta after Tauri's workspace inheritance is resolved. The files here retain
their upstream package versions and licenses. They are local source patches,
not published upstream releases.

## Changes

- Notify 8.2.0 keeps its package version, dependency graph, stream flags, and
  other platform backends. Its FSEvents lifecycle adapts the sticky shutdown
  source and startup-error propagation from
  [Zed notify commit 6566ae6](https://github.com/zed-industries/notify/commit/6566ae63331ffd1f2025b18dc00c3049fb8588c9).
  Stream and shutdown-source allocation failures return errors. Stream ownership
  also survives failed thread spawning without leaking its callback context.
  Retirement invalidates/releases the stream without the unrelated privileged
  volume-history purge RPC, following [notify PR 795](https://github.com/notify-rs/notify/pull/795).
  The FSEvents callback also never unwinds into its `extern "C"` frame, which
  would abort the process: paths are decoded as raw bytes, flag bits Apple adds
  later are ignored, a poisoned handler lock is recovered, and a panic in the
  handler drops only that batch. The `callback_robustness` tests in
  `fsevent.rs` cover this; they need the crate's own dev-dependencies, so run
  them from a copy of the crate outside the workspace.
  `native_watcher_faults` injects native failures into the actual dependency and
  tests a stop issued before loop entry. The original registry manifest and all
  source files are retained; only `src/fsevent.rs` is patched. Upstream tests are
  retained but are not automatically run as part of GitPulse's suite. Remove
  this patch when a released notify includes the fixes and passes those probes.

- Tauri, its runtime crates, TAO, Muda, WRY, WebKitGTK, and AppIndicator agree
  on GTK 0.19 / GLib 0.22. WebKitGTK and WRY use Soup 0.9. JavaScriptCore comes
  from crates.io: `javascriptcore-rs` 2.0.0 published the GLib 0.22 line, so its
  two ports were retired and WebKitGTK and WRY require `2` instead of `=1.1`.
- Removed GLib trait re-exports are imported from the prelude. WRY uses the
  current `glib::clone!` syntax while retaining weak-reference semantics.
- TAO's removed GLib channels use `async-channel` 2.5, already present in the
  application graph. GTK callbacks remain on their owning main context.
  Dispatch yields every 64 messages; dropping the event loop aborts its
  receiver tasks and closes their channels. The previous unbounded,
  nonblocking, ordered send contract is retained.
- The ported Tauri crates are at the `tauri-v2.12.1` tag
  (`30da1fd6e17de6107ecc850c95dfb16b5729f2dd`), on WRY 0.57.0 and Muda 0.20.0.
  The five Tauri crates that need no GTK changes use the same revision. Keep the
  npm `@tauri-apps/*` packages on the same major/minor as their crates: `tauri
  build` refuses a mismatch, and `scripts/advisory-lockfile-contract.test.ts`
  checks the pairs from both lockfiles. Cargo patches both the
  registry and Git source so registry plugins share the same runtime types.
- On macOS, TAO's application and window `sendEvent:` overrides use the
  `C-unwind` ABI so native AppKit exceptions can reach AppKit's event handler.
  `native_event_unwind` exercises both real callbacks with injected Objective-C
  exceptions, normal forwarding, and subsequent dispatch. See
  [DIAGNOSTICS_HARDENING.md](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/DIAGNOSTICS_HARDENING.md)
  (archived at commit 16483b7d) for the crash evidence and limits.
- The macOS platform modules of WRY and TAO carry the same scoped lint
  allows the GTK consumers already had. Muda 0.20 adopted the current bindings
  and builds without warnings in both profiles, so its allow was retired with
  the 0.20 update. Current `objc2-app-kit` marks safe what
  these revisions wrap in `unsafe`, and deprecates constants they still name;
  neither is a defect, and neither can be "fixed" without changing behaviour,
  because `NSFilenamesPboardType` and the `NS*KeyMask` constants are the
  drag-and-drop and modifier contracts the code implements. TAO's macOS module
  also allows `dead_code`, which is upstream's own API surface rather than
  anything this consumer left behind. The allows sit at the Apple-gated module
  roots, so no Linux or Windows lint is suppressed, and the two imports that no
  cfg uses at all were deleted rather than allowed. Removing the `unsafe`
  blocks instead would pin the port to one bindings version; retire the allows
  when a published WRY and TAO adopt the current bindings.

- Tauri's Android library (`tauri/mobile/android/build.gradle.kts`) moves
  `jackson-databind` and `jackson-datatype-json-org` from 2.15.3 to 2.18.12,
  the newest release of the 2.18 line. 2.15.3 is affected by GitHub advisories
  GHSA-cxp5-3px4-pw24, GHSA-wv8q-qhhj-9h54, GHSA-q4xh-88c3-wmh7,
  GHSA-rmj7-2vxq-3g9f and GHSA-j3rv-43j4-c7qm (high) and seven moderate ones,
  all fixed by 2.18.11; upstream `dev` still pins 2.15.3. Dependency audits do
  not read Gradle files, so this was checked by hand against the advisory
  database. Waylode ships no Tauri Android build today; the library is only
  compiled when one is made. Retire this change when upstream moves past it.

The GTK bindings require Rust 1.92 or later. No new native system library is
required by this migration. Ubuntu 22.04 is the native build baseline under
test; release verification is recorded in `docs/DEPENDENCY_HEALTH.md`.

## Maintenance

`.github/codeql/codeql-config.yml` excludes this directory from CodeQL default
setup, but the file only takes effect once a person attaches it in GitHub
Settings, and until then the framework crates are analysed. So the port
carries one fix of its own: `libappindicator-sys` measures its bindgen layout
tests with `::std::mem::offset_of!` instead of `&(*ptr::null::<T>()).field`,
which built a reference from a null pointer (undefined behaviour, and 40
`rust/access-invalid-pointer` alerts). The offsets asserted are unchanged. The
WRY cookie conversion is not a GitPulse sink; do not "fix" it in the port.
Revisit the exclusion when a published upstream replaces a snapshot.

Unlike `../vendored`, these are intentionally maintained local ports. Do not
refresh them with the sibling repository vendor command. For an update:

1. Obtain the exact upstream Git revision or registry archive in `PATCHES.json`;
   verify its revision or SHA-256 before comparing source.
2. For Tauri, resolve workspace inheritance using `resolveManifest` exported
   by `scripts/vendor-crates.mjs`. Keep the recorded dependency source rewrites,
   omit external examples and upstream dev-dependencies, and retain `src/test`
   because the application uses Tauri's `test` feature.
3. Review and reapply the consumer changes in `changes.patch`. Record changed
   file hashes and the full file inventory in `PATCHES.json`. Regenerate the
   review patch against the corresponding standalone upstream snapshots.
4. Run `node scripts/vendor-crates.mjs --check --allow-drift`, the strict Cargo
   audit, and the platform checks in `docs/DEPENDENCY_HEALTH.md`. The vendor
   check verifies local file integrity. It reports live upstream comparison
   as unavailable for these local ports, rather than claiming they match.

Remove each local patch only when the published upstream consumer accepts the
maintained GTK line and the complete Cargo graph resolves without old GLib or
either abandoned `proc-macro-error` implementation. Preserve the Tauri
`urlpattern` 0.6 migration when changing revisions. The latest re-check of
every criterion, with the crates.io versions it found, is in
`../../docs/DEPENDENCY_HEALTH.md` ("Framework port removal criteria").

The Linux tests `gtk_dispatch` and `gtk_runtime` exercise the actual channel
adapter and native WebKit/menu/window lifecycle. The runtime test requires a
display and a session bus, and fails if either cannot initialize. CI supplies
Xvfb and `dbus-run-session`; macOS and Windows report that GTK test as
inapplicable. Upstream tests and examples retained in registry archives are
not automatically part of GitPulse's test suite.
