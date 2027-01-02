# Runtime harness

## Reporting a verdict

`checks.ts` owns the reporting half of a harness: `createChecks()` returns the
`results` rows the runner reads, a `check(name, () => assertion)` that evaluates
the assertion itself, and a `stopped(error)` for the outer `catch`.

Pass the assertion as a thunk. Evaluating it at the call site means an assertion
that *throws* never reaches the helper, so no row is written for it and the
verdict names a built-in rather than the check — which is how a null lookup one
line above an assertion came to report `TypeError` and nothing else. `stopped`
then writes down where the run ended, because the rows after a throw are absent,
and absent reads exactly like never written.

`harness/onboarding.html` and `harness/health.html` use it. The other harnesses
still carry their own local helper; move them across as they are next edited.

## Secrets

Run `bun run test:browser -- --harness secrets` or
`bun run test:webkit -- --harness secrets`. For interactive inspection, open
`/harness/secrets.html` on the development server; `window.__gpSecrets` holds
the fixture's log of scans and reveals.

`SecretsSection` (Health's secrets section, mounted inside a scroller as Health hosts it) is driven through every report shape the backend can send —
findings across all seven Git locations, a complete empty scan, a partial and
an unverified empty scan, unreadable rows, a missing scanner, a scan Kingfisher
marked failed, missing Git status, a payload with no findings list, hostile
paths, and 2,000 shown of 20,001 (previewed at 8 rows, then expanded) — and asserts:

- **Honesty.** "No secrets reported" appears for the complete empty scan and for
  nothing else; a lossy count reads as a floor and says how many rows it lost;
  a failed rescan keeps the last report and prints its age.
- **Order and location.** `.git` metadata and tracked rows lead, ignored build
  output and outside paths trail, paths are repo-relative, and both locations of
  one value are marked.
- **Interaction.** Location chips filter and reset per repository; reveal passes
  `{repo, relative}` and never an absolute path; a failed reveal is handled.
- **Lifecycle.** One scan per open (the panel used to fire two, because its
  effect subscribed to the whole repository store); a fresh cached result is
  shown without rescanning and a five-minute-old one is refreshed; a scan that
  finishes after the panel closed, or after a repository switch, is kept for
  its repository and shown on return.

## Dependency health

Run `bun run test:browser -- --harness health` or
`bun run test:webkit -- --harness health`. For interactive inspection, open
`/harness/health.html` on the development server.

Health had no browser harness at all until this one, which is why a
three-hundred-character package name could widen the whole pane unnoticed: every
other test in the repository is source text or `render()` from `svelte/server`,
and neither measures a box.

`#app` is a fixed 1280×820 stage with `overflow:hidden`, so a width probe is
measuring the component and not the window. The page drives `HealthPanel`
through six scan fixtures — findings, nothing-found, nothing-*ran*, a saturated
report, hostile strings, and a failed scan — crossed with the four GitHub alert
states, and asserts:

- **Information architecture.** The verdict is the first thing in the scroll and
  is above the fold; findings render before inventory; every catalog section is
  present and in `HEALTH_SECTIONS` order.
- **Geometry.** The header does not clip its own contents, every section shares
  one right edge, and nothing scrolls sideways — under the saturated and hostile
  fixtures too. A long identifier is measured against its table's own clip box,
  not just against the scroller: the table wrapper is `overflow-hidden`, so a
  clipped name looks fine from outside and is unreadable inside.
- **Honesty.** An unfetched feed, an unreachable one and a clear one all read
  differently; a capped scan states its exact retained/observed counts; the
  all-clear is reachable but only when every facet is established.
- **Accessibility.** Every table has a caption, every icon-only control has a
  name, every section is labelled by a heading that exists, and a summary chip's
  jump moves keyboard focus as well as the viewport.

Text probes go through `has()`, which collapses whitespace on both sides:
`textContent` keeps the newlines Svelte emits between markup lines, so a probe
for a phrase the template happens to wrap reads as absent while it is plainly on
screen.

## Uncommitted previews

Run `bun run test:browser -- --harness uncommitted` or
`bun run test:webkit -- --harness uncommitted`. For interactive inspection,
open `/harness/uncommitted.html` on the development server.

This mounts the existing status bar, sidebars, view/repository tabs, Workspace
Overview, workspace status, worktree list, Fleet, and `DiffViewer`. Click checks
start from an old commit and require the requested worktree's changed-file rail
and actual modifications. They also cover both sides of a partially staged
file and reopening the collapsed rail. Unexpected
commands and browser runtime errors fail the run. IPC fixtures do not verify
the installed native app; store tests separately cover failed loads and late
repository, view, and diff responses.

## Diff history rail

Run `bun run test:browser -- --harness diff-history` or
`bun run test:webkit -- --harness diff-history`. For interactive inspection,
open `/harness/diff-history.html` on the development server.

This mounts `DiffViewer` over a fixture graph of two pages (a side branch near
the top, then a long straight history) and drives the rail's History tab:
⌥H and the tab buttons, the painted lane gutter beside windowed rows, the hover
card's message body, git note and provenance (and that a row only swept across
is never read), opening a commit, arming and cancelling a comparison, the
older..newer order whichever commit was picked first, the comparison's own file
list and per-file reads, leaving the comparison, the keyboard cursor, paging
older history in, and that a range selection does not borrow the working
tree's files. Unexpected commands and runtime errors fail the run.

