# Performance diagnostics

> **Evidence names.** Log and evidence file names quoted in this document (`*.log`,
> `*.json`) name local run artifacts that were never committed and are not
> retained; the figures quoted beside them are the record. They are not paths a
> reader can open. `scripts/documented-counts-contract.test.ts` rejects any new
> `/tmp/...` evidence path.

Open **Diagnostics** from the header bug icon or command palette and copy its
report after reproducing a slow action. Keep the time, repository size, open
view, and action with the report; they help correlate UI observations with
native commands.

- `performance:ui`: the visible, focused UI timer ran at least 250 ms late.
  The report records delayed samples, maximum lateness, the attribution of the
  worst sample (`worst: cause=… view=… commands=[…] watcher_events=…`) and a
  tally of causes (`causes: …`). A cause is `command:<name>` when IPC answers
  were handled during the late interval, `watcher-burst` when `repo-changed`
  events were at least as many, and otherwise `view:<surface/tab>`. It is
  what the UI thread handled inside the late interval
  (`src/lib/diagnostics/activity.ts`), a correlation and not a profile; it
  carries command and view names only, never arguments, paths or results. A
  `(activity log wrapped …)` note means the 256-event log overflowed inside
  the interval and the counts are lower bounds. It does not measure FPS, and
  it does not see the native AppKit main thread, which is a separate process
  from the web view. Hidden and unfocused windows are not sampled; unreported
  samples are dropped when leaving the foreground. Very long gaps are labelled
  as potentially including system sleep or suspension.
- `performance:nav`: a switch of surface, repository or view settled 250 ms
  or more after it started, or was still changing the page after 10 s
  (`src/lib/diagnostics/navigation.ts`). Settled is the last DOM change
  before 500 ms without one, so it includes a cold repository's hydrate or a
  lazy view's chunk, and any background update landing in that window; a
  view waiting more than 500 ms on an IPC answer with nothing changing is
  timed too early. Cold is the first visit to that destination this session.
  Each entry names the worst navigation (`settled_ms`, `first_frame_ms`) and
  carries the session's cold and warm p50/p95/max, so a fast session writes
  nothing; at most one entry per 30 s. Navigations in a hidden document are
  not timed. It carries view names only, never repository paths.
- Backend `[performance]`: a command through the shared blocking wrapper took
  at least one second. `queue_ms` measures waiting for a blocking worker;
  `work_ms` includes everything inside that command, including subprocess and
  internal lock waits. `outcome` describes the latest completed call.
- `slow_calls_since_report`, `max_queue_ms`, and `max_work_ms` summarize slow
  calls accumulated since the previous report for that operation. Each
  operation reports at most once per 30 seconds, when another slow call
  finishes. Maxima can come from different calls. At application exit,
  aggregates still held by that pacing are written as `slow command summary
  at exit`, so a session's last slow calls are not lost.
- `operation still running`: a command through the same wrapper has been
  waiting or working for 5 s, written while it is still running, and again
  each time its age doubles. One line per operation: `calls` past the budget,
  `waiting_for_worker` (queued behind a saturated blocking pool, never
  started) and `oldest_ms`. Calls are registered when queued, so pool
  starvation shows here too. At most eight operations per one-second pass;
  the rest are one counted line. `operation no longer running` follows when
  reported calls end; `operation unfinished at exit` lists every call still
  registered when the app quits. Over 1,024 concurrent calls, the excess is
  counted (`in-flight table full`), not tracked. A call that hangs the whole
  process before the watchdog's next pass can still leave no record; take a
  `sample` as below.
- `docs-refresh`: a background document rebuild failed, or the bounded queue
  could not accept additional repositories. An empty log is not proof that
  all documents refreshed.

- **Durable diagnostics log** (`~/Library/Logs/Waylode/waylode.log` on macOS,
  with dated archives `waylode.<UTC time>.log` kept for seven days; legacy
  pre-rename installs wrote `~/Library/Logs/GitPulse/gitpulse.log`). Each file
  is bounded to 2 MiB and the directory to 128 MiB. The
  Diagnostics report includes the actual path and any read/write degradation.
  The new performance records contain no command arguments or result bodies.

```sh
tail -n 200 "$HOME/Library/Logs/Waylode/waylode.log"
```

For a native stall that does not finish, identify the running Waylode PID
and take a bounded sample using macOS `sample <PID> 5 -file <output-path>`.
Native stack sampling includes waiting threads and does not profile the
separate WebKit JavaScript process. Interpret sample counts as stack
observations, not percentages of exclusive CPU time.

The [archived September 9 diagnostics audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/DIAGNOSTICS_SYMLINK_AUDIT.md) covers the
symlink diff failure and subsequent metric-scheduling regressions. Automatic
LOC, coverage, and storage refreshes now follow the same visibility and active
repository scope as document and code-index refreshes. Repeated Rescan requests
coalesce behind a running measurement instead of launching overlapping scans.
These are scheduling guarantees, not measured application-wide FPS gains.

## September 7 audit and measured changes

**Verified:** the installed 0.0.8 process showed approximately 54–56% CPU in
separate `ps` snapshots. Native inspection showed ten repository tabs open.
Five-second samples included document-vault rebuilds, branch/tag/status reads,
code-index refreshes, subprocess creation, and macOS allocator fork locks.
The original durable log contained nine startup lines and no timing records.
Samples include waiting threads and do not establish one cause for every lag.

