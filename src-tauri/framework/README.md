# Framework consumer ports and native lifecycle fixes

These eight crates are the application's local copies of Tauri's native stack:
`tauri`, `tauri-runtime` and `tauri-runtime-wry` (rebuilt from Tauri's Git tag),
`wry`, `tao` and `muda` (crates.io archives), and `libappindicator-sys` and
`notify`, which carry fixes of their own. Tauri 2.13 and the WRY, TAO, Muda and
AppIndicator releases it requires are built on GTK 0.19 / GLib 0.22 upstream, so
the GTK consumer ports this directory used to carry, and the `webkit2gtk`,
`webkit2gtk-sys` and `libappindicator` ports, are retired. The application
continues to use GTK3 and WebKitGTK 4.1. GTK, GLib, GDK and Soup come from
published maintained releases.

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

- Tauri, its runtime crates, TAO, Muda, WRY, WebKitGTK 3 and AppIndicator 0.10
  agree on GTK 0.19 / GLib 0.22 as published. WebKitGTK and WRY use Soup 0.9
  and JavaScriptCore comes from crates.io (`javascriptcore-rs` 2.0.0), so the
  graph holds one GLib (0.22.9), one GTK (0.19.0) and neither `proc-macro-error`
  crate with no GTK port of our own. The upstream moves that retired the ports:
  tao [c89d64c51](https://github.com/tauri-apps/tao/commit/c89d64c51) (GTK 0.19,
  and with it `async-channel` in place of the removed GLib channels), wry
  [86b11273c](https://github.com/tauri-apps/wry/commit/86b11273c), muda
  [9aa867da3](https://github.com/tauri-apps/muda/commit/9aa867da3) and
  libappindicator
  [1fef6b3](https://github.com/tauri-apps/libappindicator-rs/commit/1fef6b3b8cb4eb1bb3fd287f897826eb397c3165).
- TAO's Linux receivers keep two properties its bare `spawn_local` loops lack:
  `main_context_channel::attach` yields to the main context every 64 messages,
  and dropping the event loop aborts its receiver tasks, which closes their
  channels while a window or portal thread still holds a sender. TAO's own
  `async_channel` queues and senders are unchanged; only the three receivers
  (device events, window requests, the portal theme signal) go through the
  adapter. `src-tauri/tests/gtk_dispatch.rs` compiles that same file.
- The ported Tauri crates are at the `tauri-v2.13.0` tag
  (`9379ff12ec0d87b969bb3e845acc5e34f19f5b31`), on WRY 0.58.2, TAO 0.38.0 and
  Muda 0.22.0. The five Tauri crates that need no changes use the same revision.
  Keep the npm `@tauri-apps/*` packages on the same major/minor as their crates:
  `tauri build` refuses a mismatch, and `scripts/advisory-lockfile-contract.test.ts`
  checks the pairs from both lockfiles. Cargo patches both the registry and Git
  source so registry plugins share the same runtime types.
- `tauri`'s mock runtime returns `Error::WindowNotFound` from `gtk_window` and
  `default_vbox` instead of `unimplemented!()`, because callers already treat an
  error as "no GTK window" and the panic aborted every Linux mock app that built
  a window with a menu.
- `Builder::on_web_content_process_terminate`, which upstream gates to macOS and
  iOS, also runs on Linux and the BSDs: WRY gains
  `WebViewBuilderExtUnix::with_on_web_content_process_terminate_handler`, connected
  to WebKitGTK's `web-process-terminated` signal, and the Tauri crates widen their
  gates to match, so a crashed page is reloaded instead of staying blank. Without a
  hook, `tauri-runtime-wry` reloads the page as it does on macOS. Retire this change
  when upstream wires the signal. `src-tauri/tests/gtk_runtime.rs` ends a real web
  process to cover it.
- `tauri`'s Rust event listeners (`src/event/listener.rs`) hear every event. Upstream
  queues what is sent while another event is being handled, and runs the queue only
  after a later event that has a Rust listener, so an event could wait for good; a
  queued listener change could too. The emit that is under way now runs whatever was
  queued, oldest first, before it finishes, and nothing is queued when no emit is
  under way. Once it has taken over 64 actions, each further call on another thread waits
  up to 10 ms for it to end before it is queued. That slows such threads down, so the
  queue can empty; it is no limit on how long the emit under way runs. As upstream, an
  event that was queued reaches Rust listeners without its target filter; the webviews'
  listeners keep theirs. `event_delivery` in
  `src-tauri/tests/desktop_menu_integration.rs` covers it. Retire this change when
  upstream stops leaving events in that queue.
- WRY keeps its GTK lint allows (`#![allow(deprecated)]` in `webkitgtk/mod.rs` and
  `synthetic_mouse_events.rs`, the two `check-cfg` entries in `Cargo.toml`), its
  `wkwebview/download.rs` `unused_variables` allow (a release build sees `error`
  unused), an `unused_imports` allow on the `NSObject` import in
  `wkwebview/mod.rs` (only the `mac-proxy` feature and the debug inspector probe
  name it, so a default release build warns), and the removal of the `wasm.wasm` example binary and the lines of
  the example script that load it.
- WRY's Darwin `WryNavigationDelegate` (`wkwebview/class/wry_navigation_delegate.rs`
  and `wkwebview/navigation.rs`) implements `webView:didFailProvisionalNavigation:withError:`
  and `webView:didFailNavigation:withError:` and exposes
  `WebViewBuilderExtDarwin::with_on_navigation_error_handler`, suppressing
  `NSURLErrorCancelled` (`-999`) and `WebKitErrorDomain` `102`
  (`WKErrorFrameLoadInterruptedByPolicyChange`) so external browser load failures
  surface natively without pre-flight TCP probing.
- On macOS, TAO 0.38 declares `TaoApp` and `TaoWindow` with `define_class!`, and
  its `sendEvent:` overrides let Objective-C exceptions unwind to AppKit's
  handler: tao
  [8423382b6](https://github.com/tauri-apps/tao/commit/8423382b6) ("let
  Objective-C exceptions unwind through ObjC callbacks") is the upstream form of
  the `C-unwind` patch this directory carried, so that patch is retired.
  `native_event_unwind` still exercises both real callbacks with injected
  Objective-C exceptions and passes against the unpatched sources. See
  [DIAGNOSTICS_HARDENING.md](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/DIAGNOSTICS_HARDENING.md)
  (archived at commit 16483b7d) for the crash evidence and limits.
- TAO's macOS module still allows `deprecated` and `dead_code` at the Apple-gated
  module root: current `objc2-app-kit` deprecates `NSKeyUp`,
  `NSWindowFullScreenButton` and `NSFilenamesPboardType`, which are the
  keyboard and drag-and-drop contracts the code implements, and the badge
  setters, `util::yes` and the icon field are upstream's own API surface. The
  `unused_unsafe` allows and WRY's macOS allows were retired with 0.38 / 0.58:
  both build without warnings in debug and release without them. Retire the
  remaining allow when a published TAO adopts the current bindings.

- `tauri/Cargo.toml` names its build script (`build = "build.rs"`). Cargo finds
  that file by itself, but Dependabot copies only the manifests, and Cargo then
  refuses a package with `links` and no build script. Every grouped Cargo update
  that reached this crate failed on it. Keep the line on each refresh.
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

CodeQL scans this directory, because it ships. So the port carries one fix of
its own: `libappindicator-sys` measures its bindgen layout tests with
`::std::mem::offset_of!` instead of `&(*ptr::null::<T>()).field`, which built a
reference from a null pointer (undefined behaviour, and 40
`rust/access-invalid-pointer` alerts). The offsets asserted are unchanged. The
WRY cookie conversion is not a GitPulse sink; do not "fix" it in the port. Its
alerts are dismissed as false positives.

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
