# Feature: 005 - Feature Enablement, Finer Visibility & Mods

> **Status (2026-11-28)**: Specified from the customizability audit of the same date. On 2026-11-28 at 23:54Z the owner chose this lane to own feature enablement, asked directly in this lane's session. That supersedes an earlier answer relayed by `claude:customizability-coord` ("Mods worktree lane"). The mods lane (`feat/customizability-and-mods`) rebases its enablement onto this phase. That lane committed 49e3aa73d (14:42 -0700). Its `src/lib/views/capabilities.ts` still uses ids outside this spec (for example `section:history:suspects`, `bg:verification-sweep`, `manvi`). It keeps the disabled set in the webview's `interfaceStore` `localStorage`, adds no `features` block to `tools.json`, and no Rust worker reads its `bg:*` ids. Phase 1 **landed** on local main on 2026-11-29 (not pushed). Checked on the integrated tree: the targeted Rust tests, `acl_contract`, `check:ipc` (378), vitest over the features, repos, desktop, palette and views suites, `bun run check` and `bun run build`. `cargo clippy --all-targets -D warnings` fails only on `src/alerts/scan.rs`, which predates this phase. The full `ci:local` gate (coverage included) was not run because of host memory pressure. `bg:verification-sweep` was dropped from Phase 1, because cards awaiting verification cannot yet say the sweep is off. Canonical owner: **Waylode** (this repository).

## 1. Problem Statement & Motivation

Waylode can **hide** a view but cannot **turn one off**. `hiddenViews` removes the header tab and nothing else: the command palette (`src/lib/palette/catalog.ts:185`), the native View menu and its chords (`src-tauri/src/desktop/menu.rs:52-69`), restored sessions and about fifty in-app links still open the view. That is deliberate, because hiding "is about noise, never about capability" (`src/lib/views/viewVisibility.ts:7-10`). It also means that a user who never uses Mavi, the code map or coverage cannot remove them.

Background work has the same gap:

- The GitHub alert scan (on by default), coverage auto-run and the update check are switched in the webview's `localStorage` (`src/lib/stores/interfaceStore.ts:475,591-596`). No Rust code and no `waylode-mcp` caller can read them.
- The CI watch (30-600 s), the verification sweep (3 s) and DevMap's live refresh have no off switch at all.

The Rust-owned `tools.json` (`src-tauri/src/tool_config.rs:1716`) already holds such switches for the review gate, the host-load sensor and the steward, so the canonical owner exists.

Three failures follow if nothing changes:

- a user hides a view and assumes its cost and its doors went with it;
- an agent reads `waylode_status` and cannot tell which of the user's features are off;
- a future mod system grows a second, unenforced visibility mechanism beside `hiddenViews`.

## 2. Canonical Ownership & Non-Overlap Boundary

| Boundary | Surfaces & Responsibilities | Source of Truth |
| --- | --- | --- |
| **Owns** | The `features` block of `tools.json` and its lenient reader (`src-tauri/src/tool_config.rs`). `cmd_features` / `cmd_features_save`. Rust enforcement of `bg:*` ids in `workbench/ci_watch.rs` and `devmap/live.rs` (`workbench/verification_driver.rs` is deferred with `bg:verification-sweep`). The `features` field of `waylode_status`. The TypeScript feature catalog derived from `VIEW_REGISTRY` (`src/lib/features/`), the pure clamp that maps a disabled view or section to an enabled one, the Settings → Features section, and the door filters (palette, native menu state, header, section bar, shortcut rows, tray, product tour). | this repository |
| **Delegates To** | Paid and hosted capabilities → the edition gate of spec 003 (`src-tauri/src/remote/config.rs`). Enablement can only narrow what that gate allows; it never grants. Repository authorization → the guarded Git commands and repository trust. Policy decisions → **Manvi**. | spec 003, `Manvi` |
| **Non-Goals / Forbidden Overlaps** | Never let enablement widen a capability, open a socket, or touch the Keychain. Never make Work → Overview, the minimal status-bar alert strip, Settings or the command palette disableable. Never auto-convert `hiddenViews` into disabled features. Never expose a feature write path over MCP. Never run mod code in the `main` webview: a mod contributes sanitized theme CSS (a property allowlist, scoped under the moddable root, never matching recovery doors), palette commands bound to registered actions and UI slots, nothing executable. | `data-model.md`, `research.md` |