## Command palette

Run `bun run test:browser -- --harness palette`, or
`bun run test:webkit -- --harness palette` on macOS. The palette harness mounts the
production palette and prompt components with explicit repository/code-intelligence
fixtures. It tests help-mode transitions, stale responses, failed and partial
searches, registry-resolved workspace navigation, file paging, keyboard/IME behavior,
focus handoff, unavailable actions and duplicate execution. Missing completion and
runtime errors fail the gate. Open `/harness/palette.html` on the development server
for manual inspection; `?theme=light` selects light appearance. No Git mutation is
performed by these fixtures. See `docs/COMMAND_PALETTE.md` for contracts and limits.

## Tasks page and sheets

Run `bun run test:browser -- --harness tasks` or
`bun run test:webkit -- --harness tasks` on macOS. Both CI browser jobs and
`ci:local` include this gate. For interactive inspection, open
`/harness/tasks.html`; `?theme=light` selects light appearance.

The fixture mounts the production board and sheets with explicit simulated IPC.
It exercises repository switching, workspace defaults, task/workspace draft
protection, in-flight and uncertain saves, malformed save receipts, idempotent
retry, custom types, incremental pagination, status changes and conflicts,
search races, failure/recovery, and keyboard focus. Unexpected requests and
runtime errors fail the run. These checks do not launch an agent or verify
native IPC. The real-store enhancement fixture below tests that separate path.

The sheet keeps Save visible above its scrolling content. Core fields are title,
status, priority, type, primary repository and description; optional fields,
repository links, AI preferences, notifications and agent runs have named groups.
Custom type names remain supported. Cards expose status choices alongside drag
and arrow-key movement. Adding from a column uses that status. Load more keeps
existing cards and displays the loaded/total count. Repository switches preserve
open drafts, including their original repository selection.

## Agentic task boards

Run `node scripts/workbench-preview.mjs /absolute/path/to/dcstore` using the built
Manvi `dcstore` binary. The script prints an ephemeral loopback URL ending in
`/harness/workbench.html`. It creates a disposable profile database with three
repositories, a shared workspace and six tasks through the public workbench API;
normal shutdown removes that fixture. It does not open or mutate user repositories.

The page mounts the production `TaskBoard`, task editor and workspace editor.
Check global/workspace/repository counts, create a task with multiple repository
links, edit its title and status, change group membership, reload, and verify the
saved description, acceptance criteria and revisions. Use the visible runtime
error count as part of the result. Current interaction evidence is recorded in
[the implementation plan](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/AGENTIC_WORKSPACES_PLAN.md).

For brief checks, first enable **Capture copies in fixture**. Then open a task and
use **Copy saved brief**. The harness captures the text in its visible output
instead of writing to the OS clipboard. Check both repository references, task
revision and metadata. Unsaved edits must stay out of the captured text and the
copy status must say so. A concurrent saved update must refuse a stale copy and
leave the capture unchanged. This checks the rendered copy workflow with real
storage; it does not qualify the installed application's OS clipboard behavior.