**Verified macOS optimization:** Git commands changed PATH while launching a
bare executable name. Rust's current implementation explicitly falls back to
fork for this combination. Git now resolves the same effective PATH to an
absolute executable, preserving precedence, non-UTF-8 Unix path bytes, helper
environment, process groups, and cleanup. Relative PATH entries retain the OS
fallback; Windows launch behavior is unchanged. See the [Rust command
contract](https://doc.rust-lang.org/std/process/struct.Command.html) and
[Unix spawn implementation](https://doc.rust-lang.org/src/std/sys/process/unix/unix.rs.html).

The existing `process_spawn` benchmark now includes the GUI launch shape:
changed PATH, working directory, piped output, process group, and a resident
128 MiB parent. Run `cargo bench --manifest-path src-tauri/Cargo.toml --bench process_spawn`.

| 200 samples, 20 warmups per case | Median | p95 | Worst |
| --- | ---: | ---: | ---: |
| Bare executable + changed PATH | 3.643 ms | 4.859 ms | 10.020 ms |
| Absolute executable + changed PATH | 1.893 ms | 2.633 ms | 2.885 ms |

This is a **48.0% median spawn-and-wait reduction in one controlled run**, not
an application-wide FPS or CPU improvement. It isolates launch overhead using
`/usr/bin/true`, not Git's repository work.

The following behavioral regressions failed before their corresponding fixes:

| Reproduction | Original behavior | Updated behavior |
| --- | --- | --- |
| 32 repositories change together | 32 background scans admitted together | one active scan per background service |
| Files change during a build | follow-up lost | one coalesced follow-up retained |
| Continuous index events | indefinitely postponed builds | bounded debounce eligibility and recovery interval |
| Reset while an index build runs | new calls overlap; old results return | running slot retained; old results discarded |
| 1,000 repository events | unbounded per-repo timers | 64 pending keys, one timer, explicit overflow |
| Subprocess gate saturated | command deadline has not started | queue wait expires before launch |
| Descendant retains stdin after parent exits | unbounded writer join | bounded settlement; Unix writer cancellation |
| Search/graph against cached documents | global cache mutex held during query | query owns a snapshot outside the mutex |
| 34 one-MiB documents | all 34 MiB retained | at most 32 MiB, marked partial |
| Ten document repositories opened | all retained indefinitely | eight cached vaults |
| Query overlaps invalidation and refresh | old query restores stale cache | detached slots cannot republish; cold loads share a slot |
| Tracked document symlink outside repo | outside text indexed | read refused and counted unreadable |

The timing regression runs an actual blocking command that fails after about
1.1 seconds and verifies its diagnostic record excludes the error payload.
Scheduling tests cover failures, recovery, saturation, continuous changes,
reset races, and visibility/sleep handling. They measure admission and state,
not rendered FPS. Existing commit-table virtualization, frame coalescing,
graph paint caching, macOS materials, and reduced-motion/transparency rules
were inspected; this change adds no speculative GPU switches or visual redesign.

## Follow-up: background work and document reuse

The docs and code-index queues now follow the active repository and window
visibility. Inactive/hidden dirty keys consume no timers or native scans;
activation resumes coalesced work after a 200 ms rendering grace period.
Closed repositories lose their queued work and cannot publish late index
results after reopening. The app's 24-tab cap remains below each queue's
64-key bound. Explicit document queries keep their immediate path.

Renderer timers follow the same rule. While the window is hidden or unfocused,
the status poll, enhancement refresh, task-run polling, hygiene and cleaner
refreshes, Manvi operations, and the status popover stop entirely instead of
waking the renderer every period to return early. Their next run is stretched
when the event loop is already late, so a busy renderer is not given more work
to be late for.

Automatic index builds and watcher document refreshes also carry background
subprocess priority. They can occupy at most one quarter of the process slots
(at least one); interactive operations retain the rest. When no background
child is running, a waiting background class reserves the next available slot
so continuous foreground traffic cannot postpone the whole class forever.
This does not preempt already-running work or change macOS thread QoS.

Document refresh still checks tracked paths and actual bounded file bytes.
Unchanged notes reuse parsed metadata; a completely unchanged source set and
scan status reuse the indexed snapshot. Exact comparison catches same-size
edits with restored timestamps. Deletes, renames, invalid UTF-8 and files
replaced by outside symlinks remain visible in the rebuilt content/status.
The Git filter now derives all supported Markdown extensions from MarkDev and
matches their case variants; the pre-fix regression discovered only 3 of 10
tracked supported variants.

The manual debug-build workload (`docs::tests::repeated_document_refresh_workload`)
uses 100 tracked notes and 15 unchanged refresh samples. On this Mac, before/after
median time was 1,007,932 / 38,559 microseconds; sampled p95 was 1,188,446 /
92,582 microseconds. These local synthetic timings are not release-build or
whole-app frame-rate measurements. Debug builds emit `docs_refresh` counts for
admitted, parsed and reused notes and whether the whole index was reused;
release builds retain the existing slow-command observations.

Regression evidence includes 50,000 background events without scans/timers,
close/reopen while native work remains active, resumption cooldown, 1,200 mixed
priority admissions across 24 threads, priority restoration through panic,
and 24 file-churn rounds comparing incremental results with fresh rebuilds.
The new scope/extension/admission tests failed before their respective fixes.

Follow-up validation: the complete native library/integration run passed
1,968 tests across 55 suite summaries with nine explicit ignores. The manual
document benchmark was run separately. All-target Clippy with warnings denied,
Svelte/TypeScript, 187-command registration, 49 wire contracts, release-version
and workflow checks passed. The production frontend built successfully with
its existing large-chunk advisory. The project's Chromium diagnostics harness
passed 24 checks; it does not establish native WKWebView frame pacing.
The updated arm64 release executable also built via
`npm run tauri -- build --no-bundle --no-sign --ci`
(`gitpulse-followup-native-build.log`). It has not been packaged, signed,
installed, or used for a native rendering comparison.

Whole-tree gate status is recorded in [Current gate status](#current-gate-status),
not here: the frontend coverage failures this paragraph once described (two
wall-clock budgets and an editor-draft contract, in a shared
checkout) are superseded by the run recorded there.

Local evidence: `gitpulse-docs-timing-before.log`,
`gitpulse-docs-timing-after.log`, `gitpulse-docs-verified.log`,
`gitpulse-priority-runner-tests.log`, `gitpulse-followup-native-all.log`,
`gitpulse-background-browser.log`, `gitpulse-background-clippy.log`,
`gitpulse-followup-coverage-final.log` and
`gitpulse-exit-observation-baseline.log`.

Still open in the overall audit: measured native macOS rendering/idle-power
behavior with the updated build (stutter attribution and still-running
operation records closed on 2026-10-08, below). Physical Windows/Linux execution and native Mac
sleep/wake/display testing remain separate from these deterministic queue and
filesystem tests.

Closed since (2026-10-07):

- **Scope deferral covers repository state and metrics.** Repository-state
  refreshes follow `src/lib/repos/watcherRefresh.ts`: the active tab of a shown
  window after the 200 ms debounce; a background tab at most once per 30 s
  (once per 5 s across all tabs) so its tab-strip badges stay roughly current —
  bounded, deliberately not zero; nothing while the window is hidden, owed once
  when it is shown; activation hydrates in full. Subscribed metrics measure
  automatically only for the visible, active repository
  (`canMeasureAutomatically` in `src/lib/metrics/freshness.ts`) and resume on
  activation. The sentence this replaces predated both.
- **Watcher invalidation is path-aware.** `repo-changed` carries what moved —
  `refs`, `index`, `config`, `ignore`, `objects`, `git_state`, `worktree`
  (with up to 64 top-level paths), `documents`, or `unknown` — classified in
  `src-tauri/src/watcher/mod.rs` from the same paths the noise gate admitted,
  so fsmonitor cookies and split-index touches still record nothing.
  `src/lib/repos/changeScope.ts` routes it: a `git fetch` (refs and objects)
  refreshes repository state and disk usage, not line counts, coverage, the
  code index or the document vault; a source edit skips the vault. An index
  write counts as content (git writes it whenever it rewrites tracked files),
  and an unknown or unreadable change refreshes everything. The worktree watch
  is non-recursive on Linux and Windows, where a path list names top-level
  entries and means "at least these"; on macOS it is recursive and filtered
  (see the 2026-11-09 section at the end), and a path list names the files.
  There the backend also answers a status poll from the read it kept when the
  stream delivered no event at all since; where the watch is not recursive
  nothing can, and the status poll is the detector.

## Current gate status

`bun run ci:local` on branch `hx/w8-final` (commit `3299c074`, 2026-10-11, one
checkout, one Mac, other agents running): **green, 17 of 17 gates passed, none
skipped.**

- Frontend unit tests with coverage: 9,769 passed, one skipped. Lines 96.59%
  (floor 90%), branches 89.93% (floor 85%).
- Rust tests with coverage (`cargo llvm-cov … --no-fail-fast --test-threads=1`):
  4,408 passed, 0 failed, 33 ignored. Lines 87.97% (floor 80%). The LCOV carries
  no branch data, so Rust branches are reported as not gated.
- Headless Chrome and WKWebView regressions, Svelte/TypeScript check, Vite
  build, `cargo fmt`, clippy, IPC/type/release/workflow contracts, the vendored
  crate check and the gusset engine check (parity, match-any, panic firewall)
  passed.
- Two conditions of that run, stated so it is not over-read. `check:vendor-schema`
  compares against the `devmap` on `PATH`; the run put a `devmap` built from
  DevCouncil `9add99c2` first, because the installed `~/.local/bin/devmap`
  (0.2.4, store schema 26) predates the vendored schema 27 and fails the gate.
  The gusset gate ran the nested-worktree resolution that landed as `18d0f87c`
  during the run.
- The previous run of the same gate (`787f8dd5`) failed
  `spawn_rate_cap_bounds_a_concurrent_storm`: under coverage its window is
  stretched to 5 s while its cap assumed 500 ms. Fixed in `b8fa95e5` by
  bounding the count by the measured window; reproduced and verified with
  `CARGO_LLVM_COV=1`, and a gate with its rate cap removed still fails.

**Since that run, main is red again.** The host-load governor merge (`0d5f63a1`,
ft-5d8b201f) was branched before the wave-4/5 contract guards, and on the merged
tree (`c2fc9679`) four Rust guards fail (4,474 passed, 4 failed) and the
`uncommitted` browser harness fails in Chrome and WebKit:
`acl_contract` (the frontend calls `cmd_host_load_settings`,
`cmd_host_load_settings_save`, `cmd_host_load_status` and
`cmd_host_load_terminate_orphan`, none granted to the main window),
`hermetic_contract` twice (`tests/host_load_soak.rs` is not hermetic;
`sysload/snapshot.rs:1139` has a raw wall-clock loop), `supervised_threads`
(`sysload/sampler.rs` starts a raw thread), and the harness's "No unexpected
commands" check (`cmd_host_load_status`). Tracked on the board as
gp-host-load-governor-integration.

**Fixed 2026-10-11 (ft-ae39d654).** The four host-load commands are granted.
Terminate goes behind the native confirm; see `docs/LOAD_GOVERNOR.md` → Orphans.
The soak declares `mod common;`, the snapshot loop uses `coverage_relaxed`, and
the sampler runs under `supervisor::spawn_service_with(Policy::RESTART)`. A new
test failed on the raw thread (1 tick) and passes on the supervised one. The
`uncommitted` harness mocks `cmd_host_load_status` from the typed
`harness/hostLoadFixture.ts`.

`ci:local` on that tree came back 13/17, but none of the four failures touch
the change:
- Vitest failed two tests that read gitignored local state, present since
  2026-10-09: `.agents/skills/*` and `docs/PROMO.md`. CI never has those files.
- The Rust step failed two live scanner tests (`deps_live_scan`) on network
  timeouts: a TLS handshake to proxy.golang.org, and npm audit at 90 s. They
  still failed alone. Their offline skip does not recognise those shapes.
- The Rust step also failed one hook test under load (`over_the_app`). It
  passed alone, 5/5.
- Coverage floor followed from the Rust step.
- WebKit failed five harnesses. `scroll-cue` stalls at module load ("did not
  finish within 60 seconds", 25 requests), alone and identically at the
  pre-change HEAD in a detached worktree.

The four previously failing guard crates, the `uncommitted` harness
(128/128), clippy, fmt, svelte-check and Chrome `browser:all` are green.

Not covered by `ci:local` at all: see the `ci:local` row in CONTRIBUTING.md (no `bun
audit`, `cargo deny`, Go jobs, scheduled workflows, or Linux/Windows builds).

## Earlier validation and remaining gates

- **Verified:** the full native library/integration/stress run reported 1,941
  passing tests and eight explicit ignores. Five ignored real-repository graph
  and status tests, one real-repository Pulse test, and the deep graph fuzz test
  were then run explicitly and passed. Deep fuzz exercised 6,800 generated
  graphs. The network-dependent upstream-update test was not run.
- **Verified:** after the cache race fix, a fresh full library run passed 1,446
  tests with one explicit ignore. After stdin readiness polling, all 85 command
  runner tests passed, including an 8 MiB bidirectional pipe transfer,
  saturation deadlines, process fan-out, early exits, descendant-held pipes,
  executable lookup, and injected-environment defenses.
- **Verified:** all 4,920 frontend tests in the coverage run passed. Line
  coverage was 94.74%, branches 87.79%, and functions 94.11%. The coverage
  command **failed** its 95% function floor. The new paced queue and live-index
  controller each had 100% function coverage. The largest gap was the
  concurrently added terminal lifecycle module (27 unexercised functions).
  Thresholds and exclusions were not changed by this performance work.
- **Verified:** focused checks passed 310 tests. Svelte/TypeScript checks found
  zero errors/warnings. IPC checks found 185 handlers, 179 invoked commands,
  and no missing/orphaned commands. All 49 wire contracts passed. Clippy with
  warnings denied passed all targets. Release versions and workflow contracts
  passed. The vendor check passed with the configured `--allow-drift`; it
  reported upstream drift and is not proof that vendors match upstream.
- **Verified:** the production frontend build passed, retaining its existing
  advisory about a chunk over 500 kB. The full-tree formatting/whitespace check
  reported concurrent terminal edits; the Rust files owned by this performance
  change passed formatting. Earlier WorkView test failures were resolved before the passing full
  frontend run. A later rerun during additional terminal edits passed 4,936
  tests and failed nine: command registration/count drift, documented handler
  and field counts, and five terminal component contract expectations. The
  current whole-tree frontend gate therefore remains failing.
- **Unverified (as of that run; superseded by [Current gate status](#current-gate-status)):** the complete `ci:local` gate was not green because of the
  function-coverage floor and shared-tree formatting. Rust LCOV was not
  regenerated. The final arm64 macOS release executable built successfully through the Tauri CLI with
  the macOS configuration merge. Packaging/signing were explicitly skipped;
  installation and comparison of the updated native UI remain unverified.

The installed application was sampled and inspected but **not replaced**.
Updated native UI smoothness with the same ten repositories remains
unverified. A previous browser run of `harness/responsiveness.html` detected a
900 ms deliberate block (526 ms timer lateness). The broader browser stress
canary could not be evaluated in this pass: the in-app browser repeatedly
returned `target closed while handling command`, and Chrome automation was
unavailable. That is an unavailable check, not a passing canary.

**Browser harnesses, 2026-10-07** (Chromium in the desktop app's browser pane,
`bunx vite --config vite.harness.config.ts`; the harness served the main
checkout, which then held another session's uncommitted workbench edits):

- `harness/responsiveness.html`: the deliberate 900 ms block was reported as
  `1 delayed UI timer sample(s); max_delay_ms=404`. The probe measures timer
  lateness, not the block's length; the detector is live.
- Stress canary (`harness/stress.html`, `tabs=5`, `cycles=12` — a short run,
  not the 40–45-cycle sweep): `LoopCanary` tripped first (`depth=1`,
  `effect_update_depth_exceeded`; it needs at least two tabs, and at `tabs=1`
  it reads 0, which is a dead detector, not a pass). Then, each with
  `depthExceeded=0`, `mountError=null`, `otherCrashes=[]`: `PulseView/chaos`,
  `StoragePanel/switch`, `HealthPanel/chaos`, `CoverageViewer/chaos`,
  `FleetView/chaos`, `StatusBar/chaos`.
- **Not clean:** `ManviOpsPanel/chaos` reported `otherCrashes: ["TypeError:
  Cannot read properties of undefined (reading 'unregisterListener')"]` —
  probably the harness's Tauri event mock lacking unlisten internals, but not
  established, so this component is unexamined, not clean.
- **Did not arm:** `TerminalPanel/termtabs` ended with 0 terminal tabs and 0
  xterm screens. The harness mounts the panel with no repository ("Open a
  repository to start a shell") and the scenario's opener filter skips buttons
  with an `aria-label`, which the launcher now has. No terminal tab was ever
  opened, so its `depthExceeded=0` says nothing.

**Release build in an isolated profile, 2026-10-09/10 (partial).** The
release build of `f1854185` plus the `performance:nav` probe (build id
`d4124c1d`, arm64, Apple M5 Pro, 64 GB, macOS 27.0.1) ran as a copy with
bundle id `com.gitpulse.desktop.perfqual` and `HOME=/private/tmp/gpe-perf`,
so the user's installed 1.4.0 and its profile were not touched. Its
workspace held the first ten of the user's thirteen tabs, and their trust
records were copied in after a first run refused every repository command
with `REPOSITORY_TRUST_REQUIRED`. Without the user's `gh` login,
`github-alerts:check` failed throughout. Stage Manager was on.

- **Launch, verified:** process spawn (launchd) to WebKit's
  `DidFirstMeaningfulPaint`, both millisecond timestamps from the unified
  log: 394 ms for the first launch of the new bundle, then 414, 384 and
  396 ms. A fifth launch, after trust was copied in, took 360 ms. File
  caches were not purged (no `sudo`), so the first is not a cold-boot launch.
  This is the shell's first paint, not the ten tabs hydrated.
- **Repository navigation, warm only, verified:** four repository switches
  were timed by `performance:nav`: settled p50 549 ms, max 762 ms (worst
  `repository/work`, first frame 118 ms). Each switch was an open request
  sent to the running instance (`open -a … <repo>`), 4 s apart. Cold is
  **not measured**: the first pass ran while the window sat in the Stage
  Manager strip, where the document is hidden, so those visits were
  remembered but not timed, and the later visits counted as warm. View switches
  (Work/History/Code) were not driven; this host blocks synthetic input.
- **Frame pacing, not measured:** no `performance:ui` entry was recorded, but
  the window was focused for seconds, not minutes. The probe samples only
  a focused window, so this is an unobserved period, not a clean one.
- **Idle CPU/memory, not measured:** the one ten-minute idle sample ran
  while every repository command was refused for trust. It read 120 MiB and
  0.03 % CPU for an app doing no repository work, and is not an idle reading.
  The trusted run was quit from the keyboard (AppKit `performKeyEquivalent:`
  then `terminate:`, 02:33:51) before its idle phase began. While hydrating,
  shortly after the trusted launch, the app process read 140 MiB and 5.9 % CPU.
- **Eight-hour soak, not run.**

The sampler cannot see WKWebView content processes. Its companion here took
the set difference of WebKit process ids before and after launch: the GPU,
WebContent and Networking processes read 40, 109 and 15 MiB during the
untrusted idle. `scripts/native-sample.mjs` records the installed app's
resident memory and CPU over a soak (`--duration 8h --interval 60 --out
soak.jsonl`) and prints the least-squares memory slope. It keeps the app, its
bundled helpers and the processes it hosts (agent CLIs and shells in terminal
tabs) apart, and it cannot see the WKWebView content processes, which launchd
starts. Frame pacing comes from the app's own responsiveness monitor
(`performance:ui` entries in the diagnostics log during the soak) and
navigation from `performance:nav`. A remaining run needs a person at the Mac:
a launch from a background shell is not activated (macOS cooperative
activation), and a window in the Stage Manager strip hydrates nothing and is
not timed. An open request to the running instance (`open -a <app> <repo>`)
brings it on stage. A two-second smoke
run against the running 1.4.0 app read 167 MiB resident for the app process —
a wiring check, not an idle measurement: agents were working in its tabs.

## 2026-10-08: stall attribution, still-running records, canary, limits

**Verified (tests):** `performance:ui` samples are attributed to the command,
watcher burst or view handled during the late interval
(`src/lib/diagnostics/{activity,responsiveness}.test.ts`; the four new probe
tests fail against the previous probe). Native commands are visible while
running and at exit: `commands::assemble_tests::running_command_is_visible_in_diagnostics_before_it_finishes`
drives a real blocked `off_thread` call and waits for its `operation still
running` and `operation no longer running` lines; `exit_flush_writes_paced_slow_calls_and_unfinished_calls`
proves a paced second slow call and a running call are written by `flush`,
which `RunEvent::Exit` calls before terminal shutdown. Unit tests in
`logging/performance.rs` cover the doubling schedule, grouping, the 1,024-call
and eight-line caps, and that drained aggregates are not repeated.
The IPC observer forwards each answer through a new promise rather than a
side `.then`, because any reaction marks a promise handled and would hide
unhandled rejections from callers without a `catch`. That costs callers
exactly one microtask, pinned by `activity.test.ts`. It cannot sit lower:
Tauri's `invoke` is an `async` wrapper over a non-writable
`__TAURI_INTERNALS__.invoke`.

**Stress canary at full length (Chromium, headless).** Commit `0d3e9f77`
(after 737183a7), Chrome 154.0.8037.98, `tabs=5`, `cycles=44`, each scenario
twice in a fresh browser and profile with background-timer throttling
disabled, verdicts read from the posted `data-gp-result` and checked against
the requested component/scenario. All 18 runs completed 44 cycles with
`armed: true`, `mountError: null`, and identical results across both runs:

| Scenario | depthExceeded | otherCrashes | Notes |
| --- | ---: | --- | --- |
| LoopCanary/chaos | 7 | `["updated at"]` | tripped as designed; the entry is Svelte's own debug trace logged with the loop error |
| PulseView/chaos | 0 | none | `stripMatchesTabs: true` |
| StoragePanel/switch | 0 | none | |
| HealthPanel/chaos | 0 | none | |
| CoverageViewer/chaos | 0 | none | |
| FleetView/chaos | 0 | none | |
| StatusBar/chaos | 0 | none | |
| ManviOpsPanel/chaos | 0 | none | the earlier `unregisterListener` crash is gone |
| TerminalPanel/termtabs | 0 | none | opened 44 tabs, peak 31 xterm screens |

`stripMatchesTabs` is a real check only for PulseView; the others render no
repository strip and read `n/a`. LoopCanary has no documented scenario, so
`chaos` was chosen. This is Chromium, not WKWebView or the installed app.

**Startup fan-out, ten repositories (verified on this Mac, debug build).**
`watcher::registration_timing::watcher_registration_timing` (ignored; run with
`cargo test --manifest-path src-tauri/Cargo.toml --lib watcher_registration_timing -- --ignored --nocapture --test-threads=1`)
times the production `RepoFileWatcher::watch_repo` and the whole
`start_watch_inner` body against ten fresh repositories, nine interleaved
rounds with rotated order:

| Native `watch_repo`, ms | min | median | max |
| --- | ---: | ---: | ---: |
| one registration alone | 14.05 | 15.53 | 18.27 |
| ten serial, total | 122.05 | 152.42 | 177.46 |
| ten concurrent (ten threads), total | 128.65 | 149.64 | 203.27 |
| one concurrent call | 12.86 | 82.18 | 203.10 |

Registrations serialize: ten concurrent take as long as ten serial
(median ratio 0.98), and a concurrent call waits about 5.3× a lone one. A
second, busier run gave the same ratios. Startup already registers one
repository at a time (`repoStore.ts` restore loop awaits each watch before the
next tab's hydrate), so serialization costs nothing extra today: about 15 ms
per repository, roughly 150 ms for ten, interleaved with hydrates. Running
registrations in parallel would gain essentially nothing; no change was made.
Not established: whether the lock is in `fseventsd` or in the in-process
CoreServices client, and the split of the 15 ms between stream creation and
`FSEventStreamStart`.

**Bundle: Code and History split out; the 500 kB advisory accepted.** The
2026-10-08 production build measured the entry chunk `main` at 777,830
bytes, 2,170 under the enforced `MAX_PRODUCTION_CHUNK_BYTES` (then 780,000)
and up from 543 KB after the first lazy-view split. By source map,
`src/lib/components` was 415 KB of it. Following the config's own rule (defer
views not on screen at startup rather than raise the ceiling), CodeView and
HistoryView now load through `LazyView` (pinned in `src/App.test.ts`). The
rebuilt `main` is **563,540 bytes** (−214 KB); the new chunks are HistoryView
130.5 KB and CodeView 43.0 KB, carrying DiffViewer, CommitTable, CommitRow,
FileViewer and the file tree. Components shared with the eager Work tab and
sidebar (BranchList, WorktreesPanel, CodeViewer, GraphRenderer) stay in `main`.
A session restored into Code or History pays one local chunk fetch and the
skeleton once, as every other lazy view does. The ceiling is now 640,000
bytes, so a tens-of-KB leak still trips it. `main` stays above Vite's generic
500 kB warning because the default Work tab is deliberately eager; that
advisory is accepted, and the enforced budget is the ceiling. `LazyView`'s
loader type now erases props, as `LazyMount` already did, because Code and
History are the first lazy views with required props. The CI build-cache
revisit (`docs/GOOD_FIRST_ISSUES.md`) is unchanged: the build takes 5–10 s.

**Structural limits, kept with reasons:**

- *Blocked non-Unix stdin writer.* Unix writers are cancelled by stdin
  readiness polling. Windows anonymous pipes do not support overlapped
  I/O, so cancelling a blocked synchronous write needs `CancelSynchronousIo`
  against the writer thread, through new Windows FFI. That cannot be
  validated here (no Windows hardware; physical Windows runs are an open
  gate), and an untested cancellation path is worse than a documented bound.
  The runner still returns at its deadline; only the writer thread can
  outlive the settle window until the pipe closes.
- *Stalled network filesystem.* A `read`/`stat` blocked in the kernel on a
  hung mount cannot be interrupted from user space, so input budgets cannot
  give a response deadline. Such a call now appears in Diagnostics as
  `operation still running` while it is stuck, instead of leaving no record.
- *Parsed index memory.* Byte caps bound the source admitted (32 MiB of
  documents, per-note caps), not the parsed structures or snapshots held by
  active readers. A hard memory bound would need allocation accounting inside
  the vendored MarkDev/DevMap parsers, which this repository does not own.
- *Slow-call aggregates at shutdown:* fixed (above).

The semaphore saturation test initially used the global gate and interfered
with unrelated concurrent tests. It now drives the same production runner
with a private gate; the deadline assertion remains unchanged.

Platform limits: native execution was tested on macOS. Windows/Linux runtime
validation remains a CI/physical gate. Unix stdin cancellation is implemented;
a blocked non-Unix writer can outlive the caller's bounded settle window until
the pipe closes. Filesystem input budgets cannot guarantee a response deadline
from a stalled network filesystem. Source byte caps do not bound all parsed
index memory or the lifetime of snapshots retained by active readers. The
reasons each is kept are in the 2026-10-08 section above.


Evidence from this workstation is retained in `gitpulse-spawn-benchmark.log`,
`gitpulse-macos-audit-sample.txt`, `gitpulse-audit-native-tests.log`,
`gitpulse-audit-runner-final.log`, `gitpulse-audit-lib-final.log`, `gitpulse-audit-real-repo.log`,
`gitpulse-audit-pulse-real.log`, `gitpulse-audit-deep-fuzz.log`, and
`gitpulse-audit-coverage.log`. These are local run artifacts, not a CI claim.

GitNexus review of the complete dirty checkout reported 63 changed files,
192 symbols and 38 affected execution flows at CRITICAL risk. That includes
other ongoing work; it is not the scope of this performance patch alone.
The Git launcher and shared runner were separately impact-checked before
editing, and their broad read/write callers were covered by the native suites.

Current cumulative scope: selected performance source, tests, harness and this
report add 2,381 lines and remove 213, excluding shared App/command wiring and
architecture documentation. This performance work adds no dependencies.

## 2026-10-10: hook binding lookup, read-only; one family resolution per gated action

Every `gitpulse-hook` run (each agent Bash call, each file edit) resolved the
checkout's task binding through the app's creating path: `git worktree list`
and a legacy-ledger consolidation pass *before* checking whether any ledger
existed, then a read-write ledger open — directory and file chmod checks, WAL
and synchronous pragmas, the full schema DDL — against a ledger the app is
writing. In the app, a guarded command or write resolved the worktree family
twice (scope lookup, then the gate row).

**Changed.** `ledger::bindings::resolve_binding_readonly` is the hook's lookup
(`harness::hook_scope`). When the repository's own metadata
(`engine::worktree::AdmittedPair::metadata_checkouts`: the primary checkout
plus the linked-worktree registry, read without Git) shows no ledger in any
checkout, it answers "unbound" with no Git child at all. Otherwise it
authenticates with `git worktree list` as before and reads the binding through
a read-only connection (`ledger::latest_binding_readonly`) that is never
cached and cannot chmod, set pragmas or run DDL. It never consolidates: if a
sibling ledger holds rows the anchor has not imported, the binding cannot be
ruled out and the lookup fails closed (`legacy_ledger_unconsolidated`) until
Waylode has consolidated. Missing, untrusted, unrelated and foreign-row
outcomes are unchanged. The app's `guard_command`/`guard_file` resolve the
family once (`repository_address`) and hand that answer to both the scope
lookup (`bindings::binding_at`) and `record_gate`. A commit is still two gated
actions (add, then commit), so it now resolves the family twice, not four times.

**Verified (tests; each fails against the previous code, checked by
reverting the change locally):** `ledger::bindings::readonly_tests` — zero Git
children on an uninitialised ledger from a main or linked checkout; no
read-write open, no chmod (0644 stays 0644), no WAL switch (a DELETE-journal
ledger stays DELETE), no DDL (a dropped index stays dropped); unimported legacy
history refuses, then resolves once consolidated; untrusted, missing, foreign
row and unregistered gitfile each keep their code.
`harness::scope_tests::a_gated_action_resolves_its_family_once` (exactly one
`git worktree list` per `guard_file` and per `guard_command`, was two), and
`the_hook_scope_*`. `hook_protocol_stress::sixty_four_concurrent_hooks_read_a_live_ledger`
runs 64 concurrent `command-gate` processes against an initialised ledger
while the test process keeps appending to it. Every one exits 0 (a SIGBUS would
fail it), every one answers `task.scope_unavailable` (proving it read the
binding), and the ledger's 0644 mode survives. Passed 4 of 4 runs.

**Measured (release `gitpulse-hook`, interleaved A/B, alternating order per
pair, min over rounds; same commit with and without this change).** The
machine was heavily loaded by other work (load average 40–52 throughout), so
absolute numbers are well above the quiet-machine 25 ms in the 2026-10-09
audit:

| `command-gate`, payload `ls` | rounds × N | median before → after | p95 before → after |
| --- | ---: | ---: | ---: |
| trusted repo, no ledger anywhere | 7 × 30 | 35.67 → **24.03** ms | 52.95 → **33.42** ms |
| this repository (38 MB live ledger, 4 MB WAL) | 7 × 30 | 40.58 → 42.68 ms | 63.84 → 61.33 ms |
| same, second run | 10 × 40 | 52.51 → 47.53 ms | 104.28 → 100.70 ms |

The repository with no ledger loses its `git worktree list` child and is about
a third faster. On the live ledger the change removes the pragmas, DDL and
chmod checks but keeps the authenticating `git worktree list`, and the
difference is inside the noise at this load: not established either way. The
proposed ≤ 15 ms command-gate target (A19) is not met. What remains per call is
process start, the `git worktree list` on initialised repositories, and the
per-call `manvi serve --posture host` sidecar, out of scope here.

**Rulings (Fable, 2026-10-10).** D1: the zero-spawn shortcut stays. A
hand-written gitfile into a repository with no ledger anywhere is answered
"unbound": no binding can exist, trust is still required first, and the app
gate (`repository_address`) still refuses it. D2: unimported legacy sibling
history keeps failing closed (`legacy_ledger_unconsolidated`). One accepted
difference from the app: a sibling ledger file with no schema is skipped by
the hook (it holds no rows), where consolidation reports `legacy_read_failed`.
D3: this change closes without the ≤ 15 ms target (A19). The target moves,
with a per-component breakdown measured on a quiet machine, to
ft-cb0d70b8 (long-lived `manvi serve` over the app socket). D4: that sidecar
work is its own card rather than a note on ft-5a4e25c8.

## 2026-10-10: command-gate over the app mailbox (ft-cb0d70b8, Fable D9)

Every `gitpulse-hook command-gate` used to start its own `manvi serve`. While
the app is running, the hook now asks it over the single-instance mailbox
(`instance.sock` in the profile directory) and the app judges the command on a
long-lived sidecar of its own.

**Shape.** `Request::GateCommand { id, cwd, command }` is answered on its own
connection by the sink `launch::establish` attaches (`hooks::serve_gate`),
which runs the same `hooks::judge_command` the hook runs for itself, on the
app's hook lane (`harness::sidecar::Lane::Hook`). The hook (`judged_by_app`)
gives the app `GATE_APP_DEADLINE` (750 ms, inside the 5 s budget and the host's
hook timeout) and otherwise judges the command itself, exactly as before.

**Isolation from ft-6b72c703.** The hook lane is a separate `Slot`, so a
transport fault, timeout or respawn backoff on hook verdicts drops only the hook
lane's child, and a slow `work.runs.managed.prepare` on the profile sidecar or a
slow gated commit on the shared one cannot stall or tear down hook verdicts. The
lane makes one attempt (no retry-and-reset): the hook's own path is its retry.
Hook verdicts are capped at 16 in flight (`MAX_GATE_HANDLERS`), on top of the 8
relaunch handlers, so hook traffic cannot starve a relaunch; the 17th is told
"busy" at once and its hook judges the command itself.

**Measured** (`src-tauri/tests/hook_gate_bench.rs`, release `gitpulse-hook`,
real `manvi`, interleaved and rotated per round, 7 rounds x 30 calls per case,
min and median of the per-round medians, load average 22 to 27, so not a quiet
machine):

| case | min median | median median |
| --- | --- | --- |
| `start` (process alone, empty command) | 9.14 ms | 10.18 ms |
| `bare/own` (no repository, hook's own `manvi serve`) | 30.70 ms | 32.23 ms |
| `bare/app` | 9.61 ms | 11.02 ms |
| `repo/own` (repository, no ledger) | 30.51 ms | 32.16 ms |
| `repo/app` | 9.69 ms | 11.16 ms |
| `ledger/own` | 30.08 ms | 32.60 ms |
| `ledger/app` | 9.85 ms | 11.10 ms |

Per call the sidecar start is about 21 ms of the 31 ms; with the app the gate is
within 0.5 to 1 ms of the bare process start, under the 15 ms target (A19) even
at this load. Not established: the benchmark runs each hook under a fresh
`HOME`, so its repositories are untrusted there and the binding lookup and
`git worktree list` are skipped on both sides; the `ledger/*` rows therefore do
not exercise a live ledger, and the card's "38 MB live ledger" figure is not
re-measured. In the app path those costs move into the app process (off the
hook's critical path but not removed); the conditional follow-on of replacing
`git worktree list` with a registry read is not needed to reach 15 ms and was not
taken.

### `gitpulse-hook notify` by stdin size (S1-15)

The plugin runs `notify` on every tool call of every Claude Code session, and
Waylode now injects the same notification hooks into every `claude` it
launches, so what `notify` costs before it has anything to say is paid a lot.
It used to read and parse up to 4 MiB of stdin first, and refused anything
larger, losing the `tool_finished` that answers a question. It now reads no
stdin at all when the event is unknown or is a state or a resolution outside a
Waylode terminal, and otherwise reads once (up to 16 MiB) and builds only the
fields it uses.

**Measured** (`src-tauri/benches/notify_stdin_bench.rs`, then an `#[ignore]`d
test in `tests/` and a registered `[[bench]]` since; release hooks, A is the
hook built from the tree before the change and B the one after, interleaved and
rotated per round, 9 rounds x 20 calls per case, min and median of the
per-round medians, load average 4 to 5, macOS). The A rows are the bench's
`(base)` rows, present only when `GITPULSE_BENCH_BASE_HOOK` is set:

```text
cargo build --release --bin gitpulse-hook    # on the tree before the change
cp target/release/gitpulse-hook /tmp/gitpulse-hook-base
# apply the change, rebuild
GITPULSE_BENCH_BASE_HOOK=/tmp/gitpulse-hook-base \
GITPULSE_BENCH_HOOK=target/release/gitpulse-hook \
cargo bench --manifest-path src-tauri/Cargo.toml --bench notify_stdin_bench
```

| case | A min median | B min median | A median median | B median median |
| --- | --- | --- | --- | --- |
| `outside`, 0 B | 5.92 ms | 5.75 ms | 6.37 ms | 5.98 ms |
| `outside`, 100 KiB | 5.84 ms | 5.73 ms | 6.01 ms | 5.97 ms |
| `outside`, 4 MiB | 7.40 ms | 5.79 ms | 7.51 ms | 5.83 ms |
| `inside`, 0 B | 6.06 ms | 6.01 ms | 6.45 ms | 6.16 ms |
| `inside`, 100 KiB | 8.99 ms | 8.90 ms | 9.00 ms | 9.02 ms |
| `inside`, 4 MiB | 9.03 ms | 8.99 ms | 9.11 ms | 9.03 ms |

These are the numbers for the code that ships: B validates every skipped field
(a number out of range or a bad escape refuses the payload, as the whole parse
did), measured after that change, load average 5, same N, A first. `outside` is
a `tool_finished` with no `GITPULSE_SESSION_ID`; `inside` is the same from a
Waylode terminal, delivered to a socket that acknowledges it. At 4 MiB
`outside` saves about 1.6 ms per call (the 4 MiB of stdin A read), to the
process-start floor of about 5.8 ms; at 0 B and 100 KiB there is nothing to
save, and the 0.1 to 0.2 ms B leads by there is within the spread of A against
itself. `inside` at 4 MiB agrees to 0.04 ms, so validation costs the delivered
case nothing measurable at this resolution and no win is claimed there. The
`inside` rows at 100 KiB and 4 MiB are dominated by the bench socket's accept
loop (1 ms poll), not by the hook. A first version of B that walked the pipe
byte by byte through `serde_json`'s reader measured 17.5 ms at `inside`, 4
MiB, twice A, and was replaced by reading once and walking the slice. Not
measured: a payload past 4 MiB on A, which A refuses and so has no
delivered-report cost to compare.

## Security impact: who may speak on the mailbox

The mailbox already accepted `Open`, `Reveal` and `Notification` from any
process of the same user. `GateCommand` adds a caller path to the command gate,
and it can only ask for a verdict:

- It returns what `check_command_in_scope` would return in the hook's own
  process: the app re-derives the git root, trust and bound scope itself from
  `cwd` and `command`; the caller supplies no scope, allowlist or root, so a
  peer cannot ask for the unscoped answer of a bound checkout.
- It never changes a repository, a binding or the ledger, and it records
  nothing.
- A verdict that is not a real one (harness missing, busy, faulted, scope
  unresolved to an unmappable reason) is an error on the app side, never a
  reply, and the hook then reports exactly what it reports with no app.
- The hook refuses an answer whose id is not its request's, that lacks a verdict,
  that does not decode, or that says `checked: false` / `Unchecked`. Any refusal,
  timeout or absence falls back to the per-call path; nothing falls open.
- Peers must be the same uid on both ends (`peer_uid`, which now also guards the
  connecting side), in a 0700 profile directory, with the socket 0600.
- Residual risk, stated plainly: a same-uid process that binds the mailbox path
  in place of the app could lie with a well-formed allow. That process can
  already replace `manvi`, the trust store or the hook binary, so the socket
  does not widen what same-user code can do; it is not defended against.

Differential evidence: `hooks::tests::over_the_app` compares the app's answer
with the hook's own for 8 commands across a bound, an unbound and a
repository-free directory (a mutation making the app answer `bound: false`
fails it), and feeds the hook seven kinds of wrong answer plus a control
(`a_peer_that_answers_wrongly_is_not_believed`).

## 2026-10-17: collision-guard over the app mailbox

`gitpulse-hook collision-guard` runs on every Edit/Write of an agent Waylode
launched, as a fresh process, and each run read `git worktree list` and then
`git status --porcelain -z` in every worktree (up to `MAX_COLLISION_SCANS`,
16). Sampled on the live app that was 127 hook runs and at least 297 git
children in 60 s, more than the app itself spawned, in the window where every
exec was queueing behind syspolicyd. A fresh process can keep nothing between
calls, so no in-process cache could help.

**Shape.** `Request::CollisionScan { id, repo, path }` is answered on its own
connection, like `GateCommand`, by the sink `launch::establish` attaches
(`hooks::serve_collision`). The app answers from `insights::collision_memo`:
the worktree listing and each worktree's changed paths are kept for `TTL`
(5 s) and filled one caller at a time per key, so a burst of hooks costs one
scan. The hook (`scan_collisions`) gives the app `COLLISION_APP_DEADLINE` (2 s)
and otherwise scans every worktree itself, exactly as before.

**Why 2 s and not the gate's 750 ms.** A cold scan reads up to 16 worktrees (a
status read was about 150 ms on the loaded machine this was sampled on), where a
verdict is one sidecar round trip. The app finishes the scan whether or not the
hook is still waiting, so the next ask is answered from memory either way. This
was reasoned from that sample, not benchmarked end to end; the bound is inside
the hook's 5 s budget.

**What a stale answer can and cannot do.** collision-guard turns a positive
into an `ask`, which a headless agent's host turns into a deny, so the two
directions are not alike:

- A **negative** may be up to `TTL` old: a sibling that dirtied the same file in
  the last few seconds is missed. The unmemoized scan has the same blind spot
  over its own duration, so the memo widens a window that already existed.
- A **positive is never served from memory.** A scan that finds the file dirty
  elsewhere is re-read in exactly the worktrees it names before it is believed
  (`a_collision_that_has_ended_is_not_reported_from_memory`). Only the symbol
  verdict that refines it is kept for `TTL`.
- A read that failed is never kept, and a failure beside a remembered listing
  throws the listing away and scans once more.
- The reply carries `age_ms`; the hook refuses an answer older than twice `TTL`,
  one that read no worktree, and one that does not decode. Any refusal, timeout,
  busy slot (`MAX_GATE_HANDLERS` is shared with gate verdicts) or an app that
  predates the request (the frame does not parse, so it is refused) falls back
  to the hook's own full scan. An empty list never stands in for a scan that
  could not run.

**Measured** (`hooks::tests`, 5 guarded edits of one file over a repository and
6 sibling worktrees, git children counted per working directory):

| case | before | after |
| --- | --- | --- |
| uncontended file: `worktree list` / `status` / other | 5 / 35 / 0 = 40 (8 per edit) | 1 / 7 / 0 = 8 (1.6 per edit) |
| file dirty in all 6 siblings: `worktree list` / `status` / other | 5 / 35 / 60 = 100 (20 per edit) | 1 / 37 / 12 = 50 (10 per edit) |

"Other" is the symbol check's `ls-files` and `rev-parse` per party. In the
contended case the status count does not fall (37 against 35): the positive is
re-read each time on purpose. The saving there is the listing and the symbol
check, once per burst instead of once per edit.

**Not measured:** the live app. `gitpulse-hook` and the app must both be
rebuilt and reinstalled before a re-sample, and the MANVI gate does not allow
writes to `/Applications` from an agent session. An older hook against a newer
app, or the reverse, scans for itself and behaves as before.

**Security impact.** The request is read-only and adds no write path. The
caller supplies a worktree path and a relative file; the app re-derives trust
and the listing itself (`validate_repo`), so an untrusted repository is refused
exactly as it is in the hook's process. The reply discloses the paths of dirty
files in a repository Waylode is trusted in, to any process of the same user
on the mailbox, which can run `git status` itself. The reply is trimmed to the
requested file's row and the counts so it fits one frame. Same-uid, 0700 profile
and 0600 socket rules are the gate's.

## 2026-11-14: SessionStart brief asks the running app first (ft-d8b01d55)

Previously, every `SessionStart` hook (`hooks::run_session_brief`) called
`insights::snapshot` directly, listing all worktrees and running `git status`
across every checkout even when Waylode was running and already held a fresh
read of the same facts (`17` worktrees on this repository on 2026-11-10, `24`
`git` children per session start on a 17-worktree synthetic repository).

**Shape and single-deadline bound.** `hooks::run_session_brief`
(`src-tauri/src/hooks/mod.rs`) delegates to `run_session_brief_with`, which asks
the running app once over the collision-guard mailbox (`Request::InsightsRead`)
via `insights_from_app_within(&arg, ask_limit)` where
`ask_limit = SESSION_BRIEF_APP_DEADLINE.min(effective_budget / 2)`
(`SESSION_BRIEF_APP_DEADLINE` is 2 s, `BUDGET` is 5 s, `TOTAL_BUDGET` is 8 s).
When the app answers with all four facets (`worktrees`, `agents`, `changes`,
`collisions`) within `INSIGHTS_MAX_AGE_MS` (4 s), `session_brief_served` renders
`served by: app (age <N> ms)` immediately below `repo:`. When the app is absent,
slow, stale, or partial, the hook falls back to
`insights::snapshot_bounded(&arg, scan_limit)` within the remaining wall-clock
budget so a slow app costs at most one deadline (never one per facet), and
`report_agent_session_meta` checks `ask_backoff::holding` so a slow or absent
app does not incur a second mailbox wait on session metadata registration.

**Zero-`git`-child completion and linked-worktree sharing.** Inside a cold hook
process, `ledger::bindings::repository_status_readonly` resolves the repository's
worktree family, which previously fell back to `git worktree list` because the
per-process disk cache was empty. `insights::app_facets::snapshot_from_app`
(`src-tauri/src/insights/app_facets.rs`) now passes non-truncated app worktree
member paths to `engine::worktree::remember_verified_member_paths`
(`src-tauri/src/engine/worktree.rs`), which checks `admit_worktree_pair` and
set equality against `.git/worktrees/*/gitdir` metadata
(`registered_checkouts`) before populating the in-process and disk family
caches with zero `git` spawns. `CollisionMemo::memo_key`
(`src-tauri/src/insights/collision_memo.rs`) runs `validate_repo` first and keys
trusted checkouts on `resolve_git_common_dir` so linked worktrees share the
family's listing memo instead of miskeying by checkout path.

**Trust and honesty invariants.** `validate_repo` runs first in both the hook's
ledger/graph steps and `insights::app_facets::serve`; an untrusted repository
is refused by the app and produces the exact same brief as when no app is running.
Partial or uncounted replies (`not_scanned` non-empty, `deadline_expired`,
`unscanned_worktrees > 0`, `failed_worktrees > 0`, or `dirty_unknown > 0`) are
rejected by `snapshot_from_app`, leaving missing facets to the hook's own scan
so `N of N scanned`, `[partial scan]`, and `UNAVAILABLE` remain truthful.

**Measured** (`src-tauri/tests/session_brief_bench.rs`,
`session_brief_cost_before_and_after`, release `gitpulse-hook` binaries built
from `HEAD` before vs this change, `n = 15` interleaved pairs alternating order
across 17 worktrees = 1 main + 16 dirty linked siblings, per-process caches
cleared before every sample, load average `{ 31.59 36.82 39.64 }` before and
`{ 30.29 36.05 39.24 }` after):

| variant | `n` | min ms | p50 ms | max ms | `worktree list` / call | `status` / call | other `git` / call | total `git` (`15` calls) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| before (hook scans itself) | 15 | 258.02 ms | 305.58 ms | 507.30 ms | 1 | 17 | 6 | 360 (`24` / call) |
| after (served by running app) | 15 | 38.49 ms | 50.22 ms | 557.14 ms | 0 | 0 | 0 | 0 (`0` / call) |

The cold linked-worktree probe (`sibling-0`) in the same run also spawned `0`
`git` children and rendered `served by: app (age ...)`. Reproduce with:

```text
GITPULSE_BENCH_HOOK_BEFORE="$BEFORE_HOOK" \
GITPULSE_BENCH_HOOK_AFTER="$AFTER_HOOK" \
cargo test --release --manifest-path src-tauri/Cargo.toml --test session_brief_bench session_brief_cost_before_and_after -- --ignored --nocapture
```

## 2026-11-09: `gitpulse_insights` asks the app first (perf1109-mcp-asks-app)

Every agent session has its own `gitpulse-mcp`, and each keeps its own
`ref_cache` and `status_cell` statics, so N sessions asking `gitpulse_insights`
scan the same worktrees N times (the audit sampled about 26 MCP processes, three
scanning one repository within 7 s, and one call at 625-667 ms).

**Shape.** `Request::InsightsRead { id, repo }` on the same mailbox, answered on
its own connection by the sink `launch::establish` attaches
(`hooks::serve_insights`, which calls `insights::app_facets::serve`). The reply
is `AppFacets`: `repo` (the canonical path the app read), `worktrees`,
`agents`, `changes`, `collisions` (each `Option`), `age_ms`, `deadline_expired`
and `not_scanned` (`facet` and `reason` for every `None`). `agents` is the
agent-session count attributed over the same listing, which the asker cannot
attribute from the capped worktree rows. `resources::insights_document`
(`gitpulse_insights` and the `gitpulse://insights` resource) asks through
`hooks::insights_from_app` (`COLLISION_APP_DEADLINE` 2 s) and reads the ledger
and code graph itself. An answer from the app adds `served_by: {source: "app",
age_ms}` to the document, declared in the tool's output schema and described in
its description. A fallback adds `app_unserved`, the reason the app's answer
was not used (2026-11-17: before it the reason was logged only at Debug, which
release builds do not write). Every document carries `stages_ms`, the
milliseconds of each stage this process ran (`app_ask`, `observe`, `listing`,
`main_status`, `worktree_status`, `derive`, `ledger`, `codeintel`; a stage that
did not run here is absent, never 0), and over MCP `duration_ms` covers the
whole call, the ask included.

**`deadline_expired` means a cut, not a spent clock** (2026-11-17). It is set
when the snapshot clock left a worktree unread, a status read failed or was
killed under a spent clock, or a HEAD unmeasured, not merely when the clock had
run out by the time the facets were derived. The parked-operation probe
(control files, no process, about 0.3 ms a worktree in a debug build) runs
whatever the clock says. Before, a pass whose every status read had finished
but used the clock came back with `operation_ok: false` on every row and
`deadline_expired: true`, and the asker refused it as partial: 4 of 7 complete
answers from the running app were refused that way in one sample.

**Where the answer comes from.** The same status cell and listing memo as the
collision scan, with a shorter promise. The app reads with a clock that began
`APP_TTL` (2 s) ago, so a worktree status read that began within 2 s is
accepted and nothing older, and a memoised listing older than 2 s is listed
again (`CollisionMemo::listing`). **Why 2 s and not the collision scan's 5 s:**
a *negative* ("nothing overlaps") is the answer an agent about to edit acts on,
and the asker's own scan is fresh at the call. 2 s lets asks that arrive within
it share the reads already made, but at most four are served at once
(`MAX_INSIGHTS_HANDLERS`); with 26 sessions asking together, the rest scan for
themselves for that call, so the saving is the reads and listing the served
asks share, not 26 into 1. The edit hook, which is the gate and checks again at
edit time, keeps its own 5 s. The
asker refuses an answer older than `INSIGHTS_MAX_AGE_MS` (4 s, twice the
promise, so a clock hiccup does not discard a good answer). **Trust is checked
first, for every request** (`validate_repo`), because a listing served from
memory skips the listing's own check, and every read is of the canonical path it
returned. **A positive is read again**: every worktree a positive collision
names as a party (a file dirty in two worktrees) is re-read with a clock that
began now before the facets are derived, and so is a worktree that holds two or
more live sessions whose kept read shows it dirty. A shared worktree whose kept
read is clean is not a positive and is not re-read. A positive that cannot be
re-read inside `APP_BUDGET` is reported not scanned (the facets are derived
under the re-read's own bound), never served from the kept read. A facet the app
could not read is `None` with a reason, and the asker also refuses an answer
with `deadline_expired`, or with any unscanned or failed worktree, or a
worktree with no dirty count (the app's budget is shorter than the asker's own
scan's), and one about another repository: it scans for itself.

**What `age_ms` is.** The age, at the moment the facets were derived, of the
oldest read the answer stands on: the worktree listing, the status behind
`changes`, and the status of every worktree that was read. Each is stamped
*before* it is read, from the cache's report of the kept read's age (a newer
read handed over only makes the stamp older, never younger), or with the ask's
own instant when the cache would not hand its read over; a worktree read again
because it is a positive is stamped with the instant its re-read began. The
stamps are taken once and the age is computed from them, so a concurrent asker
refreshing the cache afterwards cannot lower it, and one re-read worktree does
not make the answer look fresh. When the checkout `changes` describes is itself
a positive, `changes` is taken again from the re-read, so its row and the facet
are one moment (and if that re-read missed its bound `changes` is not scanned).
The asker refuses `age_ms` above `INSIGHTS_MAX_AGE_MS` (4 s).

**Limits, stated plainly.** A shared checkout that was clean at its kept read
and has been dirtied since goes unseen for at most about 2 s, where `main`
scanned on every ask. "One status child" for a dirty shared checkout is per
ask, not per coalesced window. The child counts below are n=1, in one test
process, on a synthetic farm, taken at the load recorded with them.

**Bounds.** At most `MAX_INSIGHTS_HANDLERS` (4) reads at once, drawn from the
`MAX_GATE_HANDLERS` slots, so the MCP processes cannot fill the slots the edit
hooks use; one past is answered "busy". The handler does its git work in
`Admission::Background`, the class the asker's own scan has (`gitpulse-mcp` is a
background process), so agents' reads do not compete with the UI. The app's
status reads stop starting `APP_BUDGET` (1.2 s) after the ask, and the handler
waits `HANDLER_DEADLINE` (1.6 s, under the asker's 2 s) for its own reading and
then answers every facet "not scanned" and frees its slot; the reading is
abandoned, not cancelled (git has no handle to cancel), so at most
`MAX_ABANDONED` (4) abandoned readings may be running before new asks are
refused. A reply that would not fit `MAX_FRAME` is refused at once ("the answer
is N bytes") instead of being written. The request carries an id and an
absolute path of at most 1024 bytes.

**Asker backoff.** After an ask that failed in transport (a missed deadline, a
refusal, nobody answering) the same app is not asked again for 30 s
(`ask_backoff`), so a wedged app costs each MCP process one deadline, not one
per call, and a deferral retry never pays it twice. Three answers in a row that
could not be used (partial, too old, another repository, malformed) start the
same 30 s, and the first usable answer resets the count: one partial answer is
ordinary on a loaded host and two can be chance, but an app that cannot serve a
repository (more worktrees than its budget reads) would otherwise cost every
call the app's time and then its own scan. The reason is kept and shown in
"not asking: <reason>". **A "busy" refusal is neither**: the app is alive and
answering, so that call scans for itself and the next call asks again. The
refusal is immediate (no deadline paid), askers retry on their own calls'
schedules rather than a shared timer, and the four slots bound the app's load
however many ask, so there is nothing to synchronise into a herd. The app is
named by its socket's identity, so a new instance is asked at once.

**Version skew.** `PROTOCOL` is not bumped, and should not be: the greeting is
strictly parsed, so a bump would make a new app refuse every installed old hook
and relaunch. An older app does not parse the new `kind`, refuses the frame
(its own log line is a warning per connection, so one per backoff interval per
MCP process), and the MCP scans for itself; the MCP's fallback logs at debug
level. An older MCP never asks. An app without the sink attached refuses with
"the insights read is not attached".

**Profile directory.** The asker, like the collision-guard hook, asks only the
app that owns `tool_config::default_config_dir()` (derived from `$HOME`), which
is the directory the app claims at launch (`launch::establish`). Both use the
one resolver, so they agree with the app; a process with another `$HOME`, or an
app run under another profile, is never asked and scans for itself.

**Measured** (counts inside one test process with the real serving code, not
the installed binaries; 7 sibling worktrees dirty, a repository shaped like the
audit's sample): the asker's git children per `gitpulse_insights` call were
`worktree list` 1, `status` 7, other 5 (13) alone and `worktree list` 1,
`status` 0, other 0 (1) with a fake app replaying the app's answer
(`hooks::tests::a_fresh_app_answer_replaces_the_askers_own_scan`; the one left is
the ledger's address resolution in the asker). The *handler's* git children for
a second ask, for the two shapes of a busy main checkout (two live sessions,
two sibling worktrees, nothing contended), were: **clean** main checkout
`worktree list` 0, `status` 0
(`insights::app_facets::tests::a_clean_shared_checkout_is_not_read_again`);
**dirty** main checkout `worktree list` 0, `status` 1, the main checkout itself
(`a_dirty_shared_checkout_is_read_again_on_every_ask`). This repository is
always the second shape, so its ask costs one status child, not zero.
Re-run on 2026-11-10 with the final tree, n=1 each, in one test process on a
synthetic farm, load average 16.8 (1 min) before and 22.6 after the run: asker
alone 13 children, asker with a fake app 1, handler second ask 0 (clean shared
checkout) and 1 (dirty shared checkout), the same as above.
The live re-sample needs the app, `gitpulse-mcp` and `gitpulse-hook` rebuilt
and reinstalled.

**Security impact.** Read-only; no write path, no new socket, mode or
permission. A caller can now ask for the `worktrees`, `changes` and `collisions`
facets of a repository Waylode is trusted in. It could already read them by
running `git` there itself (and `gitpulse-mcp` does exactly that), and the
paths and counts are what `gitpulse_insights` already returns. Trust, the
same-uid peer check, the 0700 directory and the 0600 socket are the mailbox's
and `validate_repo`'s, unchanged; `resolve_worktree_family` is not on this path
and nothing here memoises it. Two changes tighten it: the app reads the
canonical path validation returned, not the string the peer sent, and echoes it
in the reply, and the asker refuses a reply about any other repository. The
app's git work runs in the background admission class, so a peer cannot use the
request to take UI-priority git slots, and a handler that cannot finish in
1.6 s answers "not scanned" and frees its slot (the readings it abandons are
capped at four).

**Why a hook process scanned while the app was up (historical, 2026-11-09).** At
the time of the 2026-11-09 sample, one path never asked: `run_session_brief`
called `insights::snapshot` directly, so every `SessionStart` hook ran a full
worktree scan whatever the app was doing (fixed in `ft-d8b01d55`, which routes
`run_session_brief` through the ask-the-app-first path above). The other ways
collision-guard itself scans are all logged at debug level (`collision guard: scanning here, the app did not:
why`): the sink not attached, "busy" past `MAX_GATE_HANDLERS` (shared with gate
verdicts), the mailbox's 24-connection admission (a connection past it is closed
without a greeting), an answer older than 10 s, a reply that read no worktree,
the 2 s deadline under load, the app quitting mid-ask ("Waylode is quitting"),
and an owner on an incompatible protocol version (`reach_owner` returns none).

## 2026-10-12: benchmark harness and the loaded-host baseline (ft-c0d9313f)

The audit's perf cards need a number to be measured against. Before this there
were three hand-run benches that printed prose, no machine-readable output, no
baseline and no scheduled run. Every bench in `src-tauri/benches` that is listed
below now runs on one harness (`benches/common`) and is run, compared and
uploaded by `.github/workflows/benches.yml` (nightly 05:37 UTC and
`workflow_dispatch`; never on a pull request).

### The harness

`cargo bench --manifest-path src-tauri/Cargo.toml --bench <name> -- [--smoke] [--json <path>]`

* **Hermetic.** Each bench includes `src/test_support/env.rs`, so `HOME`, the XDG
  roots, the git config and the trust store are a per-process temp directory
  before `main`. The developer's `~/.gitconfig`, `~/.claude` sessions and trust
  store are never read, and nothing is written to them. Fixtures are generated
  once per run (`common/fixture.rs`) with fixed content, names, dates and
  identities. `GITPULSE_BENCH_REPO=<path>` points `mcp_protocol` at a real
  checkout instead, explicitly, and the report says so.
* **Interleaved, min-of-N.** `interleave` runs one sample of every case per
  round and rotates which goes first, so drift in host load lands on every case
  alike. `min` is the figure to compare between builds; p50, p95 and max are
  reported because they are what a user feels. An A/B between two *builds* is two
  JSON files from two binaries run back to back (A B A B) and compared with
  `scripts/bench-compare.mjs`: one process cannot hold two builds of the library.
* **Work counters vs metrics.** A counter (rows laid out, segments emitted, git
  processes started, events admitted, bytes received) is deterministic for a
  fixed fixture and is asserted equal across every sample of a row; a quantity
  that legitimately varies (bytes with a duration in them, MB/s, wakeups/s,
  messages under a race) is a *metric*: reported, never gated. Git process
  counts come from git's own `trace2` (`trace2.eventTarget` in the hermetic global
  config; `GIT_TRACE*` is stripped from every child Waylode starts, the config
  key is not), in a separate untimed pass, because the log append would add to
  every process.
* **Host-load snapshot with every run.** `host.start` and `host.end` are the
  repo's own `sysload` sensor (load average, cores, memory pressure, thermal,
  power), plus `cpu_count`, `commit`, `dirty`, `os`, `arch`, `runner_class`, and
  `smoke`. The table header prints the load ratio and says when it is above 1.
  `--smoke` cuts every row to 3 samples; fixtures keep their size, so counters
  are identical to a full run's. The `--json` path is relative to `src-tauri`
  (cargo runs a bench from the package root); the workflow passes an absolute
  `GITPULSE_BENCH_JSON_DIR`.
* **A degraded answer is never timed.** `mcp_protocol`, `command_timings` abort,
  naming the tool and the facet path, on `isError`, on any `"ok": false` object
  in a payload, on a deadline-expired insights snapshot, a truncated language
  scan, a partial docs vault or a truncated `catch_up`. The language scan runs
  unbounded (`get_repo_language_stats_bounded(.., None)`): the production 10 s
  deadline is a property of the host's load, and a scan it cut short would be
  timed as if it were the whole work. Facets that report unavailability without an
  `ok` flag (`codeintel.available`, `ledger.error`) are printed, not gated;
  `agents.live` reads the host's real process table whatever `HOME` is.
* **`mcp_protocol` runs unthrottled** (`run_process_with_unlimited_spawn_rate`
  first in `main`, as the stress tests do). Before, 220 git-spawning samples spent
  the production gate's 192-spawn burst and then refilled at 8/s, so the
  repository rows could time the rate limiter or a deferred snapshot.

### The gate

`scripts/bench-compare.mjs --results <dir> --baseline src-tauri/benches/baselines/<runner class>.json`
(self-test: `scripts/bench-compare.test.ts`, run by `npx vitest run scripts/bench-compare.test.ts`):

* any **work counter** that changed (or appeared or vanished) fails;
* a row whose **min-of-N exceeds the baseline's by more than 1.5x and by more
  than 50 us** fails (the floor keeps a sub-microsecond row from failing on
  scheduler jitter); rows marked `time_gated: false` (the PTY and wakeup rows,
  whose time is a property of the OS scheduler) keep their counters in the gate
  and their wall clock out of it;
* a limit on CPU, memory or disk (`--cpu-ratio`, `--rss-ratio`, `--disk-ratio`,
  `--resource-ratio`) fails when the run has no reading to hold it against. A figure
  the platform cannot measure (child CPU and memory on Windows) is `null` in the JSON
  and "not measured" in the tables, never 0;
* a baselined bench or row missing from the run fails;
* a run from another runner class is refused (exit 2), never compared; times are
  only comparable within one class;
* **no baseline for the class is exit 2, never 0**: a check that could not run is
  not a check that passed. Seed a class by running `benches.yml` by hand,
  downloading the `bench-<runner>` artifact and
  `node scripts/bench-compare.mjs --results <dir> --write-baseline src-tauri/benches/baselines/<runner>.json`.

Exit codes: 0 no regression, 1 a regression, 2 the comparison could not run. The
report prints the host-load ratio next to every bench; **a time failure on a host
the JSON shows loaded (ratio above 1) is a reason to re-run, not a finding**.
Counter failures are not load-dependent.

Committed baselines: `local-macos-aarch64` (below, re-seeded after the lag-audit Waves 1 and 2, plus `graph_window` and `commit_graph_history` rows), `linux-x86_64` (mapped from `ubuntu-latest` in `benches.yml`), and `macos-latest` (counter-only seed mapped from `macos-latest` in `benches.yml` so deterministic work counters are gated without cross-comparing local developer timings). A missing baseline file now fails the workflow unless an explicit `workflow_dispatch` run sets `bootstrap_baseline=true`, in which case it prints a notice and exits 0 after uploading the `bench-<os>` artifact (which includes `bench-results/**/*.json` core and extended reports).

### What each bench measures, and the audit card it is the baseline for

| bench | rows | baseline for |
| --- | --- | --- |
| `mcp_protocol` | protocol layer, validation, rejected call, `gitpulse_status` / `sessions` / `collision_risk` / `insights` on a generated 400-file, 3-worktree repository | G-tests-perf-03; C-mcp-07; S3-04 `ft-9cfa5274` (protocol overhead + zero-git `gitpulse_sessions`; the codeintel deadline overhead needs a DevMap store and is not measured) |
| `graph_diff` | `compute_word_diff` at 100 / 10k / 60k chars; `LaneSolver::solve` linear and merge-heavy at 10k and 100k rows | G-tests-perf-05 |
| `leak_scan` | the commit gate's staged-diff secret scan end to end (24 staged files, ~1,000 added lines; with a same-code null pair; plus a staged 256 KiB binary, and a 24 MiB binary read through the streamed path), `Tally::scan_blob` / `parse_patch` on 4 MiB of generated input, and the push gate's range scan (`resolve_push` + `scan_range`) of 20 unpushed commits with a same-code null pair and of 500 commits | in-house secret scan (target: staged scan about 50 ms; measured 2026-11-15: push range 20 commits 228 ms p50 against a 230 ms null pair, 500 commits 792 ms p50) |
| `graph_window` | `assemble_commit_graph` (lane solve plus payload), `serde_json` encode and decode, and the size of the `unchanged` token answer, on generated 5k / 30k / 100k-commit windows, with payload bytes | perf1109-graph-blame-reads (lane-solve time and IPC bytes for a 100k-row window) |
| `watcher` | `record_event_signal` over a 10k-event burst, `IgnoreRules` populated with 600 prefixes, events/s | G-tests-perf-05 (through `watcher::bench_seam`, below) |
| `repo_read` | `get_status` at 1k and 10k files, clean and dirty, with git processes | A-git-05; git-status-assist-spike |
| `command_timings` | insights snapshot, `list_worktrees listing`, `list_worktrees full`, language stats, docs refresh, `catch_up` (steady and cold), commit details, and `PreToolUse` hook collision guard (`hook collision guard uncontended`, `hook collision guard contended`) on an 18-worktree fixture | the lag audit's snapshot / listing / stats / docs / catch-up / commit-details cards and `PreToolUse` collision latency (ft-9cfd557403d57dca25e3cfdb97144689); `list_worktrees listing` (`list_worktrees_scanned` at `ScanDepth::Listing`, the `cmd_list_worktrees` default) is the baseline for ft-28c58695 (card 4), and `list_worktrees full` (`ScanDepth::Full`, the Worktrees panel's explicit opt-in) is the baseline for the Worktrees panel path |
| `terminal_pty` | MB/s through a real PTY, IPC messages per MiB, keystroke echo p50 idle and during a flood in another session | terminal-output-channel; terminal-reader-kqueue |
| `alerts_worker_throughput` | sustained notices/s through the intake, the 64-slot queue and the real notification worker: hook state reports and renderer answers over 64 sessions, 50,000 per sample, a full queue retried and counted. Time is gated like every bench (the producer/worker hand-off is the work); counters gated: `notices`, `sessions`, and `drained`, 1 when the worker took a probe offered after the last notice | ft-9cfd5474 (S1-08; row in ft-c0d9313f) |
| `notify_stdin_bench` | `gitpulse-hook notify` per call (median of 20) at 0 B, 100 KiB and 4 MiB of stdin, outside a Waylode terminal and inside one against a socket that acknowledges; `(base)` rows beside each when `GITPULSE_BENCH_BASE_HOOK` names a hook built before a change (printed, never written to the JSON, so never in a baseline). Time is **recorded, not gated** (a process start); counters gated: `calls`, `stdin_bytes` and `reports_acked` (the reports the socket acknowledged). A hook that delivers but is slower is not caught: a 100 ms sleep added to it compared `OK` | ft-9cfd5174 (S1-15) |
| `idle_wakeups` | process interrupt wakeups/s with 0, 1, 8, 32 idle terminal sessions, an idle mailbox, 8 / 24 idle watches, an idle alerts bridge and the host-load sampler | terminal-reader-kqueue; always-on-pollers; ft-79394019 (Wave 0) |
| `live_index` | duty cycle of the live index under a 40-tick, 250 ms-cadence edit storm against a stub `devmap` | live-index-duty-cycle |
| `worktree_teardown` | `remove_worktree` (lock-held) and `merge_and_teardown_worktree` on a worktree with 100k ignored files, and the merge with 0 entries as the control; `contender_wait_ns` of a `lock_worktree` issued mid-teardown | CARD 22 S5-11 (ft-9d04447403db7f9525dce4db970e4b8a) |
| `graph_spawns` | `cmd_get_commit_graph` at the default 5,000-row cap on 6,000 commits; `cmd_get_stack_hierarchy` with 20 branches beyond its 2,000-commit window, cold and with refs unmoved; each with git processes | ft-9cfa4f74 (S4-03, S4-04) |

`src/watcher/bench_seam.rs` is a `#[doc(hidden)]` module that builds the same
`IgnoreRules` (through the same `parse_ignored_directories`) and calls the same
`record_event_signal` the watch loop calls. It was needed because both are
private and a bench is a separate crate; it adds no logic and no behaviour.

**Not measured, and why.** Tab-switch settle (warm and cold) and the compositing
A/B (GPU-process CPU and frame time) need the installed app and its webview; they
cannot be reproduced from `cargo bench` and are left to the installed-app
qualification (ft-9167572a) rather than faked. `decode_xml_entities` on an 8 MiB
artifact (E-integrations-01), transcript ingest over 400 MB (E-integrations-10), a
devmap preview via a stub binary other than the live-index stub, one task search
over 100k tasks, and the hook command gate (`tests/hook_gate_bench.rs`, still a
hand-run `#[ignore]`d test) have no bench here. The echo rows measure a keystroke
in a session *beside* a flooding one, not in the flooded session itself. The
wakeup counter is per process, so the per-session cost is the slope across the
four rows, and a thread class not tied to a session (host sampler, watcher,
live-index poller) is in the app process and not started by the library from a
bench. Spawns for rows other than the ones listed come from `trace2` and exist
only where a row lists `git_processes`.

### Baseline, `local-macos-aarch64`, after the lag-audit Waves 1 and 2

#### Committed baselines (generated from `src-tauri/benches/baselines/*.json`)

<!-- perf-table:start committed-baselines -->
| Runner class | OS / Arch | Benches | Total rows | Sample commit(s) | Smoke? |
| --- | --- | ---: | ---: | --- | --- |
| `dedicated-macos-aarch64` | `macos/aarch64` | 34 | 288 | `011ac9a2`, `62bb6e0b`, `20ffb148`, `c462eda6`, … | full |
| `linux-x86_64` | `linux/x86_64` | 33 | 335 | `1e09a65e`, `af9ce086` | mixed |
| `local-linux-x86_64` | `linux/x86_64` | 1 | 6 | `a3153b26` | smoke (N=3) |
| `local-macos-aarch64` | `macos/aarch64` | 14 | 103 | `011ac9a2`, `c462eda6`, `43f54d7f`, `920c25c3` | full |
| `macos-latest` | `macos/aarch64` | 34 | 347 | `1e09a65e`, `af9ce086` | mixed, counter-only |

| Host class | Mode | Commit | Bench | Row | min-of-N | Counters |
| --- | --- | --- | --- | --- | ---: | --- |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver linear 100k` | 34.51 ms | connections=99999, merges=0, rows=100000, width=1 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver merge-heavy 100k` | 22.94 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `assemble 100k` | 57.94 ms | connections=108332, rows=100000 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `serialize 100k` | 28.20 ms | payload_bytes=52395766, rows=100000 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `decode 100k` | 137.45 ms | payload_bytes=52395766 |
| `dedicated-macos-aarch64` | full (N=7) | `43f54d7f` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 606.00 ms | rows=100001 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_diff` | `lane_solver linear 100k` | 23.29 ms | connections=99999, merges=0, rows=100000, width=1 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_diff` | `lane_solver merge-heavy 100k` | 19.01 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_window` | `assemble 100k` | 33.58 ms | connections=108332, crossings=0, rows=100000 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_window` | `serialize 100k` | 26.27 ms | payload_bytes=11189204, rows=100000 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `graph_window` | `decode 100k` | 2.15 ms | payload_bytes=11189204 |
| `linux-x86_64` | smoke (N=3) | `1e09a65e` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 536.40 ms | rows=100001 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver linear 100k` | 34.51 ms | connections=99999, merges=0, rows=100000, width=1 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_diff` | `lane_solver merge-heavy 100k` | 22.94 ms | connections=83000, merges=16600, rows=99601, width=4 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `assemble 100k` | 57.94 ms | connections=108332, rows=100000 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `serialize 100k` | 28.20 ms | payload_bytes=52395766, rows=100000 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `graph_window` | `decode 100k` | 137.45 ms | payload_bytes=52395766 |
| `local-macos-aarch64` | full (N=7) | `43f54d7f` | `commit_graph_history` | `window 100k graph-on shipped: one cold walk (read and parse)` | 606.00 ms | rows=100001 |

_Generated by `node scripts/generate-perf-docs.mjs` from `src-tauri/benches/baselines/*.json`. Full methodology, host load, and real-repository / soak harnesses live in [docs/PERFORMANCE.md](PERFORMANCE.md)._
<!-- perf-table:end -->

This is the committed baseline. It was re-seeded on 2026-10-12 from `main` at
`43f54d7f`, in full mode (not `--smoke`).

The machine and toolchain are the same as for the earlier baseline below:
Apple M5 Pro, 18 logical CPUs, macOS 27.0.1, rustc 1.99.0, git 2.56.0.

Load was much lower than in the first run, but it was not idle:
- 6.0–9.6 on 18 CPUs (0.3–0.5x) for every bench except `repo_read`.
- Other sessions' builds pushed load to 21 by the end of the run.
- In that run, `repo_read`'s 1k-file `get_status` rows recorded a min of 22 ms.
  A re-run measured 12.2 ms and then 8.3 ms, so the outlier came from the load
  spike, not from the code.
- `repo_read` was therefore re-run on its own, at load 22.5 (1.2x), and that
  JSON is the one committed.

Every bench JSON carries its own host snapshot.

Against the pre-fix baseline below, the comparator flagged only the intended
work-counter changes and the renamed row:

| row | before (`a92e40fb`) | after (`43f54d7f`) | card |
| --- | --- | --- | --- |
| insights snapshot, git processes | 37 | **21** | ft-c242f35b |
| MCP `tools/call insights`, git processes | 11 | **6** | ft-c242f35b |
| commit details, git processes | 2 | **1** | ft-fa9dbbe1 |
| language stats, git processes | 1 | 2 (adds `check-attr` for linguist attributes) | ft-9cc9813f |
| live-index storm, builds started for 40 ticks | 40 (duty cycle 1.00) | **1 (duty cycle 0.04)** | ft-fa689914 |
| `list_worktrees` | one row, `ScanDepth::Full`, 39 git processes | split: `full` 38, **`listing` 1** | ft-28c58695 |

`command_timings` uses N = 15, and N = 5 for the cold catch-up. Its fixture has
600 files, 61 commits and 18 worktrees, 17 of them dirty. Load was 8.9.

| row | min | p50 | p95 | counters |
| --- | --- | --- | --- | --- |
| insights snapshot | 165.0 ms | 248.8 ms | 270.8 ms | 18 worktrees, 7 facets ok, 21 git processes |
| list_worktrees full | 349.1 ms | 435.7 ms | 489.3 ms | 18 worktrees, 38 git processes |
| list_worktrees listing | 7.3 ms | 23.3 ms | 24.6 ms | 18 worktrees, 1 git process |
| language stats | 17.6 ms | 32.3 ms | 39.3 ms | 600 of 600 files, 8 languages, 2 git processes |
| docs refresh | 387.3 us | 446.1 us | 757.4 us | 75 notes |
| catch_up steady | 34.3 ms | 48.7 ms | 53.6 ms | 0 recorded |
| catch_up cold | 61.0 ms | 69.8 ms | 71.6 ms | 485 recorded, 60 transcripts, 5 reflog entries |
| commit details | 123.8 us | 156.2 us | 205.1 us | 1 parent, 1 git process (repeat views are cache hits) |

Other benches:
- **`live_index`**: duty cycle **0.04**, 1 build started and 39 ticks skipped by
  the cooldown, over 40 ticks.
- **`mcp_protocol`**:
  - `tools/call insights`: min 29.3 ms, 6 git processes.
  - `collision_risk`: min 25.1 ms.
  - `tools/list`: min 341.3 us, 57.7 KB (57,695 bytes; the timing is from the run before the typed-argument change).
- **`repo_read`**, from the re-run at load 22.5:
  - 1k files: clean 8.3 ms, dirty (50) 23.9 ms.
  - 10k files: clean 25.3 ms, dirty (500) 70.8 ms.
- **`graph_diff`**:
  - lane_solver: linear 100k in 34.5 ms, merge-heavy 100k in 22.9 ms.
  - word_diff: 10,000 chars in 356.6 us.
- **`watcher`**: 10,000 events in 13.1 ms.
- **`terminal_pty`**: the cards that change these numbers are terminal cards 11
  and 12. They landed after this baseline was taken (the `hx/lag3-terminal`
  merge), so these numbers are from before them; the baseline has not been
  re-seeded.
  - Flood: 30.5 MB/s, still 1,024 IPC messages per MiB.
  - Echo: 20.8 us idle and 7.6 us beside a flood.
- **`idle_wakeups`**: 2.2/s with no sessions, 12.2/s with 1, 80.8/s with 8 and
  315.4/s with 32. That is still about 9.8 wake-ups per second for each idle
  session, the reader's poll. Card 12, the kqueue reader, is what brings it
  down; it landed after this baseline, which has not been re-measured.
  - **2026-10-15 re-measure with the pollers (`0f0e0b4b`, bench rows added on
    unmodified production code; ft-79394019, Wave 0).** Three runs of N = 3
    windows of 5 s, `ri_interrupt_wkups`, `ri_pkg_idle_wkups` 0 throughout. The
    figure is each run's median of its 3 windows; the harness does not keep
    per-window values, so "min" below is the min of the three runs' medians.
    The host was loaded throughout (load average 38.3 / 21-86 / 67-86 on 18
    cpus, thermal `fair`, pressure `normal`), so absolute wakeups are an upper
    bound on a quiet machine; the floor and the rows moved together.

    | row | run 1 | run 2 | run 3 | min | over the floor |
    | --- | --- | --- | --- | --- | --- |
    | idle 0 sessions (process floor) | 2.40 | 2.40 | 2.40 | 2.40/s | n/a |
    | idle 1 / 8 / 32 sessions | 2.20 | 2.20 | 2.20 | 2.20/s | none (kqueue reader) |
    | idle mailbox | 2.20 | 2.00 | 2.20 | 2.00/s | none |
    | idle 8 / 24 watches | 2.20 / 2.40 | 2.20 / 2.20 | 2.20 / 2.40 | 2.20/s | none |
    | **idle alerts bridge** | 6.99 | 7.00 | 7.19 | **6.99/s** | about +4.6/s, the 200 ms `wait_readable` accept loop (5/s) |
    | idle alerts bridge, after the self-pipe accept loop (`pf/79394019-bridge`) | 2.20 | 2.20 | 2.20 | **2.20/s** | none: the accept loop blocks in `wait_readable_or_woken` and is woken only by a connection or by `stop`/`start`; 6.99/s before. Measured at load average 56.8 / 78.1 / 23.7 on 18 cpus, with the floor at 2.40 and the idle mailbox at 2.20/2.20/2.20 in the same runs |
    | **idle host-load sampler** | 2.80 | 2.80 | 2.80 | **2.80/s** | about +0.4/s, the 2 s tick |
    | workbench `external_changes`, window hidden | see the table below | | | | |
    | workbench `external_changes`, window visible | see the table below | | | | |

    The bridge row binds the listener under a throwaway `HOME` with no
    clients; the sampler row is `sysload::start` with `SamplerOptions::new`
    (`host_load` enabled, 2 s cadence, a full process scan per tick) after
    its first tick has settled. The sampler's 2 s scan adds only about one
    wakeup per tick; the CPU it costs is not what this bench counts. The
    external_changes watcher (1 s visible, 2 s hidden) had no row in wave 0:
    `run` needed a Tauri `AppHandle` with a real `main` window. Its schedule is
    now `external_changes::drive` over an `Env` trait, and
    `external_changes::bench_seam::IdleLoop` runs it on a real clock and a
    private profile with the window as a flag; that is what the rows below
    measure.

    **external_changes cadence, before and after (ft-79394019, wave 1, lane
    B2).** Before is `503761fd` (the seam as a pure refactor: 2 s hidden sleep,
    1 s visible sleep); after is `c0c037eb` (hidden loop blocks on a beacon,
    bounded by the 30 s window check and retention's 10 min clock). Three full
    runs each, N = 3 windows of 5 s, `ri_interrupt_wkups`, `ri_pkg_idle_wkups` 0
    throughout; each cell is that run's median of its 3 windows. Host load
    average (1 min) when each run started: before 142 (taken before its build;
    the bench itself reported 26.7 once running) / 52 / 51, after 81 / 45 / 75
    on 18 cpus (the runs were not alternated one-for-one: before first, after second,
    because each needs its own release build).

    | row | before runs 1 / 2 / 3 | after runs 1 / 2 / 3 | floor in the same runs (0 sessions) |
    | --- | --- | --- | --- |
    | idle external_changes (hidden) | 2.80 / 2.80 / 2.80 | 2.20 / 2.20 / 2.20 | 2.40 / 2.40 / 2.40 before; 2.40 / 2.40 / 2.20 after |
    | idle external_changes (visible) | 3.20 / 3.20 / 3.20 | 3.20 / 3.20 / 3.20 | same |

    Hidden: min 2.80/s down to 2.20/s, from +0.4/s over the floor (the 2 s
    sleep, 0.5/s computed) to none; the row's own round counter (last window of
    each run) went from 3 to 0 per 5 s, as the loop now wakes about twice a
    minute. Visible: unchanged at +0.8/s, the
    1 Hz pass the UX latency contract needs (an external task appears within
    about a second); it is deliberately not slower. One wakeup is 0.2/s at
    this window length, so differences below 0.4/s are one event.

### Pre-fix baseline (`a92e40fb`, loaded host), superseded

This is kept as the record of the numbers before Waves 1 and 2. The committed
JSON is the baseline above.

Machine: Apple M5 Pro (Mac17,8), 18 logical CPUs, 64 GiB, macOS 27.0.1, rustc
1.99.0, git 2.56.0, release profile (`cargo bench`). Library code is main
`a92e40fb` plus the watcher seam; benches at `9789a8e6` with the fixture and
format fixes made afterwards (the JSON says `dirty: true`; they are committed
as `6a24c3b1`, and change no counter or measured path). A `--smoke` run
(N = 3) compared against this full-mode baseline on the same loaded host passed
every counter and failed 3 of 40 time rows (`catch_up steady`, `commit details`,
`docs refresh`, 1.7x to 2.3x): min-of-3 against min-of-15 under load. CI classes
should therefore be seeded from the workflow's own smoke artifact, so the
baseline and the run have the same N.

**The host was not quiet.** Other repositories' builds and agents were running:
the one-minute load average was 43.7 at the start of the run and 24.0 at the end
(2.4x down to 1.3x of 18 CPUs), and was above 300 during the first compile. Every
time below is a loaded-host time; min-of-N is the least inflated statistic but is
still inflated. Treat the *counters* as exact and the *times* as an upper bound
for this machine, and re-seed this class from a quiet run when one is available.
N is the sample count per row (full mode, not `--smoke`).

`graph_diff` (N = 100 word diff, 30 lane solver 10k, 7 lane solver 100k):

| row | min | p50 | p95 | counters |
| --- | --- | --- | --- | --- |
| word_diff 100 chars | 3.83 us | 4.88 us | 9.79 us | 5 / 5 segments, 4 changed |
| word_diff 10,000 chars | 374.6 us | 465.5 us | 560.3 us | 74 / 74 segments (500-token cap) |
| word_diff 60,000 chars | 1.62 us | 2.92 us | 5.21 us | 1 / 1 segment (past the 50,000-byte guard) |
| lane_solver linear 10k | 2.45 ms | 2.89 ms | 3.34 ms | 10,000 rows, 9,999 connections, width 1 |
| lane_solver merge-heavy 10k | 1.88 ms | 2.33 ms | 2.81 ms | 9,997 rows, 8,330 connections, 1,666 merges, width 4 |
| lane_solver linear 100k | 41.07 ms | 43.12 ms | 45.32 ms | 100,000 rows, 99,999 connections |
| lane_solver merge-heavy 100k | 24.83 ms | 25.82 ms | 29.00 ms | 99,601 rows, 83,000 connections, 16,600 merges, width 4 |

`graph_window` (perf1109-graph-blame-reads; N = 7, load average 16.2 on 18
cores, generated 12-commit merge cycle with ~55-character subjects, no
repository; `assemble` includes cloning the input commits, as the command
moves them, so it slightly overstates the solve):

| row | min | p50 | p95 | counters |
| --- | --- | --- | --- | --- |
| assemble 5k | 2.15 ms | 2.69 ms | 2.90 ms | 5,000 rows, 5,415 connections |
| assemble 30k | 15.23 ms | 16.56 ms | 17.77 ms | 30,000 rows |
| assemble 100k | 57.94 ms | 65.20 ms | 71.10 ms | 100,000 rows, 108,332 connections |
| serialize 100k | 28.20 ms | 31.08 ms | 32.86 ms | 52,395,741 payload bytes (about 524 B per row) |
| decode 100k (`serde_json::Value`, a stand-in for `JSON.parse`) | 137.45 ms | 147.57 ms | 157.86 ms | same bytes |
| serialize 5k / 30k | 1.34 / 8.51 ms | | | 2.6 MB / 15.7 MB |
| unchanged payload serialize | 4.21 us | 5.08 us | 8.83 us | 208 payload bytes |

The last row serializes a hand-built `unchanged` struct and nothing else: its
208 bytes are the size of the answer on the wire, but its 4 us is not the cost
of an unchanged reload. A real hit still stats every ref file and runs the
HEAD, ref-decoration, default-branch and hidden-ref probes before it can
answer; the real hit and the stale-token reload, whose probes now run before
the history walk instead of beside it, are timed in the `graph_hit_path` table
below. The token is also
refused once it is older than the ref cache's 60 s TTL (the stamp cannot see
files pulled in by `include.path`), so a reload after a minute is a full one.

`graph_hit_path` (perf1109-graph-blame-reads): the real command
(`cmd_get_commit_graph` plus the JSON the IPC layer writes) with and without a
revision token, on `main` plus 20 branches of empty commits, 6,000 commits with
the default 5,000-row window and 100,000 commits with a 30,000-row window. 23
rounds, the first 2 discarded, n = 21; the arm that goes first alternates by
round parity; each cold arm reads its own fresh APFS clone (a path the process
has never read); each warm pair starts from one untimed read. Load average 8.4
at the start and 11.5 at the end (18 cores, both below 30). `old` is the
command with no token, which is the previous path plus one stamp read and one
token hash (the merge-base build has no token argument and cannot be called
from the bench); `new-hit` is the unchanged answer; `new-stale` is a
well-formed token that names nothing real; `new-moved` is the genuine token the
same repository issued before one ref moved by one commit (4 s earlier, so the
stamp has settled). Times in ms; the paired difference is second minus first;
git processes come from an untimed trace2 pass. These are the numbers after the
fix below. A first run of the same bench before the fix measured the cold
stale-token reload at +53 ms (5k) and +118 ms (30k), and a second run's
moved-ref null pair was biased (the second-prepared clone always went to one
arm, 16 of 21 rounds), so it was thrown away and the harness counterbalanced.

| pair (window) | first arm: median / min / max | second arm: median / min / max | paired diff median [IQR] | second faster | git processes (first / second) |
| --- | --- | --- | --- | --- | --- |
| warm null, old vs old (5k) | 4.75 / 3.84 / 5.98 | 4.69 / 3.80 / 6.30 | +0.06 [-0.05, 0.14] | 9/21 | 0 / 0 |
| warm, old vs new-hit (5k) | 4.79 / 3.81 / 10.57 | 1.15 / 0.69 / 4.37 | -3.66 [-3.85, -3.40] | 21/21 | 0 / 0 |
| cold null, old vs old (5k) | 130.11 / 101.95 / 173.23 | 130.37 / 103.51 / 150.89 | +0.35 [-9.62, 3.90] | 10/21 | 11 / 11 |
| cold, old vs new-stale (5k) | 133.35 / 120.37 / 206.68 | 130.53 / 118.59 / 147.93 | -1.04 [-13.58, 8.20] | 12/21 | 11 / 11 |
| moved null, old vs old (5k) | 101.55 / 85.51 / 159.35 | 103.16 / 94.29 / 122.12 | -0.41 [-5.63, 2.95] | 13/21 | |
| one ref moved, old vs new-moved (5k) | 103.98 / 82.78 / 128.50 | 104.23 / 88.03 / 160.01 | -1.02 [-5.71, 3.28] | 12/21 | |
| warm null, old vs old (30k) | 26.44 / 21.94 / 31.74 | 25.51 / 22.28 / 37.41 | +0.28 [-0.33, 0.61] | 7/21 | 0 / 0 |
| warm, old vs new-hit (30k) | 25.19 / 22.08 / 37.83 | 1.11 / 0.78 / 1.72 | -24.06 [-26.56, -22.03] | 21/21 | 0 / 0 |
| cold null, old vs old (30k) | 1802.66 / 1622.58 / 2143.66 | 1805.21 / 1626.35 / 2192.85 | -10.23 [-21.13, 45.91] | 11/21 | 16 / 16 |
| cold, old vs new-stale (30k) | 1845.16 / 1581.91 / 2104.27 | 1730.51 / 1598.72 / 2120.15 | -31.93 [-105.80, 9.02] | 13/21 | 16 / 16 |
| moved null, old vs old (30k) | 1644.62 / 1521.41 / 2020.79 | 1668.69 / 1535.05 / 2061.33 | +5.90 [-45.85, 41.18] | 10/21 | |
| one ref moved, old vs new-moved (30k) | 1655.00 / 1539.31 / 2074.76 | 1641.83 / 1557.01 / 2008.49 | -11.44 [-71.26, 34.98] | 11/21 | |

Git child CPU (median) was 0 in every warm arm (no git process ran) and within
a few percent between the two arms of every cold and moved pair. All six null
pairs are valid (median within half the IQR of its own paired differences), so
the noise floor is about 0.1 ms warm at 5k and 0.5 ms at 30k, about 7 ms cold
and 4 ms moved at 5k, and about 34 ms cold and 44 ms moved at 30k. Where a
cold reload's time goes, cold, n = 21 (probes alone, then walk alone, each on
its own fresh clone): 127 / 58 ms at 5k and 122 / 1931 ms at 30k.

Reading it. **Faster:** a warm unchanged reload, 4.8 to 1.15 ms at 5,000 rows
(3.7 ms faster) and 25.2 to 1.11 ms at 30,000 (24.1 ms faster), in 21 of 21
rounds, far outside the noise; none of it is git (both arms spawn nothing, the
old warm path being answered from the ref cache), so the saving is the cached
walk text, the lane solve and the serialization. **Not slower, not faster:** a
cold reload with a stale token and a reload after one ref moved by one commit
are level with no token (differences of -1 and -1 ms at 5k, -32 and -11 ms at
30k, each inside its null pair's spread, 11 to 13 of 21 rounds); the earlier
+53 ms (5k) and +118 ms (30k) are gone. The cause was that any request
carrying a token waited for the four probes before starting its walk, so a
stale one paid the probes and the walk in series where no token overlaps them,
a cost equal to the smaller of the two (probes 122 to 127 ms, walk 58 ms at 5k
and 1,931 ms at 30k). A token that cannot hold (another view, another stamp,
expired) now starts the walk at once, decided by one comparison of the stamp
already read. A token that does hold (same view and stamp) still waits for the
probes to compare tip content, and if the content then differs the walk runs
after them: that rare case still pays the series cost and is not measured. A
reload after a ref moved is still a full re-read, about 100 ms at 5k and
1.65 s at 30k, of which the probes are 122 to 127 ms and, at 5k, more than the
walk itself. **Recommendation, not built:** at 30k and above the walk is the
cost (1.9 s), and a window can be patched after a one-commit ref move by
walking only `old-tips..new-tips` and re-solving lanes over the spliced rows,
which would take the reload to about the probes; at 5k the probes (the
for-each-ref, HEAD, default-branch and hidden-ref reads) are the larger cost,
and speeding them up, or sharing one ref listing between them, would pay more
than patching. There is no read-ahead on this branch, so scrolling to an older
window is the `old` path and is not a separate arm. Only the first window of
one view carries a token, and only while the stamp has settled (3 s after the
last ref write).

So the audit's 45-60 MB estimate for a 100k-row reload holds (52.4 MB on this
fixture) and the lane solve is tens of milliseconds, so on the payload side the
cost of a reload that changed nothing is bytes and decode rather than the
solve; the `graph_window` rows alone do not say what the token answer saves
against what its probes cost, which is what the `graph_hit_path` table above
measures. A real repository's subjects and lane width move the byte counts.

`watcher` (N = 60): `record_event_signal` over 10,000 events: min 15.14 ms, p50
18.21 ms, p95 20.17 ms; 549k events/s at p50-ish (metric); 7,000 admitted, 3,000
dropped, 64 paths recorded (the window's bound; `truncated`), 3 change classes.

`repo_read` (N = 15):

| row | min | p50 | p95 | rows | git processes |
| --- | --- | --- | --- | --- | --- |
| get_status 1k files clean | 11.63 ms | 14.54 ms | 31.51 ms | 0 | 1 |
| get_status 1k files dirty (50) | 34.12 ms | 49.69 ms | 67.98 ms | 50 | 2 |
| get_status 10k files clean | 31.22 ms | 36.52 ms | 42.20 ms | 0 | 1 |
| get_status 10k files dirty (500) | 96.64 ms | 110.10 ms | 145.72 ms | 500 | 2 |

Opening and saving a file (ft-f16fad35), `repo_read` rows added in the same
bench. One text file in a clean 10-file repository; the save alternates two
same-size texts so the publish is real. Three interleaved A/B pairs (before,
after, before, ...) of N = 15 each, min over the three, on the shipped build
(integration head c13d0af8, with the per-block lane mixing and the `as_chunks`
loop), host load 6.5 to 21.9 on 18 CPUs. "Before" is the release bench binary
built without the base token; "after" adds the base token a save is judged
against: one digest pass over the bytes `get_file_blob` reads, and one over the
bytes the save's entry transaction reads. The `get_file_blob` gap held in every
pair (1 MB: 0.966/1.239, 0.966/1.251, 1.117/1.235 ms; 8 MB: 7.64/9.22,
7.64/9.20, 8.46/9.62 ms), while the save rows moved in both directions.

| row | before (min) | after (min) | change |
| --- | --- | --- | --- |
| get_file_blob 1 KB | 129.9 us | 134.6 us | +3.6% |
| get_file_blob 1 MB | 0.966 ms | 1.235 ms | +27.9% |
| get_file_blob 8 MB | 7.64 ms | 9.20 ms | +20.4% |
| save_edited_text 1 KB | 7.63 ms | 6.97 ms | within run-to-run spread |
| save_edited_text 1 MB | 8.74 ms | 8.58 ms | -1.9% |
| save_edited_text 8 MB | 18.40 ms | 17.87 ms | within run-to-run spread |

An earlier build without the per-block lane mixing measured +14% / +10%; the
mixing that closes the same-lane collision (see `digest` in
`diff/conflict_fs.rs`) costs the difference.
The cost applies only to the editor open (`cmd_get_file_blob`, whose base names
the bytes the user saw). View-only reads (`get_file_content`, the code graph's
file text) use `get_file_blob_view` and skip the digest pass.

The diff viewer's image reads pass `withDigest: false` to `cmd_get_file_blob`
and take the `get_file_blob_view` path. `repo_read` carries a
`get_file_blob_view` row beside each `get_file_blob` row (2026-10-18, load
average 25.9 on 18 CPUs, 15 samples, min): 1 MB 1.22 ms to 1.08 ms, 8 MB
9.47 ms to 8.09 ms, 1 KB 146 us to 79 us. The digest is gone from that path.
Single run, not interleaved A/B, on a loaded host.

The open path is over the 5% budget at 1 MB and 8 MB, and that is accepted as
the cost of correctness. Without a base, a save writes the whole draft over
whatever an agent or `git pull` put on disk while the file was open, with no
prompt (D-frontend-03); with one, the backend refuses it. The base is a digest
of the bytes and has to be computed from the bytes the open read, because the
editor's textarea returns LF text while the save re-adds CRLF, so only the
backend can say what is on disk; a stat (mtime and size) misses a same-size
rewrite inside one timestamp tick and reports a conflict for a bare `touch`.
The remaining cost is one pass over memory already read, about 1.6 ms per 8 MiB
(roughly 5 GB/s), once per file opened in the editor. It is bounded by `MAX_FILE_BYTES` (8 MiB). The first digest,
FNV-1a, cost +130% (7.58 ms to 17.5 ms at 8 MiB) because its multiply is a
serial chain per byte; the shipped digest takes four lanes a word at a time.
It is an accidental-change detector, not collision-resistant against a crafted
input (see `digest` in `diff/conflict_fs.rs`).

Ledger redactor (ft-1de1ff48), `repo_read` rows `redact::text 4 fields`, `7
fields` and `transcript edit` (2,000 redactions per sample; the transcript edit
is the object path plus the 4-field `detail_json`), and `transcript_pass`. Five
interleaved A/B pairs (base, new, base, ...) of the release bench binary in
`--smoke` mode (3 samples per row per run), so N = 15 per side, min over all
15, host load 38 to 95 on 18 CPUs (so the absolute times are inflated; the
ratio held in every pair). "Base" is `1b3175dd` (the bench row added to the
unmodified redactor); "new" parses each string once, gates the 15-pattern
contextual chain with one `RegexSet`, and copies on write through the chain and
the vendor-token pass.

| row | base (min) | new (min) | change |
| --- | --- | --- | --- |
| redact::text 4 fields | 32.17 ms (16.1 us/call) | 23.70 ms (11.9 us/call) | -26% |
| redact::text 7 fields | 60.17 ms (30.1 us/call) | 42.72 ms (21.4 us/call) | -29% |
| redact::text transcript edit | 38.94 ms (9.7 us/call) | 28.17 ms (7.0 us/call) | -28% |
| transcript_pass 100k lines | 4.376 s | 3.606 s | -18% |
| transcript_pass 10k cwds | 441.3 ms | 360.7 ms | -18% |
| transcript_pass 10k departed cwds | 497.4 ms | 403.9 ms | -19% |

This is about a quarter off, not an order of magnitude: the remaining cost is
dominated by dc-redact's per-segment `contains_secret` (its own pattern set,
vendored, not editable here) and by the one failed JSON parse per leaf. The
vendor-token skip is exact (`!contains_secret(segment)` implies
`redact_secrets(segment) == segment` for a segment with no whitespace; see the
property test `a_segment_dc_redact_does_not_detect_is_returned_unchanged`), so
a cheaper pre-filter has to come from dc-redact itself.

`command_timings` (N = 15, cold N = 5; 600 files, 61 commits, 18 worktrees, 17
dirty):

| row | min | p50 | p95 | counters |
| --- | --- | --- | --- | --- |
| insights snapshot | 485.0 ms | 547.2 ms | 613.6 ms | 18 worktrees, 7 facets ok, 37 git processes |
| list_worktrees | 541.6 ms | 579.7 ms | 642.0 ms | 18 worktrees, 39 git processes |
| language stats | 55.4 ms | 75.7 ms | 86.2 ms | 600 of 600 files, 8 languages, 1 git process |
| docs refresh | 11.4 ms | 20.4 ms | 23.1 ms | 75 notes |
| catch_up steady | 35.8 ms | 69.7 ms | 86.6 ms | 0 recorded, 0 transcripts (watermark) |
| catch_up cold | 76.2 ms | 97.5 ms | 112.1 ms | 485 recorded, 60 transcripts, 5 reflog entries |
| commit details | 16.1 ms | 40.8 ms | 50.4 ms | 1 parent, 2 git processes |

`mcp_protocol` (N = 200 protocol rows, 30 work rows): `tools/list` min 349.8 us
(57.7 KB, 57,695 bytes; the timings on this line are from the run before the
typed-argument change, the sizes are after it), `server/discover` 3.3 us, `resources/read server/manifest` 605.8 us
(122.8 KB), validation 0.4 to 0.8 us; `gitpulse_status` min 69.3 ms,
`collision_risk` 36.0 ms, `insights` 118.8 ms with 11 git processes and 7 facets
ok. `tools/list` is 339x cheaper than one insights call.

`terminal_pty` (N = 9, not time-gated): 16 MiB flood in min 548.7 ms, **25.6
MB/s**, **1,024 IPC messages per MiB** (16,384 for the flood; one message per
1 KiB read); keystroke echo p50 of a 12-key sample **29.0 us idle** (min) and
**15.2 us beside a flood** in another session (2.5 MiB flowing during the
keystrokes), worst key 0.05 ms: a flood in one session did not delay another
session's echo on this host.

`idle_wakeups` (N = 3 windows of 5 s, not time-gated), `ri_interrupt_wkups`:
**2.2/s with no sessions, 12.2/s with 1, 80.9/s with 8, 317.0/s with 32: about
9.8 wakeups per second per idle session** (the reader's poll). `ri_pkg_idle_wkups`
read 0 throughout.

`live_index` (N = 3 storms of 40 ticks, 250 ms apart, stub build 300 ms): **duty
cycle 1.00, 40 builds started for 40 ticks**, 40 status probes. On main, every
`repo-changed` tick of a storm starts a build, so the indexer is busy for the
whole storm. This is the figure the live-index governor (lane
`hx/lag1-live-index`) should bring down; the bench goes through the public
`devmap::live::maybe_refresh` only.

`worktree_teardown` (N = 5, one fresh worktree per sample holding 100 000
ignored files, 1000 directories of 100 hard links of one 512 B file): before
any lock split, **`remove_worktree` holds the repository mutation lock for
4.38 s (min), and a `lock_worktree` issued 2 ms into it waited for the whole
removal** (`contender_wait_ns` about 4.66 s, median). `merge_and_teardown` takes
4.30 s in all against 0.12 s with no entries, so the entries are about 97% of
it; 22 git processes in the merge path, 4 in the plain removal. The decision
rule (more than about 50 ms under the lock at 100k) called for the rename-aside
split.

After the split (the lock is held across the rename and the record removal;
the files are deleted once it is released), the row is timed to the moment the
lock is released: **13.5 ms (min, N = 5) at 100k entries**, a `lock_worktree`
issued mid-teardown waiting 22 ms (median), and the deletion itself, 3.66 s
(`delete_ns`, median), now outside the lock. `merge_and_teardown` total is
3.74 s against 0.11 s for the control: the merge path still waits for the
deletion before it returns (the hooks run after it), it just no longer blocks
the repository's other mutations while it does.

## 2026-10-13: `git status` against user-enabled `core.untrackedCache` / `core.fsmonitor` (spike ft-7450105d)

Question: is there a case for a Health hint that tells a user how to turn these
two git features on? **Owner decision, unchanged by this spike:** Waylode never
writes repo config and never passes `-c core.untrackedCache` or
`-c core.fsmonitor`. (The later exceptions, the tuning apply, the two extensions
git sets itself when it makes a worktree, and `core.hooksPath` when someone runs
`waylode-hook install-pre-push`, are listed at the top of
`tests/git_config_posture.rs`.) Two reasons stand independent of the numbers:

* every git child runs with `GIT_OPTIONAL_LOCKS=0` (`engine/process/env.rs` and `engine/git_cli.rs`), which
  stops `git status` from refreshing the index, and the untracked cache is a
  feature of the index, so `-c core.untrackedCache=true` could neither help nor
  persist;
* `-c core.fsmonitor=true` starts a long-lived `git fsmonitor--daemon` per
  repository that procguard and the spawn gate do not own, and that outlives
  Waylode.

`storage/mod.rs` passes `core.fsmonitor=false` on `ls-files`, so a read there
cannot start the daemon. `tests/git_config_posture.rs` scans the production
source and fails on any `git config` write argv, and on any
`core.untrackedCache` / `core.fsmonitor` that is not `=false`.

### How it was measured

`node scripts/bench-git-status-config.mjs --repo <source> [--synthetic <files>]
[--untracked <n>] [--rounds <n>] [--json <file>]`. Each source is cloned four
times into `tmp/` (default, untrackedCache, fsmonitor, both) and the user's
configuration is applied to the clone with `git config --local`; the source repo
is never touched. `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`
keep the default variant default. Per round every variant runs once, the order
rotated; the figure is min-of-N (and p50) of the warm rounds, after two plain
`git status` runs (the user's own, which populate the cache and start the
daemon). Two invocations: **gitpulse** (`STATUS_ARGV` with
`GIT_OPTIONAL_LOCKS=0`, what Waylode runs) and **plain** (a terminal). Cold is
the first GitPulse-style status after configuring, with the OS page cache not
dropped, so it is indicative only. Every clone's daemon is stopped with `git
fsmonitor--daemon stop` before its directory is removed, on normal exit and on
SIGINT / SIGTERM; the script counts the daemons it started by the IPC socket
each holds open under its own clones, and fails if any outlives the run
(**leaked after cleanup: 0** in every run below).

Host: macOS arm64, 18 cpus, git 2.56.0, **loaded** (load average 10 to 44 at the
start of the runs; other agent sessions were building). Min-of-N and the
interleaving are the mitigation; read ratios, not single milliseconds. Sources:
this repository (2,798 tracked files), DevCouncil (6,220) and Manvi (977) as
read-only clone sources, plus **synthetic** repositories (flat `src/pkgNNNN/`
trees of one-line files) standing in for repositories too large to keep around.

### Result: warm `git status`, min of N, Waylode invocation

| repository | tracked | default | untrackedCache | fsmonitor | both |
| --- | --- | --- | --- | --- | --- |
| Manvi | 977 | 9.6 ms | 9.0 (0.94x) | 11.6 (**1.21x**) | 10.2 (1.07x) |
| Waylode | 2,798 | 13.2 ms | 13.2 (1.00x) | 18.2 (**1.38x**) | 13.8 (1.05x) |
| DevCouncil | 6,220 | 22.1 ms | 21.7 (0.98x) | 20.1 (0.91x) | 19.5 (0.88x) |
| synthetic | 40,000 | 49 to 51 ms | 48.9 to 52.0 (1.00 to 1.02x) | 27.8 to 39.0 (**0.55 to 0.80x**) | 29.0 to 30.9 (0.59 to 0.63x) |
| synthetic | 100,000 | 115.1 ms | 113.3 (0.98x) | 64.6 (**0.56x**) | 65.1 (0.57x) |

(The 40,000-file row spans three runs, with and without 3,000 extra untracked
files; the 6,220 / 2,798 / 977 rows are from the 15-round run. The plain
invocation gives the same picture: fsmonitor 1.29x slower at 977 files, 1.73x at
2,798, 0.91x at 6,220, 0.49 to 0.63x at 40,000 and above.) The untracked cache
was verified to be in effect (the `UNTR` extension is present in the index of
the two variants that enable it) and made no measurable difference at any size
here, with or without 3,000 untracked files, in either invocation.
**Both invocations passed `-u` (all untracked files).** The 2026-11-06 section
below ("Untracked cache, corrected twice") measured the same cache with the
default untracked mode and found it about a quarter to a third faster there, and
found that `-u` is what removes the gain; a re-run of this script on 2026-11-06
reproduced the 1.00x here. The two agree: the cache does not help the
invocation Waylode itself uses.

Daemon cost, per repository with the daemon on: **one extra process, about 8 MB
resident, about 0.02 s of CPU over the whole run, 0.0 idle wakeups per second
sampled with `top` on a quiet tree** (low confidence: `top`'s IDLEW column, not
`ri_interrupt_wkups`, and a quiet tree is the best case; a build that writes
continuously costs the daemon one event per write).

### Decision

* **No Health hint is shipped.** `core.fsmonitor` only pays above roughly 10k
  tracked files (parity at 6k, 20 to 45 percent faster at 40k, 44 percent at
  100k), and it **costs 20 to 40 percent more** on the 1k to 3k-file repositories
  that are the common case, because every status then waits on a round trip to the
  daemon. The absolute saving at the top of the range, 20 to 50 ms per status,
  is on a background read. `core.untrackedCache` showed no effect on these `-u` invocations, and under
  `GIT_OPTIONAL_LOCKS=0` Waylode's own status cannot refresh it.
* **If a hint is ever added**, it is for `core.fsmonitor` only, shown only when
  the repository has at least 40,000 tracked files, `core.fsmonitor` is unset,
  and git is new enough to ship the built-in daemon; it shows the `git config`
  command for the user to run themselves and writes nothing. Never for
  `core.untrackedCache`.
* **Self-echo (cookie write) risk is covered, not eliminated.** With the daemon
  on, every `git status` writes a cookie under `.git/fsmonitor--daemon/cookies`.
  The watcher classifies those writes (and a linked worktree's) as noise
  (`watcher/mod.rs`, tests `fsmonitor_daemon_writes_are_noise_but_lookalikes_are_not`,
  `a_linked_worktrees_fsmonitor_writes_are_noise_to_the_main_worktree`,
  `a_status_read_under_fsmonitor_does_not_announce_itself`), so enabling it does
  not create a refresh loop; the daemon process itself is the user's to manage,
  and `git fsmonitor--daemon stop` is the only thing that ends it.
* **Not measured:** installed-app behaviour (the app's own status is spawn-gated
  and admission-controlled); Linux and Windows (the built-in daemon differs);
  repositories with very large ignored trees (where the untracked cache is
  documented to help, and which the synthetic fixtures do not model); the page
  cache is never dropped, so "cold" is indicative only.

## 2026-10-13: the pulse walk no longer verifies signatures (ft-9cfa4e7403d33c0e25e752db97175af9)

`%G?` runs the user's signing program for every signed commit it prints. The
pulse walk carried it, so its cost was the number of signed commits times the
verifier (10 s for one PGP commit, measured). The walk now reads whether each
commit carries a signature from the commit objects and starts no verifier; the
selected commit is verified alone by `cmd_verify_commit_signature` (30 s limit,
cached for 60 s against the config files, every file the config includes, the
allowed-signers and revocation files and the keyring, and coalesced so two
selects of one commit start one signing program). Commit details keep
`git_processes = 1`.

### How the walk reads signatures

Git has no placeholder for "is signed" that does not also verify, so the header
is read from the object. A first version fed the log's ids to one
`git cat-file --batch` after the log; that put a whole extra process on the
critical path (the adversarial pass measured +31 to +34 ms, about +90%, on the unsigned 5,000-commit walk). The walk now runs
`git rev-list --header` over the same refs **beside** the log, on its own
thread under the caller's admission class, and parses its stream as it arrives
(`ProcessObserver::drains_stdout`: each chunk is dropped once the parser has
seen it, the byte cap still counts it). Per commit only the id and the
signature kind are kept; per record only the id line and the header run the
classifier reads (256 KiB at most). `--pretty=raw` would skip `--use-mailmap`,
so the log keeps its own format. A commit the stream does not hold (output cut
at its 32 MiB budget, git failed or timed out, refs moved between the two
reads) is `unknown`, never `none`.

### A/B

Release builds, `command_timings` rows, N = 5, min-of-N, on a loaded host (load
15 to 33 on 18 CPUs; absolute times are inflated, ratios are the figure). A is
the base commit `8026dd7e` with the same bench file
(`GITPULSE_BENCH_ALLOW_VERIFIER=1`, which the bench otherwise refuses without,
because a walk that starts the signing program at all would be timed as the
verifier). B is this change. Runs were B, A, B, A (columns are run 1 / run 2).

| row | A min | B min | B vs A (min of both runs) | verifier calls A / B | git processes A / B |
| --- | --- | --- | --- | --- | --- |
| pulse unsigned 500 | 7.82 / 9.49 ms | 10.96 / 10.91 ms | +3.1 ms (+40%) | 0 / 0 | 1 / 2 |
| pulse unsigned 5,000 | 28.16 / 29.26 ms | 32.46 / 29.50 ms | +1.3 ms (+4.8%) | 0 / 0 | 1 / 2 |
| pulse unsigned 25,000 | 119.74 / 132.26 ms | 120.62 / 118.21 ms | -1.5 ms (-1.3%) | 0 / 0 | 1 / 2 |
| pulse signed 0 | 25.13 / 31.21 ms | 25.57 / 41.75 ms | +0.4 ms (+1.8%) | 0 / 0 | 1 / 2 |
| pulse signed 50 | 2.06 / 2.20 s | 29.43 / 32.04 ms | 70x faster | 50 / 0 | 1 / 2 |
| pulse signed 500 | 21.06 / 22.72 s | 28.15 / 46.84 ms | 750x faster | 500 / 0 | 1 / 2 |

A grows with the signed count (about 40 ms per signed commit with the 20 ms
stand-in verifier, process start-up included); B does not depend on it.
`commit details` is unchanged (A 139 / 129 us, B 175 / 135 us, 1 process each,
loaded-host noise).

**The unsigned rows are within 5% of A at 5,000 and 25,000 commits and at 0
signed, and not at 500.** The 500-commit walk takes 8 ms, and the extra
`rev-list` child costs about 3 ms of process start-up and gate admission that
the walk cannot hide behind a log that short (+3.1 ms, +40%). Above 5,000
commits the log is long enough to cover it. It is a fixed cost per walk, not a
per-commit one (5,000 commits: +1.3 ms; 25,000: none), it is paid concurrently
with the log rather than after it, and removing it means not reading signatures
at all, which the Signed card needs. Accepted. (The first version, a batch read
after the log, was measured at +31 to +34 ms at 5,000 commits by the adversarial pass.)

### Memory

`peak_rss_mb` is this process's high-water mark, so it is read from
`GITPULSE_BENCH_ONLY="pulse unsigned 25000"` runs that did nothing else
(a 500-commit row in the same harness peaks at 12.3 to 13.1 MB, the harness
baseline). 25,000 commits, two runs each: A 76.1 / 70.3 MB, B 70.7 / 78.0 MB.
B is within the run-to-run spread of A. The parser keeps an id and a kind per
commit and one bounded record, and a test feeds it 16 MiB of message and
asserts the record buffer stays under 257 KiB; the earlier version that
buffered the whole `rev-list --header` text was measured at about 87 MB against 46 MB for A by the adversarial pass (not re-measured here)
in that harness. The figure includes the harness's own fixture (the import stream, the
count pass), which is why it is far above the 12 MB baseline for both builds;
git's own memory is not in it.

### DORA

`--since-as-filter` walks past the first old committer date instead of stopping
there, so the scan reads commits plain `--since` skipped. **On a dormant
repository the filter walks the whole history to find nothing:** with an empty
window and 25,000 commits the adversarial pass measured about 60 ms where plain `--since` costs
about 10 ms. That is bounded by the 60 s DORA deadline and by the history size,
and is the price of not losing the in-window commits behind one inverted date.
On git older than 2.37 the scan is count-bounded (`-n cap+1`, window applied
here); a row past the cap is reported as a possibly cut window, because without
a date bound nothing says the window does not continue behind it, and the
window's true size is not claimed.

## 2026-10-15: hub rename stages in one batch (ft-434d7befe170abdb85cb4e91264d9e6e)

Renaming a note that 5,000 notes link to ran one `git add` per rewritten file
(`GitWriter::stage_file`, about 16 ms each) and one `guard_file` policy call per
file. Staging is now one `git add --pathspec-from-file=-` per 2,500 files
(`GitWriter::stage_files_attributed`, which reuses `change_index_with`), and the
rewrites are judged together (`harness::guard_files`).

### Measured

`docs_rename_benchmark` row `target=hub`, 5,000-note corpus, 5,000 rewrites,
release build, **min of 3** end to end (`rename_doc`, gate `|_| Ok(())`), on a
host with other agents building and testing at the same time. Same benchmark
body for both rows (only the hub run count and a `runs=` column were added).

| build | `rename_end_to_end_ms` (hub) | `git add` processes |
| --- | --- | --- |
| before (`0f0e0b4b`) | 150,106 | 5,000 |
| after | 44,642 | 2 |

The leaf row (1 rewrite, min of 7) is unchanged within noise: 131.5 ms before,
152.1 ms after.

### What the policy calls cost (counting gate)

The rows above ran with a gate of `|_| Ok(())`, which says nothing about the
per-file policy cost. `docs_rename_benchmark` now runs the rename through a
counting gate (`counting_gate_rename`, `docs/rename_tests.rs`) that makes the
calls `commands::knowledge::docs_rename_guarded` makes (the move, the source
delete, the destination write, then every other rewritten note through the
fan-out `harness::guard_files` uses, `judge_in_order`) and counts and times
each one. A simulated per-call latency is slept inside every call to stand in
for the sidecar round trip. **The latency is a stand-in, not a measurement of
the sidecar**, and the gate does not do the real scope lookup or IPC; it
measures the call count, the fan-out and what that fan-out buys.

Release build, 5,000-note corpus, hub target, **min of 5**, the four arms run
interleaved in each round, on a host with other agents building at load (the
hub rename takes 84 to 101 s here against 44.6 s above, so read the shares, not
the absolute rename times):

| latency per call | workers | policy calls | files judged | gate wall (ms) | sum of call times (ms) | rename (ms) | gate share |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 0 ms | 1 | 5,002 | 5,001 | 0.56 | 0.19 | 97,315 | 0.0% |
| 0 ms | 8 | 5,002 | 5,001 | 2.00 | 6.62 | 92,792 | 0.0% |
| 2 ms | 1 | 5,002 | 5,001 | 18,635 | 18,622 | 101,509 | 18.4% |
| 2 ms | 8 | 5,002 | 5,001 | 2,401 | 19,109 | 83,781 | 2.9% |

- One rename is 5,002 policy calls: the `git mv` line, the source delete, the
  destination write, and 4,999 rewritten notes (the moved note's own rewrite is
  judged as the destination). 5,001 distinct files, each once; the bench
  asserts no file is judged twice.
- With a free gate the policy is nothing (0.0% of the rename). With 2 ms a call
  one worker costs 18.6 s (18.4% of the rename); the production 8 workers cost
  2.4 s (2.9%), a **7.76x** shorter gate (the bench asserts it beats one worker
  within `coverage_relaxed`). What `GUARD_FILES_CONCURRENCY` buys is therefore
  about 16 s per hub rename at 2 ms a call, and it scales with the sidecar's
  real latency, which this bench does not know.
- Leaf target (no linking notes): 3 calls, 2 files; at 2 ms the gate is 7.6 ms
  with 1 worker and 24 ms with 8 (the workers do not overlap anything there and
  the spawn plus scheduling noise dominates). No speed claim is made for it and
  the bench asserts none.
- Not measured: the real sidecar's round-trip latency, the scope lookup, and
  the ledger recording `guard_files` does per verdict. (Measured below.)

### The real sidecar round trip (2026-10-16, base b91c79fc)

`docs_rename_live_sidecar_benchmark` (rename_tests.rs, `#[ignore]`d) runs the
same 5,000-note hub through the real policy path against a live `manvi serve`
sidecar: `harness::guard_file` for the source and destination, then
`guard_files`' production walk (scope once, judge, record in the ledger, gate)
at 8 workers and at 1. It reaches the real path through two `#[cfg(test)]`
hooks in harness/mod.rs (`guard_files_with_workers_for_bench`,
`time_file_checks_for_bench`); no production code changed. The sidecar runs
under the test build's hermetic HOME. The `git mv` line is not judged in the
live arms (4,999 rewrites plus 2 = 5,001 calls against the simulated arms'
5,002). Release build, **min of 5**, six arms interleaved and rotated each
round.

- manvi: `~/.local/bin/manvi`, v0.1.0, revision
  142fd8f67f2ca470decbd65b8d9387c472258820 (clean). First call (spawn plus
  call) 34.9 ms, excluded from the figures.
- Host load: load average 19.8 on 18 cores at the start, 12.2 at the end, other
  agents building throughout. Absolute rename times (39 to 48 s) are noisy;
  read the shares.

| arm | calls | per-call p50 | p95 | max | gate wall (min) | rename (best run) | gate share |
| --- | --- | --- | --- | --- | --- | --- | --- |
| no-op gate (0 ms, 8 workers): harness overhead | 4,999 | n/a | n/a | n/a | 1.5 ms | 41,485 ms | 0.0% |
| simulated 2 ms, 8 workers (control) | 4,999 | 2 ms (slept) | n/a | n/a | 1,526 ms | 48,101 ms | 3.2% |
| live, 8 workers, full gate incl. ledger | 4,999 | n/a | n/a | n/a | 1,162 ms | 39,082 ms | 3.0% |
| live, 1 worker, full gate incl. ledger | 4,999 | n/a | n/a | n/a | 1,770 ms | 43,080 ms | 5.0% |
| live calls only (no ledger, no rename), 1 worker | 4,999 | 0.18 ms | 0.39 ms | 0.95 ms | 1,133 ms | n/a | n/a |
| live calls only, 8 workers | 4,999 | 1.14 ms | 1.66 ms | 53.8 ms | 807 ms | n/a | n/a |

Per-call figures are the min over the 5 rounds of each statistic. The worst
single round for the 1-worker arm had p50 0.45 ms, p95 0.84 ms, max 8.8 ms; for
8 workers p50 2.14 ms, p95 3.49 ms, max 108 ms (queueing behind one sidecar).

- The real round trip is **about 0.2 to 0.5 ms** (p50, one call in flight),
  an order of magnitude under the 2 ms stand-in and far under the 10 to 20 ms
  that would justify a new op. The harness's own overhead is 1.5 ms for the
  whole walk, so the figures above are the sidecar, not the test.
- The whole gate, with scope lookup and a ledger record per verdict, is 1.2 s
  with 8 workers and 1.8 s with 1: **3.0% and 5.0%** of a hub rename, and the
  rename is dominated by the durable writes in the next section.
- 8 workers overlap only about 1.5x on the calls alone (807 ms against
  1,133 ms) and per-call latency rises to about 1.1 ms: the sidecar serves them
  nearly serially. The fan-out saves about 0.6 s per hub rename, not the 16 s
  the 2 ms simulation implied.
- Decision input: at the measured cost a multi-path policy op could save at most
  about 1.2 s of a 39 s rename (3%), so it does not clear the 15 to 30% bar.
  The caveat on this run was an unbound checkout and an empty ledger; the next
  section re-measures with both changed.

### The same measurement under realistic state (2026-10-16)

`docs_rename_realistic_state_benchmark` (rename_tests.rs, `#[ignore]`d) builds
five hub repositories and runs, per round and rotated, the calls-only arm at 1
and 8 workers and the full gate inside a hub rename at 8 workers in each. The
sidecar is the same manvi (v0.1.0, 142fd8f6) behind a counting wrapper that logs
every start. Release, **min of 5**. Hermetic HOME, never the user's profile.
Host load: 31 (peaking above 50) at the start, 5.9 at the end, on 18 cores,
so rename times (32 to 38 s here) and the 8-worker maxima are noisy.

| state | scope bytes per request | calls p50 / p95 / max, 1 worker | calls p50 / p95 / max, 8 workers | gate wall (min) | rename (best run) | gate share |
| --- | --- | --- | --- | --- | --- | --- |
| unbound, empty ledger | 0 | 0.15 / 0.19 / 0.44 ms | 0.98 / 1.13 / 53.8 ms | 1,145 ms | 35,271 ms | 3.5% |
| bound, glob scope (`notes/**`, `moved/**`) | 186 | 0.15 / 0.20 / 0.45 ms | 0.92 / 1.11 / 1.8 ms | 1,255 ms | 34,462 ms | 4.0% |
| bound, all 5,000 notes listed as planned files | 125,186 | 1.16 / 1.46 / 2.79 ms | 5.73 / 7.15 / 8.4 ms | 4,044 ms | 37,532 ms | 11.2% |
| unbound, 20,000 prior ledger events | 0 | 0.14 / 0.18 / 0.47 ms | 0.89 / 1.06 / 6.5 ms | 1,092 ms | 32,385 ms | 4.6% |
| bound glob scope, 20,000 prior ledger events | 186 | 0.16 / 0.22 / 0.59 ms | 1.03 / 1.21 / 29.1 ms | 1,205 ms | 37,848 ms | 3.6% |

- **The sidecar evaluated policy.** Every one of the 4,999 verdicts per state
  came back `checked=true`, `gate_failed=false`, `degraded=[]`. Unbound, all are
  `Demoted` with rule `task.absent` (the task rung was reached and the host
  posture demoted it); bound, all are `Allowed` with the declared task id. The
  harness errors on any check that could not run, so none is counted as fast.
- **A bound scope costs nothing at a realistic size.** A declared scope of a few
  entries adds 186 bytes to each request and no measurable time. Only a scope
  that lists every note (125 KB per request, 626 MB through the pipe per hub
  rename) moves the gate: 4.0 s, 11.2%.
- **A 20,000-event ledger costs nothing measurable** (1.09 and 1.20 s gates, the
  same as the empty ledger within noise).
- **No respawn.** One sidecar start across the whole run, including 25 full hub
  renames (`sidecar_starts_during=0` on each). The call timeout is 15 s
  (`DEFAULT_CALL_TIMEOUT`) against a worst observed call of 108 ms, and a
  timeout or transport fault is what arms the 30 s `RESPAWN_BACKOFF`, so a
  respawn needs a call to stall 140x longer than anything seen.
- **Rule set.** Manvi's file ladder is code (hard rules, scope rung) with three
  booleans read when the sidecar starts (hard rules, neighbour scope, same-dir),
  not a rule file that grows with a repository, so there is no larger rule set
  to load. The bound states exercise the scope rung. Whether an ambient
  `MANVI_*` flag changes the rung count was not tested.
- **Flip threshold.** With about 34 s of non-gate rename, 15% needs a 5.9 s gate:
  about 1.2 ms of effective cost per call at the 8-worker rate, about 4.6x the
  measured 0.25 ms (1.2 s over 5,001 calls). Only one state gets near it, the
  all-listed scope at 11.2%, and that is a payload cost (125 KB of scope
  re-sent with every call), not a round-trip cost.
- **Best case for a multi-path op.** One request carrying all 5,001 paths pays
  one round trip and sends the scope once. The gate keeps Manvi's per-path
  evaluation (not measurable from here, so it is not subtracted) and
  Waylode's per-verdict ledger record (the full gate is about 0.45 s above the
  calls-only wall of 0.68 s unbound). So it saves at most about 0.7 s (2%) in
  the realistic states and at most about 3.6 s (10%) in the all-listed state,
  where the saving is the repeated scope payload (inferred from the 186-byte
  against 125,186-byte rows, not measured in isolation).

### What is left in the 44.6 s

It is not git and not policy. It is the durable write of each rewritten note:
`write_regular_expecting` calls `sync_all` on the temporary file and on the
directory, which on macOS is `F_FULLFSYNC`. A throwaway measurement of that
shape alone (file full-fsync, rename, directory full-fsync) costs 7.95 ms per
file against 0.27 ms for plain `fsync`, which matches 44.6 s / 5,000 = 8.9 ms.
Amortizing the directory syncs across files in one folder would need a batched
variant of that shared write transaction; it was not changed here because the
conflict-resolution saves rely on it.

### Bounds

- Git processes: `ceil(rewrites / 2,500)` for a clean batch, plus one per 128
  notes whose path is not ASCII. Those go as arguments, not on stdin: on macOS
  `git add --pathspec-from-file` exits 0 and stages nothing for a decomposed
  (NFD) spelling, which would have reported such a note staged while it was not
  (the old per-file `git add` was unaffected). The same fix covers the
  file-tree selection that shares `change_index_with`. A batch that fails
  is first cleared of ignored paths (`git add` exits 1 on one but still stages
  the rest, so those are named by `git check-ignore`, outside the budget), then
  halved to find the file at fault, at most 64 extra runs per rename; past
  that the files still ungrouped each carry the batch's error and say it was
  not attributed to one path. A held `index.lock` is never halved.
- Policy: one scope lookup, then at most 8 file checks in flight; the first
  refusal, or a check that could not run, stops new checks. Verdicts are
  recorded and gated in order, so the rename refuses on the same file it did
  before. The sidecar protocol has no batch op (`policy.check.file` takes one
  path), so each rewrite is still judged on its own.

## 2026-10-15: graph and stack history walks (ft-9cfa4f74, S4-03 and S4-04)

Bench: `cargo bench --manifest-path src-tauri/Cargo.toml --bench graph_spawns`.
Rows and fixtures are described in the bench's header. The cold rows move a tag
before every timed call so the ref cache cannot answer; the warm row reads a
repository whose refs have been idle for longer than the cache's racy window.

**The spawn counters are the gate.** This host runs at load 40 to 200 on 18
cores, so the time columns are recorded with the load beside them and do not
pass or fail anything.

### Baseline (unmodified `cd52ff3c`)

| row | git processes | min of 2 runs | run 1 min / p50 | run 2 min / p50 | load1 at start (run 1, run 2) |
| --- | --- | --- | --- | --- | --- |
| S4-04 graph default page, 5,000 rows of 6,000 commits | **12** | 61.3 ms | 70.0 / 91.1 ms | 61.3 / 73.6 ms | 49.3, 49.5 |
| S4-03 stack refresh, 20 branches beyond the window, cold | **28** | 237.6 ms | 237.6 / 286.6 ms | 264.6 / 315.8 ms | 49.3, 49.5 |
| S4-03 stack refresh, refs unmoved (warm) | **20** | 236.3 ms | 236.3 / 289.7 ms | 255.4 / 295.6 ms | 49.3, 49.5 |

N = 9 per row after one warmup, two runs. The warm stack row still spawns 20
processes: the first-parent repairs bypass the ref cache, so an idle repository
pays one walk per unresolved branch on every tick, and nothing else (the branch
listing, the history read and the default-branch probes are answered from the
cache). The cold row's 28 are 20 walks and 8 others. A spawn log of the same
refresh in a unit test names 7 of the 8: the default-branch probes (`config
--list`, two `symbolic-ref`, `remote`, a `for-each-ref` over the conventional
names), the branch listing and the history read. The eighth is not identified
(trace2 counts every process, including ones git starts itself).

**Counting the warm row.** `count_git_processes` rewrites the hermetic global
git config, and the ref cache stamps that file, so the first call inside a
counted block is always cold and nothing is kept until the new file is older
than the 3 s racy window. The warm count is the difference between two counted
blocks that wait that window out: one call, and two calls. (The first version
of this bench counted the warm row in one block and printed the cold figure,
28, beside a warm time; the pre-fix test
`a_stack_refresh_with_no_ref_movement_spawns_nothing` independently saw 20
`rev-list` walks and nothing else on a warm tick.)

Baselines were built from the unmodified tree at `cd52ff3c` plus this bench file
only (`src-tauri/src` and `src-tauri/tests` checked out from `HEAD`), and run
interleaved with the fixed build (A B A B) so host load lands on both.

### After

| row | git processes, before to after | min of 2 runs, before to after | after, run 1 min / p50 | after, run 2 min / p50 | load1 at start (run 1, run 2) |
| --- | --- | --- | --- | --- | --- |
| S4-04 graph default page | 12 to **11** | 61.3 to 35.4 ms | 40.7 / 63.0 ms | 35.4 / 45.6 ms | 47.8, 43.6 |
| S4-03 stack refresh, 20 branches beyond the window, cold | 28 to **9** | 237.6 to 19.4 ms | 23.4 / 27.5 ms | 19.4 / 22.3 ms | 47.8, 43.6 |
| S4-03 stack refresh, refs unmoved (warm) | 20 to **0** | 236.3 to 2.1 ms | 2.1 / 3.5 ms | 2.2 / 3.0 ms | 47.8, 43.6 |

The counters are the result; the times are recorded beside load 44 to 50 on 18
cores and gate nothing. What changed:

* **S4-04.** A kept history chunk is `chunk` rows plus the first row of the next
  one, so a window of n rows needs ceil((n - 1) / chunk) chunks. The default
  page is 5,000 rows plus the has_more probe: one `git log -n5001` instead of
  `-n5000` and a second `--skip=5000 -n5000` walk for one row. Chunks stay
  aligned and kept, so growing the window still reads only the chunks it has
  not held (`chunk_windows_around_every_boundary_read_the_fewest_walks` pins
  c, c+1, 2c, 2c+1 and 2c+2, and the existing grow test is unchanged). The
  one process saved is the 5,000-row walk and parse, not the whole page; the
  other 11 are not touched by this change (inferred: the graph's ref, HEAD and
  default-branch reads, and one more).
* **S4-03.** The 20 per-branch `rev-list --first-parent --max-count=100000`
  walks are one `rev-list --first-parent --parents` over every unresolved tip,
  read through the ref cache over `refs/heads`, with a 20 s deadline and the
  same 100,000-commit cap shared across the tips. The cap is read newest first
  across every tip, so a deep unrelated branch can spend it before a shallow
  branch's fork point is reached; a chain the shared cap cut therefore gets its
  own single-tip pass over the deadline that is left, as the per-branch walks
  had (only after the shared cap is exhausted, so it costs nothing in the
  common case). An idle repository's next tick
  is answered without a process. `--not` is deliberately not used: excluding
  the other tips also excludes whatever a tip sitting mid-chain can reach
  (`excluding_other_tips_would_cut_a_chain_a_mid_chain_tip_shares`), and the
  window's own commits cannot be excluded for the same reason. A branch the pass could not
  finish (cap, deadline, a failed git) is counted in the payload as
  `unresolved_branches`, with `walk_incomplete`, and shown in the Stack view;
  it was previously left parentless without saying so.
* **Not changed.** The default-branch probes (`config --list`, two
  `symbolic-ref`, `remote`, one `for-each-ref`) run again after any ref moves,
  5 of the 9 remaining cold spawns. They are outside this card.

## 2026-10-15: branch churn survives a default-branch advance (ft-9cfa497403d3338f25e75bdb97176a44, S4-06)

`churn_store` keyed a row `(repo, inputs, base, tip)`, so one commit on the
default branch missed every branch's row and `branch_stats` ran one
`diff --shortstat` per branch again (96 a call, serial, 5 s budget). The row is
now keyed `(repo, inputs, tip)` and records the base it was measured against.

The rule for keeping an answer over a moved base lives with the value
(`churn_store::Kept::carried`): the new base must descend from the recorded
one, and the tip's ahead count against the new base (from the one
`tip_counts_against` listing, always fresh) must be the recorded count. The
set of a branch's own commits can only shrink as the base grows, so an equal
count is an equal set, hence the same merge base and the same diff. Behind is
taken from the listing; the carried answer is re-kept against the new base. The
descent costs one `merge-base --is-ancestor` per distinct stored base, at most
`MAX_CARRY_BASES` (4) a call, and none when every row is already against the
current base. A rewound or replaced base, a branch the base absorbed (fully or
in part), a tip the listing did not count, a git without the listing, and any
changed input (the fingerprint is still in the key) are measured as before.

**Persisted data.** The table's primary key changed, so `SCHEMA_VERSION` is 2.
The file is now `churn.v2.sqlite`: named for the schema, so an older build
keeps its own `churn.v1.sqlite` and the two never drop each other's table
(sharing one name, every start of either build emptied the other's cache and
the loser fell back to memory;
`builds_of_different_schema_versions_do_not_rebuild_each_others_cache`). A
same-named file of another version is still dropped and rebuilt empty by
`ensure_schema` (`a_cache_from_before_the_base_left_the_key_is_rebuilt`). The
file is derived data, so the cost is one measurement per branch on the first
launch; the orphaned `churn.v1.sqlite` is left for the older build. No
DevCouncil-owned schema is involved.

Bench `churn_spawns` (new): 32 branches, each one commit ahead; `main` gets an
unrelated commit; the call after it. Process counts come from trace2 on two
repository copies (advance only, advance and call), so priming and the advance
do not count. Interleaved pre-fix / post-fix binaries, two rounds each, on a
host at load 91-104 on 18 cores; the counters are the gate, the times are
recorded.

| | shortstat | merge-base | ahead-behind listing | all processes | min (round 1, 2) | p50 (round 1, 2) |
|---|---|---|---|---|---|---|
| before | 32 | 0 | 1 | 44 | 650 ms, 666 ms | 874 ms, 731 ms |
| after | 0 | 1 | 1 | 13 | 162 ms, 181 ms | 212 ms, 253 ms |

The 13 after are the call's fixed reads (config, ref listings, the base
probes, the `for-each-ref` ahead-behind listing) and the one ancestry check.
`merge-base` is 0 before because `diff --shortstat <base>...<tip>` finds its
own merge base inside the shortstat process.

## 2026-10-16: `local-macos-aarch64` baseline brought up to the integration head (ft-f069aa425202f3abe84fe2a573dbbf6a)

The committed baseline had drifted from `bl/integrate-1013` (`c462eda6`), so the
gate failed on counters. A fresh `command_timings` run at that head against the
old baseline reported exactly one counter change; the two new benches had no
rows at all. Every counter that moved, and what moved it:

| bench / row | counter | before | after | cause |
| --- | --- | --- | --- | --- |
| `command_timings` / list_worktrees full | git_processes | 38 | **42** | CARD 20 (ft-9d044274, merge `94443dfb`): destructive callers read the default base fresh, not from the cache |
| `command_timings` / commit details | git_processes | 1 | **1** (no baseline change) | the bench counted the one-time `git version` probe as 2; the warm-up below removes it |
| `graph_spawns` (3 rows) | git_processes 11, 9, 0 | no row | added | CARD 17 (ft-9cfa4f74): the rows this card's own section above records as its "After" |
| `churn_spawns` (1 row) | git_processes 13 | no row | added | CARD 19 (ft-9cfa4974): the "after" row of the churn table above |

**list_worktrees full, 38 to 42.** Measured, not inferred: the same bench with
`src-tauri/src` taken from `94443dfb^1` (the integration head without CARD 20)
counts 38, and at `c462eda6` it counts 42. The `git` argv list at 42 is 18
`status --porcelain -z`, 17 `diff --no-ext-diff HEAD --shortstat`, one
`worktree list`, one `for-each-ref` over the ahead/behind listing and the
default-branch names, and the four default-base reads: `config --list -z`,
`symbolic-ref --quiet HEAD`, `symbolic-ref --quiet refs/remotes/origin/HEAD`
and `remote`. The listing is intended to start those four: the default-branch
protection (`is_default_branch`) and the default base now read config and HEAD
straight from git (`Reads::Fresh`) so an `include.path` change or a moved HEAD is
seen at once. The cached `default_base` path is unchanged.

**commit details, and the `git version` probe.** The old baseline said 1 and the
integration head's bench reads 2 without a warm-up (measured with the warm-up
removed, `--smoke`: the two processes are `git version` and the `git show`). The
second process is `git version`, the process-wide probe `git_preflight` runs once and
caches when it passes. `GitReader::get_commit_details` reaches it through
`git_supports(DIFF_MERGES_OPTION)`, so whichever row calls it first in a process
pays for it; the counted commit details pass was the first. Production does not
pay it per call: it is one process per run of the app, and a later call finds the
cached answer. The bench now calls `git_preflight` before the first counted pass
and asserts the status is Ok (a failed probe is never cached, so a broken git
would put the probe back inside a counted row), and the commit details pass
records its argvs and asserts none of them is `git version` (trace2's argv starts
with the git binary and the app's `-c` pairs, so the subcommand is matched as a
whole word after argv[0]). With the warm-up removed the assertion fails and
prints both argvs; with it restored the counter is 1.

Update 2026-11-29: merge rendering no longer calls `git_supports`. The
`-m --first-parent` spelling for git < 2.31 was removed once the git floor
(`MIN_GIT_VERSION`) reached 2.36, so commit details and patch reads no longer reach
the `git version` probe. The bench's warm-up stays, because other rows still
ask `git_supports`.

**New rows.** `graph_spawns` and `churn_spawns` are seeded into the baseline
with `scripts/bench-compare.mjs --write-baseline` run over a directory holding
only their two reports, and those two benches spliced into the committed file
(load 0.4 to 0.5x when they ran). The existing `command_timings` times were not
re-seeded: that run was at load 19.5 on 18 cores (1.1x), and a baseline taken
then would loosen the time gate for every row. Only the `list_worktrees full`
counter was changed in that bench. Its min-of-N (349.1 ms) was left as it is;
the fresh run measured 321.2 ms with the extra four processes, so the time gate
is not weakened by the counter change.

`.github/workflows/benches.yml` runs a fixed `BENCHES` list that does not name
`graph_spawns` or `churn_spawns`. A class with a committed baseline that carries
them would fail the compare with "baselined but produced no report". Only
`local-macos-aarch64` carries a baseline today, and it is compared by hand; add
both benches to that list in the same change that seeds `ubuntu-latest` or
`macos-latest`.


## 2026-10-19: merge-tree per pair on a 2,000-file repository (ft-9cfd4d7403d5703225e3d7db97145421)

`gitpulse_merge_conflicts` merges every pair of worktree HEADs, so its cost is the
pair count (capped at 64 at the time) times one `merge_tree_candidate`. The figures below came
from a harness bench (the same fixture and rows, since moved into the crate as an
ignored test; the harness version printed p95 and the process count too). Run it
now with `cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --exact
insights::merge_conflicts_bench_tests::bench_merge_tree_per_pair --nocapture`, which
prints min and median per row and the load. 2,000 tracked files in
50 directories, three one-file lanes off `main`, rows interleaved, N = 15 per row
after 2 warm-up rounds, min-of-N. Load average at the start 17.15 (1 min) on 18 cores,
16.60 at the end: the host was busy with other lanes throughout, so read the ratios
and not the absolute milliseconds.

| row | n | min ms | p50 ms | p95 ms | git processes |
| --- | --- | --- | --- | --- | --- |
| `merge_tree_candidate` clean pair | 15 | 33.26 | 49.03 | 68.39 | 5 |
| `merge_tree_candidate` conflict pair | 15 | 33.18 | 54.22 | 85.76 | not counted |
| raw `git merge-tree --write-tree` (control) | 15 | 9.99 | 11.99 | 13.38 | 1 |

The five processes of a lone `merge_tree_candidate` are the two `git config` reads
that tell a partial clone, two `rev-parse` operand resolutions and the merge. The
conflict pair costs the same as the clean one: the merge itself is a few milliseconds
on this tree, and the rest is process spawns. The tool does not pay the guard per
pair: it tells a partial clone once per call and passes the worktrees' full HEAD
oids, so each pair is one `merge-tree` (plus the quarantine directory's create and
delete) through `merge_tree_resolved`. That per-pair figure is inferred from the
code path and the 10 ms control, not measured: the bench reaches only the public
entry point. The control writes its merged tree into the fixture's object store,
which is the write the quarantine exists to prevent.

## 2026-10-16: word diff annotates a bounded window (ft-02b836b8)

`DiffViewer` used to word-diff the whole del-run plus add-run of a replacement block
when its first row rendered (`annotateRange` over `replacementBlockBounds`), one LCS
per pair on the UI thread. `annotateAround` (`src/lib/diff/wordDiff.ts`) now annotates
the row's own pair plus up to `WORD_DIFF_PAIR_HALO` (24) pairs each side, nearest
first, within `WORD_DIFF_CELL_BUDGET` (1,000,000) LCS cells per call. Other pairs
stay plain until their own row renders.

`bun scripts/bench-word-diff.ts --whole` (2000 pairs, 3,895 chars per line, load 58
on 18 cores, min-of-N, first visible row):

| path | runs | min ms | pairs annotated |
| --- | --- | --- | --- |
| `annotateRange` whole block (before) | 2 | 2728.92 | 2000 |
| `annotateAround` (after) | 5 | 3.28 | 3 |

Not yet a row in the Rust bench harness above: this is a TypeScript bench with its
own JSON line, kept beside the harness until that harness can ingest it.

## 2026-10-16: commit-graph off, on, and with Bloom filters (ft-9cfa487403d331dc25e75cdb97176bf7, S4-05)

Waylode now reads whether a repository has a commit-graph (`storage/commit_graph.rs`, surfaced under Git internals in the Storage view with the command to run). It reads the graph files and HEAD from the git directory and spawns nothing; writing or refreshing a graph from the app was Owner Decision 3, approved 2026-10-19 and built as a user-clicked, gated action (see "Update" below). This section measures what a missing graph costs.

`cargo bench --manifest-path src-tauri/Cargo.toml --bench commit_graph_history` (`-- --smoke`, `-- --json <path>`). Argv mirrors `engine/git_reader.rs` (topo-order history page, `--parents` path log, `for-each-ref %(ahead-behind:)`, `rev-list --count`, `blame --line-porcelain`), run through `git_cli::git_text` so the readers' caches do not hide the walk. Fixture: bare repositories built with `git fast-import`, 5k and 50k linear commits on `main`, a path (`rare/target.txt`) touched by 50 of them, and 20 branches three commits ahead of fork points along `main`. Each size is cloned three times (graph-off; `commit-graph write --reachable --no-changed-paths`; `--changed-paths`) and the 3 states are measured interleaved, 9 samples per row after 1 warm-up round, warm page cache. Each copy's state is asserted with the new detector, and each operation's output is asserted identical across the three, so a row cannot get faster by answering differently. The graph writes are fixture setup only.

**Load: 46 to 60 on 18 cores (2.6x to 3.3x oversubscribed; other agent sessions were building), git 2.54.0 (Apple Git-157), macOS arm64.** Absolute times are inflated and p95 is noise; read the min column and the ratios.

| operation (min of 9, ms) | 5k off | 5k graph | 5k +bloom | 50k off | 50k graph | 50k +bloom |
| --- | --- | --- | --- | --- | --- | --- |
| history page, first | 21.4 | 8.5 (2.5x) | 9.1 | 168.1 | 15.5 (10.8x) | 14.6 (11.6x) |
| history page, deep (skip n/2) | 20.1 | 8.1 (2.5x) | 9.2 | 162.6 | 17.6 (9.2x) | 14.6 (11.2x) |
| path log (rare path) | 25.0 | 12.9 (1.9x) | 10.9 (2.3x) | 260.0 | 115.4 (2.3x) | 38.7 (6.7x) |
| ahead/behind, 20 branches | 19.9 | 9.0 (2.2x) | 8.3 (2.4x) | 168.7 | 17.8 (9.5x) | 18.1 (9.3x) |
| `rev-list --count` | 10.8 | 7.0 (1.5x) | 8.0 | 50.1 | 11.2 (4.5x) | 10.2 (4.9x) |
| blame (rare path) | 21.8 | 13.9 (1.6x) | 13.1 (1.7x) | 209.0 | 91.1 (2.3x) | 44.5 (4.7x) |

Parenthesised figures are off divided by the state. Where the +bloom column carries none, the difference from `graph` is inside the noise of a loaded host (a Bloom filter does not help a walk that never filters by path).

Reading it: a missing graph costs a roughly linear walk, so it is invisible at 5k commits (about 10 ms to 20 ms extra) and large at 50k (150 ms on every history page and every ahead/behind listing, roughly 5x on path-limited reads). Changed-path Bloom filters matter only for path-limited reads, where they are worth another 3x on top of the graph at 50k (path log 115 to 39 ms, blame 91 to 44 ms). That is the shape the hint follows: it is advice only, it is shown for a missing graph, a graph without HEAD, and a graph without Bloom filters, and it names a single command (`git commit-graph write --reachable --changed-paths`).

Not measured: a repository where auto-maintenance keeps the graph fresh (this repository, 1,398 commits, topo 5000 in 29 ms, cannot show a gap); cold page cache; split chains versus a single file; the cost of writing a graph; repositories with many merges (the fixture is linear, which is the best case for the no-graph walk).

**Not in the committed baseline.** `benches/baselines/` is untouched and the bench is not wired into the scheduled `benches.yml` gate; whether to baseline it is a separate decision. The numbers above are a one-off run.

**Update 2026-10-19: the write (Owner Decision 3, approved; part 2 of this card).** The table above is the case for it: at 50k commits no graph costs about 10x on history pages and ahead/behind. The Storage panel now offers "Write commit-graph..." when the detector reports `missing`, `stale` or `no_bloom`, and runs exactly `git commit-graph write --reachable --changed-paths` after the person has seen that line and the common directory it writes under and confirmed it. `--changed-paths` is in the argv on these numbers: Bloom filters are another 3.0x on a path log (115.4 to 38.7 ms) and 2.0x on blame (91.1 to 44.5 ms) at 50k, file history and blame are screens Waylode opens constantly, and without the flag a graph that lacks Bloom data (`no_bloom`) could never be fixed from the button. Blame's gain is 2x rather than 3x, so this is a judgement on a one-off, loaded-host run, not a measured need; dropping the flag is a one-line change to `COMMIT_GRAPH_WRITE_ARGV` and the contract that pins it. No `--split` (one file, no chain to maintain) and no git config write: `core.commitGraph` and `gc.writeCommitGraph` are untouched. The cost of the write itself is still not measured (listed under "Not measured" above); the run is bounded at 600 s, cancellable, and one per common directory.

## 2026-10-14: xterm WebGL renderer, built and NOT yet measured (ft-406d1f4a)

**Status: merged to main on 2026-10-16 on the owner's instruction, before the
A/B ran.** The owner approved `@xterm/addon-webgl` "if it's better", and the
win rule below decides "better"; that run is still owed. Until it meets the
rule, the renderer ships unmeasured, on by default, with Settings ›
Terminal › GPU terminal rendering as the way off. If a run misses the
rule, the renderer and the dependency are removed.

### What the branch carries

* `@xterm/addon-webgl` **0.19.0, pinned exact** (as `addon-search` is). It
  declares no peer range. npm shows it was published on 2025-12-22, 13:51 UTC,
  the same day as `@xterm/xterm` 6.0.0 (13:50 UTC), `addon-fit` 0.11.0 and
  `addon-search` 0.16.0. The harness checks below load it against 6.0.0 in
  Chrome and in WKWebView. `@xterm/addon-canvas` is not an option: nothing
  exists for xterm 6.
* `src/lib/terminal/gpuRenderer.ts` owns the lifecycle, and
  `TerminalSession.svelte` drives it from the same `onscreen` signal it
  reports to `terminalAttendance`:
  * A session takes a context only while it is on screen (the selected tab,
    or either half of a split, in an open dock on the active repository). It
    disposes the context the moment it is hidden.
  * Contexts come from one pool capped at `MAX_VISIBLE_SESSIONS` (8). Today
    the panel can put at most two sessions on screen, so the cap is
    insurance, not the bound in practice.
  * Context loss is handled through the canvas's own `webglcontextlost`
    event, captured on the session's host element. The addon's
    `onContextLoss` is kept as a backstop. Reading `addon-webgl.mjs` shows the
    addon `preventDefault`s the loss and waits **3 s** for a restore before it
    fires `onContextLoss`, with a blank canvas on screen the whole time.
    Disposing on the event itself is what keeps the pane from blanking.
  * The session is then marked `lost` (`data-renderer="lost"` on its
    container) and is never attached again. A context that cannot be created
    (no WebGL2) is final in the same way.
* Settings › Terminal › **GPU terminal rendering**, on by default. It is
  the escape hatch for a driver that draws wrongly, and it is how the A/B
  switches arms on one build.

### Verified

* `src/lib/terminal/gpuRenderer.test.ts`: attach, hide and show; synchronous
  dispose on loss with no re-attach across five hide/show rounds; a failed
  create treated as final; the cap of 8 across 11 sessions.
* `harness/terminal.html` passes 137 of 137 checks in headless Chrome 155 and
  137 of 137 in WKWebView (macOS 27), 2026-10-14. The GPU block checks that:
  * the on-screen session draws through WebGL, and the hidden tab and the
    other repository's session hold no canvas;
  * hiding the dock releases the context, and showing it attaches a fresh one;
  * `WEBGL_lose_context.loseContext()` leaves no canvas, the session reads
    `lost`, and DOM rows carry text two frames after the loss event (within
    1 s, not 3 s);
  * a hide/show cycle does not re-attach it, while another session still gets
    WebGL;
  * turning the setting off returns a live WebGL session to DOM rows.

  This is what proves the brief's inferred claim that xterm reverts to its
  DOM renderer when the addon is disposed. With the capture listener removed,
  the run fails at "a lost context is disposed at once".
* A host with no GPU was reproduced with `--disable-gpu`. Chrome then
  refused WebGL2 and the page stopped at its WebGL2 check. With
  `--enable-unsafe-swiftshader`, which the runner now always passes, the page
  passed 137 of 137 on software GL. This was not run on the CI Linux runner
  itself.
* The other checks on that page read xterm's DOM rows, so the page runs them
  with the setting off and turns it on only for the GPU block. As a result,
  hover, link and search behaviour **under WebGL** is not exercised.

### The bench, and why it has not run

`scripts/tui-redraw-bench.mjs` runs inside a Waylode terminal session, so
its bytes take the production path: PTY → reader → per-session output
Channel → xterm → ack. The bench does not use the legacy events sink that
`terminal_pty` measures.

* `--mode redraw` repaints every cell at 60 Hz for 30 s.
* `--mode flood` writes 100 MiB and is timed to the DSR answered after the
  last byte.
* `--mode idle` waits 60 s.

Each run samples the test app's WebContent process with `ps -M`. `ps -M`
reads per-thread CPU of a WebContent process from a normal user shell; this
was checked on 2026-10-14. Each run appends one JSON line to the results
file. `--summarize` applies the win rule and fails closed:

* exit 0: ships;
* exit 1: misses;
* exit 2: undecided, with every missing piece named.

**The frame probe.** `redraw` also records `dropped_frame_fraction` and
`frame_p95_ms` from inside the page. The bench asks the session's terminal
over a private OSC: `OSC 7700 ; frames-start [; period=<ms>]`, then
`OSC 7700 ; frames-stop`. The terminal answers through the PTY as a terminal
reply, as it does for a cursor-position report
(`src/lib/diagnostics/frameProbe.ts`).

* Before the CPU sample starts, 2 s of idle frames measure the page's own
  rAF period. WebKit can run rAF slower than the display (60 Hz on a 120 Hz
  panel), so the display's refresh rate would be the wrong yardstick.
* A dropped frame is an interval longer than 1.5× that period, the
  definition ft-cc4be67b uses. That card can drive the same probe.
* The harness checks the probe answers exactly once, through the PTY, and
  draws nothing on the grid (139 of 139 in Chrome and in WKWebView). With
  the reply removed, the check fails.
* What a program in a terminal can learn this way: the page's frame-interval
  statistics over a window of at most 120 s. It gets no content, no other
  session's data and no input.

It has not run, for two reasons:

1. **`allowTransparency` is undecided.** ft-cc4be67b is still in backlog. Both
   arms must use the value it decides, and that card has to run first.
2. **It needs an attended window and a quiet host.** The installed app must
   be quit, and no other WebKit host app can be running. On 2026-10-14 the
   load average was 32 on 18 cores, with 10 agent sessions live.

Known limits of the apparatus, as built:

* The "main thread" is the first thread `ps -M` lists. That is inferred from
  creation order; `ps` prints no thread names.
* The echo figure is the round trip of a DSR (`ESC [6n`) sent every 250 ms
  during the redraw. It is a **proxy** for keystroke-echo p95: it covers the
  PTY, the Channel and the parse on the main thread, but not the keydown or
  the final paint.
* `--arm` and `--transparency` are declared by the person running the bench.
  The script cannot observe them.

### Procedure, once ft-cc4be67b has decided

1. Set `allowTransparency` in `TerminalSession.svelte` to the decided value
   and build. Copy the bundle with `cp -c` under a different bundle id. Pass
   `--env HOME=/private/tmp/gpe-bench` on every `open`. Also pass
   `--env WAYLODE_AGENT_HOME=<your real home>`. The model picker then runs
   `agy models` there, with your sign-in and login keychain. Under the scratch
   home, agy saving its token raises macOS's "A keychain cannot be found"
   dialog. Agent terminals in that copy still inherit the scratch home.
2. Quit the installed app and every other WebKit host app. Size the window to
   1280×850, and record the display refresh rate.
3. To find the test app's WebContent pid, run
   `pgrep -f com.apple.WebKit.WebContent` before and after launching it. The
   new pid is the one.
4. Open one terminal session and keep it visible. Use Settings › GPU terminal
   rendering to pick the arm. A session marked `lost` is a failed run: close it
   and open a fresh one.
5. Run seven rounds of each mode, alternating which arm goes first (A B, B A,
   …):

   ```
   node scripts/tui-redraw-bench.mjs --mode redraw --arm <dom|webgl> --transparency <decided> \
        --webcontent-pid <pid> --out tmp/tui-bench.jsonl
   ```

   Then `--mode flood` and `--mode idle` the same way.
6. Run `node scripts/tui-redraw-bench.mjs --summarize tmp/tui-bench.jsonl`.
   Add the figures and the verdict to this section. Ship the branch only on
   exit 0.

**The win rule** (owner decision, 2026-10-12, set by Fable):

* WebContent main-thread CPU-seconds in `redraw` must be at least 2× lower
  with WebGL.
* None of these may be worse:
  * keystroke-echo p95 (here, the DSR proxy);
  * dropped-frame fraction;
  * flood throughput;
  * 60 s idle CPU, which must stay within 1 pp of a core.
* Any miss means no dependency.

| row | DOM | WebGL | verdict |
| --- | --- | --- | --- |
| all | not yet run | not yet run | undecided |

## 2026-10-15: WebContent WebKit Malloc, continued soak of the pre-wave install (ft-bc59566cd39b)

The 2026-10-13 baseline (WebKit Malloc 290–291 MB dirty, phys_footprint 486–547 MB, peak 941 MB) was this same installed process at 13.5 h. The captures below are that process still running. They are not a post-wave build, and they are not a fixed workload taken an hour after a reinstall. Quitting the process, or replacing `/Applications/GitPulse.app`, would end the live session, so that sample was not taken. There is no "after" number for a rebuilt app.

### Workload and host

Process start, confirmed still alive while the figures below were read: Mon Oct 12 22:53:27 2026.

* App pid 53224, `/Applications/GitPulse.app/Contents/MacOS/gitpulse`. This binary predates the lag-wave merges. `GRAPH_CACHE_LIMIT` (6) and the scrollback defaults are in this source tree and are not in that binary.
* WebContent pid 53227. GPU pid 53226. WebContent is not a child of the app; `ps` does not attribute it.
* The session is the user's real one. Repository count and terminal-tab count were not controlled, and the app's direct child processes are not a tab count, so this note states neither N nor M.
* Host memory is 64 GB (`68719476736` bytes). Load while the captures were parsed, with those three processes still up: `{ 61.66 41.30 35.41 }`. `memory_pressure` then: pages free 63753, swapins 554850, swapouts 1028827 (page size 16384). The footprint files do not record load. The machine was not idle.

### `footprint -v` (page size 16384)

Two captures of pid 53227, minutes apart, printed by `node scripts/memory-footprint.mjs --footprint`. Category rows other than WebKit Malloc are from the same summary block in each file.

| | first | second |
| --- | --- | --- |
| phys_footprint | 1094 MB | 1103 MB |
| phys_footprint_peak | 1905 MB | 1905 MB |
| WebKit Malloc dirty | 632 MB (140 MB reclaimable, 201 regions) | 669 MB (10 MB reclaimable, 209 regions) |
| Untagged dirty | 257 MB | 266 MB |
| Owned physical footprint (unmapped) (graphics) dirty | 148 MB (174 MB reclaimable) | 109 MB (32 MB reclaimable) |
| JS JIT Generated Code dirty | 34 MB | 35 MB |
| Malloc Small dirty | 12 MB | 12 MB |

Graphics belongs to ft-cc4be67b and is not part of WebKit Malloc. Untagged is not folded into it either. RSS of pid 53227 at the later reading was 777152 KB; RSS is not phys_footprint.

The other two processes at the same time, so they are not mistaken for the WebContent heap:

* App pid 53224: phys_footprint 268 MB, peak 1165 MB, WebKit Malloc dirty 5.19 MB (6 regions).
* GPU pid 53226: phys_footprint 170 MB, peak 510 MB, WebKit Malloc dirty 1.66 MB (8 regions).

Against the 2026-10-13 baseline, this pre-wave WebContent grew. WebKit Malloc dirty went from 290–291 MB to 632 MB and then 669 MB. phys_footprint went from 486–547 MB to 1094 MB and then 1103 MB. Peak went from 941 MB to 1905 MB. Between the two captures, reclaimable WebKit Malloc fell from 140 MB to 10 MB while dirty rose, so the second capture is not a smaller heap.

### What was not attributed

No Web Inspector heap snapshot of this WebContent was taken. The running release view was not started inspectable, and a second Waylode or `tauri dev` cannot sit beside the single-instance app. A Node heap is not WebKit Malloc. The top five retainers of the 669 MB are not named here because they were not measured.

The class costs below are V8, from `node --expose-gc scripts/memory-footprint.mjs` on this run. The terminal figure does not call `term.open()`, so it has no DOM.

* Graph, a first page of 5000 rows: scholarlmConfluence retains 2.85 MB (597 bytes a row, from 87 rows); devprismMainline retains 3.08 MB (645 bytes a row, from 240). Six such pages are about 18 MB, which is what `GRAPH_CACHE_LIMIT` is for. That cap is not in the sampled binary.
* One xterm, scrollback 5000, 200 columns: 5050 rows hold 11.56 MB of cells; heap +2.38 MB, ArrayBuffers +12.12 MB. Scrollback 1000: 2.40 MB of cells, heap +0.55 MB, ArrayBuffers +2.91 MB. Scrollback 5000 at 120 columns: 6.92 MB of cells.
* The DOM renderer keeps a row element per viewport row (`DomRenderer._refreshRowElements`), not per scrollback row. Cell bytes and WebKit Malloc were not measured in the same process, so this note does not assign the 669 MB to terminals or the Untagged 266 MB to cell buffers.

### Bound

What still grows with time, and with how many repository tabs have hosted a dock: each strip keeps up to `MAX_STRIP_TABS` (128) tabs, ended ones included, and each mounted tab holds an xterm. Repository tabs have no ceiling. Live PTY sessions are already capped (`DEFAULT_TERMINAL_SESSIONS` 32, `MAX_TERMINAL_SESSIONS` 128). One buffer plateaus at its scrollback. The accumulation is finished tabs left mounted.

`shouldReleaseEndedBuffer` is true only for status `exited` while off screen. `releaseEndedScrollback` sets scrollback to 0, which is when xterm drops the rows. The last screen stays in the viewport. A plain-text tail of `ENDED_TAIL_CHARS` (32768), at most `MAX_ENDED_TAILS` (32) process-wide, is written back only when that viewport is empty, so it is not appended onto the screen the trim kept. The replay has no color. A live session, hidden or not, is not trimmed. The component stays mounted: unmounting calls `leave()`, which detaches or closes a process that may still be running. Ended tabs past the tail cap, and every ended tab's rows above the last screen, are dropped on purpose.

`endedBuffer.test.ts` fills a 200-column xterm past a 5000-row scrollback, requires more than 8 MB of cells, and requires under 200 KB after the release, including after the option is raised to 5000 again. Raising the option does not allocate the rows back until new output, and an ended session produces none. `TerminalSession.test.ts` requires that call and the empty-viewport guard.

Shared reads (`src/lib/ipc/sharedReads.ts`, the map in `invoke.ts`) join an in-flight read. They are not a retained result cache. This pass did not re-audit the oid-keyed churn cache that `cmd_branch_stats` fills.

### Footprint parser

`node scripts/memory-footprint.mjs --footprint <file>` prints phys_footprint, peak, and WebKit Malloc dirty, reclaimable, and regions. It does not need `--expose-gc` and it does not run the microbench. A category the file does not contain is reported absent, not as zero. Covered by `scripts/footprint-summary.test.ts`.

## 2026-10-24: notification worker msgs/sec (ft-9cfd547403d57c1725e3ccdb97144170, S1-08; row in ft-c0d9313f)

`alerts_worker_throughput` (N = 9, release, 18 cpus): 50,000 notices per sample over 64 sessions through `alerts::try_offer`, the 64-slot queue and the real worker, a full queue retried. Measured as an ignored test (`cargo test --release --manifest-path src-tauri/Cargo.toml --test alerts_worker_throughput -- --ignored --nocapture`), because `Cargo.toml` was held. It is now a `[[bench]]` on the shared harness (`cargo bench --manifest-path src-tauri/Cargo.toml --bench alerts_worker_throughput`) and is in `benches.yml`'s `BENCHES`; `ubuntu-latest` and `macos-latest` have no committed baseline at all (so the scheduled compare step notices that and compares nothing, per `4797eb40`), and `local-macos-aarch64` does not carry this bench (a by-hand compare against it notes "ran but has no baseline" and does not fail). Its first baseline is the `bench-<runner>` artifact of a scheduled or manual `benches.yml` run, committed with `scripts/bench-compare.mjs --write-baseline`.

| row | min | p50 | notices/s at min |
| --- | --- | --- | --- |
| hook state reports (`turn_finished` / `tool_finished` alternating) | 111.29 ms | 112.68 ms | **449,280** |
| renderer answers (`prompt_submitted`) | 91.72 ms | 92.59 ms | **545,151** |

The rate to compare between builds is `50000 / min`. The producer retries a full queue (millions of retries across the samples; it outruns the worker), so the figure is the worker's own rate, less the last 64 notices still queued when the span ends (under 0.2%). One machine's reading; there is no row from before the intake change, because the test calls `try_offer`, which that change introduced.

## 2026-10-28: terminal smoothness, branch `term/smooth`

Symptoms reported: a blank or flickering pane and laggy output, with GPU rendering on or off. The causes below were each reproduced before they were fixed, and each fix has a test that fails without it (`harness/terminal.html`, `gpuRenderer.lifecycle.test.ts`, `syncFrames` tests). None of these figures comes from the installed app; they are browser-harness and model figures.

- **Synchronized-output stall (xterm.js #6071, still open in 6.1.0-beta.317).**
  - Claude Code 2.1.312 sends `CSI ? 2026 $ p` once the terminal has answered its XTVERSION query, and uses mode 2026 when the answer says the mode is known. xterm.js answers both (`xterm.js(…)`, `CSI ? 2026 ; 2 $ y`). In a PTY that replied as xterm.js does, 50 keystrokes in Claude Code's prompt produced 57 begin/end pairs, one per redraw; in a PTY that replied to nothing, it produced none. Nothing was submitted to the model.
  - Real session, 2 s of continuous frames. Chrome: 6–7 distinct frames before, 118 after. WebKit: 0 before, 58–118 after.
  - Standalone arms: 0–2 paints before, 99–121 after, with GPU on and off.
  - A 100 MiB escape-dense flood ran about 3% slower: median 60.4 → 58.5 MiB/s, n=6, Chrome.
  - Idle echo was unchanged.
- **Hidden-tab resize storm.** 100 seeded tab switches told the PTY 140 resizes before (11 × 6 grids) and 1 after. A drag resize told it 50 resizes before and 26 after. The frame median was unchanged, so no speedup is claimed.
- **WebGL context churn (xterm.js #6068).** A model of 200 hide/show rounds × 11 sessions evicted 1385 contexts before and 0 after. Peak live contexts: 8. The release's own `loseContext()` is what prevents the eviction: the harness runs 40 hide/show cycles with the hold at 0 ms and the on-screen session stays on WebGL.
- **The hold, measured** (`node scripts/terminal-switch-bench.mjs <chrome|webkit> 15`, three repeats per row, 15 shows per arm per repeat, arms alternated A B B A on one 120 × 40 terminal; load 12.5–12.8 on 18 cores, M5 Pro, macOS 27). "fresh" is the hold at 0 ms, the build before it. The gap is fresh minus held, show to first WebGL draw, per adjacent pair.

  | engine | DPR | held, median of the 3 medians | fresh | gap, medians (range over all pairs) | fresh slower |
  | --- | --- | --- | --- | --- | --- |
  | WKWebView | 2 | 17 ms | 24 ms | 7, 7, 6 ms (4–9) | 45/45 |
  | Chrome | 2 | 16.9 ms | 21.2 ms | 4.8, 4.3, 4.3 ms (3.4–6.5) | 45/45 |
  | Chrome | 1 | 16.9 ms | 19.5 ms | 2.6, 2.7, 2.9 ms (2.2–3.6) | 45/45 |

  Of the fresh arm's extra time, 3–7 ms is the synchronous context creation in `sync(true)`; the rest is rebuilding the glyph atlas. In every row both arms drew on the first animation frame after the show and presented on the same frame (show to the following frame: 50 ms median in both arms, rAF-quantized), so on this machine and this page the hold saves main-thread time, not a visible frame. A page with more work in the show's frame (the app also fits and re-renders on a show) is where the 4–7 ms would decide a frame; that was not measured. With one terminal on the page, a released context also drops xterm's shared glyph atlas, so the fresh arm is the worst case for the atlas.

  **What a held context occupies**, read in the same run at a 1100 × 720 CSS-pixel pane: a drawing buffer of 10.5 MiB (WKWebView, DPR 2) or 9.3 MiB (Chrome, DPR 2), and one 512 × 512 atlas page, 1.0 MiB. The browser may keep more than one buffer per context; that is not visible from the page. At most 8 contexts exist, the on-screen ones included, so the hold can keep up to 7 hidden panes' buffers alive for 5 minutes, about 80 MiB at this pane size, scaling with pane area. The addon's ceiling is `min(32, MAX_TEXTURE_IMAGE_UNITS)` = 16 atlas pages of up to 4096² here; the agent-CLI screen used one.
- **WebGL atlas corruption at DPR 2** (xterm.js #5847/#5883, not transparency). Corrupted runs were 2–5 of 5 on 0.19 in both engines, 0 of 5 on the 6.1.0-beta.316 / 0.20.0-beta.310 pair, and 0 of 5 when the atlas is cleared every 25 chunks. Repro: `node scripts/glass-atlas-repro.mjs webkit "arms=glass-a0&runs=5&frames=300&pace=3&ops=8"`. The branch pins 6.1.0-beta.317 / 0.20.0-beta.311, whose `lib/` matches .316 / .310 apart from the version string.
- **ghostty-web 0.4.0 spike.** Not adopted. Against xterm's DOM renderer it used 2.3× the CPU and parsed floods 2–4× slower. WASM memory grew about 23× the bytes written. It paints in the middle of DEC 2026 frames, and about half of the xterm APIs Waylode uses are missing. The raw data is kept, untracked, under `tmp/ghostty-spike-2026-10-28/` in the main checkout.
- **The WebGL A/B win rule (§ 2026-10-14) is still owed.** It needs the installed app quit and an attended window, and its first blocker, the `allowTransparency` decision (ft-cc4be67b), is still open. The atlas repro above says the corruption that card was opened for is the atlas bug, not transparency.


## 2026-11-06: terminal scroll smoothness (ft-d779b65338ff15967e69baf8fa5fea7f)

Owner report: flicker is fixed, scrolling could be smoother. This section is the bench, what it showed, the change it supports, and what it says about the framework. Figures are browser-harness figures from one M-series Mac (macOS 27, 60 Hz display, load not controlled), not the installed app.

### What xterm 6.1.0-beta.317 does (source read, not remembered)

- Defaults: `smoothScrollDuration` 0, `scrollSensitivity` 1, `fastScrollSensitivity` 5 (`node_modules/@xterm/xterm/src/common/services/OptionsService.ts:23,38,40`). Waylode set none of them.
- A wheel event's distance comes from `wheelDeltaY / 120` when the event has it, else `-deltaY / 40`, times 50 px (`browser/scrollable/mouseEvent.ts:233,247`, `browser/scrollable/scrollableElement.ts:23`). How many rows a notch moves therefore depends on the `wheelDeltaY` the platform reports for it: a Chromium-on-Windows notch (`deltaY` 100, `wheelDeltaY` 120) is 50 px, about 3 rows at the 13 px / 1.15 line height this terminal uses; a faster or accelerated wheel is more.
- With a duration set, xterm animates only what its `MouseWheelClassifier` calls a physical wheel (`scrollableElement.ts:56,423-425`). That classifier scores a whole-number delta stream as a wheel, and a trackpad can send whole numbers, so Waylode does not rely on it alone (`isWheelNotch`, below).
- The viewport is row-quantized: `Viewport._handleScroll` rounds the pixel position to a row (`browser/Viewport.ts:212`) and both renderers index rows as `y + ydisp` (`addon-webgl/src/WebglRenderer.ts:458`; `browser/renderer/dom/DomRenderer.ts:537`). "Smooth" can only mean the same distance in smaller row steps.
- No public call scrolls without the smooth viewport: `Terminal.scrollLines`, `scrollPages` and `scrollToLine` all go through `Viewport.scrollLines` (`browser/CoreBrowserTerminal.ts:702-707,728-732`), and `Terminal.scrollToBottom()` passes no argument (`browser/public/Terminal.ts:213-215`), though the core method has a `disableSmoothScroll` parameter (`CoreBrowserTerminal.ts:720`).

### The bench

`node scripts/terminal-scroll-bench.mjs <chrome|webkit> [rounds] [deadlineSeconds] [query]`, page `harness/terminal-scroll.html`, code `harness/scrollBench.ts` and `harness/scrollScript.ts`, unit tests `scripts/terminal-scroll-bench.test.ts`. Run it from the checkout to measure (Vite serves from the working directory).

- **Trial:** a fresh 120 × 40 terminal with a 6,000-row scrollback, filled with 5,000 rows of colour-run text (`line` in `scrollScript.ts`), WebGL through the real `createGpuRenderer` and the attach `TerminalSession` uses, or the DOM renderer. Then one scripted gesture and 600 ms of settling.
- **Input,** as `WheelEvent`s on `.xterm-screen`, one per animation frame (every scripted event that has come due is summed, as a browser coalesces them). A constructed event reports `wheelDeltaY` with the wrong sign and scale for xterm (Chrome: `+100` for `deltaY` 100), so `wheelEvent` sets it. The two relations used are **inferred**, not read from a device: `wheelDeltaY = -1.2 × deltaY` for the wheel inputs (100 px is a notch of 120 units, as Chromium reports on Windows) and `-3 × deltaY` for the trackpad inputs (120 units per 40 px, the relation xterm's `-deltaY / 40` fallback assumes). No real wheel or trackpad was available.
  - `wheel`: 24 notches of `deltaY` 100, one per 70 ms: 50 px, about 3 rows each.
  - `wheel-fast`: the same 24 events at three notches each (`deltaY` 300): a spun or accelerated wheel, about 10 rows each.
  - `pixel`: trackpad-like, 120 Hz, fractional pixel deltas: 48 events of a finger phase, then momentum decaying 4% per event to under half a pixel.
  - `pixel-int`: the same rounded to whole pixels, the case xterm's classifier would call a wheel.
- **Output:** idle, or streaming 2 colour lines every 16 ms (about 125 lines/s) throughout. The scrollback is larger than the fill so streaming never trims the buffer and moves the viewport by itself.
- **Metrics:** per animation frame, the time since the previous frame (p50, p95, max, frames over 18.5 ms, frames over 33 ms; 18.5 is 16.7 ms plus the 1.8 ms WebKit's whole-millisecond timestamps and vsync jitter add, so it reads "missed a vsync" on a 60 Hz panel), and the rows `viewportY` moved (largest step; stalls = frames that did not move between the first move and the last). Stalls are only a smoothness measure when the gesture moves more than a row per frame: at 3 rows per 70 ms (`wheel`) a perfectly even glide still has frames with no row boundary in them, so read `wheel` by its largest step and `wheel-fast` by both. Also the synchronous cost of the wheel dispatch and of the `onScroll` handler, and (`option-cost` lines) what two `smoothScrollDuration` writes cost on a full terminal: synchronous time per pair and the length of the next frame against a frame with no write, 30 pairs per renderer. "Gesture lost" is a streaming trial that ended with the view at the bottom.
- **Design:** every round runs every arm once, in an order that rotates per round (`roundOrder`). Each metric is computed per trial and reported as min and median over the rounds; N = 5 per arm in the table. The WebKit runner is the system WKWebView (the app's engine), Chrome is headless Chrome; both ran. One WebKit page cannot run more than a few dozen WebGL trials (a 60-trial page never reported in 600 s; cause not investigated, WebKit's active-context cap in `gpuRenderer.ts` is the suspect), so the WebKit rows ran as one page per renderer, output and input. The classifier in xterm is a process-wide singleton with five items of memory, so the first events of a trial can be scored against the previous trial's; the rotation spreads that, it does not remove it.
- **Not exercised:** fit and resize during a scroll, link scans, a warm glyph atlas (each WebGL trial starts with a cold one, so atlas uploads are inside every number), a display above 60 Hz, a real wheel or trackpad.

### What it showed

1. **Frame pacing is not the problem, with one exception.** On both engines and both renderers, idle and streaming, p50 is one vsync (Chrome 16.7 ms; WebKit 17 ms) and p95 is 16.7-19 ms. Frames over 33 ms: 0 in the 240 DOM trials of both engines; 6 in the 120 Chrome WebGL trials and 8 in the 120 WebKit WebGL trials, scattered across rows, before and after pooled in the table. The WebGL-only jank is **inferred** to be glyph-atlas upload on a cold atlas (every trial starts cold, DOM has no atlas, and the frames are rare and isolated); the bench did not isolate it, and it is the same before and after the change. The `onScroll` handler, including the `scrolledBack` write, costs at most 0.02 ms per event over the 480 trials (WebKit's 1 ms timer makes that an upper bound), most of its events being output lines. **No per-event Svelte write, fit or resize is attributable from these numbers, so none was changed.**
2. **A discrete wheel moves in whole-row jumps.** With xterm's defaults a `wheel` notch moves 3 rows in one frame and then nothing until the next notch; a `wheel-fast` event moves 9-10. Both are 74 stalled frames of about 100 in a gesture, on every engine and renderer.
3. **A smooth duration of 150 ms spreads them:** largest step 3 → 2 (`wheel`) and 9 → 5 (`wheel-fast`); `wheel-fast` stalls 74 → 3-7. The benefit grows with the size of the notch; at 3 rows a notch there is little left to smooth.
4. **Trackpad-like input is not changed.** `pixel` and `pixel-int` are within the spread in every row (below), by design: the glide is on only while the gesture is notch-like.
5. **Opening the glide opens a race with streaming output** (next section).

Duration sweep (Chrome DOM, idle, N = 5, median; `"renderers=dom&streams=false&inputs=wheel,wheel-fast&smooths=0,100,150,250&guards=false,true"`): `wheel-fast` largest step 9 at 0 ms, 5 at 100, 150 and 250 (4 at 250 unguarded); stalls 74, 14 (4 guarded), 3-4, 3-4. `wheel` is 3 → 2 and 74 → 42-44 at every duration. 150 ms is the shortest duration at which the stalls are gone for the fast wheel and the largest step has stopped improving; longer only adds latency before the view reaches its target.

### The race smooth scrolling opens, and the guard

At the bottom, output moves the view (`ydisp` follows `ybase`) until the buffer counts the user as scrolling, which happens when a whole row of scroll reaches it (`common/services/BufferService.ts:143`). A smooth animation's first frames round to zero rows; a line of output landing in that window makes `Viewport._sync` see a `ydisp` it did not set and cancel the animation (`browser/Viewport.ts:195`). The gesture is swallowed and the view stays at the bottom.

Measured with the first notch model (8 rows a notch, `wheelDeltaY = -3 × deltaY`; `"inputs=wheel&streams=true&smooths=150&guards=false,true"`), 150 ms and no guard: 5 of 50 streaming trials ended at the bottom in Chrome (4/25 WebGL, 1/25 DOM; earlier runs 3/50 and 2/10) and 1 of 10 in WebKit DOM, against 0 of every unsmoothed arm. In the final matrix below (the 3-row and 10-row notches) the same arm lost 1 of 80 streaming trials, and the guarded arm 0 of 80.

The guard (`createScrollFeel` in `src/lib/terminal/scrollFeel.ts`) delivers one row at once on the first notch at the bottom, before xterm's own handler. A first version that called `scrollLines(-1)` without suspending the smoothing was **worse** (14/50 lost against 3/50): `Terminal.scrollLines` goes through the viewport and animates too, so it committed nothing. Because there is no public non-animated scroll, the guard writes `smoothScrollDuration` to 0 around that one call when the glide is on.

**What the option writes cost.** Each write fires `onOptionChange`, which refreshes every row (and the DOM renderer rewrites its CSS). The bench's `option-cost` lines, 30 pairs per renderer per page:

| engine | renderer | two writes, synchronous (min / median / max) | next frame (median / max) | control frame, no write |
| --- | --- | --- | --- | --- |
| Chrome | WebGL | 0.00 / 0.10 / 0.20 ms | 16.7 / 16.8 ms | 16.7 / 16.8 ms |
| Chrome | DOM | 0.10 / 0.20-0.30 / 0.30-0.40 ms | 16.7 / 16.8 ms | 16.7 / 16.7-16.8 ms |
| WebKit | WebGL | 0 / 0 / 1 ms (1 ms timer) | 16-17 / 18-22 ms | 16-17 / 18-19 ms |
| WebKit | DOM | 0 / 0 / 1 ms (1 ms timer) | 16-17 / 19 ms | 16-17 / 18-28 ms |

(Chrome: 2 pages per renderer; WebKit: 8 pages per renderer; ranges are across pages.) Under a frame on both engines and both renderers, so the cost is accepted; it is paid at most twice per gesture that starts at the bottom with the glide already on, once when the device changes, and never per event.

### Device class, setting, reduced motion

The glide is on only while the current gesture is a wheel notch, so xterm's own classifier is never the only thing standing between a trackpad and an animation.

- `isWheelNotch` judges one event: `deltaMode` lines, or `wheelDeltaY` a non-zero multiple of 120 (xterm divides it by 120); sub-pixel deltas (under 1 px) are never a notch; with no `wheelDeltaY` (Gecko) a whole-number `deltaY`. A gesture is the events within 250 ms of each other; the first decides its class and any later non-notch event ends the notch class for the rest of it (`createGestureClassifier`). The duration is written only when the class changes, at the first event of a gesture or on a switch of device, not per event.
- The guard fires only for a notch, so a trackpad's resting jitter (`deltaY` -0.1) never moves a row.
- **Settings → Terminal → Smooth mouse-wheel scrolling in terminals** (`terminalSmoothWheel`, on by default, applies to open terminals at once). The system's `prefers-reduced-motion: reduce` turns the glide off whatever the setting says, follows changes live, and its listener is removed when the terminal is torn down.
- **Diagnostic, opt-in:** `localStorage.setItem("gitpulse.debug.wheel", "1")`, then open a terminal. The last 50 wheel events (`deltaY`, `wheelDeltaY`, `deltaMode`, the event's verdict and the gesture's) are readable as `__gitpulseWheelLog()` in the Web Inspector console and each is written to `console.debug("[gitpulse-terminal]", "wheel", ...)` (Verbose level). See docs/TERMINAL.md for how to read it. This is the 2-minute check for whether a real mouse and trackpad are classified as the table assumes.

### Before and after (N = 5 rounds per cell)

"before" is xterm's defaults (`smoothScrollDuration` 0); "after" is what ships: the glide for notches, the guard, and the classifier (the bench's `guard` arm is `createScrollFeel`). p95 and max are the minimum over the rounds, the others the median. The last column is gestures lost to streaming output: before, then smooth 150 without the guard or classifier, then with them.

| engine | renderer | input | output | n | p50 ms | p95 ms (min) | max ms (min) | frames >18.5 ms (med) | frames >33 ms | max rows/frame | stalls (frames) | gestures lost to output |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Chrome | webgl | wheel | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 1 | 3 → 2 | 74 → 44 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | wheel | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 3 → 2 | 74 → 44 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | wheel-fast | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 2 | 9 → 5 | 74 → 4 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | wheel-fast | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 1 | 9 → 5 | 74 → 4 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | pixel | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 11 → 10 | 15 → 15 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | pixel | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 10 → 11 | 14 → 16 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | pixel-int | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 1 | 9 → 10 | 16 → 18 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | webgl | pixel-int | stream | 5 | 16.7 → 16.7 | 16.8 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 10 → 9 | 17 → 17 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | wheel | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 3 → 2 | 74 → 44 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | wheel | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 3 → 2 | 74 → 45 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | wheel-fast | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.7 | 0 → 0 | 0 | 9 → 5 | 74 → 4 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | wheel-fast | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 9 → 5 | 74 → 4 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | pixel | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 10 → 11 | 16 → 15 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | pixel | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 10 → 10 | 15 → 15 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | pixel-int | idle | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 9 → 10 | 17 → 17 | 0/5 → raw 0/5, guarded 0/5 |
| Chrome | dom | pixel-int | stream | 5 | 16.7 → 16.7 | 16.7 → 16.7 | 16.8 → 16.8 | 0 → 0 | 0 | 10 → 9 | 17 → 17 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | wheel | idle | 5 | 17.0 → 17.0 | 18.0 → 19.0 | 19.0 → 19.0 | 4 → 15 | 0 | 3 → 2 | 74 → 45 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | wheel | stream | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 5 → 6 | 0 | 3 → 2 | 75 → 43 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | wheel-fast | idle | 5 | 17.0 → 17.0 | 19.0 → 18.0 | 30.0 → 21.0 | 14 → 12 | 1 | 9 → 5 | 74 → 7 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | wheel-fast | stream | 5 | 17.0 → 17.0 | 19.0 → 19.0 | 30.0 → 22.0 | 8 → 7 | 0 | 9 → 5 | 74 → 7 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | pixel | idle | 5 | 17.0 → 17.0 | 19.0 → 19.0 | 25.0 → 24.0 | 8 → 15 | 2 | 8 → 10 | 15 → 16 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | pixel | stream | 5 | 17.0 → 17.0 | 19.0 → 18.0 | 26.0 → 20.0 | 9 → 6 | 1 | 10 → 10 | 15 → 16 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | pixel-int | idle | 5 | 17.0 → 17.0 | 19.0 → 18.0 | 20.0 → 20.0 | 12 → 7 | 2 | 8 → 7 | 18 → 19 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | webgl | pixel-int | stream | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 24.0 → 21.0 | 10 → 7 | 1 | 10 → 8 | 19 → 19 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | wheel | idle | 5 | 17.0 → 17.0 | 19.0 → 19.0 | 19.0 → 19.0 | 14 → 14 | 0 | 3 → 2 | 74 → 42 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | wheel | stream | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 5 → 4 | 0 | 3 → 2 | 74 → 43 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | wheel-fast | idle | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 8 → 5 | 0 | 9 → 5 | 74 → 4 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | wheel-fast | stream | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 5 → 7 | 0 | 9 → 5 | 74 → 3 | 0/5 → raw 1/5, guarded 0/5 |
| WebKit | dom | pixel | idle | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 7 → 8 | 0 | 9 → 7 | 15 → 15 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | pixel | stream | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 3 → 5 | 0 | 7 → 7 | 15 → 15 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | pixel-int | idle | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 9 → 8 | 0 | 7 → 7 | 19 → 19 | 0/5 → raw 0/5, guarded 0/5 |
| WebKit | dom | pixel-int | stream | 5 | 17.0 → 17.0 | 18.0 → 18.0 | 19.0 → 19.0 | 7 → 4 | 0 | 7 → 7 | 19 → 19 | 0/5 → raw 0/5, guarded 0/5 |

Reading it: for `wheel-fast`, the largest step falls from 9 rows to 5 and the stalled frames from 74 to 3-7, on both engines and both renderers, idle and streaming; for `wheel` the largest step is 3 → 2 and stalls 74 → 42-45. p50 and p95 are unchanged within the 1 ms timer grain. Frames over 18.5 ms have no consistent direction (Chrome 0 → 0 in all 8 wheel rows; WebKit 3 of 8 rows higher, 5 lower or equal, for example 4 → 15 in WebGL idle `wheel` and 14 → 12 in WebGL idle `wheel-fast`; identical arms swing that far). For `pixel` and `pixel-int` the largest step and stalls are within about two rows, in both directions, in all 16 rows (WebKit `pixel-int`, which an earlier version of this change made worse, is 7 → 7 to 10 → 8). `scripts/terminal-scroll-bench.mjs` asserts what the table assumes: every gesture moved toward history, streaming did not pull a scrolled-back view to the bottom, a smoothed arm ends within a row of the unsmoothed one, and the option-cost probe ran (the runs above passed all of them).

**What this does not settle.** The classifier is judged on the bench's two inferred `wheelDeltaY` relations. A real mouse whose notches are not multiples of 120 in `wheelDeltaY` (a macOS mouse may report others; not checked) is taken for direct input and gets no glide, which is today's behaviour, not a regression; the diagnostic above shows whether that is happening. Use it with the mouse and the trackpad on the installed app before relying on the table.

### What changed

- `src/lib/terminal/scrollFeel.ts`: `SMOOTH_SCROLL_MS = 150`, `scrollFeelOptions()`, `isScrolledBack()`, `isWheelNotch()`, `createGestureClassifier()`, `createScrollFeel()` (glide per gesture class, guard, reduced-motion listener, `refresh()` and `detach()`), `attachScrollGuard()`. `src/lib/terminal/wheelDiagnostic.ts`: the opt-in log.
- `TerminalSession.svelte`: the options, `isScrolledBack` in `onScroll` (same expression as before), `createScrollFeel` after `open()`, `refresh()` on the setting, `detach()` on teardown. `interfaceStore.ts`, `settingsCatalog.ts`, `SettingsModal.svelte`: `terminalSmoothWheel`, following `terminalOptionAsMeta`.
- Tests: `scrollFeel.test.ts` (real xterm buffer: scrolled back while output streams stays put and "Latest output" clears it; `scrollOnUserInput` still returns a typed-into view to the bottom; wiring), `scrollFeel.device.test.ts` (classifier, gestures, setting, reduced motion with listener teardown, bounded option writes, the diagnostic), `scrollFeel.adv.test.ts` (review's edge cases on a real xterm; its option-write test now asserts the bound above, with the measurement as its justification), the `interfaceStore` test for the setting, `scripts/terminal-scroll-bench.test.ts`. The race itself is only reproducible in a browser; the bench's streaming check and its "gestures lost" column are its regression test.

### Where the limit is: an owner decision, not built

What is left after the change is whole-row quantization: a trackpad flick still moves up to 7-11 rows between two frames, because xterm moves `ydisp` in integer rows and both renderers draw row `y + ydisp` at an integer position (sources above). A notch is now spread over several frames in steps of at most 2 rows (`wheel`) or 5 (`wheel-fast`), which is as fine as whole rows get at this font size. What a sub-row renderer would take, from the same reading (**inferred**, not prototyped):

- a fractional scroll offset carried from `Viewport` (which already holds a fractional `scrollTop` and rounds it) into the render model, and a translate of the row layer by `scrollTop mod cellHeight`: a DOM-renderer change (one extra transform on the rows container) and, for WebGL, a vertical offset in the cell and glyph vertex shaders plus one extra row drawn at each edge so the translated layer has no gap;
- selection, link hover, cursor, search decorations and the IME helper position all assume integer rows; each needs the same offset or they drift by up to a row during a scroll;
- it has to be carried as a patch to `@xterm/xterm` and `@xterm/addon-webgl` (neither exposes it), re-applied on every bump of the beta pins, or replace xterm: the 2026-10-28 ghostty-web spike above measured 2.3x the CPU and 2-4x slower floods and is not an option as it stands.

This bench would be the gate for it: the same `stalls` and `maxStep` columns, plus a sub-row measure it does not have yet. Not started. (Built since, without patching xterm and without the extra row at each edge: 2026-12-22, at the end of this file.)

### Reproduce

```
node scripts/terminal-scroll-bench.mjs webkit 5 300 "renderers=dom&streams=true&inputs=wheel-fast&smooths=0,150&guards=false,true"
node scripts/terminal-scroll-bench.mjs chrome 5 600 "renderers=dom&streams=false&smooths=0,150&guards=false,true"
```

Keep a WebKit page under about 15 WebGL trials (`3 arms x rounds`); a Chrome page ran 60.

## 2026-11-06: git spawn profile (ft-bb756f5e, Phase 1)

Bench: `cargo bench --manifest-path src-tauri/Cargo.toml --bench git_inprocess_reads`. The question was which git processes Waylode starts on its hot read paths, so that an in-process reader is built only for reads that are hot.

**Method.** A fixture repository (600 files, 61 commits, 18 worktrees with a dirty file in each linked one, 120 branches, 30 tags) is driven through one *refresh*: `get_status`, `current_branch`, `head_id`, `list_branches`, `list_tags`, `branch_stats`, `read_commit_history_paged`, `list_worktrees` (Full and Listing) and `insights::snapshot`. Git's own trace2 logs every process (`GIT_TRACE2_EVENT` through the hermetic global config), so nothing can escape the count. Each process is reduced to an argv shape (subcommand and flags; refs, paths, oids and the app's `-c` pairs dropped). Wall time is trace2's own start-to-exit figure: it leaves out fork/exec and pipe drain, so it is a floor on what the caller waited. Nested processes (git starting git) are reported separately; there were none.

- **idle**: one uncounted warm-up refresh (counting rewrites the global config the ref cache stamps, so the first read in a counted block is always cold), then 12 refreshes of an unchanged repository.
- **active**: the same, with one file rewritten, one commit and one branch moved before each refresh (12 times). Fixture git calls are told apart by lacking the app's `-c`; none were mis-attributed (the idle run asserts every process has `-c`).
- The app's refresh is event-driven, not a timer, so the per-minute figure assumes 12 refreshes a minute and is an assumption; the per-refresh figure is the measurement.

Host load 17.4 on 18 cores for this run (74 for an earlier run with the same counts and shapes, times about 1.4x lower). Times are for ranking, counts are exact. One run each.

### Idle (715 processes, 59.6 per refresh, 29.0 s git wall over 12 refreshes)

| rank | by count | n | total wall | each |
| --- | --- | --- | --- | --- |
| 1 | `status --porcelain=v1 -u -z` | 456 | 21,709 ms | 47.6 ms |
| 2 | `diff --no-ext-diff --shortstat` | 204 | 6,734 ms | 33.0 ms |
| 3 | `worktree --porcelain -z` | 36 | 414 ms | 11.5 ms |
| 4 | `symbolic-ref --quiet` | 12 | 60 ms | 5.0 ms |
| 5 | `for-each-ref --format=%(refname)%00%(objectname)` | 2 | 15 ms | 7.3 ms |

By wall time the order is the same for the first four; the fifth is `for-each-ref --format=%(HEAD)...` (1 x 31 ms).

### Active (1,073 processes, 89.4 per refresh, 35.0 s git wall)

| rank | by count | n | total wall | each |
| --- | --- | --- | --- | --- |
| 1 | `status --porcelain=v1 -u -z` | 456 | 24,691 ms | 54.2 ms |
| 2 | `diff --no-ext-diff --shortstat` | 204 | 6,578 ms | 32.3 ms |
| 3 | `symbolic-ref --quiet` | 132 | 810 ms | 6.1 ms |
| 4 | `for-each-ref --format=%(refname)%00%(objectname)` | 73 | 685 ms | 9.4 ms |
| 5 | `remote` | 60 | 332 ms | 5.5 ms |

By wall time the fifth is `worktree --porcelain -z` (36 x 373 ms total).

### What it says

- `status` and `diff --shortstat` are 92% of idle processes and 98% of idle git wall time (28.4 of 29.0 s). Per refresh that is 38 `status` and 17 `diff --shortstat`: one per worktree, from the worktree listing at Full depth and the insights snapshot, each of which scans the working tree.
- The reads an in-process reader could answer from refs and the commit graph (`symbolic-ref`, `rev-parse`, `for-each-ref`, `merge-base`, `rev-list`, `show-ref`, `remote`) are **17 processes, 2.4% of idle count and 0.4% of idle wall**. In the active scenario, where every refresh follows a ref move, they are 349 processes (32.5% of count) but 2.9 s of 35.0 s (8.4%) of wall time.
- Phase 2 was **not started**. The card's gate says to stop when the hot spawns are not reads that can be answered safely in-process. The hot ones here are working-tree scans, which depend on the index and the file system and not on refs or the commit graph, and the ref reads that are left are cheap (2 to 9 ms) after the ref cache. Removing all of them would save at most about 0.4% of idle wall and 8% of active wall.
- Where the time is: the worktree listing and the snapshot each scan every worktree. Making that scan once per refresh, or skipping worktrees whose index and HEAD stamps have not moved, is the lever; neither is a ref read. Recommended as its own card.

## 2026-11-08: one status per worktree per pass, shortstat skipped by a stamp (ft-b7a499bf, wave 2)

The profile above named the lever: the listing, the snapshot, the collision scan and `get_status` each read every worktree. Now one owner reads each worktree (`status_cell` in `engine/worktree.rs`) and `diff --shortstat` is skipped when a stamp proves nothing it depends on moved (`diff_stamp`, same file). Bench: the same `git_inprocess_reads` (18 worktrees, 17 linked and dirty, 12 refreshes after a warm-up) and `command_timings`.

**Method.** One release bench build; "before" is that modified build with reuse disabled by a temporary environment switch (`status_cell` always leads, `diff_stamp` never skips; the switch was removed before the commit), not a build of the unmodified base; "after" is the same binary without the switch. The "before" counts reproduce the 2026-11-06 table (38 status and 17 shortstat per refresh), which is the check that the switch restores the old behaviour. One run each; host load 14 to 24 on 18 cores, so times are for ranking and counts are exact.

| scenario | before: status / refresh | after | before: shortstat / refresh | after |
| --- | --- | --- | --- | --- |
| idle (12 refreshes) | 456 / 12 = 38 | 444 / 12 = 37 | 204 / 12 = 17 | 0 in two of three runs; 17 in the third (one refresh's worth: the warm-up ended inside the 3 s racy window, so the first counted refresh measured and stamped) |
| active (a commit, a rewritten file and a moved branch in main per cycle) | 456 / 12 = 38 | 444 / 12 = 37 | 204 / 12 = 17 | 17 over the 12 refreshes (inferred: the first counted refresh, whose files were still inside the 3 s racy window; not broken down) |

Processes per refresh: idle 59.6 to 41.3 (44.5 in the run that measured once), active 90.0 to 73.3 (74.8 in the repeat). The first after run showed idle `status` at 92.8 ms each against 40.5 ms in its active phase; two interleaved repeats (before, after, before, after, load 13 to 16) gave 30.9 and 35.1 ms before and 32.9 and 33.6 ms after, so the 92.8 ms was host load (24 on 18 cores during that run), not the change. Status falls by one because a snapshot used to read the main checkout twice (`get_status`, then its row); it does not fall further because each of the refresh's calls (`get_status`, the Full listing, the snapshot) is a separate caller that asked after the previous one finished, and a read is only ever handed to a caller that asked before it began. Skipping status for an unchanged worktree is not delivered: with today's non-recursive root watcher nothing proves a worktree unchanged (a deeper edit surfaces only as an index or ref write), and ft-c242f35b / ft-28c58695 refused a HEAD and index stamp for the same reason. It needs a recursive per-worktree watcher, a bounded reuse window the caller opts into, or gix (AC4), an owner decision.

`command_timings` (min of 15, load 0.8x before and 1.3x after, so the after column is the harder one):

| row | counter before to after | min before | min after |
| --- | --- | --- | --- |
| `insights snapshot` | `git_processes` 27 to 26 | 250.7 ms | 247.2 ms |
| `list_worktrees full` | `git_processes` 42 to 42 (the counted pass is the first Full listing of a fresh fixture, so it is cold) | 474.8 ms | 234.8 ms |

This change takes the snapshot from N+1 to N status reads (27 to 26 processes in the bench). The committed baseline for `insights snapshot` `git_processes` stays at 21: the gap to what the bench measures (and `facets_ok` 10 against 7, plus the `catch_up` and `pulse unsigned 500` time rows) is drift that predates this change and is tracked on ft-f069aa42; the baseline must not absorb it, so those rows still fail `bench-compare` as they did before. The 27 above came from a build with reuse disabled by a temporary switch, not from a build of the base. `list_worktrees full` keeps its counter at 42 on purpose: the counted pass is the first Full listing of a fresh fixture, whose files are inside the racy window, so it measures every worktree; the timed samples that follow are warm and skip the shortstat, so the row's counter describes the cold listing and its time the warm one. A warm-up before the counted pass would make the counter depend on the 3 s window, which is why it was not added.

**What keeps a stale answer from being served.**

- A shared status read is reused only if it *began* at or after the caller's `not_before`, which is by default the moment its pass asked. A read already running when a caller arrives is never its answer (`a_listing_already_reading_is_never_handed_to_a_later_caller` still holds). The hook-path collision memo passes `now - 5 s`, as its own memo did, and re-reads the worktrees a positive names with `not_before = now`. `merge_and_teardown`'s safety check keeps the default.
- Cells are keyed by canonical path and admission class, hold one answer of at most 256 KiB, are capped at 512 and evict a removed worktree first. A failure, a refusal and a deadline cut are never kept; a failure reaches only the callers waiting on that read.
- The shortstat stamp holds HEAD's commit (read from the files, no process), the pass's status bytes, the index, every changed path's device, inode, size, mtime and ctime (both sides of a rename) and the repository and user config, plus the attributes files git reads for every diff (the repository's `info/attributes`, `$XDG_CONFIG_HOME/git/attributes` and its `~/.config` default, and each file `core.attributesFile` names; a config that sets the key in a form that cannot be read with certainty measures every time). It is captured before the diff and again after, kept only if equal, and refused while any timestamp is inside `ref_cache`'s racy window. A directory among the changed paths (a submodule), an unreadable or unexplained-absent path, a non-UTF-8 name, an untracked `.gitattributes`, a reftable store, more than 1,024 changed paths or a non-unix target measure every time. Entries live 60 s and are capped at 64. Files a config `include`s are not stamped; the 60 s bound is what covers them, as in `ref_cache`.
- A read with no caller deadline that ends at git's own 90 s limit ends every waiter on it with the same error at the same moment; only a cut that was a caller's deadline is retried by the next waiter.
- `changed_paths_only` (a pathspec-limited status) is a different question and is not routed through the cell.

## 2026-11-10: `get_status` numstat limited to the reported paths, up to 100 (perf1109-refresh-scope, F-3)

`get_status` read `git diff --numstat -z` (and `--cached`) over every index entry to find churn for the few paths `status` had just named. It now passes those paths as literal pathspecs behind `--` (both sides of a rename or copy), and reads the whole tree when there are more than `MAX_NUMSTAT_PATHSPECS` = 100 paths, more than 16 KiB of them, a path that is not valid UTF-8, or a path `listing_must_match_path_exactly` names (`*?[:`, which Git for Windows mishandles after `:(literal)`). A numstat that fails still fails the report.

Bench: `repo_read`, `numstat_paired` (`GITPULSE_BENCH_ONLY="50k files" GITPULSE_BENCH_ROUNDS=21 cargo bench --bench repo_read`). Synthetic repository: 50,000 files in 500 directories, 24-line files, 2 commits; one repository per dirty count shared by both arms. n=21 pairs per count after 2 discarded rounds. Each round does one untimed status read, then runs both arms in an order that alternates by round. Host load 11.9 at the start of the run and 9.3 at the end on 18 cores. The "whole" arm is `get_status_whole_tree_numstat`, the read this replaced. Median ms [min..max]; "paired" is limited minus whole per round, "smaller" is the rounds in which limited was faster:

| dirty | wall limited | wall whole | paired median, smaller | child CPU limited | child CPU whole |
|---:|---|---|---|---|---|
| 1 | 128 [114..172] | 159 [146..206] | -32, 20/21 | 482 [443..829] | 897 [859..988] |
| 50 | 139 [123..172] | 158 [140..508] | -21, 20/21 | 523 [403..832] | 935 [846..1065] |
| 100 | 144 [135..168] | 155 [150..165] | -11, 19/21 | 585 [531..881] | 1032 [959..1075] |
| 200 | 180 [168..199] | 186 [161..234] | -4, 13/21 | 964 [909..1291] | 965 [856..1260] |
| 300 | 196 [177..245] | 198 [177..226] | +3, 8/21 | 971 [894..1279] | 982 [883..1340] |
| 500 | 219 [205..247] | 218 [202..270] | -2, 14/21 | 946 [889..1337] | 963 [900..1308] |
| 2000 | 405 [343..563] | 409 [364..440] | -3, 11/21 | 1179 [1125..1449] | 1183 [1127..1474] |

Above 100 both arms are the same code (the shipped read falls back), so the rows at 200 to 2000 are four null checks: the arms agree within their spread (paired medians -4, +3, -2, -3 ms). The run also aborts if the 2000 pair disagrees beyond the smaller arm's inter-quartile range; it passed.

What this saves: child CPU, about 46% at 1 dirty file, 44% at 50, 43% at 100. Wall time improves by 10 to 30 ms (7 to 20%) at 1 to 100, with the limited arm faster in 19 or 20 of 21 rounds; at 50 the medians differ by 19 ms but the whole arm's max is an outlier (508), so read the paired column. What it does not save: anything above 100, which is the whole-tree read again.

Why the cap is 100. The same bench before the cap was lowered (cap 512, same repository shape, load 9 to 15), limited minus whole in median wall: 1 dirty -29 ms, 50 -23, 100 -10 (17/21, min 139 vs 154), 200 +16 (5/21, min 194 vs 172), 300 +31 (2/21), 500 +57 (1/21); the same-code pair at 2000 read +16 (7/21), the noise floor. Raw `git diff --numstat -z` with one literal pathspec per dirty file at 2000: 746 ms against 322 ms whole tree, limited smaller in 0 of 21. So pathspec matching cost grows with the list; beyond about 100 paths it costs more wall time than the whole-tree stat pass it avoids, though child CPU stayed lower up to 500 (about -24%). The rule took the largest measured count whose median and min are not worse, erring low. Not measured: path depth and length (the 16 KiB byte bound caps argument size regardless), and counts between 100 and 200.

Earlier numbers in this work that should not be used: the first two tables (4 counts, then 7 counts) queued each pair's arms in a fixed order, so the first arm paid the cold file-system cache and looked slower even at 2000 where both arms ran the same code. Their child-CPU columns were probably less affected but showed the same bias.

## 2026-11-06: repository tuning thresholds (ft-6b68be32)

The Storage panel may offer, and on a click apply, three changes: `core.untrackedCache`, `core.fsmonitor` and `git maintenance start` (owner decision, 2026-11-06). Each is offered only from a threshold taken from the measurements below (`storage/repo_tuning/advice.rs`; the test `nothing_is_offered_below_any_threshold` and `each_offer_starts_exactly_at_its_threshold` pin them). Nothing is offered below its threshold, and an input that could not be read offers nothing.

**Method.** `scripts/bench-git-tuning.mjs <packs|loose|files>`: throwaway repositories under a scratch directory built with `git fast-import` (4,000 commits, 4 changed files each, 2,000 files, for `packs`; 500 files for `loose`), git 2.54.0 (Apple Git-157), `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_OPTIONAL_LOCKS=0`, `core.commitGraph=false` so object lookups are what is timed. Arms are interleaved (every round runs each arm once, order rotated), 9 rounds (7 for `files`), min of N reported. The machine was loaded the whole time (load average 17 to 40 on 18 cores, M5 Pro, macOS 27), so the noise floor is wide: at `packs=1` the three arms are the same repository content and differed by up to 1.21x on a history walk and 0.63 to 1.96x on `status`. **`status` figures from `packs` and `loose` are therefore not used**; a history-walk ratio is read only when it is clearly outside about 1.2x. The tables give min-of-9 ratios against the baseline arm (below 1 is faster); raw logs were kept in the lane scratch directory, not committed.

### Packs, and a multi-pack-index (`packs`)

One pack is the baseline. The packs were cut from the same history (`pack-objects` per slice), 286 being 4,000 commits one slice each.

| packs | rev-list --count | log -n 200 --stat | log -- path | rev-list --objects |
| --- | --- | --- | --- | --- |
| 10 | 0.94 | 0.89 | 1.09 | 0.97 |
| 30 | 1.05 | 1.01 | 1.10 | 1.02 |
| 100 | 1.23 to 1.44 | 1.04 to 1.13 | 1.32 to 1.38 | 1.15 to 1.22 |
| 286 | 1.78 to 1.97 | 1.43 | 1.61 to 1.86 | 1.59 to 1.77 |

(Where two figures are given they are the two runs, `packs.md` then `packs2.md`.) Many packs cost a history walk 1.2 to 1.4x at 100 and 1.6 to 2.0x at 286, and nothing outside noise at 30 or fewer. Two things did **not** help, and are why pack count is not an offer:

* A multi-pack-index written over the many packs was no faster than the many packs themselves (`rev-list --count` 1.03, 0.91, 1.11, 1.44, 1.97 against 0.97, 0.94, 1.05, 1.44, 1.97 for no index). It is reported by the detector (`midx`) and not offered.
* One `git maintenance run --task=incremental-repack` over 100 and 286 equal-sized packs left 101 and 287 packs (it added one), and the walk was as slow as before (1.33 and 1.96x `rev-list --count`). Consolidating them is `git repack -a -d`, a different and heavier action that this change does not offer.

### Loose objects (`loose`)

The same history held as loose objects, against packed.

| loose objects | rev-list --count | log -n 200 --stat | log -- path | rev-list --objects |
| --- | --- | --- | --- | --- |
| 1,571 | 1.31 | 8.0 | 1.67 | 2.76 |
| 5,471 | 2.00 | 8.9 | 4.03 | 6.70 |
| 15,235 | 3.18 to 4.80 | 8.2 to 9.2 | 7.2 to 7.6 | 12.6 to 12.8 |
| 39,690 | 7.98 | 11.8 | 12.0 | 16.1 |

After one `git maintenance run --task=loose-objects` on the 15,235-object repository the walk was back to the packed figure: 1.09, 1.00, 1.04 and 1.10x for the four operations (one pack made; the loose copies are left for `prune-packed`). That is the action `git maintenance start` schedules, and the one measured benefit that supports an offer.

### Untracked cache (`files`), corrected twice

The first version of this section compared a plain repository against one with `feature.manyFiles` whose index had been rewritten and whose untracked cache primed, and showed `status` at 0.28 to 0.87x. A review control (a plain repository after one ordinary, index-refreshing `git status`) matched the primed arm, so that comparison is withdrawn, with its index-size figures. The re-measurement below replaced it, and a second pass then found that its headline number did not apply to Waylode's own status reads.

**Method.** Four repositories per size from one `fast-import` commit (N files in 100 directories, one untracked `extra.txt`): `default`, `default-b` (a second plain copy, the identical-arm control), `manyFiles` (`feature.manyFiles=true`) and `untracked cache only` (`core.untrackedCache=true`). In all four, one ordinary `git status` with `GIT_OPTIONAL_LOCKS` unset, so git may write the index. Then reads with `GIT_OPTIONAL_LOCKS=0` are timed, interleaved, min of 11 to 15 rounds. Load average 10 to 30 on 18 cores. `scripts/bench-git-tuning.mjs files`.

Noise floor: the identical-arm control differed from `default` by 0.96 to 1.06x on every operation.

| invocation | files | manyFiles | untracked cache only |
| --- | --- | --- | --- |
| `git status --porcelain` (default untracked mode) | 20,000 | 0.69, 0.69, 0.69, 0.71, 0.74 | 0.74, 0.72, 0.77 |
| | 40,000 | 1.00, 0.67, 0.68 | 0.65 |
| | 100,000 | 0.63, 0.66, 0.89 (heavy load) | 0.93 (heavy load) |
| `git status --porcelain -z` | 20,000 | 0.68 | 0.74 |
| **`git status --porcelain -u`** (all untracked files) | 20,000 | 0.97 | 1.01 |
| **Waylode's argv** (`-c core.quotepath=off status --porcelain=v1 -u -z`) | 20,000 | 0.98, 1.04 | 0.98, 1.04 |
| | 40,000 | 1.00 | 0.97 |

(Each cell is one run; the control, `ls-files` and one-file `add` stayed 0.90 to 1.07x throughout.)

What it shows, and what it does not:

* **An ordinary `git status` is about a quarter to a third faster** with the untracked cache, in nearly every run at 20,000 and 40,000 files, well outside the noise floor. One 40,000-file run showed no gain and one 100,000-file run under heavy load showed 0.89 to 0.93x.
* **`-u` is what removes the gain, not `-z`.** With `--untracked-files=all` the cache did nothing measurable (0.97 to 1.04x). Waylode's own status reads (`GitReader::STATUS_ARGV`) pass `-u`, so **this change does not speed up Waylode's own reads**. It speeds up a person's own `git status` in a terminal, and any tool that runs it in the default mode. The earlier table was labelled "GitPulse-style" because it set `GIT_OPTIONAL_LOCKS=0`, but it used the default untracked mode; that label was wrong.
* **The gain is the untracked cache's, not the index format's.** After the refreshing `status` the `manyFiles` index was still format 2 (read from the header) and about 4.6 KB (4,586 to 4,587 bytes) **larger** than the plain one (the untracked-cache extension), not smaller. The cache-only arm matched `manyFiles`. `index.version=4` and `index.skipHash` were not shown to help, and they carry the compatibility costs (git older than 2.40 reports a corrupt skipHash index on `fsck`, git older than 2.13 refuses the index). So the offer is `core.untrackedCache`, not `feature.manyFiles`; the latter is detected and reported, never offered or written.
* **The gain needs git to write the index once with the cache**, which is the next ordinary `git status` (with locks) after the key is set. Nothing changes at the click, and Waylode's own reads cannot do it, because `GIT_OPTIONAL_LOCKS=0` never lets `status` write the index. The preview says so.
* Direct evidence for the cache alone is the `untracked cache only` column (five runs). The `manyFiles` cells attribute to it by inference.

**Reconciliation with the 2026-10-13 spike below.** That spike's "`core.untrackedCache` showed no effect" does not contradict this; both are right for the invocation they measured. The spike timed Waylode's argv in `gitpulse` mode and `status --porcelain=v1 -u -z` in `plain` mode, both with `-u`; it did let git write the index (two ordinary priming runs) and checked the `UNTR` extension was present. I re-ran that script today on a synthetic 40,000-file repository: `untrackedCache` 1.00x (gitpulse argv) and 0.95x (plain argv, which still has `-u`) with `UNTR` present, and `fsmonitor` 0.71x and 0.75x, the same picture as its table. The difference is the untracked-files mode, `-u` against the default, shown directly in the table above. The spike's table stands for the invocation it measured, and that note is added under it.

**Threshold.** 20,000 tracked files, the smallest size measured. The offer is a strict subset of what the owner approved (one of the two config keys, `core.untrackedCache`, in place of `feature.manyFiles`). A repository whose index is a split index (the `link` extension, or a `sharedindex.*` file beside an unreadable index), with `core.splitIndex` set, or with a split index in another worktree, is never offered it. On git 2.54, `feature.manyFiles` over a split index was reproduced breaking add-then-commit and crashing `git status`; `core.untrackedCache` alone over a split index (in config, as the index's own extension, and with a delta past `splitIndex.maxPercentChange`) was run for several add, commit and status rounds at 5,000 and 30,000 files and did not reproduce it. It is refused anyway, because which part of `feature.manyFiles` breaks the split index was not isolated.

**Undo.** `git config --local --unset core.untrackedCache` alone leaves the untracked cache in the index: git keeps what the index has when the key is unset, and it stayed after a further index write (run on git 2.54, `UNTR` present before and after). `git update-index --no-untracked-cache` removes it, with no warning when run after the unset; `git help update-index` says it takes effect immediately, whatever the key. The preview lists both, in that order, and runs neither.

### fsmonitor

Unchanged from the 2026-10-13 spike below: 1.29 to 1.73x slower under about 10,000 tracked files, parity near 6,000, 20 to 45 percent faster at 40,000 and above. **40,000 tracked files**, on macOS only (the only platform measured), and only for git 2.36.0 or newer. The boolean value and the built-in daemon arrived in 2.36.0: git's `Documentation/config/core.txt` at v2.35.1 and v2.35.2 describes only a hook command, and at v2.36.0 it says that if `core.fsmonitor` is set to true git enables the built-in daemon, and that older git reads `true` as a hook path. It was not re-measured today.

### Thresholds, as shipped

| change | offered when | evidence |
| --- | --- | --- |
| `core.untrackedCache` | 20,000 or more tracked files (exact count, index walked and valid), key unset, `feature.manyFiles` not on, no split index here or in another worktree | the corrected `files` table; speeds an ordinary `git status`, not Waylode's own `-u` reads. `feature.manyFiles` is detected, never offered |
| `core.fsmonitor` | 40,000 or more tracked files, macOS, key unset, git 2.36.0 or newer | the 2026-10-13 spike |
| `git maintenance start` | about 6,700 or more loose objects and past `gc.auto`, not registered, `gc.auto` and `maintenance.auto` not turned off | the `loose` table and the `loose-objects` task row |
| pack count, multi-pack-index | never offered; reported only | the `packs` tables |

An unset key is the only one offered for: any value the person set (`false`, a hook path, `true`) is respected.

## 2026-11-07: worktree create critical path, BEFORE (ft-8de63fe1c732adcc2fecf7da50053f4f, branch `b1106/worktree-create-fast`)

`cargo bench --manifest-path src-tauri/Cargo.toml --bench worktree_create` drives `engine::worktree::add_worktree_with_devmap` with the arguments `gitpulse_worktree_create` passes (default `CacheSelection`, `DevmapMode::Copy`, hooks on) on a trusted synthetic fixture: 3 000 tracked files plus 400 Rust files, an ignored `node_modules` of 25 000 small files, and a nested `sub/Cargo.toml` with a 300-file `sub/target`. `GITPULSE_BENCH_REPO=<path>` runs it on a real checkout instead. Rows are interleaved with a rotating start; `t_*` are milliseconds after `.git` appeared, polled every 2 ms.

Smoke run, n=3 (1 warmup), release profile, load 12.4 on 18 cores, current source (main 064839f0), APFS. This is the only BEFORE reading so far. It is n=3 and the phase poller in that run mis-named two paths (checkout, nested target) and the fixture has no `cas/`, so only four phases were seen; the poller is fixed in the committed bench but not re-run, see below.

| row | min | p50 | max | notes |
| --- | --- | --- | --- | --- |
| create e2e (share_cache) | 1.32 s | 1.43 s | 2.64 s | t_store 817 ms, t_csr 820 ms, t_overlay 955 ms, t_node_modules 1331 ms (medians) |
| `cp -c -R node_modules` (baseline) | 2.99 s | 3.22 s | 3.92 s | the fixture's 25k files |
| `clone_ignored_caches` (node_modules + sub/target) | 515 ms | 587 ms | 712 ms | 2 caches |
| `sync_worktree_overlay` alone | 53 ms | 74 ms | 126 ms | clean worktree, no deltas |

What this says, and what it does not:

- On current source the node_modules clone is already faster than one `cp -c -R` (0.59 s against 3.2 s for the whole cache clone, both caches). `clone_tree` (`engine/cow_clone.rs`) takes `clonefile(2)` on the directory root for a non-`require_clone` copy, and only falls back to `copyfile` recursion. So per-file walking is not what the create path does on macOS today. The 15-17 s on the card was measured on the installed binary, which predates 29a61881 (per the card); it is not reproduced here.
- The overlay sync is not a 9 s gap on this fixture (the whole alone-call is 74 ms, the create reaches overlay.json at about 0.96 s, concurrent with the cache clone). A real repository's gap is not reproduced by this fixture; it needs a run on the real shape (`GITPULSE_BENCH_REPO`), which was not completed (below).
- The fixture's `sub/target` is 300 files. A real `src-tauri/target` is about 10 GB and goes through `rewrite_build_outputs`; that is the likely remaining cost and is not measured here.

## 2026-11-06: worktree create, first end-to-end runs of `worktree_create` (lane wtbench, base cd9be37a)

The bench had never run end to end. It runs unmodified at cd9be37a: no code fix was needed, so there is no regression test. Spawn path: the fixture's `devmap build --manifest` goes through `output_locked()` and the `cp -c -R` baseline through `status_locked()`; the bench asserts the build left a store and that `cp` exited 0, and both rows produced samples, so both spawn calls ran (no spawn counter exists to cite). `phases_seen=6` in every run (7 phases minus `cas`, which this fixture does not have), so the poller fix from 1c74e31d works.

Setup: `devmap` copied to scratch (`devmap 0.2.5, store schema 29, build 947090b7fa87`) and pinned with `GITPULSE_DEVMAP_BIN`, so a mid-run swap of `~/.local/bin/devmap` cannot change results. Synthetic fixture (3 000 tracked + 400 Rust files, 25 000-file `node_modules`, 300-file `sub/target`), APFS, 18 cores, bench profile for the full runs (dev profile for the smoke), engine code of cd9be37a (not the uncommitted edits in the main checkout). The host was loaded the whole time (load 16.8, 18.2 and 30.4 at the three starts), so absolute times are inflated.

| run | profile | n | create e2e min / p50 | `cp -c -R node_modules` min / p50 | `clone_ignored_caches` min / p50 | overlay sync min / p50 |
| --- | --- | --- | --- | --- | --- | --- |
| smoke | dev | 3 | 1.72 s / 1.80 s | 4.27 s / 5.31 s | 577 ms / 613 ms | 38 ms / 43 ms |
| full 1 | bench | 5 | 1.83 s / 1.90 s | 4.60 s / 6.29 s | 548 ms / 700 ms | 42 ms / 62 ms |
| full 2 (identical config) | bench | 5 | 2.55 s / 3.93 s | 4.82 s / 13.05 s | 691 ms / 798 ms | 50 ms / 55 ms |

Median per-phase `t_*` ms after `.git` appeared, full 1 then full 2: checkout 604 / 2145, store 1227 / 3155, csr 1232 / 3163, overlay 1369 / 3289, node_modules 1844 / 3846, nested target 1862 / 3864.

- Noise floor: identical config, back to back, moved the create min by 39% (1.83 s to 2.55 s) and the `cp` p50 by 2x, with the host load at 17 to 18. Only the ordering is stable: create e2e < `cp -c -R` in every run, create min is 0.40x to 0.53x of the `cp -c -R` min, and the cache clone alone is 0.12x to 0.14x of it. Absolute numbers carry about 40% noise at this load; the stable minima are 1.7 to 1.8 s (smoke and full 1).
- The ~1.4 s hypothesis is not confirmed on this host. The earlier smoke (quieter) saw 1.32 s min; under load 17 to 30 the create takes 1.7 to 2.6 s. The create is ~1.3 to 1.7x the 1.4 s claim, which fits "milliseconds to low seconds on a fixture", not 19 s. This does confirm that current source does not take anything like 15 to 19 s on a fixture, which leaves the stale-installed-binary explanation standing but unproven; no installed binary was run here.
- Where the time goes (full 1): checkout is ready at ~0.6 s, the store (DevMap seed) at ~1.2 s, the overlay at ~1.4 s, and the caches at ~1.85 s, so the cache clone (0.55 to 0.7 s alone) overlaps the store seeding, and the nested target and node_modules finish last. A real `src-tauri/target` (about 10 GB, `rewrite_build_outputs`) is not modelled by a 300-file fixture; `GITPULSE_BENCH_REPO` was not run.
- Run 2 is not a better or worse build: same binary, same fixture, same devmap. Do not read its slower create as a regression.

## 2026-11-07: gix in-process status, parity and per-scan cost (ft-75cf4dff, pulled forward from ft-b7a499bf AC4)

Question: is gix's in-process status correct against `git status --porcelain=v1 -u -z` (the 47.6 ms idle spawn in the git spawn profile above), and is it cheaper per scan? Standalone crate `crates/git-status-parity/` (own `Cargo.lock`, no workspace; `src-tauri/Cargo.toml` and `Cargo.lock` untouched). gix 0.90.0 (latest on crates.io on 2026-11-06), `default-features = false`, features `status` and `sha1`. A crate feature `max-performance` adds gix's own `max-performance` bundle. Written against the 0.90.0 docs.rs pages for `gix::status` (`Repository::status`, `Platform::{untracked_files, index_worktree_submodules, into_iter}`, `Item`, `index_worktree::Item::summary`); the compiler was the check on the rest.

Commands:

- Parity: `cargo test --manifest-path crates/git-status-parity/Cargo.toml -- --nocapture` (prints the table below).
- Cost: `GSP_FILES=3000 GSP_ROUNDS=40 cargo bench --manifest-path crates/git-status-parity/Cargo.toml [--features max-performance]` (release profile, `harness = false`; `GSP_FILES` 600 or 3000, `GSP_DIRTY` modified files per worktree, default 3).

### Parity (39 cases, plain-`git` fixtures, gix `UntrackedFiles::Files`, submodules `check_dirty: true`)

Both sides are reduced to sorted `(path, X, Y)` rows; git runs with `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_NOSYSTEM=1` and a scratch `HOME`, and gix is opened in the same process environment. **38 match exactly; 1 diverges and is pinned by the test** (a gix change that fixes or alters it fails the test).

| area | cases | result |
| --- | --- | --- |
| clean, modified, staged add, add then modify, staged then modify (`MM`), worktree delete, staged delete, staged delete then recreated (`D ` plus `??`) | 8 | match |
| staged rename, staged rename plus modify (`RM`) | 2 | match |
| untracked file, untracked dir (nested files listed), empty untracked dir (not listed) | 3 | match |
| ignored (`*.log`, `build/`), nested `.gitignore` with negation and anchored pattern, `info/exclude` | 3 | match |
| submodule clean, new commit inside, modified content inside, untracked content inside | 4 | match (gix needs `check_dirty: true`; the default `false` would not see content changes) |
| cone sparse checkout (modified and untracked inside the cone, rest absent) | 1 | match |
| symlink added, retargeted, dangling untracked, file replaced by symlink (`T`) | 4 | match |
| case-only rename staged (`git mv c.txt C.txt`), case-only rename on disk only (git: clean) | 2 | match (APFS, case-insensitive) |
| CRLF: `core.autocrlf=true` and `.gitattributes text=auto`/`eol=crlf` rewritten stat-dirty but content-clean, real change under CRLF, LF index vs CRLF worktree (git says `M`; gix agrees), no normalisation | 5 | match |
| exec-bit change, staged and unstaged; stale stat (touched, same bytes) | 3 | match |
| intent-to-add (`git add -N`: git prints ` A`), plus a staged modification beside it | 2 | match |
| status run inside a linked worktree while the main checkout is dirty differently | 1 | match |
| merge conflict (both modified) | 1 | **diverges**: git `UU a.txt`, gix reports ` U a.txt` |

The one mismatch is the conflict code only. gix's `index_worktree::Item::summary()` collapses a conflict to `Summary::Conflict` and the harness maps it to the worktree letter, so the stage pair (`UU`, `AA`, `DU`, ...) is lost; the path is reported, so "this file is conflicted" is right and the exact two-letter code is not. The detailed stages are in `EntryStatus::Conflict`, which this harness does not decode; an adoption would map them. Waylode's own use of the porcelain codes decides whether that matters.

Not covered, said plainly: other conflict shapes, rewrites in the worktree (`index_worktree_rewrites`, git does not report them in porcelain v1), copy detection, `core.fsmonitor`/untracked-cache interplay, `skip-worktree` set by hand outside a sparse checkout, paths that are not UTF-8, and nested repositories that are not submodules. A fixture that passes is evidence about that fixture, not a proof for every repository. Read against the one pinned case: the oracle can fail, it did.

### Per-scan cost

Fixture shape (the phase-1 profile, scaled): one main checkout plus 17 linked worktrees, **every one dirty** (3 modified files and 1 untracked file each; 72 status rows per sweep), 30 directories. Two sizes: 600 tracked files (the profile's) and 3,000. One **sweep** is one status of all 18 worktrees in order (one Waylode refresh), and the per-scan figure is the sweep divided by 18. Each round runs every arm once with a rotating start (interleaved); round 1 is a warm-up and is dropped. Arms: `git status --porcelain=v1 -u -z` spawned (output parsed to rows); the same arm a second time under another label (the noise floor); `git status -uno`; gix with `Repository` handles opened once outside the timing (warm) and with `gix::open` inside the timing (cold), each with untracked `Files` and `None`. Before any timing the bench asserts gix's rows equal git's for every worktree (0 mismatches in all runs). Release profile, git 2.54.0 (Apple Git-157), M5 Pro, 18 cores, APFS, hermetic git config (the app's `-c` pairs are not added, and the profile's 47.6 ms was taken under load 17; these runs were under load 18 to 39, so absolute milliseconds are not comparable with it, ratios are).

**Noise floor** (git spawn timed twice per round): paired ratio 0.94x to 1.16x at n=15 (600 files, lean); 0.53x to 1.25x at n=40 (3,000 files, lean, load 39); 0.77x to 1.43x at n=40 (3,000 files, max-performance). Min over min of the two copies is 1.00x to 1.03x. A gap has to clear the min/min figure and, for a claim about one round, the paired range.

Min-of-N sweep time in ms (per scan in parentheses), and ratio to `git spawn -u`:

| arm | 600 files, lean, n=15 | 3,000 files, lean, n=40 | 3,000 files, max-performance, n=40 |
| --- | --- | --- | --- |
| git spawn `-u` | 371.3 (20.6), 1.00x | 276.5 (15.4), 1.00x | 315.8 (17.5), 1.00x |
| git spawn `-u`, second copy (noise floor) | 368.4, 0.99x | 267.9, 0.97x | 311.3, 0.99x |
| git spawn `-uno` | 332.2, 0.89x | 246.7, 0.89x | 269.9, 0.85x |
| gix warm, untracked Files | 97.5 (5.4), 0.26x | 180.1 (10.0), 0.65x | 76.5 (4.3), 0.24x |
| gix warm, untracked None | 78.0 (4.3), 0.21x | 134.8 (7.5), 0.49x | 72.4 (4.0), 0.23x |
| gix cold open, untracked Files | 122.3 (6.8), 0.33x | 180.8 (10.0), 0.65x | 87.8 (4.9), 0.28x |
| gix cold open, untracked None | 80.3 (4.5), 0.22x | 143.0 (7.9), 0.52x | 85.6 (4.8), 0.27x |

Medians and maxima are in the bench output; for example gix warm Files at 3,000 files and max-performance has median 88.6 ms and max 222.4 ms against git spawn's 357.9 and 628.8. An earlier n=15 run of the lean 3,000-file arm had a noisier floor (A against A' min/min 1.28x, so its 0.56x is not used).

What it says:

- **Cheaper, by more than the noise.** With gix's own performance bundle, a sweep is about 4x cheaper than spawning (76 against 316 ms, 4.3 against 17.5 ms per scan, n=40, floor 1.01x). With the lean feature set it is 3.8x cheaper at 600 files and only about 1.5x at 3,000 files under load 39, so the lean set (no `parallel`) leaves most of the win on the table at size. The bundle enables more of gix's own optional dependencies (not counted here); that choice is the owner's and is not made here.
- **Warm against cold open barely matters** (0 to 25% across the three columns): opening a repository is not the cost, the index read and the stat/hash pass are.
- **Untracked `None` against `Files`:** small here (a few percent with the bundle; up to 1.3x lean at 3,000 files), because the fixture has only one untracked file and no large ignored trees. `git -uno` saves 11 to 15%. The fixture says nothing about a worktree with a large untracked or ignored tree (`node_modules`); that cost is in the directory walk and was not measured.
- Not measured: a clean tree, a repository with 20,000+ files, memory, CPU time (only wall time), and the cost of building the snapshot rows Waylode needs beyond (path, X, Y).

### Verdict: adopt with fallback

- **Correctness:** adopt for the 38 matching cases. For conflicted entries, fall back to the git spawn (or decode `EntryStatus::Conflict` and add a test per stage pair before trusting it); there is no other known mismatch.
- **Cost:** about 4x cheaper per scan with `max-performance`; 1.5x to 3.8x with the lean set. Note `diff --shortstat` (17 per refresh, 33 ms each in the profile) is not addressed by this card: this crate does not evaluate an in-process shortstat, so that cost remains unaddressed.
- **Conditions of adoption:** pick the gix feature set with the owner (the bundle is the one that gives the measured win), keep a spawn fallback on any gix error, and add the parity suite to the app's tests.
- **This crate is throwaway.** The adoption change in `src-tauri` deletes `crates/git-status-parity/` in the same commit (its fixtures and the table above move into the app's tests; the harness's `gix_status` mapping is the code to carry over).


## 2026-11-08: file-claim store append latency at a full store (ft-9cfa517403d3412725e753db97175cac, lane b1106w9/claims; row for ft-c0d9313f)

What: one `append_claim` into `<git-common-dir>/gitpulse/file-claims.jsonl` at its compaction threshold (cap 4096, 6,786 rows, about 2 MiB, realistic 311-byte rows), and six hook processes of 50 appends each against that store.

Where: Apple Silicon macOS, debug (unoptimized) test profile, `src-tauri/tests/claims_store_stress.rs`; the "before" numbers are the reviewer's attack tests run against the unmodified store at merge `759adb03`. Release builds are faster; none was measured.

| | before (every append past the threshold rewrote and fsynced the file, under the exclusive lock) | after (shared lock, no fsync, compaction every few thousand appends) |
| --- | --- | --- |
| one process, appends below the threshold | p50 3.06 ms, p99 5.79 ms, max 15.2 ms (n=1,265) | p50 48 to 68 us, p99 94 to 207 us (n=400, 5 runs) |
| one process, appends past the threshold | p50 23.1 ms, p99 43.9 ms, max 49.5 ms (n=1,735) | the single compaction in the 400: max 35 to 120 ms; every other append as above |
| 6 processes x 50 appends at the threshold | 252 of 300 failed on the 20 ms lock wait | 0 of 300 failed, 5 of 5 runs; 0 skipped lines |

The 20 ms lock wait was not widened. Why it holds now: appends take a shared lock, so they do not queue behind each other; only the compaction takes the exclusive lock, and it prepares the new file before asking for it and copies onto it what was appended meanwhile, so the lock covers one read of a short tail, one write and a rename. Hooks that cross the threshold together find the store already compacted and append to it instead of compacting again. The compaction itself (about 35 ms in this build) is outside the lock except for that write.

Not measured: the target of under 1 ms per append is met at p99 for the append alone in this build (0.2 ms), but the whole hook also reads the store twice (attribution and notices), each a lock-free read and parse of up to about 2 MiB; that read was not timed separately.

Round 3 (same lane): compaction now keeps every live row up to the cap (4,096 live rows after the stress run, where the half-cap compaction left about 2,340), and the new file is written before the exclusive lock is taken, so the lock covers a read of a short tail, one small write and a rename. Three more runs of the same tests, debug build, machine under load: 0 of 300 appends failed in each; single-process append at a full store p50 77 to 94 us, p99 0.21 to 1.6 ms, max 62 to 72 ms (the one compaction). A read is a lock-free parse of up to about 2 MiB: 28 to 59 ms in a debug build per the reviewer, not measured in release, and listed as a follow-up.

## 2026-11-08: steady `git rev-parse` rate, and who spends it (ft-cd18575e943d4aa0b55bc2df720bcc79)

What: the steady-state rate of `git rev-parse` launches with the verification driver holding 23 cards, before and after the head and base reads moved onto `ref_cache` (merged at `a1e1bc02`).

Where: the 2026-10-17 lane measurement from the card log (recorded here from that log; this build was not re-measured on 2026-11-08). The motivating export came from installed build 836adcf7 (1.4.0): `rev-parse=2,217,369` of about 2.42M launches, and between 04:32:35 and 04:42:35 (600 s) the counter rose by 4,521, about 7.5/s.

| | before | after |
| --- | --- | --- |
| steady `rev-parse` launches per second, 23 cards | 7.65/s | 0.38/s |

Method: the driver sweeps every `SWEEP_PERIOD` (3 s) and `settle()` reads each card's head once per sweep, so 23 cards over 3 s is 23 / 3 = 7.67/s, which matches the 7.5/s in the export. The lane run counted `git rev-parse` children launched over 60 s, two rounds, over 23 cards, then divided by the window. After the change the cost is one launch per card per cache TTL (a stamp younger than 3 s is never stored, so a hit is never stale). The target is at most 1/s; it was met in the lane. It has not been measured on an installed build; that re-measure stays open.

How to read the new field: the periodic gate line now ends with the call sites behind the `git rev-parse` total.

    WARN [spawn_gate] reactive admitted=... | background shed=... | top: git rev-parse=N git worktree=... | rev-parse by: verification_gate.current_head=A graph.refs.detached_head=B unattributed=C rest=D

- `rev-parse by:` lists at most the 5 largest sources, largest first, ties by name. `rest=` sums the sources not shown (it is absent when zero). A source is a fixed call-site name set with `process::with_spawn_source`, never a path or ref name.
- `unattributed` is a launch whose caller set no source. The share that is unattributed is the share still not accounted for; tag the biggest caller next.
- At most 32 distinct sources are kept; beyond that, new ones count under `other`.
- The counters are cumulative since process start, the same as `top:` and the class totals. To get a rate, take two lines and subtract; a single line says who has spent the most overall, not who is spending now.
- Only the launching caller is counted. A read that joined another caller's in-flight identical read (coalesced) launched nothing of its own, so the leader's source is credited and the joiner's is not.
- A thread that hops (`thread::scope`, a pool) starts `unattributed`; carry the source across with `with_spawn_source(current_spawn_source(), ...)`, as `current_admission()` is carried.

## 2026-11-09: macOS worktree root watched recursively, events filtered for delivery only (ft-cb978b2f6a22e7c93aa9f69715b40426)

On macOS the worktree root is registered with the same FSEvents stream as `.git`, which is recursive in the kernel; the backend's `NonRecursive` mode only discarded nested paths in user space. It is now `Recursive` (`watcher/filter.rs` `ROOT_WATCH_MODE`), so an edit, create, delete or rename at any depth announces `repo-changed` within the debounce instead of waiting for the 6 s status poll. Linux and Windows keep the non-recursive root watch (inotify holds a descriptor per directory; ReadDirectoryChangesW reports a whole tree).

What would flood the bounded event queue (a build writing thousands of files under `target/`) is dropped on the backend's own callback thread by the same classifier the debounce loop uses (`event_has_signal`), before it takes a slot. A full queue is answered with one full refresh, which is the cost the filter avoids.

### What the filter may be wrong about

Only delivery. The 6 s status poll reads every time, exactly as before this change, and nothing treats the absence of an event as proof that the worktree is unchanged. A path wrongly dropped therefore costs one refresh at most one poll late, which is what a nested edit cost before. The ignore list behind the filter is `git ls-files -o -i --directory`: it says which directories hold only ignored files now, not which are excluded by a rule (a `:build/` holding only a swap file is listed), and it can be stale (renaming a directory that holds a `.gitignore` leaves its old names listed). Two reproductions of exactly those cases are tests (`a_renamed_ancestor_of_a_rule_file_costs_at_most_a_poll`, `a_directory_listed_as_ignored_only_because_of_its_contents_costs_at_most_a_poll`): the event is dropped, the poll reads and shows the file.

Ignored FILES (not directories) that the same listing prints one by one, such as a nested `.claude/settings.local.json`, `crates/x/lcov.info` or `.DS_Store`, are dropped too when an event names nothing else: main produced no event at all for a nested file (the backend discarded every nested path), so forwarding them would be a new refresh per write. The list is bounded (4,096 names, 256 KiB of names); past either bound a file is forwarded, never dropped. An editor's atomic save (write a temporary file, rename it over the tracked file) is still forwarded: the event that names the tracked path is not all-ignored, and the tracked path alone is not listed.

A `.gitignore` event under a directory the list names, or under a build-looking name (`node_modules/pkg/.gitignore`), is itself dropped by the callback and never reaches the loop, so it cannot ask for a reload. That does not matter for delivery: git ignores a `.gitignore` inside an ignored directory, and in a directory listed only because its files are ignored a stale list costs a refresh now and then, which the poll covers. Forwarding them would hand a reload to every `npm install`.

On Linux and Windows nothing below the root is delivered, so a new directory does not ask for a reload there (a stale list hides nothing); only the recursive macOS watch does.

Never dropped: a backend error, a must-rescan flag, an event with no path, an event naming the worktree root (the only trace of a repository that moved away).

### When the ignore list is reloaded

One bounded (3 s) `git ls-files` on the watch thread, when a `.gitignore` or `info/exclude` event arrives or a directory appears outside `.git`, or every 30 s while the last attempt failed. At most one per `SCAN_COALESCE` (2 s) however many triggers arrive: a trigger that falls inside the window is remembered and served when it ends. A write to `index`, `HEAD` or `config` is not a trigger, so a terminal full of `git add` reloads nothing (`index_writes_never_reload_the_rules_and_a_directory_storm_reloads_at_most_once_per_window`: 20 index writes, 0 reloads; 30 new directories over about 3 s, at most one reload per window).

### Event volume

Asserted, not timed, by `ten_thousand_writes_under_an_ignored_directory_are_never_announced` through the real watcher and loop: 10,000 files written under a directory a `.gitignore` names announce nothing, the callback classifies each delivered path once (no git is spawned per event), and nothing reloads the rules.

Callback cost, measured (`measure_callback_cost_of_ignored_churn_main_versus_stage_1`, `#[ignore]`, `cargo test --lib watcher::tests::measure_callback_cost -- --ignored --nocapture`): 50,000 file creations in an ignored directory, three arms interleaved per repetition (no watcher, main's non-recursive watch, the recursive watch with the filter), n = 3.

| arm | callbacks | forwarded | process CPU ms (3 runs) |
| --- | --- | --- | --- |
| no watcher | 0 | 0 | 3979, 3625, 2771 |
| main (non-recursive) | 0 | 0 | 3977, 3645, 3111 |
| recursive + filter | 165039, 158964, 160596 | 0 | 4727, 3306, 3375 |

The recursive watch costs about 3.2 callback invocations per created file (create, modify and flag events) and forwards none of them; main's callback never ran because the backend dropped the nested paths before it. The CPU difference between the arms is inside the spread of the no-watcher arm (2771 to 3979 ms), so it is not resolved at n = 3, and the bulk of the process time is the test's own file creation. Load average (1 min) was 26.6 at the start and 24.5 at the end of a busy host, below the 30 line but not quiet: an indication of order of magnitude, not a precise cost.

### The status poll skips its read only when nothing happened

`cmd_get_status` takes `skipIfUnchanged` (only the 6 s poll sets it; a refresh the user or the watcher asked for always reads). When the worktree has a live recursive watch, a read kept from an earlier poll is returned again, with no `git status` spawned, if the stream delivered NO event of any kind since that read began: not on an ignored path, not inside `.git`, not one the delivery filter would drop, not a rescan flag or a backend error. The callback counts every event the notify layer delivers to it before it filters (`watcher/skip.rs`, `EventFilter::admit`), so no path is ever classified as unable to matter. Events that carry no flags are dropped inside the notify layer, before that counter, so they do not move the epoch; that is the one place the rule is not "any event at all", and it is the layer's own contract rather than a decision made here. Three earlier designs that did classify (by ignore rules) were each broken by a rename of a directory holding a `.gitignore`, a directory named like a git pathspec (`:build`), and a listing artefact; none of those reasonings exist now. The epoch is taken before a read starts and the answer is kept under it, so an event that lands while the read runs is never covered by it.

An active build in an ignored directory therefore makes every poll read, exactly as before; an idle worktree skips.

The skip needs one kernel-recursive stream over the worktree. macOS has it, and so does Windows for a tab, whose watch goes through the multiplexer (`watcher/multiplexer.rs`). On Linux a tab's inotify watch also reports each file opened, so a poll's own read is an event and the next poll reads again. A watch registered without recursion (`ROOT_WATCH_MODE` on Linux and Windows) answers `Unavailable` every time and the poll reads as it always did. The unit tests that arm a watch need a root identity (device and inode, or on Windows the volume serial and file index) and run on Unix and Windows; the cases that need none (non-recursive, no root) run everywhere. Most real-stream tests are gated to `target_os = "macos"`. Against a real session, `without_a_recursive_root_watch_every_poll_reads` covers Linux and `an_idle_poll_is_skipped_until_a_nested_edit_is_seen` covers Windows.

Unknown is never clean: the poll reads, and keeps nothing, when the root watch is not recursive (see above), the watch has ended or was never registered (failed registration, parked, evicted), the worktree root is no longer the directory that was registered (checked by its identity, since a moved root sends no event), or the watch is convicted. A kept read older than 60 s is not served, and an answer of more than 4096 rows is not kept (it is logged once; such a worktree reads every poll).

#### Does Waylode's own read move the epoch?

Measured with a recursive FSEvents watch while the read set of a refresh ran five times (status, `diff --numstat` both ways, refs, `rev-parse`, stash, log) with `GIT_OPTIONAL_LOCKS=0`, which every Waylode git child already has and which this change does not depend on:

| config | events from Waylode's own reads |
| --- | --- |
| default | 0 |
| `core.untrackedCache`, `feature.manyFiles`, `index.version=4` | 0 |
| `core.fsmonitor=true` | 15: `.git/fsmonitor--daemon/cookies/<pid>-<n>`, one per read |
| `core.splitIndex=true` | 10: `.git/sharedindex.<sha>` touched by every index read |

On the default configuration an idle worktree and ten rounds of the whole refresh read set move the epoch zero times with the real watcher (`an_idle_worktree_and_its_own_reads_move_no_epoch_so_the_poll_is_skipped`). Under `core.fsmonitor` and `core.splitIndex` git itself writes under `.git` on a read, the epoch moves on every read, and the poll reads every time, which is what it did before: the skip is inert there, not wrong. Excluding those two paths would be a path-based guess about which events cannot matter, which is the thing this design refuses to do; preventing them at the source would mean disabling fsmonitor or the split index for Waylode's own reads, which costs the users who turned them on for speed. Not done.

#### How stale can an answer be

| situation | bound on a stale answer | why |
| --- | --- | --- |
| healthy watch | the stream's delivery latency (not measured; the stream is created with zero latency and no deferral), corrected by the next poll | an event is counted when the callback runs; a change made a moment before a poll may not have been delivered yet, and is seen by the following poll |
| dropped queue entry, rescan flag, backend error | same | each is a callback invocation, so each moves the epoch |
| silent stream (registered, delivers nothing) | up to 60 s (`KEPT_STATUS_MAX_AGE`) | the read at the cap is compared with the kept one; if the paths or status codes differ with no event, the watch is suspect, and convicted after 3 s without one |
| a change no worktree watch can see (global excludes file, `~/.gitconfig`) | up to 60 s | indistinguishable from a silent stream, and handled the same way: the read at the cap differs, the watch is convicted |
| convicted | none; every poll reads | until the watch is re-registered |

Only paths and status codes are compared between two reads. Line counts and warnings depend on a budget (an untracked-file scan stops at 2,000 file opens, and a warm cache does not spend it), so they differ between two reads of an unchanged tree and convicted a healthy watch with 2,100 untracked files (`a_large_unchanged_tree_with_budget_limited_counts_is_not_convicted`).

A conviction is visible in the `watcher` log target, in words that say what happens (the poll now reads every time for that worktree) and that the cause may be a change no worktree watch can see rather than a lost event; so is an answer too large to keep. Both lines end with that watch's poll counters.

The counters are also appended to the existing periodic gate line (`log_refusals`, log target `spawn_gate`, at most every 30 s, written when the spawn gate refuses work), as one segment: `[poll-skip] skipped=S read_after_events=E read_aged=A read_suspect=X read_convicted=C unavailable_no_root=.. unavailable_not_recursive=.. unavailable_ended=.. unavailable_no_identity=.. unavailable_root_moved=..`. `skipped` above zero is a skip that is alive and firing; `skipped=0` with `read_after_events` climbing is a skip that is alive but whose events never stop (a build, or `core.fsmonitor`); `read_convicted` is a conviction; any `unavailable_*` names why this process's watches never could. The counts are process-wide since start. That segment appears only when the gate refuses. To read the counters on a healthy host, open the diagnostics modal (or export its report): reading the backend log tail (`cmd_diagnostic_log_tail`) records the same `[poll-skip] ...` text as one ordinary `watcher` entry when the counters have changed since the last read, so it is in the ring and in the durable log, with no timer, no new command and no new wire field. An untouched process (no poll decided yet) records nothing, so an empty log still reads as empty. There is no backend-to-frontend channel for watch health today (`watchState.ts` is fed by the result of `cmd_watch_repo` and by `repo-gone`), so the status bar does not show it; adding one is an IPC change and was not done here.

### Measured

`cargo test --lib watcher::tests::measure_poll_skip -- --ignored --nocapture`, one M-series Mac (macOS 27), `src-tauri/src/watcher/mod.rs`, on a scratch repository (an empty `git init` plus one ignore rule, not a real checkout). Counter-based: `git status` spawns counted at the spawn site over ten real polls at the production cadence (`STATUS_POLL_INTERVAL_MS`, 6 s, so 60 s). Four arms run side by side in every repetition, each in its own repository: an idle worktree and one with a build writing a file into an ignored directory every 200 ms, each polled the old way (`skipIfUnchanged` off: what the poll did before, and what stage 1 leaves untouched) and the new way.

| arm (n = 5 repetitions, arms side by side) | spawns per 10 polls (60 s) | spread |
| --- | --- | --- |
| idle, every poll reads (before) | 10, 10, 10, 10, 10 | none |
| idle, skip | 1, 1, 1, 1, 1 | none |
| build churning an ignored directory, every poll reads (before) | 10, 10, 10, 10, 10 | none |
| build churning an ignored directory, skip | 10, 10, 10, 10, 10 | none |

Load average (1 min) at the start of the run 12.0, at the end 10.0, below the 30 line, so this run is a result. A first run of the same test started at load 43.9 (the build of the test binary raised it) and is not a result; it printed the same counts. The ten polls span 54 s, inside the 60 s cap, so "1" is the first read; in steady state the cap adds one capped read per minute, so an idle worktree makes about one read per minute against ten before. The churn arm shows the cost of the dumb rule on purpose: a build writing in an ignored directory ends the skip for every poll, exactly as before this change.

A separate, contaminated indication from a review (load average 41 falling to 25, so not a result): with Waylode running, 13 of 20 six-second windows were quiet on the main checkout and on a lane; the windows that were not quiet were other lanes' `.git/worktrees/<lane>/index.lock` and files under the common directory. Any event moves the epoch, so another worktree's activity in the shared common directory costs this one a read that window, which is the safe direction.

Not measured: a real app over wall-clock time with other tools writing in the worktree (DevMap and ledger writes under `.devcouncil` in a checkout are events and end the skip like any other), a worktree under `core.fsmonitor` or `core.splitIndex` (inert by construction), and anything on Linux or Windows.

---

## Pre-edit hook collision guard latency on 18 worktrees (ft-9cfd557403d57dca25e3cfdb97144689)

Path-scoped `PreToolUse` collision checks (`hooks::run_collision_guard` -> `insights::collision_for_path` -> `worktree::changed_paths_only` with `-u -- :(literal)...`) replace the repo-wide `insights::collision_risk` read on an 18-worktree generated fixture (`600` tracked files, `61` commits, `1` main checkout + `17` linked dirty worktrees; `SPEC` in `src-tauri/benches/command_timings.rs`). `hooks::BUDGET` is `5 s`. Note that because `MAX_COLLISION_SCANS` is `16`, an uncontended edit across `17` other worktrees leaves one worktree unscanned and returns an incomplete-scan notice (`asked = 0`), while `d000/f000000.rs` (dirty in `wt00`) triggers entity classification and `Ask` (`asked = 1`).

Measured with `GITPULSE_BENCH_HOOK_COLLISION_ONLY=1 cargo bench --manifest-path src-tauri/Cargo.toml --bench command_timings` (`n = 15` interleaved samples, `warmup = 2`, `18` CPUs; host was loaded at `load avg = 35.5` = `2.0x` cores, so absolute wall-clock times are upper bounds relative to an idle machine):

| row | n | min | p50 | p95 | max | counters |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `hook collision guard uncontended` | 15 | 69.35ms | 94.03ms | 123.26ms | 125.68ms | `asked=0 git_processes=17` |
| `hook collision guard contended` | 15 | 85.75ms | 133.89ms | 148.92ms | 195.66ms | `asked=1 git_processes=21` |
| `hook collision repo-wide (pre-W6)` (unrecorded comparison) | 15 | 68.55ms | 109.61ms | 138.77ms | 152.44ms | `git_processes=17 overlapping_files=0 scanned_worktrees=16` |

All timed samples in both the focused run (`max = 195.66ms`) and `cargo bench --manifest-path src-tauri/Cargo.toml --bench command_timings -- --smoke` (`n = 3`, `load avg = 26.9` = `1.5x` cores; `uncontended max = 166.78ms`, `contended max = 217.46ms`) stayed under the `5 s` `hooks::BUDGET` assertion while catching single-holder contention (`asked=1` vs `overlapping_files=0` from the pre-W6 repo-wide scan).

---

## 2026-11-14: `gitpulse_sessions` cold-process scan and zero-git MCP call (`ft-9cfa527403d342da25e756db971761c5`, S3-04; row in `ft-c0d9313f`)

What: cold-process `insights::sessions` (`GITPULSE_HOST_LOAD_ONCE=mcp_sessions`) compared side by side against `ft-7ba9b4b2`'s `observe_sessions` scan (`GITPULSE_HOST_LOAD_ONCE=sessions`), plus `tools/call sessions` in `mcp_protocol -- --smoke` alongside `gitpulse_collision_risk` and `gitpulse_insights`.

Where: Apple Silicon macOS release build (`host_load` 15 fresh cold processes each on the active repository with 27 host agent sessions and 4 repo-attributed sessions; `mcp_protocol -- --smoke` on a generated 400-file, 3-linked-worktree fixture under a hermetic `HOME` with `alerts::start` active).

| path | min | p50 | p95 | max / worst | notes |
| --- | --- | --- | --- | --- | --- |
| `host_load` once `sessions` (`observe_sessions`, n=15) | 9.73 ms | 40.39 ms | 89.90 ms | 161.52 ms | 27 host sessions (`ok=true`) |
| `host_load` once `mcp_sessions` (`insights::sessions`, n=15) | 11.90 ms | 16.03 ms | 32.16 ms | 36.49 ms | +registry, CARD 11, ledger, hub snapshot (`total=4`, `app_ok=false`, 0 git) |
| `mcp_protocol` `tools/call sessions` (`--smoke`, n=3) | 26.46 ms | 34.20 ms | 47.51 ms | 47.51 ms | `facets_ok=7`, `git_processes=0`, `bytes=1690` (load avg 74.1 on 18 CPUs) |
| `mcp_protocol` `tools/call collision_risk` (`--smoke`, n=3) | 110.98 ms | 163.04 ms | 289.38 ms | 289.38 ms | `facets_ok=1`, same smoke pass |
| `mcp_protocol` `tools/call insights` (`--smoke`, n=3) | 180.23 ms | 274.93 ms | 675.48 ms | 675.48 ms | `facets_ok=10`, `git_processes=10`, same smoke pass |

The cold-process `insights::sessions` call tracks `ft-7ba9b4b2`'s ~10 ms `observe_sessions` baseline (`min` 11.90 ms vs 9.73 ms on this host) and spawns 0 `git` processes (verified via git `trace2` in both `mcp_protocol` and `tests/mcp_sessions.rs`), compared to 10 `git` processes for `gitpulse_insights`. On `mcp_protocol -- --smoke`, load average was 74.1 across 18 CPUs, so absolute times reflect shared host load while `min`, relative ratios, `facets_ok`, and `git_processes=0` establish the comparison.

---

## 2026-11-15: commit secret scan recall against Kingfisher and Betterleaks

How much of what Kingfisher finds does the commit gate's scan (`leak_scan`, the vendored `dc_redact::find_secret` table) find? This is the measurement that drives which shapes go upstream into DevCouncil `rust/dc-redact`.

### Reproduce

Kingfisher and Betterleaks must be installed (PATH, the GUI fallback directories, or `GITPULSE_KINGFISHER` / `GITPULSE_BETTERLEAKS`). Neither validates anything live.

```bash
GITPULSE_LEAK_RECALL_OUT=/tmp/leak-recall.md cargo test --manifest-path src-tauri/Cargo.toml --lib leak_scan::recall_tests::measure_recall -- --ignored --exact --nocapture
```

The run takes about 15 s after the build.

- **How plants are made:** `src-tauri/src/leak_scan/plant_sampler.rs` samples candidates from each visible Kingfisher rule's own regex. It makes four at minimum length and two with the secret at a realistic length, seeded by the rule id. Each must match the rule as the `regex` crate reads it.
- **What counts as a plant:** Kingfisher scans the candidates once, and a rule's plant is the first candidate it reports as that rule. **Kingfisher is therefore 100% by construction.**
- **Rules that need a helper:** some rules are reported only when one of Kingfisher's hidden helper rules also matches the same file, for example `aikido-client-secret` beside `aikido-client-id`. Betterleaks behaves the same on those files.
  - A rule Kingfisher confirms on no candidate alone is planted again, after one sample of each hidden helper rule with the same vendor stem. Kingfisher then scans those files a second time.
  - Those plants are reported in their own table and never added to the comparable one.
  - On them, Betterleaks and dc-redact are credited only for a hit on the secret's lines. Several helpers are secrets themselves, and a hit on a helper line is named in the report and not credited.
  - Choosing helpers by stem is a heuristic. A confirmation beside them shows that the rule needs a helper on the same input.
- **Scoring:** Betterleaks and dc-redact (through `Tally`, the gate's own entry point) are then scored on the same files.
- **No committed tokens:** plants live in a temporary directory, and both oracles run with `--redact`. The report names rules only, and `assert_no_plant_in` refuses to print or write it if any 16-character run of a plant appears in it.
- **Fails loudly, never scores zero:** a missing binary, an unexpected exit status, a missing or unparseable report, or an oracle that finds nothing in a non-empty corpus fails the run. Betterleaks exits 0 on a directory that does not exist, which is why the directory is checked first.
- **Spread:** `GITPULSE_LEAK_RECALL_SALT=<n>` draws a different deterministic corpus, for measuring how much the numbers move.
- **Stderr in failures:** a failure message carries the oracle's stderr with every run of 16 or more token characters redacted.

**Old-table column.** Swap the older table in, run the command above, then restore:

```bash
git checkout 7583a7b0 -- src-tauri/vendored/dc-redact
```

```bash
git checkout HEAD -- src-tauri/vendored/dc-redact
```

- **Which commit holds the old table:** `7583a7b0`. Its `lib.rs` is byte-identical to `b07f2d9b`, the commit this was first measured from, which now survives only in backup refs after a history rewrite.
- **Telling runs apart:** the report header's detector line comes from `ENGINE`, a constant, so it names the current table even in an old-table run. Use the table fingerprint, an FNV-1a of the vendored source:
  - `1c12c06020db8cec`: the old table;
  - `8d1f4ea6dc4a1dc0`: `cbd51369`;
  - `c7355cc99cbb070d`: `b9b2314d`, the current table.
- **`cbd51369` is no longer on the branch.** Its vendor commit carried plaintext test credentials and was folded away. Its column below is kept as measured.

### Measured (kingfisher 2.16.0, betterleaks 1.10.1, salt 0)

Kingfisher lists 454 visible rules (368 high, 86 medium), plus 47 helper rules it never reports on their own.

| confidence | plants | Kingfisher | Betterleaks | dc-redact, old table (`b07f2d9b`) | dc-redact, DevCouncil `cbd51369` | dc-redact, DevCouncil `b9b2314d` (current) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| high | 316 | 316/316 | 306/316 | 42/316 | 49/316 | **60/316** |
| medium | 76 | 76/76 | 58/76 | 9/76 | 10/76 | **10/76** |

**Spread over five corpora (salts 0–4, same build):**

| table | high | medium |
| --- | --- | --- |
| old | 42, 40, 42, 44, 41 | 9, 10, 10, 10, 10 |
| `cbd51369` | 49, 47, 48, 50, 48 | 10, 11, 11, 11, 11 |
| `b9b2314d` | 60, 58, 59, 61, 59 | 10, 11, 11, 11, 11 |

- **`cbd51369` over the old table:** gains 6 to 7 high plants and 1 medium plant on every one of the five corpora.
- **`b9b2314d` over `cbd51369`:** gains exactly 11 high plants on every corpus, and the same medium. The 11 are the formats this measurement listed as missing for vendors dc-redact already named:
  - AWS Bedrock long- and short-lived keys;
  - Gemini;
  - GitLab incoming-mail token, runner registration token and session cookie;
  - four Slack formats;
  - `stripe-access-token`.

**Rules measured beside their helper rules** (not part of the table above; all are high confidence):

| salt | plants | Kingfisher | Betterleaks | dc-redact, any of the three tables |
| --- | ---: | ---: | ---: | ---: |
| 0 | 30 | 30/30 | 30/30 | 0/30 |
| 1 | 31 | 31/31 | 30/31 | 0/31 |
| 2 | 30 | 30/30 | 29/30 | 0/30 |
| 3 | 30 | 30/30 | 29/30 | 0/30 |
| 4 | 30 | 30/30 | 30/30 | 0/30 |

- **What these rules are:** client secrets, API secrets and tokens whose id, URL or account name is a separate helper match. Examples: Alibaba, Azure storage account key, PayPal, MongoDB Atlas, PlanetScale, Snowflake, Supabase, Auth0, Salesforce.
- **dc-redact finds none of them** on any salt, on any of the three tables.
- **Where line attribution mattered:**
  - On salts 3 and 4, dc-redact flagged a Polymarket helper line (the helper is itself a secret), not the `polymarket-api-key` plant.
  - On salts 1 to 3, Betterleaks reported a Tableau helper line, not the token.
  - Neither is credited.
- **Every measured rule, salt 0:**

  | confidence | plants | Betterleaks | dc-redact, `cbd51369` | dc-redact, `b9b2314d` |
  | --- | ---: | ---: | ---: | ---: |
  | high | 346 | 336 | 49 | 60 |
  | medium | 76 | 58 | 10 | 10 |

**Against the lost 2026-11-14 corpus (41/308 high, 14/75 medium):**
- **High reproduces:** 42/316 on the old table is 13.3%, the same as 41/308.
- **Medium does not reproduce with this table's method.** It comes out at 9–10 out of 76–77 on every salt, not 14.
- **One reconstruction comes close but not exactly** (the report's "reconstructed" section). It counts a plant when Kingfisher reports any rule on it, and bins it by that finding's confidence.
  - On the old table this gives dc-redact **14/83** medium, which matches 14.
  - But it gives 83 plants, not 75, and Betterleaks 65, not the earlier 62.
  - The extra medium hits are high-confidence Betterleaks rules whose bytes Kingfisher hands to a medium Veles rule (npm, DigitalOcean, OpenRouter).
  - So the earlier corpus probably counted sibling-claimed plants under medium. That is inferred, not established, since the generator is lost.
  - On `cbd51369` and on `b9b2314d` the reconstruction gives 15/83.

**Rules without a confirmed plant: 32 (22 high, 10 medium), down from 62 before helper rules were planted.** None of them is measured. The ranked list in the report shows them per vendor in a "not measured" column, so a vendor is never read as covered because its rules went unplanted. Each rule's reason is in the report:

| reason | rules |
| --- | ---: |
| Kingfisher reported nothing, and no hidden helper shares the vendor, so the cause is not established. Examples: `slack-webhook-url`, `twilio-api-key`, `gcp-application-default-credentials`, `kubernetes-secret-yaml`, `resend-api-key`. | 17 |
| A sibling rule claims the bytes. For example, Kingfisher reports the Veles npm rule instead of Betterleaks' `npm-access-token`, and `generic-credential-uri` instead of `sidekiq-sensitive-url`. | 7 |
| Not confirmed alone or beside the helpers planted: `aws-session-token`, `azure-ad-client-secret`, `browserstack-access-key`, `ovh-application-secret`. For Azure, the sampler could not produce `azure-client-id` or `azure-tenant-id`, so only `azure-storage-account-name` was planted. | 4 |
| No sample matched the rule's own regex. | 3 |
| Its only helper (`canva-client-id`) could not be sampled, so nothing was planted. | 1 |

Unmeasured rules for common vendors include:
- AWS: `aws-session-token`, CodeCommit and CodeCatalyst git credentials;
- Azure AD client secret;
- `gcp-application-default-credentials`;
- Twilio;
- `slack-webhook-url`.

Each of the three helpers that could not be sampled has a `\b` beside a lazy gap, for example `client_id\b(?s:.{0,24}?)<uuid>` or `id(?:.|[\n\r]){0,16}?\b(OC-…)`. At minimum length the sampler draws that gap empty, so the boundary falls between two word characters and the sample never matches.
- This is inferred from the patterns; the sampler does not report why a draw failed.
- Teaching `plant_sampler.rs` to keep such a gap non-empty would let these rules be tried properly.

### Where dc-redact misses (current table, `b9b2314d`)

- **Length artefacts:** 8 misses are found once the secret is at a realistic length, for example Slack bot and app tokens whose minimum-length plant is under dc-redact's floor. The report labels these and keeps them out of the ranking.
- **Real misses:** 344 rules, grouped by vendor.
  - That is 314 measured alone, plus the 30 measured beside their helpers.
  - On `cbd51369` it was 355; `b9b2314d` closed 11.

| tier | vendors missed | rules missed |
| --- | ---: | ---: |
| cloud | 20 | 33 |
| CI, source and packages | 38 | 62 |
| payments and finance | 30 | 43 |
| AI providers | 32 | 38 |
| databases and data | 21 | 31 |
| messaging and email | 20 | 27 |
| observability and on-call | 11 | 20 |
| identity and secret managers | 8 | 9 |
| generic and context | 3 | 4 |
| other SaaS | 60 | 77 |

Each tier is ranked by how common the credential is (the order of `VENDORS` in `recall_tests.rs`).

**Formats missing for vendors dc-redact already names:**
- OpenRouter's Veles form, `sk-or-v<n>-` with a free body. dc-redact only has `v1` with a 64-hex body.
- The other ten on this list for `cbd51369` (Bedrock, Gemini, GitLab, Slack and Stripe formats) are found by `b9b2314d`.
- **Heuristic error:** "persona" matches inside dc-redact's "digitalocean personal access token", so the report says dc-redact names Persona. It does not.

**Vendors with no shape at all, first in each tier:**
- **Cloud:** Azure (Teams webhook, storage account key), Alibaba (2), Cloudflare (4), Heroku (2), Vercel (6), Netlify, Fly.io, IBM Cloud, Exoscale.
- **CI and packages:** Bitbucket (3), Docker (4), RubyGems, NuGet, crates.io, Packagist (3), Gitea, CircleCI (3), Travis, Buildkite (2), HashiCorp Terraform and Vault (3), Pulumi, Artifactory (2).
- **Payments:** Square, Plaid (3), Coinbase, Flutterwave (3), Paddle, GoCardless, PayPal, Razorpay, Ramp.
- **AI providers:** Cohere, Groq, Mistral, Perplexity, DeepSeek, Together, Cerebras, NVIDIA, Langfuse.
- **Databases:** PlanetScale (3), MongoDB Atlas, Snowflake, ClickHouse, Supabase (2), Upstash, Neon, Databricks, Elastic, Confluent (2), and the four Kingfisher connection-string password rules.

The vendors added to these lists by the helper planting: Alibaba, Azure storage, Exoscale, Artifactory, PayPal, Razorpay, Ramp, Langfuse, MongoDB Atlas, Snowflake, ClickHouse, Supabase, Upstash, and a third PlanetScale rule.

**Betterleaks misses 10 high and 18 medium plants in the comparable table**, and none of the 30 beside their helpers at salt 0. Each is named in the report, as one of three cases:
- a Veles or Kingfisher-native rule it has no counterpart for;
- a rule it has, whose filters drop the plant;
- a plant at minimum length only, which it finds at realistic length.

**Report sections:** the funnel, the comparable table, the rules measured beside their helpers (with the helpers planted for each), every measured rule together, per-rule results for all three tools, the ranked vendor list (misses and not-measured rules), the reconstructed old method, every disagreement with its reason, and every rule without a plant with its reason.

---

## 2026-11-15: macOS watch scope keeps ignored build trees out of the FSEvents stream

`fseventsd` pays for every event under a registered root, whether or not the client wants it. Exclusion paths do not change that; only the registered roots do. Every tab used to register its whole worktree, so a build under `target/` cost `fseventsd` once per covering tab, and a main checkout covered every nested worktree's `target/` too.

**The default scope is Narrow.** It is set in Settings → Agents → Watch scope; Whole worktree is the old behaviour. Narrow leaves a directory out of the stream only when all of these hold:
- `git check-ignore` names the directory itself;
- `git ls-files` finds no tracked path under it;
- it is build output, or holds another checkout.

The rest of the directory's parent is registered entry by entry. A kqueue on those parents re-registers when their entry names change. The whole worktree is registered again when any of these happens:
- a step fails;
- the path count exceeds 256;
- a status row lies under an excluded directory;
- the poll convicts the watch.

See `src-tauri/src/watcher/scope.rs` and the exception in `watcher/skip.rs`.

### Measured

One M-series Mac (macOS 27), with about 19 other sessions running. The storms are synthetic zero-byte files in a scratch repository whose `.gitignore` is `target/`.

**Callback volume:** `cargo test --lib measure_callback_volume_by_watch_scope -- --ignored --nocapture`. One watcher, a 50,000-file storm under `target/`, n = 5, load 11.5 at start and 19.6 at end.

| arm | native callbacks per storm |
| --- | --- |
| whole | 162,278 · 164,233 · 163,134 · 163,152 · 165,093 |
| narrow | 0 · 0 · 0 · 0 · 0 |
| whole (null pair) | 164,763 · 164,654 · 163,514 · 164,672 · 165,041 |

**fseventsd CPU:** `cargo test --lib watcher::storm::measure_fseventsd_cpu_by_watch_scope -- --ignored --nocapture`. 24 watchers per arm, 200,000 files created and deleted under `target/`, and a 45 s settle. CPU was read with the setuid `/bin/ps`. n = 3, with the arm order rotated each repetition.

| arm | fseventsd CPU seconds per storm | notes |
| --- | --- | --- |
| no watcher | 16.3 · 16.8 · 15.3 | |
| whole | 152.5 · 146.3 | a third run (125.0) ended at load 33.1 and is not a result |
| narrow | 23.8 · 22.5 · 18.6 | |
| whole (null pair) | 224.7 · 136.2 · 124.3 | |

- **Narrow takes out about 96% of what the whole scope adds** over no watcher.
- **The sign held in every run:** narrow's highest run is far below whole's lowest.
- **Narrow is not free.** It sits about 5 s above no watcher, which is outside the no-watcher spread. The cause is not established. Each watcher still registers `.git` recursively and about 75 top-level paths.

**On the real checkouts** (2026-11-15):
- The main checkout excludes `.claude/worktrees`, `.gitpulse/worktrees`, `tmp`, `target`, `src-tauri/target`, `node_modules` and `.claude/labs-target`. It registers 102 paths, and planning took 73 ms after a 36 ms listing.
- Linked worktrees exclude their own `src-tauri/target` and register 73 to 76 paths.

**Not measured:**
- the installed app over wall-clock time;
- fseventsd memory (the growth that motivated this was not reproduced by any arm on 2026-11-14);
- Linux and Windows, which are unchanged by construction: their root watch is non-recursive.

## 2026-11-17: Explorer search, dcgrep against the git fallback

Explorer's content search (`cmd_search_content`) and its file listing (`cmd_list_repo_files`) ask DevCouncil's `dcgrep` first when a compatible one is installed. Compatible means `dcgrep health` reports `schema_version: 1` and all nine capabilities `engine::dcgrep::health_supports_explorer` requires. Otherwise they use git: `git grep --untracked`, plus a second pass over tracked-but-ignored paths, and `git ls-files --cached --others --exclude-standard`. See `src-tauri/src/engine/dcgrep.rs`.

### Reproduce

`node scripts/bench-dcgrep.mjs --repo <path> [--rounds 15] [--dcgrep <bin>] [--json <file>]`. Each arm runs the request or argv Waylode sends, without its spawn gate.

- **Parity is checked before timing.** Both arms must agree, unlimited, on each case's match count, and the dcgrep listing unioned with the index must equal `git ls-files`. A case that disagrees is reported and not timed, and the exit code is 1.
- **Interleaving.** Rounds are interleaved ABBA after one discarded warm-up. A dcgrep-against-itself arm ("null") gives the spread on the same host.
- **The git search arm is cut at 500 records**, as Waylode's observer cuts it (`DEFAULT_MAX_MATCHES`).
- **The dcgrep listing arm is `dcgrep files` alone.** Waylode also reads `.git/index` in-process and unions the two, so that arm is a lower bound.

### Measured

Waylode main checkout, about 4,000 files. dcgrep 0.2.5 (`~/.local/bin/dcgrep`), git 2.56.0, one M-series Mac. 15 rounds, warm page cache, about 30 other agent sessions and a cargo build on the host, load 14.2 at start and 19.0 at end. Times are min / p50 in ms.

| case | matches (dcgrep / git) | dcgrep | git | null | git ÷ dcgrep (min) |
| --- | --- | --- | --- | --- | --- |
| rare literal `search_working_tree` | 17 / 17 | 44.0 / 48.5 | 124.2 / 132.9 | 44.0 / 46.6 | 2.8× |
| common literal `let` (stops at 500) | ≥5,000 / 129,175 | 26.5 / 35.8 | 96.8 / 155.9 | 27.3 / 28.6 | 3.6× |
| regex `fn [a-z_]+_tests?[ (<]` | 42 / 42 | 49.9 / 78.2 | 190.3 / 249.9 | 67.8 / 81.7 | 3.8× |
| case-insensitive literal `DCGREP` | 186 / 186 | 55.1 / 73.1 | 151.3 / 216.8 | 55.1 / 69.1 | 2.7× |
| file listing | 4,024 / 4,024 paths | 66.4 / 77.6 | 27.3 / 32.0 | 75.4 / 85.1 | **0.4×** |

An earlier run of the same comparison at load 8–12, from a shell prototype of the script, gave the same shape: search 2.4–3.8× faster with dcgrep, listing 52 vs 21 ms min.

- **Content search: dcgrep is 2.7–3.8× faster** by minimum on every case. Medians differ by more than the null arm's spread in every case.
- **File listing: dcgrep is 2.4× slower** than `git ls-files`, and Waylode's dcgrep listing path also reads the index on top of it.
- **Cold cache and repositories larger than this one were not measured**, nor was the installed app. The installed GitPulse.app predates the dcgrep wiring.

### Why the listing is slower

Process start is not the cost: `dcgrep health` takes 3.5 ms (min of 12). For comparison, `rg --files --hidden` (ripgrep 15.2.0) uses the same `ignore` walker and takes 19 ms in parallel, 32 ms with `-j1`. dcgrep's `list_files` (DevCouncil `rust/dc-grep/src/lib.rs`) took 53.5 ms in that comparison.

- **It walks serially**, with `walker.build()` rather than `build_parallel()`.
- **It stats every file again.** `entry.metadata()` runs for every regular file, even when `include_oversized` makes the size unused. On unix, walkdir 2.5.0's `DirEntry::metadata()` issues a fresh `lstat` (`dent.rs` line 139 in `walkdir`), contrary to the comment beside the call.
- **It probes every directory for `.git`**, about 395 of them here.
- **It answers a larger question than Waylode asks.** Waylode takes tracked paths from the index and needs only the untracked ones from dcgrep. dcgrep still walks all of them, while `git ls-files --others --exclude-standard` alone takes 22 ms.

The split of the ~21 ms above `rg -j1` between the second and third causes is inferred, not profiled. The work is filed as ft-2dbd0e846139e15afef8d63a90db01f7: keep the listing on git unless a dcgrep listing measures faster, and fix the upstream walk.

## 2026-11-19: cold 100k history window, one walk against the old `--skip` paging; refs-only answer to a ref change (ft-dc93ddb1d4ac5c8143a68a54922d55be)

Synthetic: a 100,001-commit linear `main` written with `git fast-import` (built in 6.0 s), bare clones with no commit-graph file (graph-off) and with one (graph-on, `commit-graph write --reachable --no-changed-paths`), each state asserted by `storage::commit_graph::inspect`. Bench: `commit_graph_history` (`cargo bench --bench commit_graph_history`, release, `GITPULSE_BENCH_WINDOW_ROUNDS` default 7 plus 1 warmup). The four arms run interleaved, one sample of each per round in rotating order, every sample on a branch no earlier sample read, so the reader's ref cache is cold. Before any sample the bench asserts the old paging and the shipped read return the same 100,001 ids, and that both clones return the same ids.

* **old**: the 20 `git log -n5001 --skip=k*5000 --topo-order <production format> <branch>` walks of the old chunk loop, run by the bench itself (no production code resurrected), read alone: git time only, **no parse**, which understates the old read.
* **shipped**: `GitReader::read_commit_history_paged(.., 0, 100_001, Some(branch), None, Named)`: one walk, parsed.

Host load average at start 36.2 on 18 cpus (2.0x), 24 to 29 at the end, other lanes building and testing throughout, so absolute times are inflated; compare min. n = 7 per arm.

| arm | n | min | p50 | max (spread min to max) |
|---|---|---|---|---|
| graph-off, old (20 `--skip` walks) | 7 | 7.89 s | 8.18 s | 10.09 s (2.2 s) |
| graph-off, shipped (one walk) | 7 | 534 ms | 571 ms | 631 ms (97 ms) |
| graph-on, old (20 `--skip` walks) | 7 | 1.35 s | 1.42 s | 1.76 s (0.41 s) |
| graph-on, shipped (one walk) | 7 | 606 ms | 630 ms | 678 ms (72 ms) |

Without a commit-graph the single walk is 14.8x faster by min (7.89 s to 0.53 s); with one it is 2.2x faster (1.35 s to 0.61 s), and that with the parse counted only on the shipped side. The ranges do not overlap in either state. **Not an improvement, not explained:** the shipped read was 72 ms slower by min with the commit-graph file than without (606 against 534 ms, ranges overlapping at 631 against 606); the host load and n = 7 do not support reading it as a real effect, and it was not investigated. Against the audit's figures (about 8 s, about 2 s, 0.55 s): the no-commit-graph walk (7.89 s) and the graph-off shipped read (0.53 s) agree; the graph-on old paging measured 1.35 s here against the audit's about 2 s, so that one is not reproduced.

### A ref change that leaves the window alone

The "Recommendation, not built" above (splice `old-tips..new-tips`) is still not built, and nothing here stitches or patches lanes. What changed is the token: it now also carries a hash of the walk's result (every field of every commit read, the has_more probe row included) and of what anchors the mainline (resolved branch tips, fallback tip, HEAD branch name). A reload whose token is stale only because a ref moved still pays the walk and the four probes on the server, but when the new walk hashes to the token's window the answer is `window_unchanged`: **no row on the wire, no lane solve, no row serialization**, only the current decorations, HEAD, notices and a fresh token. Anything else, a different commit set or order, a replace graft changing a parent inside the window, the default branch moving to another commit, a filter (whose notices come from assembly) or a degraded facet, is a full page as before. Decided from the walk, not from the ref tips, because identical tips can sit on different history (grafts, replace refs, shallow) and a new tip already inside the window can still reorder a topo walk.

Tests (`commands::graph_token`, 300-commit fixture, window 100): a new branch on an in-window commit, a tag, and a ref that moves deep beyond the window each answer `window_unchanged` with no rows, under 1/20 of the full page's bytes, and the next reload is `unchanged`; the refs-only answer for a window of 100 and of 300 differs by under 64 bytes; a new tip commit, a replace graft with unchanged tips, a second parent added inside the window (same commits, different parents), the default branch moving back to an ancestor, a filtered view, a degraded facet and an old 48-character token are full pages; a refs-only answer built while the stamp is unsettled carries no token (never the held one). The frontend counts what it decodes (`graphStore.decodeCounters()`: answers, full, unchanged, refsOnly, rowsDecoded, refsDecoded); the vitest case shows a refs-only answer adds refs and no rows. **Not measured:** the wall time of a reload that ends refs-only on a 100k window (the walk still runs, cold, about as above); the saving is the wire and decode cost (inferred, not measured on a 100k window: the 52.4 MB payload above would become about the size of the ref list; the tests show the answer's bytes do not grow with the window at 100 and 300 rows), not the server walk.

## 2026-11-29: status skip for unchanged worktrees, on a watch's word (ft-b7a499bf AC0/AC1)

What was built (owner decision 2026-11-29: build it, including watches on worktrees no tab watches):

- **One trust owner.** `watcher::skip::PollSkip`, which already decides when the 6 s status poll may skip, now also answers the worktree status cell (`engine::worktree::status_cell`, shared by the listing, insights, collision and `get_status`): a kept read is handed out with no new read when the watch on that worktree saw no event of any kind since the read began. The epoch is taken before the read; the age cap (60 s) counts from the real read; suspect and convicted watches vouch for nothing; two reads at one unchanged epoch whose bytes differ make the watch suspect; a row under an excluded directory widens the watch and is not kept under it. Its decisions are counted on their own `[scan-skip]` line beside `[poll-skip]` in the spawn-gate report.
- **Opt-in only.** Only the app's answers to agents' insights (`insights::app_facets`) and to the edit hook's collision check (`insights::collision_memo`) consent, through `read_cancel::with_reuse_unchanged`, carried to worker threads by `CallerScope`. A positive is still re-read for real (`without_reuse`), and a worktree answered on a watch's word counts as memory for that rule. Every other caller (the Worktrees panel, the Work view, a read after a write, `get_status`) compares against the real read's start, as before. A vouched read reports its age from the vouch, so the asker's age promise (APP_TTL 2 s) still holds.
- **Scan watches.** The app keeps up to 32 watches (`watcher::scan_watch`, beside the 32 tab watches) on worktrees those scans read and no tab watches, one registration at a time from one thread, retired after 10 minutes unasked or when a tab watch arrives. macOS only (elsewhere a watch is not recursive). `waylode-mcp`, hooks and headless runs register nothing.
- **Hardening found on the way.** A re-registration (narrow to whole, a rule reload) now moves the epoch: a wider stream covers directories whose earlier writes no event announced.

Measured (this host, load 7 per core, 44 GB swap, fseventsd delivery visibly stalled for the live watcher tests in the same runs, so read these as orders of magnitude):

| what | value | how |
|---|---|---|
| git children one scan watch costs | 1 at start (`ls-files` for its ignore rules), 0 over 5 index writes | `watcher::scan_watch::tests::measure_git_children_one_scan_watch_costs` (ignored; run with `--ignored --nocapture`), one-commit fixture with no excluded directories |
| git children a status read costs | 0 (in-process gix since 2026-11-07) | section "gix in-process status" above |
| in-process status per worktree | about 4.3 to 10 ms | same section, 3,000-file fixture |

So the saving is CPU (one gix status walk per quiet worktree per app-served ask), not git processes, and each scan watch costs one git child to start plus a stream, its loop thread and a kqueue thread. Every watch registers the repository's common git directory recursively, so any commit, stage or object write anywhere in the family moves every watch's epoch; the main tab's live counters on 2026-11-29 (`skipped=13,847 read_after_events=9,604`) put the quiet share of 6 s windows at about 59% with about 30 agent sessions active.

**Not measured:** the skip rate and the CPU saved in the running app (needs an installed build: read `[scan-skip]` from the spawn-gate line); fseventsd CPU with the extra streams; a fixture with exclusions in force (where index writes re-check narrowing and do spawn). The post-gix `benches/git_inprocess_reads.rs` profile run was not repeated.

## 2026-11-30: terminal output delivery, `Channel` eval versus fetch (J2): unmeasured

**Nothing is measured for J2.** An earlier version of this section recorded 5.8 us and 29.7 us per frame from a JavaScriptCore micro-benchmark. That script is not in the repository, its history, or the lane scratch directory (`jsc_bench.js` and `jsc_full.js` there are an unrelated loopback-URL and output-hook benchmark, and neither builds a `Uint8Array` literal or calls `eval`), so the figures could not be reproduced and are struck. Nothing below stands on them.

- **What the code does** (verified by reading `src-tauri/framework/tauri/src/ipc/channel.rs`, the local port of `tauri` 2.12.1, the version in `src-tauri/Cargo.lock`): a raw frame under `MAX_RAW_DIRECT_EXECUTE_THRESHOLD` (1024 bytes, line 38) is turned into a JSON number array by `serde_json::to_string` and delivered with `webview.eval(...)` (line 302 to 304, `JavaScriptChannelId::channel_on`; the same raw branch repeats at lines 421 to 427 in `Channel::from_callback_fn`). Larger frames go through the fetch path.
- **Only external support:** upstream's comment at line 37 of the same file, that a 1024-byte payload runs roughly 30% faster through `eval` than through fetch on macOS. A comment in someone else's source, not our measurement, and no host, frame rate or method is given.
- **Not measured, by anyone here:** the cost per frame of the `eval` path in WKWebView (including `evaluateJavaScript` dispatch across processes, the likely dominant cost); the fetch alternative end to end; either path at a stated frame rate in the live app.

To decide: measure `eval` against fetch end to end in the live app, at a stated frame rate, with the script committed under `scripts/` and its output under `docs/perf-data/`.

## 2026-11-30: terminal output acknowledgement cost, answered versus one-way (J1): re-measured

The first figures (10.5 us CPU per answered ack, 3.8 us one-way, p50 9.7 us) came from a single ABBA set with no spread. They were re-measured with `terminal::tests::ack_cost` (`#[ignore]`; `cargo test --release --lib -- --ignored --nocapture --test-threads=1 what_an_output_acknowledgement_costs`; that filter matches one test, `1 passed`): a release build, 2,000 acks per block, **null sets** first (the same configuration in both arms of an ABBA set: 2 answered, 2 one-way), then **5 ABBA sets** (answered, one-way, one-way, answered), in one process on one spawned session, which the test closes at the end and checks is gone. Sets are separated by a 3 s pause (`ACKCOST_GAP_MS`): one set takes about 0.1 s, so the run is 29.8 s and the 9 sets span about 25 s of host load. Apple M5 Pro, 18 cpus; the host was busy, load1 15.97 at the start and 13.52 at the end (`uptime` before and after is in the data file; the per-block `load1` is the kernel's 1-minute average, so it is a label for the run, not a per-block reading). Raw output: `docs/perf-data/ack-cost-2026-11-30.txt`.

**Provenance correction.** The previous committed output (893b1b377) was produced with the filter `ack_cost`, which also matches the ignored watcher test `measure_callback_cost_of_ignored_churn_main_versus_stage_1` (`callback_cost` contains `ack_cost`), so its `2 passed ... 102 s` line was mostly that other test; its 28 blocks spanned 0.43 s in total, so its "n = 5" spread was sub-second variation, and the load wording there ("10.8 to 13 during the run", "does not move in a 100 s run") was not supported by its readings (two `uptime` stamps 22 minutes apart). That output is replaced by this one; its figures (answered 11.1 us, one-way 5.5 us) are in git history only.

| per ack, socket leg only, n = 5 sets (null: n = 2 each) | median | min to max |
|---|---|---|
| null gap, answered vs answered, CPU | 1.2% | 0.1% to 2.2% |
| null gap, one-way vs one-way, CPU | 3.2% | 3.0% to 3.4% |
| answered: CPU | 12.8 us | 11.9 to 20.5 |
| answered: voluntary context switches | 2.00 | 2.00 to 2.00 |
| answered: unix syscalls | 4.00 | 4.00 to 4.01 |
| answered: wall p50 | 10.4 us | 10.3 to 22.8 |
| one-way: CPU | 5.0 us | 4.9 to 6.8 |
| one-way: voluntary context switches | 0.09 | 0.07 to 0.11 |
| one-way: unix syscalls | 2.57 | 2.32 to 2.68 |
| one-way: wall p50 | 1.35 us | 1.2 to 2.2 |

Reading it: the answered arm is steady except for set 0, the first after the null sets (15.5 and 25.6 us per block); the other four sets are 11.9 to 13.4 us. The one-way blocks are bimodal in time, not in arm order: the ten values sorted are 4.44 to 5.27 us for sets 0 to 2 and 6.15 to 7.08 us for sets 3 and 4, and the one-way null gap (3.0% to 3.4%) is larger than the answered one, so read one-way as "4.4 to 7.1 us, about half the answered cost", not a point value; its wall time is 1 to 2 us because the call returns before the host has finished. Per-block summaries (n = 10 each) are in the data file.

What it supports (inferred products, not measured at those rates): 12.8 us answered at about 60 acks/s is 0.077% of a core. The 2026-10-28 flood (58 to 60 MiB/s) implies about 540 acks/s by the coalescer's bound: 0.69% of a core at the median, **1.45x under the 1% that would justify a wire change, and 1.1% at the slowest set (20.5 us), over it**; that flood rate comes from a Chrome benchmark (60.4 to 58.5 MiB/s), not WKWebView. The conclusion for frame-paced output is unchanged: the wire stays answered. For the flood the margin is thinner than the first run suggested (1.45x, not 1.7x) and one set crossed the line, so that case is undecided, not passed. **Not measured:** the Tauri invoke, the tokio await and the `control_async` pool hop; a WKWebView delivery rate; repeated process runs (the 5 sets share one process and one session, so this is n = 1 process run); a quiet host.

## 2026-12-22: terminal rows scroll by pixels, not whole rows

xterm keeps a fractional scroll position and draws the nearest whole row at the top, so every movement was a multiple of a row (17 to 18 px here). `src/lib/terminal/scrollFeel.ts` now shifts `.xterm-screen` by the rest, half a row at most, with a CSS transform. xterm is not patched; the private names it reads are pinned in `scrollFeel.internals.test.ts`, and without them the terminal scrolls by whole rows as before.

- **Trackpad:** the shift waits for the draw xterm already has queued, so rows and shift appear in the same frame and no draw is added.
- **Glide:** its steps already run inside an animation frame, where xterm's own draw would come a frame late. The rows are drawn at once and the queued draw is dropped.
- **Rest:** 140 ms after the last movement the view eases to the next whole row in the direction of travel, and xterm's position goes there too. A nudge at the very bottom goes back to the bottom, so that it does not stop following output.
- **Not shifted:** the alternate screen, programs that read the mouse, reduced motion, the setting off.

**Method.** `scripts/terminal-scroll-bench.mjs`, arms `subrows=off,css` alternated within each page; 6 rounds per engine with WebGL, 3 with the DOM renderer. "Light" is 2 rows of output every 16 ms, "heavy" 40. Apple M5 Pro, 60 Hz, one-minute load 8.0 to 21.8. "Before" is the same build with the shift off. The bench's scripted events, not a real device, and the engines on their own, not the installed app. Every median, range, sign count and load: `docs/perf-data/terminal-subrow-2026-12-22.txt`.

Median change of speed between two frames, px (lower is steadier); median of the rounds [lowest-highest]:

| WebGL | WebKit before | WebKit after | Chrome before | Chrome after |
|---|---|---|---|---|
| wheel, no output | 18.0 | 3.5 [3.4-3.8] | 17.0 | 3.2 [2.9-3.6] |
| wheel, light output | 18.0 | 4.1 [3.6-4.4] | 17.0 | 3.4 [3.1-3.8] |
| wheel, heavy output | 18.0 | 3.9 [3.7-4.3] | 17.0 | 3.3 [3.1-3.3] |
| trackpad, no output | 18.0 | 1.5 [1.0-6.0] | 17.0 | 2.0 [1.0-4.0] |
| trackpad, light output | 18.0 | 3.5 [2.0-5.0] | 17.0 | 3.0 [2.0-9.0] |
| trackpad, heavy output | 18.0 | 2.0 [2.0-9.0] | 17.0 | 3.0 [2.0-7.0] |

- The table is from the version before review. Three more rounds with WebGL after its fixes: 1.0 to 5.0 after, better in all 36 pairs, load 6.6 to 12.7.
- Better in every round of every row; the DOM renderer's rows are alike (1.0 to 4.0 after).
- Frame times are close but not all equal: p50 16 to 17 ms and p95 16.7 to 19 ms in both arms, but in 7 of the 72 WebGL pairs of the first run the shifted arm had one frame over 33 ms and the other none, and in no pair the reverse. In the 36 pairs of the second run it was 1 and 1.
- Time inside a wheel event stays at 1 ms or less at p95 in both arms.
- Output speed against the release branch, 11 pairs each: medians within 2.3% at the bottom, while scrolling back and with the history growing, and the new version the faster one in 3 to 7 of the 11. The release branch was not run against itself, so how much of that is the bench is not known.
- **The cost:** a strip at the top or bottom edge, in the terminal's background colour, is uncovered while a shift is on: up to 9 px while scrolling, and up to 16 px (nearly a whole row) in the 90 ms it eases to rest. xterm draws no spare row to put there.

**One skip is left.** Scrolling on with a trackpad while the view eases to rest goes on from where the rows are. A wheel glide started in those 90 ms does not: moving the position would end it, so what is left of the easing, up to a row, is skipped.

**A bug in xterm, fixed on the way.** After a font size change xterm's scroll position still counts the old rows' pixels. In plain xterm 6.1.0-beta.340, scrolled back to row 250, a 3 px scroll after 13 px to 17 px text went to row 187. The position and range are now measured again at the first draw with the new height.

**Scrolling was dead once the history was full.** With a full history each new line drops the oldest, and xterm answers each one by setting its position to a whole row, which ends the glide under way and discards any part of a row. While a program printed 2 lines a frame, a wheel notch (51 px with room in the history) and a slow trackpad scroll both moved the text 0 px, in WebKit and Chrome. `scrollFeel.ts` now carries the part of a row, and the rest of the glide, across that. The page below checks both inputs against the same scroll in a history with room, and that text being read stays put while lines are dropped, at rest and between two rows. The position carried is not rounded: near the middle between two rows a whole pixel is another row, and on a display of ratio 2 the rows of 8 of the 15 text sizes (10, 11, 15, 16 and 20 to 23 px) are half pixels high.

Every new line also raises xterm's scroll event, for the longer range or for following the bottom. Neither is a scroll: taken for one, a shift never came to rest while a program printed.

**Checks.** `harness/terminal-shift.html` runs a real xterm in both engines and with both renderers, resting between two rows: selection, links, search highlight, cursor (DOM renderer only), the last row, following output, the alternate screen, mouse reporting, font size, resize, reduced motion, and that nothing is drawn or restyled at rest.

**Not measured:** the installed app, a real wheel or trackpad, displays over 60 Hz, a second display with another scale, processor use, and time from input to screen. No other terminal was compared.

## 2026-12-23: the terminal engines in the real app (debug build, loaded host, superseded)

> Superseded by the automated release capture harness (`scripts/bench-terminal-e2e.mjs`) wired into Tier 2 `benches-dedicated-macos` below. Kept for historical reference.

**Setup.** Apple M5 Pro, 120 Hz built-in display, macOS 27.3. Waylode is a debug build of this change with its page built for production and served from `localhost`, "Render the interface above 60 Hz" on (it is off by default). The control is a plain AppKit list, the most this Mac and the bench can show. `scripts/terminal-motion-bench.swift` films the windows; the arms take turns, in another order each round. The Mac was not idle: swap was nearly full, about 22,500 pages came in and 11,400 went out during the 9 minutes of scrolling, and another build started near the end.

**Scrolling.** 22 rounds of a flick up and one down, the same 4,000 lines in each terminal, load 5 to 11. Median [quartiles] of 44 flicks.

| | Rust engine | xterm | control |
| --- | --- | --- | --- |
| new pictures a second | 75.7 [71.4-83.7] | 81.7 [73.1-91.6] | 106.2 [94.5-111.6] |
| delay, ms | 27.0 [24.5-29.5] | 29.0 [25.5-31.5] | 15.0 [13.5-17.5] |
| longest pause, ms | 22.9 [20.7-26.6] | 25.5 [24.1-27.6] | 20.4 [17.9-25.0] |
| unevenness, pt | 22.5 [20.0-23.5] | 21.0 [20.0-23.0] | 11.0 [2.0-14.0] |

- Both engines move the text 1.25 to 1.28 points for each point asked; the control moves it one.
- The Rust engine drew 4.6 fewer pictures a second than xterm (95% 0.5 to 7.5, 18 of 22 rounds) and was 1.1 ms quicker (0.5 to 3.5). A busy window, which it is made for, was not part of this.

**From a key to its letter.** Timed as `--keys` does, with `cat` in each terminal. The worker used to wait for the page's next frame before it drew any output. The first short output within 80 ms of a key is now drawn when it arrives. Both versions ran in one app, as two tabs; the change was in the second tab for 10 rounds and in the first for 3, when the load rose above the limit of 14 and ended the run. The first key after each change of window is left out: it took 55 to 61 ms in every arm.

| ms | median [quartiles] | p95 | keys |
| --- | --- | --- | --- |
| Rust engine before | 21.6 [18.2-26.1] | 29.9 | 195 |
| Rust engine now | 15.6 [11.3-19.5] | 24.6 | 210 |
| xterm | 22.0 [18.9-25.9] | 30.5 | 195 |

Now against before: 5.5 ms less in the median round, less in 13 of 13.

**Not measured:** a release build, this engine with the setting off, which is the default, a display at 60 Hz, a real trackpad or keyboard (the events are made by the bench), programs that send the answer to a key in several pieces (the first is then drawn alone; zsh, bash and vim were seen to send one), and any system but macOS.

## 2026-12-30: automated release end-to-end terminal baselines (60 Hz default)

> **What the rounds time.** The journeys run in the page `harness/terminal-e2e-capture.html` in a browser engine, not in the app's window. With `--mode desktop` the release app is also started once, for its boot time. The table below is a headless Chrome run on a Linux virtual machine with no GPU and no release binary: it shows that the harness works, and says nothing about speed in the released app.

**Setup.** `scripts/bench-terminal-e2e.mjs` automates end-to-end terminal capture against the release desktop binary and its staged sidecars (`waylode`, `waylode-ptyd`, `waylode-mcp`, `waylode-hook`, `wl`, `wayloded`) using an isolated profile with the shipped 60 Hz interface setting (`highRefresh: false`; 120 Hz is available only as an optional `--refresh 120` secondary arm). It runs as an independent reporting step inside the Tier 2 `benches-dedicated-macos` job in `.github/workflows/benches.yml` alongside `scripts/bench-startup.mjs` — never on untrusted fork pull requests or shared Tier 1 runners, and without altering existing `src-tauri` Cargo benchmark gates.

**Host health gating.** Before and after every run, the harness checks CPU load average (`<= 0.6` per core), swap utilization (`<= 75%`), swap activity delta (`<= 100` pages via `vm_stat` + `sysctl vm.swapusage` on macOS, `/proc/vmstat` + `/proc/meminfo` on Linux), and empty-page control-frame pacing (`<= 2%` frames exceeding `1.5x` median). Any violation aborts with exit code `2` and refuses to write or update baseline files.

**Commands.**

```bash
# Tier 2 dedicated macOS release capture (default 60 Hz, 7 interleaved rounds)
node scripts/bench-terminal-e2e.mjs \
  --binary "$RUNNER_TEMP/desktop/waylode" \
  --rounds 7 \
  --refresh 60 \
  --json bench-dedicated-reports/terminal_e2e_release_60hz.json \
  --markdown bench-dedicated-reports/terminal_e2e_release_60hz.md \
  --compare docs/perf-data/waylode-term-e2e-release-60hz.json

# Optional 120 Hz secondary arm (macOS ProMotion display)
node scripts/bench-terminal-e2e.mjs --binary "$RUNNER_TEMP/desktop/waylode" --rounds 7 --refresh 120

# Refresh committed baseline after a clean dedicated-macos-aarch64 run
node scripts/bench-terminal-e2e.mjs \
  --binary "$RUNNER_TEMP/desktop/waylode" \
  --rounds 7 \
  --refresh 60 \
  --write-baseline docs/perf-data/waylode-term-e2e-release-60hz.json \
  --markdown docs/perf-data/waylode-term-e2e-release-60hz.md
```

**Committed baseline dataset.** Full per-round samples, quantiles, runner metadata, and host-health snapshots live in [`docs/perf-data/waylode-term-e2e-release-60hz.json`](perf-data/waylode-term-e2e-release-60hz.json) and [`docs/perf-data/waylode-term-e2e-release-60hz.md`](perf-data/waylode-term-e2e-release-60hz.md). The initial committed dataset below was captured with the automated 7-round interleaved harness on `local-linux-x86_64` (4-core Xeon, headless Chrome software WebGL2, load/core 0.42→0.59, 0 swap pages, 0.0% late control frames at 16.70 ms median); refresh with `--write-baseline` from the `bench-dedicated-macos-aarch64` artifact on the first clean Apple Silicon Tier 2 dispatch for hardware Metal/WKWebView and release desktop boot timings.

| Journey (60 Hz default, N=7 interleaved rounds) | Samples | median (ms) | p95 (ms) | IQR (ms) | min–max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Time to first token (TTFT) | 7 | **561.50** | 588.16 | 227.10 | 55.00–594.10 |
| Key-to-screen echo (idle) | 35 | **175.50** | 788.58 | 129.85 | 147.90–797.80 |
| Key-to-screen echo (streaming) | 35 | **527.40** | 725.84 | 237.35 | 157.10–921.20 |
| Local session reconnect (worker reset) | 7 | **626.70** | 641.31 | 30.15 | 589.30–641.70 |
| Control frame interval | 210 | **16.70** | 16.80 | 0.10 | 16.50–16.80 |

## 2026-12-27: what the nightly benches found on `main`

Benches run [52105169632](https://github.com/bharathvbcr/GitPulse/actions/runs/52105169632)
at `0430734b` was the first scheduled run to reach the comparison with the
`linux-x86_64` baseline, mostly seeded at `1e09a65e`. It failed on 14 lines.

**Two were delays in the app, and are fixed.** Their baselines are taken again from
the first run with the fixes,
[52146784483](https://github.com/bharathvbcr/GitPulse/actions/runs/52146784483).

| row | baseline | run | cause |
| --- | --- | --- | --- |
| `commit_graph_history` / history_page_deep 5k graph-on, graph+bloom | 7.74 ms, 7.85 ms | 17.57 ms, 17.74 ms | git's pipes close just before it can be reaped. A poll in that gap had no pipe left to wake it and slept a whole 15 ms step. The wait is older than both runs and comes and goes. These two values are older than the rest of the file: `be4d773e` kept them from a slower run at `20ffb148`, because the run at `1e09a65e` already showed the wait. |
| `mcp_protocol` / tools/call rejected argument | 48.4 us | 826.3 us | `9e9f1be4` moved the call inspector to a shared SQLite file and opened and closed it on every call, with a checkpoint and a sync at each close. |

**That run's machine was slow.** Plain git, which runs none of our code, took 1.94
times its baseline, and the median of 311 rows was 1.47 times. So 108 rows failed on
time, and none on a counter. Only the rows of the two fixes were taken from it:

| row | old baseline | new baseline |
| --- | --- | --- |
| history_page_first 5k graph-on, graph+bloom | 8.11 ms, 8.40 ms | 4.94 ms, 4.74 ms |
| history_page_deep 5k graph-on, graph+bloom | 7.74 ms, 7.85 ms | 4.76 ms, 4.60 ms |
| history_page_first 50k graph-on, graph+bloom | 22.88 ms, 22.97 ms | 15.00 ms, 14.46 ms |
| history_page_deep 50k graph-on, graph+bloom | 23.78 ms, 23.36 ms | 15.65 ms, 15.09 ms |
| tools/call rejected argument | 48.4 us | 231.6 us |

They are upper bounds: a normal machine is faster still. The other 107 rows keep their
baselines, so the job fails again whenever it lands on a machine this slow.

**Counters that moved for a reason, taken into the baseline.** Landing a branch
now scans it for secrets (`cd3b9029`, one scan per batch since `e930fdcf`), and a
push scan reads commit messages too (`8f95df33`).

| bench / row | counter | before | after |
| --- | --- | --- | --- |
| `worktree_teardown` / both merge_and_teardown rows | git_processes | 36 | **40** |
| `fleet_coordination` / waylode 10, 50, 100 branches | git_processes | 122, 477, 917 | **126, 481, 924** |
| `leak_scan` / push range 20 commits, and its null pair | lines, bytes | 1,000, 91,895 | **1,060, 92,066** |
| `leak_scan` / push range 500 commits | lines, bytes | 25,000, 2,327,945 | **26,500, 2,332,837** |

- **Processes:** a clean scan of N text commits starts 1 + 3 x ceil(N / 64): one
  `rev-list`, then a patch, a raw and a message `git log` for each 64 commits.
  That is 4 for up to 64 commits and 7 for 100.
- **Lines and bytes:** each fixture message, `change N`, counts as three lines (the
  text, git's own newline and the empty tail) and as its own length in bytes.

The same run's `macos-latest` job showed the same causes. Its baseline takes the
`leak_scan` figures above, `worktree_teardown` 46 to **50** and `waylode_10_branches`
122 to **126**.

**The process count for 50 and 100 branches varied on macOS** (484, 494 and 492 for 50
in three runs). The bench gave the branches 2 ms to join one landing batch, and a slow
host split them. Each extra batch starts more git processes: 23 in a local build on
Linux. The bench now allows 5 s. That adds no delay, since the batch closes when the
last branch joins, and in that build it gave the same counts in both runs.
Benches run 52146784483, the first with this change, measured 481 and 924 on
`macos-latest`, the same as on Linux, and its baseline now holds them (484 and 941 before).

**What a rejected tool call still costs** (local build without LTO, caches warm): about
190 us. About 140 us is the record of the call: some 80 us masks secrets in the error
text, twice since `e0fed5eb`, and some 45 us saves it. The remaining 50 us is the call
itself. The old baseline comes from a commit that masked the text once and kept the
record in memory.

`dedicated-macos-aarch64` is not changed: it has not run since, and its counts are
taken from its own runs.