## 3. User Stories & Acceptance Scenarios

### US1: Turn A View Or Section Off (Priority: P1)
As a developer who does not use some of Waylode's views,
I want to turn a view or a section off so that no door opens it,
So that the app only shows what I use.

**Acceptance Scenarios**:
- **Scenario 1: Every door closes**
  - **Given** `view:mavi` is disabled
  - **When** I look at the header, the command palette, the native View menu, the shortcut list and the product tour
  - **Then** Mavi is absent from the header and the shortcut list, is shown disabled with the reason "Turned off in Settings → Features" in the palette, its `tab-mavi` menu item is disabled, and its accelerator does nothing.
- **Scenario 2: A link into a disabled view is refused visibly**
  - **Given** `view:history` is disabled
  - **When** an in-app link (terminal file link, "inspect in diff", a tray action) asks for History
  - **Then** the switch is refused, the current view stays, and one notice links to Settings → Features. The notice never lands the user silently on Work.
- **Scenario 3: Restore clamps without losing the saved value**
  - **Given** a saved session whose active view is Code and `view:code` is disabled
  - **When** the app starts
  - **Then** Work → Overview is shown and Code's pane never mounts. The persisted value stays Code, so re-enabling Code restores it.
- **Scenario 4: A disabled section falls back to its view's landing section**
  - **Given** `section:insights:coverage` is disabled and a session was on Coverage
  - **When** Insights opens
  - **Then** Pulse is shown, Coverage is absent from the section bar and its ⌥N chord, and coverage auto-run does not start because its pane never mounts.

### US2: Turn Background Work Off (Priority: P1)
As a developer on a loaded or metered machine,
I want to switch off background workers I do not need,
So that Waylode does not poll GitHub, re-index or sweep on my behalf.

**Acceptance Scenarios**:
- **Scenario 1: CI watch stops in Rust**
  - **Given** `bg:ci-watch` is disabled in `tools.json`
  - **When** the CI-watch loop wakes
  - **Then** it skips the sweep and makes no `gh` call, whether or not the webview is open, and its health reports "turned off", never "healthy".
- **Scenario 2: DevMap live refresh is skipped with a reason**
  - **Given** `bg:devmap-live-refresh` is disabled
  - **When** the watcher asks `cmd_devmap_maybe_refresh`
  - **Then** the answer is the `skip_disabled` decision and no build starts. Two answers come first because they start nothing: a build that finished is still handed back, and one still running answers `skip_building`, so a build running when the switch flips is not stranded. Manual builds, activation and worktree seeding are unaffected (this id covers only the watcher-driven path).
- **Scenario 3: Agents can see what is off**
  - **Given** any disabled ids
  - **When** an agent calls `waylode_status`
  - **Then** the result carries `features.disabled` and `features.unreadable`.

### US3: A Damaged Settings File Never Costs Other Settings (Priority: P1)
As a user who edits `tools.json` by hand,
I want a malformed `features` block to degrade on its own,
So that I keep my other settings and never lose features silently.

**Acceptance Scenarios**:
- **Scenario 1: Unreadable fails open and refuses to overwrite**
  - **Given** a `features` block that is not an object, or an id list longer than 64 entries
  - **When** Waylode reads it
  - **Then** every feature is enabled, the fault is reported in Settings → Features and in `waylode_status`, the raw block is written back as it was read, and `cmd_features_save` refuses until it is fixed or removed.