For enhancement generation, append `/absolute/path/to/manvi` as a second binary
argument. The fixture starts that actual host with a disposable profile and a
scripted loopback model, using an isolated configuration root. No live provider
is contacted. Opening Manvi enhancements should show `local` / `fixture-model`.
The **Run enhancement checks** button creates a task through the editor and checks
generation, editing a suggestion while retaining original model text, selected
acceptance after an intentionally lost reply, undo, unsaved edit protection,
saved field locks, acknowledged cancellation, automatic generation after Save,
and persisted Stop controls that preserve ready reviews. Fixture seeding disables
automatic work; the checks explicitly enable it through the production UI.
It reports nine checks and a
visible pass/fail verdict. **Lose next acceptance reply** can also be armed
manually: the write commits, then the adapter throws a transport failure. Retry
must reconcile the original receipt and leave the task at one new revision.

The scripted response deliberately marks itself as test output. These checks
establish workflow behavior, not semantic rewrite quality. Startup failure and
normal shutdown close the model listener and Manvi child; process-lifecycle
regressions also run in the ordinary unit suite.

This harness sends requests to a real Manvi store through a bounded local HTTP
adapter. Storage calls create a CLI process per request; generation/configuration
reuse one real Manvi host. This is not a native IPC or
performance benchmark. Native folder picking and event delivery are unavailable
here; a live-update-unavailable message is expected. Native registration is
covered separately by Rust tests using disposable Git repositories. Installed
desktop activation, notifications and managed-agent execution need their own
qualification.

To verify the native adapter against real Manvi binaries, set
`GITPULSE_WORKBENCH_TEST_MANVI` and `GITPULSE_WORKBENCH_TEST_DCSTORE` to their
absolute built paths and run:

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib \
  real_profile_host_shares_native_revisions_and_refuses_a_stale_generation -- --ignored
```

This explicit integration test is ignored in the ordinary suite because it
requires separately built Manvi artifacts. When invoked, absent artifacts fail
the test. It uses a disposable profile and a child-scoped wrapper; configuration
must not open storage, and Manvi must observe a native task revision change and
refuse a stale generation before provider resolution. It does not launch the
installed desktop app or evaluate a live model.

## The Code page's editor

`editor-groups.html` drives editor groups and tabs: splitting, dragging, closing
and reopening, diff tabs, one draft shown in two groups, and the files list's
"Open changes" and "Open to the side". `editor-margin.html` drives what stands
around the open file: change marks and blame beside the code, the overview,
the language checks and their fixes, and the file's own history with old
versions read in place. Both use a mocked host: the language rules and `git`
are checked by the Rust tests, not here. Open `editor-margin.html#shot` to look at
the page without running the checks.

## Blame and its code-age timeline

Run `bun run test:browser -- --harness blame`, or
`bun run test:webkit -- --harness blame` on macOS. For interactive inspection,
open `/harness/blame.html` on the development server; the buttons across the
top swap the blame fixture and toggle density, timestamp style and theme.

It mounts the production `BlameViewer` over simulated IPC and settles the two
things a node test cannot reach:

- **The strip and the rows are one population.** A column that claims 45% of
  the file is clicked, and the filtered count under it has to be the 45 lines
  the column counted. The same run adds up every column's claim and requires
  it to equal the file's dated lines, so a share can neither be invented nor
  dropped on the way to the DOM.
- **The rows are exactly as tall as the windowing math thinks.** Checked at
  both densities, against neighbouring row positions. The rows used to carry a
  fixed `h-6` while `VirtualList` placed them from `rowHeight("blame", …)`, so
  a compact row overhung its 20 px slot — invisible to every node test,
  because nothing mounts there.

- **The rail maps the list actually drawn.** Under a filter the file and the
  drawn list are different lists, and a map of the other one points every mark
  at a row that is not there. The run filters to one band and requires the rail
  to carry only that tone. It also clicks the rail in the *middle* of the list
  and requires the click to land in the middle of the viewport: at the ends,
  centring and top-aligning both clamp to the same place, so that is the one
  position where the rule is visible at all.

It also covers a long line's horizontal scroll, commit-block grouping and
hover, the age column following the shared timestamp preference, the legend's
per-band shares and the filter behind them, and the four states an
empty-looking pane can be in: nothing committed, an empty file, a failed read
with its retry, and a clock-skewed or undated line named beside the axis
rather than placed on it. Unexpected IPC and runtime errors fail the run. No
git command executes.

## Code diagnostics

Run `bun run test:browser` for the automated Chrome gate, or
`bun run test:webkit` on macOS for the system `WKWebView` gate. Chrome must
already be installed (`CHROME_BIN` can select its executable); WebKit uses
the installed Xcode command-line tools. Neither command installs dependencies.
Each run starts an isolated loopback Vite server and temporary browser profile,
requires all 24 assertions, and fails on missing completion, browser exit,
or the 60-second deadline. CI runs Chrome on Linux and WebKit on macOS;
`ci:local` includes Chrome. WebKit briefly opens a dedicated test window.

That window may never become key, or may lose key to another app mid-run.
On WKWebView the product's polls pause whenever the window is not focused,
so a harness whose waits depend on a poll must call `holdForeground()` from
`harness/foreground.ts` before `mount`. Put `describeForeground()` in its wait
timeout message too, because the runner returns only the verdict and never
the console.

For interactive inspection:

Run `node node_modules/vite/bin/vite.js --config vite.config.ts --host 127.0.0.1 --port 5189 --strictPort`
and open `http://127.0.0.1:5189/harness/diagnostics.html`. This harness needs the
production Vite configuration so Tailwind compiles the real layout styles.

The page automatically mounts the production Blame, Map, Markdown, and Diagnostics
components with explicit IPC fixtures. It checks unrelated store publications,
cleared selections, disappearing build failures, out-of-order searches and graph/document requests, repeated
backlinks and capped broken-link lists, and 2,000 hostile keys across 200
reconciliations. An intentional duplicate-key canary must fail and produce one
contextual stack report. It also exercises repeated same-status refreshes,
coalesced Blame loads, A–B–clear–A selection races, background index publications,
Map request context, and storage failure/retry in the actual Diagnostics window.
Any other pane failure or unconfigured command fails
the run. The visible result and `window.__gpResult` must show every check passing.

These gates verify Svelte's actual browser lifecycle, including native WebKit
when selected. The fixtures do not verify
native IPC, the installed app, or a specific user's repository; run the Rust
Git integration tests separately for native blame behavior.

## Markdown

Run `bun run test:browser -- --harness markdown` or
`bun run test:webkit -- --harness markdown`. For interactive inspection, open
`/harness/markdown.html` on the development server (add `?theme=light` for
the light theme).

It mounts the explorer's `MarkDevViewer` and the commit-message
`MarkdownBody` with what `cmd_markdown_render` really returns for
`markdown-kitchen-sink.md`. The fixture, `markdownRender.fixture.json`, is the
renderer's own output: the Rust test
`markdown::tests::the_harness_fixture_is_what_render_returns` fails when the two
differ, and `GITPULSE_BLESS_FIXTURES=1` on that test rewrites it. Edit the
kitchen sink, never the JSON.