- **Scenario 2: Pinned ids cannot be disabled by hand**
  - **Given** a hand-edited file that lists `view:work` or `section:work:overview`
  - **When** the frontend reconciles the set
  - **Then** those ids are ignored and Settings shows them locked with the reason.

### US4: Finer Visibility (Priority: P2, Phase 2)
As a user arranging the window,
I want to hide sections, reorder the header, hide the dock, Fleet or Agents surfaces, reset one Settings section, export and import my preferences, and pick a preset (Minimal, Git-only, Agent-heavy) on first run,
So that the app is laid out the way I work. These remain cosmetic and never close doors.

**Acceptance Scenarios**:
- **Scenario: A hidden section keeps its doors**
  - **Given** the Storage section of Insights is hidden
  - **When** I open the palette or press its ⌥N chord
  - **Then** Storage opens, and only its section-bar entry is gone.
- **Scenario: Exported preferences round-trip**
  - **Given** a preferences file exported from one machine
  - **When** I import it on another
  - **Then** every valid field is applied, every invalid field is listed and skipped, and nothing outside the allow-list is read.

### US5: Declarative Mods (Priority: P2, Phase 3)
As a user who wants to share a setup,
I want to install a `waylode-mod/1` package carrying sanitized theme CSS, palette commands bound to registered action ids, and UI slot contributions,
So that I can customize Waylode without running anyone's code. On 2026-11-29 the owner approved CSS-carrying mods; key bindings, themes, saved queries and recipes are not mod content (manifests naming them are refused).

**Acceptance Scenarios**:
- **Scenario: A mod's CSS can only theme**
  - **Given** a mod whose CSS uses a property outside the theming allowlist, an escaped property name, `url()`, `@import`, a custom-property definition, `!important`, a substring attribute selector or a forbidden pseudo-class
  - **When** it is installed or refreshed
  - **Then** the declaration is dropped or the sheet is refused with the reason listed (`!important` is stripped unconditionally), every remaining selector is scoped under the moddable root, and recovery doors (`data-waylode-protected`) are never matched.
- **Scenario: Agent supervision controls are isolated from mod CSS via Shadow DOM or top-level protected mounting**
  - **Given** an active community mod (or arbitrary document-level CSS injected into `#waylode-mod-styles`)
  - **When** inline agent supervision controls (`MaviApproval`, `MaviQuestion`, `AgentDecisions`, `HarnessBadge`, `HostLoadSegment`, and `StatusBar` alerts) or modal supervision overlays (such as `TerminalSession`'s bypass acknowledgement dialog) render
  - **Then** inline supervision controls render inside `SupervisionShadowHost` Shadow DOM roots that adopt only Waylode's compiled app stylesheets (excluding `#waylode-mod-styles`) with explicit `:host` resets for every inheritable allowlisted property, and modal supervision overlays mount inside a top-level `<div data-waylode-protected="true" data-waylode-supervision-host="true">` sibling outside every `data-waylode-moddable="true"` ancestor so document-level mod rules cannot match or restyle them.
- **Scenario: Consent is bound to content**
  - **Given** an installed mod
  - **When** it has not been enabled, or one byte of its manifest or CSS changes after enabling
  - **Then** none of its CSS, palette commands or slots apply until the user enables it again from a card showing the full CSS, commands and slots, and an enable carrying a stale content hash is refused.


### US6: Sandboxed And Executable Mods (Priority: P3, Phase 4, not built)
As an advanced user,
I want panels contributed by a mod,
So that Waylode can grow surfaces it does not ship. Not built: the agy branch's `mods/webview.rs` and `mods/runtime.rs` were stubs (no webview was created, and nothing called the runtime), so on 2026-11-29 the owner chose to drop them. A future panel runs only in a separate webview with its own capability file (no `allow-cmd-*` grants) or as an MCP-backed panel; executable mods run only out of process. Both need a security review first, and manifests naming `sandboxed_panel` or `executable` are refused until then.

**Acceptance Scenarios**:
- **Scenario: A panel cannot reach app commands**
  - **Given** a mod panel in its own webview
  - **When** it calls any `cmd_*` command
  - **Then** the call is refused by the capability file, and only the narrow message API answers.

## 4. Success Metrics & Testability Criteria

- **SC-001**: For each disabled view and section, the palette item carries `disabledReason`, `MenuState.enabled` lacks its menu id, the header and shortcut rows omit it, and `clampView` maps it away. One table-driven vitest over every catalog id passes.
- **SC-002**: With `bg:ci-watch` disabled, a Rust unit test shows the loop's sweep is not called. With `bg:devmap-live-refresh` disabled, `start_refresh` returns `skip_disabled` without starting a build.
- **SC-003**: Every surface that reports a disabled worker's health says "turned off", never "healthy".
- **SC-004**: A malformed `features` block leaves every other `tools.json` field readable; a save while it is unreadable is refused and the raw block survives (Rust unit tests).
- **SC-005**: The parity test fails when the Rust `KNOWN_BACKGROUND_FEATURES` and the TS background catalog differ in either direction.
- **SC-006**: A `tools.json` without a `features` block yields an empty disabled set, and the pre-existing suites pass unchanged.
- **SC-007**: `devcouncil spec validate 005 --strict --project-root "$PWD"` returns `"valid": true`.

## 5. Edge Cases, Exclusions & Open Questions

- **Startup race:** the disabled set arrives by async `invoke`. The frontend keeps a last-known copy in `localStorage` for the first synchronous render, and the Rust answer replaces it. Rust stays the owner, and the copy is never written except from a Rust answer.
- **Disabling the current view:** it switches to Work → Overview immediately.
- **Tray and Go menu:** their hard-coded targets (`section:history:graph`, `section:insights:pulse`; `src/lib/desktop/menuState.ts:80-81,631`) fall back to `section:work:overview` when disabled.
- **Excluded from Phase 1:**
  - Moving `autoScanGithubAlerts`, `autoRunCoverage` and `checkForUpdates` into `tools.json`. They already stop their requests when off, because the webview starts those jobs. Moving them is a follow-up for agent visibility. The GitHub alert scan additionally requires `section:insights:health` to be enabled.
  - Per-repository enablement.
- **Verification sweep (deferred):** `bg:verification-sweep` is not in Phase 1. The driver settles held done claims without a visible trace, so switching it off would leave cards waiting for verification with no sign of why. It ships in a later lane, once those cards can say "turned off".
- **Open question:** should Phase 3 mods carry a signature, or only an exact-content hash approved per install? Phase 3 starts with the hash, as `worktree_hooks.rs` does.
- **Security impact (Phase 1):** two new webview commands read and write the user's own preference in `tools.json`, granted to the `main` window only. MCP gains one read-only field. Enablement only narrows behaviour, and no access widens.
- **Security impact (customizability and mods port, 2026-11-29):** The owner signed off on mods and the related security items ("Everything, I sign off"), then narrowed the scope to the parts that work ("Real parts only"). What ships:
  - **Mods:** mods install from a local directory, `.json`, `.wmod` or zip, or from an `https://` git URL. The git clone goes through the guarded seam, with submodules off and LFS smudge skipped. Installs are atomic and size-capped, and symlinks, `.gitmodules` and LFS filters are refused.
  - **Consent:** mod CSS, palette commands and slots apply only after an explicit enable that is bound to the content hash.
  - **Settings import and export:** these cannot write protection modes (`shared_checkout_guard`, `host_load_hook_mode`, `idle_memory_mode`, `mcp`).
  - **MCP switches:** per-family switches in `tools.json` (`mcp`) can refuse MCP tools and resources. Every tool and facet is classified, or allow-listed with a reason.
  - **Hide switches:** `hide:*` ids only hide UI.
  - **Not shipped:** no new capability file and no webview scope change (`default.json` stays `windows`).
 