The checks cover structure (no leaked syntax, nesting, tables, callouts,
footnotes, frontmatter as fields), that the stylesheet applies (heading sizes,
list markers by depth, borders, monospace, callout colours), the document
boundary (namespaced ids — a heading "App" must not shadow `#app` — inert raw
HTML, no script links, pictures that cannot resolve against the app's origin),
links (OS opener for https and mailto, middle click claimed, refusals with
reasons, section and outline scrolling including ids that start with a digit,
relative links opening repository files), code copy, the over-cap notice, and
a failed re-render taking the old page down. The fixtures do not verify native
IPC or the installed app.

## DevMap canvas

Run `bun run dev -- --port 5191` and open
`http://localhost:5191/harness/devmap.html`. This mounts the production canvas
with a deterministic 288-node fixture, including sparse connections and a
truncated-payload warning. The harness controls are outside the production UI.

`Run runtime checks` verifies same-count/same-generation canvas replacement,
refresh and repository isolation, fitting supplied coordinates, combined filters,
paged browsing, directed neighbors, keyboard file activation, removed selection,
malformed-payload containment, and empty/unavailable states in the actual Svelte
client runtime. The repaint check fails against the original cached canvas with
`Same-count payload did not repaint`. The check waits for layout and paint to
settle before comparing the images.

`Run stress checks` exercises 5,000-node sparse, dense, and isolated graphs
(0 / 5,000 / 50,000 links) at 320 and 1,440 px. It reports mounted load/settle
time and the maximum of eight keyboard pan/zoom frame measurements per case,
and rejects unbounded group controls. Both checks fail if browser errors or
unhandled promise rejections occur during the run. Avoid editing imported source during
checks: hot reload can replace the harness and discard its verdict.

Also check search → Enter → selection, Open file (the harness records the
callback path), group highlighting, dragging without losing selection,
pointer-centered wheel zoom, keyboard pan/zoom/reset, and light/dark themes.
For a local payload, place a `GraphVizPayload` JSON file at
`harness/.devmap-preview.json` and use `?real=1`. This is an optional inspection
fixture, not a source artifact. `?theme=light` selects the light preview.

The September 2026 redesign was initially checked with MarkDev's 288 files,
36 file-import edges, and 27 communities. The hardened cross-file projection
now supplies 5,094 relationships from that source graph, including calls,
references, and inheritance. All 226 Swift files have displayed connections.
The preview explicitly reports 13 unresolvable graph records.
See [docs/QUALIFICATION.md](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md) for open gates and [the archived DevMap audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/DEVMAP_AUDIT.md) for the dated verification ledger.
Browser callback verification does
not verify opening a file inside the installed Tauri application.

`bun run test` **cannot** catch a Svelte reactive loop. `vitest.config.ts` sets
`environment: "node"`, where `$effect` compiles out entirely — which is why
every Svelte test in this repo is source-text or `render()` from
`svelte/server`, and why `effect_update_depth_exceeded` reached a release.

`scripts/effect-loop-contract.test.ts` guards the *shape* statically. This
harness is how the *behaviour* gets checked, in a real browser with the real
Svelte client runtime.

```bash
bunx vite --config vite.harness.config.ts
# then open, e.g.:
#   http://localhost:5188/harness/stress.html?c=PulseView&tabs=5&scenario=chaos&cycles=45
```

`window.__gpResult` holds the run's verdict; `window.__gpDepth` is published
every 250 ms so a run that wedges the renderer still reports (a severe loop
never reaches the final assignment — that is how the StoragePanel defect
presented).

- `c` — `PulseView` | `StoragePanel` | `HealthPanel` | `CoverageViewer` | `FleetView` |
  `TerminalPanel` | `GitHubPanel` | `StatusBar` | `LoopCanary` | `FileTreePanel`
- `scenario` — `mount` | `churn` | `switch` | `storm` | `remount` | `chaos` | `termtabs` | `treebuilds`
- `treebuilds` counts how many times the Code view's file tree is built
  (`fileTreeBuildCount()`, read at `buildFileTree`) per file click, per unrelated
  publish and per status change, into `__gpResult.treebuilds`. A count, so load
  does not move it. Expected on the current tree: 0, 0, 1. On the tree before
  the identity fix (`git checkout 55d605b8 -- src/lib/components/files/FileTreePanel.svelte
  src/lib/files/fileStatus.ts src/lib/files/fileQuery.ts`, then back with
  `git checkout HEAD -- …`): 1, 1, 1.
- Run it with `node scripts/stress-probe.mjs "<query>"` (the browser
  runner cannot select a stress.html scenario), e.g.
  `"c=FileTreePanel&scenario=treebuilds&paths=20000&dirty=20&tabs=1&cycles=8"`.
  The cost of one build is `bun scripts/tree-build-bench.ts` (skips itself above
  a 1-minute load of 30).
- `termtabs` drives the terminal strip through the real DOM (open / switch / close),
  because that state is internal to the component. Pair it with `TerminalPanel`:
  every open mounts an xterm into a visible box and hides the previous one, which
  is the only place the reveal effects can form a loop. Named apart from the
  `tabs` count parameter below, which means repositories, not terminal sessions.
  The harness hands TerminalPanel the first repository as `repoPath`, as the dock
  would, and finds the opener by `[data-terminal-new]`. The verdict's
  `termtabs: { initial, opened, peakXterms }` counts only tabs the scenario
  opened (the panel opens one shell on mount by itself); a run that opens none,
  or mounts no xterm, sets `armed: false`, puts the reason first in
  `otherCrashes` and titles the page `gp-stress FAIL unarmed …`.
- `tabs`, `cycles`
- `css=1` — load the real stylesheet, for *looking* at a component instead of
  only stressing it. Off by default: a behaviour run should not depend on
  Tailwind having compiled.

Two rules learned the hard way:

1. **Check `armed` and `otherCrashes` before believing `depthExceeded: 0`.** A component
   that throws mid-render tears down the effects below it, so an incomplete
   fixture turns a loop into a false clean. Every fixture here is shaped from
   the real interface in `src/lib/**/types.ts` for that reason.
2. **Run `LoopCanary` first.** It reproduces the defect on purpose, so a clean
   sweep can be told apart from a harness that detects nothing. And pick a
   scenario that can actually arm the bug: StoragePanel's loop needs the effect
   to *re-run* against a cached measurement, so `mount` reports a false clean
   and `switch` is what catches it.


## `settings.html` — the settings page's document-side behaviour

Three of the Settings preferences do not live in a component at all: the accent
writes an inline `--c-accent` on `<html>`, "reduce motion" stamps `data-motion`,
and the tab width publishes `--gp-tab-size`. None of that is reachable from
`environment: "node"` — there is no stylesheet, no cascade and no computed
style — so the unit tests can only check that the appliers *would* write the
right thing.

```bash
bunx vite --config vite.harness.config.ts
# then open:
#   http://localhost:5188/harness/settings.html
```

The page mounts the real modal through `SettingsHost.svelte` (which owns
`isOpen`, so the close/reopen transitions can be driven) and runs the same
three appliers `App.svelte` runs. `window.__gp` exposes the stores and
`window.__gpSetOpen(bool)` opens and closes the dialog. What it is for:

- click a swatch, then read `getComputedStyle(document.documentElement)` —
  `--c-accent`, `--accent-color` (the canvas graph's input), `--ring-focus` and
  `--shadow-glow` must all move together, and the default must *remove* the
  inline property rather than restate it;
- toggle reduce motion and read `animationName` on a `.gp-view` element;
- pick a tab width and read `tabSize` on a `<pre>`;
- type in the search box and check that a filtered-out row computes to
  `display: none` — the attribute alone is not enough, which is why app.css
  carries `[hidden] { display: none !important }`.

**Agents → Agent models** runs against a mocked backend that applies the same
save rules as `validate_model_choice` (`window.__gpAgentDefaults()` reads what
was stored). `cmd_agent_models` answers like `agent_models.rs`: Claude's
aliases plus one "settings" model, and for Antigravity the real `agy models`
shape. Set `window.__gpAgyModels` to `"fail"` (an error answer), `"slow"` (2 s,
to see the button lock and a second press start nothing), or `"throw"` (CLI not
installed) before pressing **List models**; `window.__gpModelCalls` records
every request. Check that only the Claude list loads when the pane opens, that
a failed refresh keeps the last list, and that a stored Antigravity model the
list lacks is flagged.

## Terminal

The real-store workbench fixture also exposes **Activity inbox**. Use
`node scripts/workbench-preview.mjs /absolute/path/to/dcstore` with a freshly
built Manvi store binary. The printed profile path is disposable. Create
enhancement/run outcomes through that profile's store API, then check the
global, workspace and repository scopes, read/unread filters, snooze,
dismiss/restore, linked task opening and persistence after reload. These
controls must leave the task and proposal states unchanged.

Expand **Desktop notifications** to exercise the real store settings: sound,
local quiet hours, background preference and workspace/repository/task mutes.
Open a task for its mute control. Clearing saved scope mutes edits the draft;
verify the stored settings remain unchanged until Save, and that saving retains
sound/quiet hours. The browser adapter reports native authorization and delivery
as unavailable; it never pretends that a banner was displayed.

To test recovery, use the disposable profile's public store API to enable
notifications, create a new eligible enhancement/run outcome, claim its notice
and activate the returned exact native identity. Reloading the fixture should
open a task review; change/delete the task before activation to exercise stale
target explanations. Closing acknowledges the activation only. Confirm current
task/proposal states are unchanged and the activation queue is empty. These
seeded records test durable recovery, not a real OS callback. Native permission,
banners, click-after-quit and the optional provider/event bus are separate tests.
The fixture isolates its Vite cache and cleans it after cancelled optimizer
writes drain; its lifecycle regression checks both SIGTERM and failed startup.

`task-runs` runs with the other browser regressions
(`node scripts/browser-regressions.mjs --harness task-runs`), and the same page
still answers **Run handoff checks** when opened by hand on the development
server. It exercises `TaskAgentPanel`, the shared `TaskHandoffForm`, repository
opening and the terminal dock. Its 36 interaction checks cover checkout
resolution from an open tab (deduplicated against the folder derived from the
git common directory), lost launch/preparation replies, same-attempt
reconnection, duplicate tab refusal, the form locking itself while a
preparation outcome is unknown, per-attempt bypass acknowledgment, suspended
polling, exact request text, decision retry after a lost reply, separate answers
and denials, stale request controls, and receipt recovery when reopening review.
Two checks pin the remembered-settings rule deliberately: an ordinary permission
mode survives its launch, and `bypass` never does.
This fixture simulates the native process/database transport;
it does not launch a coding agent. Real PTY/store tests live in
`src-tauri/src/workbench/terminal_run.rs`. Installed CLI help checks are explicitly
ignored by default and probe version/help only, without sending a coding task.

Open `/harness/terminal.html` on the development server and run **Run terminal
checks**, followed by **Run input stress checks**. This mounts the real dock,
panels, sessions and xterm with Tauri's official mock IPC; no shell commands
execute. The first suite exercises layout, Find, focus, two repositories, global
capacity, tabs and split panes, including a 200px dock. The input suite checks an
exact 300,000-byte Unicode paste and atomic oversize rejection. Visible counters
report spawns, kills, writes, resizes, runtime errors and individual assertions.

Native PTY stress tests are separate. See [the archived terminal audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/TERMINAL_AUDIT.md)
for commands, ownership contracts, reproduced failures and platform limits.

Managed runs are also covered by `/harness/task-runs.html`: the retained checks
exercise a lost managed launch reply, one-session retry, output loaded on demand,
multiple question answers, Stop without task acceptance, and failed initialization
without a provider thread or automatic replacement.
The transport is simulated. For the real native/provider path, explicitly run the
ignored Rust tests — one per provider, because each needs a different binary
present and each should be reportable on its own:

```sh
GITPULSE_WORKBENCH_TEST_MANVI=/abs/manvi \
GITPULSE_WORKBENCH_TEST_DCSTORE=/abs/dcstore \
GITPULSE_WORKBENCH_TEST_CLAUDE=/abs/claude \
  cargo test --manifest-path src-tauri/Cargo.toml --lib \
  workbench::managed_run::tests::installed_managed_claude -- --ignored
```

and the same with `GITPULSE_WORKBENCH_TEST_CODEX` for
`installed_managed_codex`. Each sends one read-only marker turn to the installed
provider and asserts the recorded configuration came from that provider's own
handshake — a build identity a fixture could not produce. Supply a Manvi built
from the harness checkout you are testing; the installed one may predate the
adapter.

Health evidence fixtures: open
`stress.html?c=HealthPanel&scenario=mount&tabs=1&health-evidence=rows&css=1`
(or `health-evidence=empty`). Both return a completed local audit with a capped
inventory and an incomplete DevMap walk. Verify the warning in the rendered
panel and copied report; the empty variant must not display a dead-code
all-clear. The fixture exposes copied text on the `data-gp-copied` HTML attribute
without writing the system clipboard.

## Scroll cue

`bun run test:browser -- --harness scroll-cue` drives `ScrollCue` and the
`overflowHint` helpers through a strip, a padded `min-w-max` toolbar and a
vertical list: padding-only overflow, retargeting, hiding, unmounting, a
supplied hint, 400 rounds of child churn, a seeded storm of resizes, scrolls,
refills, retargets and zooms, a fractional-width sweep at eight zoom levels,
every wheel case, and the scrollbars `VirtualList` draws on macOS when a row's
text changes and the number of rows does not. The storm's oracle reads item boxes, not `scrollWidth`,
so padding cannot pass for content; under 2.5px hidden it skips as undecidable.
A failing storm prints its seed. Replay it on the dev server with
`/harness/scroll-cue.html?seed=<n>&ops=<n>`.

## Agent prompt box

`bun run test:browser -- --harness agent-composer` mounts `AgentComposer` with a
recording session and drives it by key: Return and ⌘Return send, Shift/Option+
Return keep the newline, Return during input-method composition sends nothing,
Escape leaves, a blank prompt is refused, a refused send keeps the text, a
half-delivered one clears it, a send in flight is not repeated, an edit made
meanwhile survives, and forty lines scroll inside the box without growing it.

## `appearance.html` — Settings -> Appearance against the real stylesheet

Mounts `AppearanceSettings` (the panel the modal renders) next to probe elements
(a menu, a float, a panel wearing the surface fill, a radius probe) and drives it
through the real controls. Vitest has no cascade, so what the settings DO to a live
document is held here: density and corner style move `--gp-row-h` and the radius
ladder; a code font reaches `--font-mono`; a near-black custom accent is adjusted
and the computed `--c-accent` reads at 4.5:1 on every surface in both themes;
float blur 20 / 40 compute `blur(Npx)` and **0 computes `backdrop-filter: none`**;
material intensity moves the surface fill's alpha and is held at the measured
floor in the light theme; an imported theme round-trips through export, and a CSS
string, a `url()`, a filter key and a z-index key are each refused with a
`describeFailure` notice that changes nothing; **reduced transparency wins**: with
the setting on Reduced (or the system answer reduced) the surface is opaque and the
float has no blur whatever the sliders say, and a focus re-read of a `standard`
system answer does not undo the reader's choice; off a native-material host the
Material group says so instead of showing dead sliders.

It is not in `BROWSER_HARNESSES` yet (that list is pinned to the Swift runner's
allow-list by `scripts/browser-regressions.test.ts`). Run it with the measurement
runner, from the checkout whose code it should test:

```bash
node harness/runPage.mjs chrome /harness/appearance.html   # or: webkit
```

`frame-rate.html` takes `?blur=<0..40>` to measure the float at a chosen blur radius
the way Settings sets it (`--gp-float-blur`, or `data-float-blur="off"` at 0).

## Slow-switching context bench

`node scripts/churn-bench.mjs --tier compact|roomy --output idle|stream [--phases 20:600,30:600] [--out result.json]`
runs `harness/churn-bench.html` in WebKit for twenty minutes by default. It is not part of `test:browser` or CI.
One idle on-screen pane and five docks, on the real pool and hold of the chosen tier, switched at a human pace
(a dock every 20 s for 10 minutes, then every 30 s for 10 minutes). It records each context creation and each
loss the engine forced, with the pane it hit, and the idle pane's final renderer. Check the machine's load first
(under 30), and run it with the page otherwise idle and with steady output into the shown dock. `--phases 2:16`
is a smoke run.

## Manvi: delegating and handing over

`harness/mavi.html` draws the real Manvi view over a simulated host
(`maviFixture.ts`); `?scenario=` picks what it shows. `?check=1` runs
`maviChecks.ts` over the "delegations" scenario: where the keyboard lands after
`/delegate`, `/continue` and `/end`, which agents can be chosen, that "Delegate
anyway" sends only what was refused, what Remove, End and Continue say while
delegated threads run or their list cannot be read, and that a hand-over ends
one agent and starts the other with a recap that is not sent. The Agents window
part mounts only its Manvi table, not the whole window.

```bash
node scripts/browser-regressions.mjs --harness mavi
```

## Host load: Settings and Health

`harness/settings.html` and `harness/health.html` render the governor's UI
through `harness/hostLoadFixture.ts`, whose settings, status and previous-boot
fixtures are typed against `hostLoadStore.ts`.

Settings > Agents > Host load: every input row (swap, compressor segments, CPU
load, heat, battery, free disk) at its starting mode, thresholds, unit and live
reading; a mode change and a threshold change each save the whole settings with
one input changed (the mock keeps a log of every save attempt); a slow-down
level above the refuse level, a negative, a non-numeric and an out-of-range
value are refused on screen with no save; a save the backend rejects shows its
reason and puts the control back; the command gate's Refuse / Advise / Off saves
`hook_mode`, and after a remount shows the saved choice. The width check is
made at 900 px (the window's `minWidth`) and with the card forced to 375 px: the
dialog's own rail leaves its content pane about 60 px at a 375 px window, which
the app cannot be.

Health > Host load: "Before the last restart" with a previous boot (peaks, last
readings, the dropped count only when non-zero), with none, with an unreadable
trace, and the sampler's drop problem line. The runner reports a verdict only; it
has no screenshot step, so look at a page by serving the harness config on a
free port (`vite --config vite.harness.config.ts --port <n>`).
