# Gaps and owners

[About this matrix](README.md) · [Matrix](MATRIX.md) · [What changed](CHANGES.md)

Where the [matrix](MATRIX.md) of 2026-12-25 shows Waylode behind, or the code shows a limit behind a ✅. Each gap has one owner and a test for done. Order within a section is priority.

"Owner" is the work loop for that area, tracked in [owners.json](owners.json). **Status** is `open`, `handed over` (with the date and where) or `closed` (with the pull request). A gap closes when its matrix cell changes, not when code merges.

## Parity loop (this one)

### P1. Installers for Windows and Linux are described but not published

- **Status:** the pages are fixed (2026-12-25); publishing the installers was handed over the same day to the session working on distribution, by message. Not yet accepted.
- **Evidence:** the only GitHub release on 2026-12-25 is `v0.2.0-beta.1`, with macOS files only. Seven of the eight workbenches ship Windows and Linux builds, two of them with Linux in beta.
- **Done for the pages:** the download links in `docs/README.md`, `docs/INSTALLATION.md` and `wiki/Installation.md` now come from the release record that `README.md` already used, so they change when that record does. `bun run check:docs` fails if one of those pages links to the unpublished release, and a test in `scripts/gen-docs.test.mjs` proves it for each page without the network.
- **Done when:** the installers can be downloaded. Only then do the `platform.windows` and `platform.linux` cells change.

### P2. Import reads five tools by default

- **Done:** several found repositories open in one action, each source's groups become tab groups and saved workspaces, and a missing folder is skipped and named. The import grants no trust: a repository you have not approved opens as a tab that asks, and a group is saved once all its members are approved.
- **Evidence:** `src-tauri/src/workspace/importers.rs` reads VS Code, Cursor, GitKraken, Claude Code and Codex by default, and also reads GitHub Desktop, Sublime Merge, Tower, Fork, Conductor, T3 Code and Orca when picked. Portable non-security settings (appearance, terminal font size, tab width, diff layout/word-wrap, sidebar side, monospace font) are extracted read-only from VS Code, Cursor, T3 Code and Orca with a preview diff before opt-in apply; trust, command gates, policy locks, protection modes and secrets are never modified. Past sessions from T3 Code (`statev2.sqlite`) and Claude Code (`~/.claude/projects/*/*.jsonl`) are redacted via `ledger::redact::full_text` and imported as view-only archives, searchable in Mavi's transcript index while that index is on, without resuming external agent processes. Imported MCP definitions are stored disabled in Waylode's `tools.json` and can be enabled per server in Mavi's MCP drawer (gated by `mavi_mcp_actions`, repository trust and a confirmation by the system).
- **GitHub Desktop:** it has no export, so `chromium_idb.rs` reads the database it keeps its list in. Chromium has a second, SQLite format for such databases that is off by default; if GitHub Desktop moves to it, this source needs a second reader.
- **Sublime Merge:** its session file has no published format. This source follows what build 2136 wrote on Linux and skips non-UTF-8 entries with a warning. The macOS and Windows folders are from its documentation and have not been tried. The file is written when Sublime Merge quits, so repositories opened since then are not in it.
- **T3 Code:** its projects and archived threads are read from `~/.t3/userdata/statev2.sqlite` (`projection_projects`, `projection_threads`, `projection_messages`) with SQLite `immutable=1` read-only flags. Changes the running app has not written back from WAL yet are missing, and the preview says so.
- **Tower, Fork, Conductor and Orca:** the folders, file names and fields are not from a published format and have not been tried on real files. Fixture tests in `src-tauri/tests/workspace_importers_integration.rs` cover them, Orca's versioned `profiles/` files among them.
- **Fork:** `repositories.json` is read as public tools describe it: folders are in `categories`, and a repository names its own by `parentId`. Those tools also say that newer versions write `repositories.toml` instead, and that Windows keeps both in `%LOCALAPPDATA%\ForkData`. Neither is read yet, and the samples they give of the newer file hold no folders.
- **Spec:** keep every importer strictly read-only, size-bounded, and opt-in for MCP activation, portable settings, and archived sessions.
- **Done when:** each source on that list is read, or the reason it is not is recorded here.

### P3. Some shortcuts cannot be changed

- **Evidence:** catalogued actions can be rebound (`src/lib/keyboard/keymap.ts`). Menu, repository tab and some diff shortcuts are fixed. Orca, T3 Code, Conductor, Warp and lazygit document rebinding.
- **Spec:** list every fixed chord in one place, move each into the catalogue or record why it is fixed, and show fixed ones as fixed in the shortcuts window.
- **Done when:** a test fails on a new chord that is neither in the catalogue nor on the recorded list.

### P4. Settings move between machines by hand

- **Status:** closed 2026-12-27 in [#2519](https://github.com/bharathvbcr/GitPulse/pull/2519), with its done test met. Most appearance settings, layout, features and shortcuts sync through a folder the user picks. The matrix cell stays ◐ on purpose: Waylode does not carry the file between machines itself; terminal recipes, notification routing and the editor choice still move by export and import; and the light or dark theme and the session alert settings (sound, quiet hours) are set again on each machine.
- **Evidence (2026-12-25):** profiles export and import as JSON. Warp documents real sync; GitKraken, Tower, T3 Code, Orca, Conductor and Cursor are partial.
- **Spec:** a settings file in a folder the user chooses (their own synced folder or dotfiles repository), read at start and written on change, with a conflict shown rather than overwritten. No account and no server, which keeps the app local-first. Hosted sync is a Labs feature and is not part of this.
- **Done when:** two profiles pointed at one folder converge, a conflicting edit is shown, and secrets and trust grants are never written to the file.

### P5. Our own docs claim more than the code does

- **Status:** closed 2026-12-25 in [#2417](https://github.com/bharathvbcr/GitPulse/pull/2417) (`2912d8781`).
- **What was wrong:**
  - The remote-approval relay was described as existing. In this build `wayloded --relay` always exits with an error (`src-tauri/src/remote/mod.rs`).
  - Waylode's own Git operations were said to take an undo snapshot. Only force-moving a branch, creating an orphan branch, resolving conflicts in bulk, restacking and restoring a checkpoint do (the callers of `record_op_snapshot`).
  - Every agent launch was said to be refused under memory pressure. Manvi threads did not go through that check on 2026-12-25 (later fixed in `e7a35cf19`; see A1).
  - `v0.2.0-beta.2` was described as published (see P1).
  - The other way round: image attachments, the Land Queue button, agents on your own SSH hosts, and Linear and Jira issue import were listed as missing. All are in the app on `main`.
  - The runners panel offered "Cloud VMs (BYOK AWS)" without saying that it needs a `gitpulse-cloud` helper that does not come with Waylode. It now says so above the forms.
  - `docs/WHY_WAYLODE.md` had its own comparison tables, kept by hand since November. They are now drawn from this matrix, and always show every row where Waylode is behind.
- **Done when:** met when [#2417](https://github.com/bharathvbcr/GitPulse/pull/2417) merged.

### P6. The matrix left out two products and five things it used to compare

- **Status:** closed 2026-12-25 in [#2417](https://github.com/bharathvbcr/GitPulse/pull/2417). VS Code, Zed and four rows were added: several repositories in one window, finding agents the app did not start, a command and policy guard, and agents filing follow-up tasks. The app runtime is a fact about a product, not a capability, so it stays in the text.

## Agent sessions

**Owner:** Agent sessions (`KUIsJS5UEhs`). **Status:** assigned.

### S1. The chat view starts only Claude Code

- **Status:** closed on `main` (reconciled 2026-12-29). `src/lib/components/mavi/MaviNewThread.svelte` and `src/lib/mavi/providers.ts` now offer Claude Code, Codex, Manvi, and custom ACP launcher profiles in the structured chat view, with capability limits stated in the UI (attachments are Claude Code only; custom ACP threads cannot resume after their process ends; reasoning effort is Claude Code only).
- **Evidence (2026-12-25):** T3 Code, Orca, Conductor, Vibe Kanban and Warp run agents from several vendors. Waylode previously offered only Claude Code in the new-thread form even though a Codex backend existed in Rust.
- **Spec:** offer Codex in the new-thread form through the existing backend, with the same timeline, approvals, queue, resume and image handling. A capability the vendor's protocol lacks is shown as unavailable, not hidden or faked.
- **Done when:** both Claude Code and Codex (plus custom ACP launchers) start from the new-thread form with protocol limits surfaced in the UI; matrix notes in `docs/parity/data/waylode.json` updated to match `main`.

### S2. A session cannot be followed from another device

- **Evidence:** the only ❌ in the chat section, against ✅ for all eight workbenches.
- **Spec:** decide the design first. A local-first option is a read-only view served on the user's own network or over their own SSH or VPN, off by default, paired by a one-time code and revocable. Approving from the other device is a second step, after a security review.
- **Done when:** a paired browser follows a running thread, an unpaired one gets nothing, and turning it off closes the port.

### S3. Rewind restores files only, on macOS, after a switch is turned on

- **Evidence:** checkpoints are off by default, are captured on macOS only, and the restore is not in the chat view.
- **Spec:** put "restore files to before this turn" on each turn in the chat, offer to turn checkpoints on where it is first used, and capture on Linux and Windows. Say plainly that the conversation is not rewound.
- **Done when:** a restore from the chat returns the files, undoing it returns the later ones, and a turn without a checkpoint says so.

### S4. Messages sent during a turn wait for it to end

- **Evidence:** the queue in `src/lib/mavi/store.svelte.ts` sends when the turn ends. Revocable session-scoped approvals are now available via `MaviSessionRulesPopover` in `src/lib/components/mavi/MaviPane.svelte`, and Claude Code threads support creation-time, live, and resume reasoning-effort selection.
- **Spec:** add "send now" where the agent's protocol accepts input mid-turn.
- **Done when:** a message sent now reaches the running turn.

### S5. The command gate covers one agent and lets most commands through

- **Evidence:** Claude Code desktop, the Codex app and Cursor are ✅. In Waylode only Claude Code sessions with the plugin are checked, and outside a task scope a command that is not on the allowlist runs without a notice (a comment in `src-tauri/src/hooks/mod.rs` records this for `rm -rf /`). No setting for a person's own deny rules was found in the app.
- **Spec:** let a person write deny rules that refuse a command in every posture, and apply them to each agent whose hooks allow it. Show, per agent, whether its commands are checked.
- **Done when:** a test proves that a user's deny rule refuses a command with no task scope bound, for every agent the panel shows as covered.

## Parallel agents

**Owner:** Agent coordination, collision radar & Land Queue (`v9A48K718a4`). **Status:** assigned.

### A1. Manvi threads skip the memory check

- **Status:** closed on `main` in `e7a35cf19` (reconciled 2026-12-29). Local Manvi thread starts and resumes now call `sysload::admit(Site::AgentSpawn, root)` in `src-tauri/src/mavi/mod.rs` and return typed `HostPressure` errors under critical pressure while leaving already-running threads undisturbed, guarded by `a_new_local_thread_is_refused_under_the_pressure_that_refuses_a_terminal`.
- **Evidence (2026-12-25):** `sysload::admit` was called from `src-tauri/src/terminal/mod.rs` and `src-tauri/src/workbench/terminal_launch.rs`, but not under `src-tauri/src/mavi`.
- **Spec:** starting or resuming a Manvi thread passes the same check, names the reason when refused, and offers the same person-only override.
- **Done when:** a test with critical memory pressure refuses a new thread and a resume, and a thread already running is left alone.

### A2. Only Claude Code is warned before an edit collides

- **Status:** closed (2026-12-30).
- **Evidence:** `ToolConfig.launch_guard` now defaults to `true` (`src-tauri/src/tool_config.rs`, with explicit opt-out preserved and a startup notice on config read error). Local Claude, Codex, races, campaigns, and ACP all receive default collision checks (`src-tauri/src/mavi/mod.rs`), `Session::spawn_acp` wires `LaunchPermit` into `AcpLaunchConfig.env` (`COLLISION_HOOKS_PATH_ENV` + per-process `core.hooksPath`) and runs `ClaimCheck` on ACP permission requests and edit tool calls (`src-tauri/src/mavi/session.rs`, `src-tauri/src/mavi/codex.rs`), and SSH launches run a local-first host-side pre-launch collision check with remote push-time gating when `waylode-hook` is present or an explicit degraded-coverage notice when absent (`src-tauri/src/mavi/ssh.rs`, `src-tauri/src/mavi/mod.rs`).
- **Verification:** `src-tauri/tests/cross_agent_collision_guard.rs` (`cross_agent_six_mode_collision_catch_rate_is_100_percent_with_zero_sibling_false_positives`, `ssh_prelaunch_check_detects_claimed_branch_and_emits_degraded_notice_under_250ms`), `src-tauri/src/mavi/session.rs` (`spawn_acp_consumes_permit_injects_hooks_path_and_guards_colliding_edits`), and `src-tauri/benches/command_timings.rs`.

## Git client

**Owner:** Git client core (`gXtBhZ3eJl8`). **Status:** assigned.

### G1. No undo command

- **Evidence:** Waylode is ◐: recovery goes through HEAD moves and the branch-delete notice. GitKraken, Tower, Sublime Merge and lazygit have a single undo.
- **Spec:** "Undo last Git operation" in the Git menu, the palette and the notice after an operation, covering commit, merge, reset, rebase, cherry-pick and branch delete. It names what it will undo, refuses when it would lose uncommitted work, and can itself be undone. Record what each operation needs before it runs, in the snapshot format already used under `refs/gitpulse/ops/`.
- **Done when:** a test per operation shows undo restoring refs, index and files exactly, and redo returning.

### G2. File history stops at 20 commits, at renames, and at paths with spaces

- **Status:** closed on `main` (reconciled 2026-12-29). `src-tauri/src/commands/file_history.rs`, `src/lib/files/history/client.ts`, and `src/lib/files/fileHistory.ts` pass `filePath` as a literal pathspec (handling spaces and glob characters), follow renames, and paginate past 20 commits (default 50, up to 200 per page via `limit` and `skip`).
- **Evidence (2026-12-25):** file history was previously capped at 20 commits in `src/lib/components/files/FileHistoryMenu.svelte` and did not follow renames or handle spaces in paths.
- **Spec:** pass the path to the backend as its own field instead of through the query text, page beyond 20, and follow renames, showing the old name where it changed.
- **Done when:** a file with a space in its path, renamed twice and with over 100 commits, shows all of them.

### G3. Git LFS is preview and pull only

- **Evidence:** no controls to track a pattern, or to list, take or release locks.
- **Spec:** show tracked patterns, add one from a file's menu, and list, take and release locks, with an override that needs confirmation.
- **Done when:** a test against a local LFS server covers track, lock, a refused push by another user, and unlock.

### G4. Interactive rebase could not stop at a commit

- **Status:** closed (2026-12-25), re-applying pull request #1930. The dialog has an `edit` step, and a rebase that meets a conflict stays paused.
- **How:** Git's own `git rebase -i` runs the plan, so what is left of it is in the repository: continue and abort work after an app restart, and in a terminal.
- **Left out on purpose:** `exec` steps. Waylode does not run a command that a rebase carries.

## Commit graph

**Owner:** Performance & commit-graph engine (`YgeXk1glU_s`). **Status:** assigned.

### C1. No drag and drop

- **Evidence:** actions run from a commit's menu; no dragging was found.
- **Spec:** drag a branch onto another to choose merge or rebase, and a commit onto a branch to cherry-pick. A drop opens the existing confirmation and never runs on its own. Every drag has a keyboard route.
- **Done when:** a browser test covers each drop, a cancelled one, and the keyboard route.

## Pull requests

**Status:** handed over on 2026-12-25 to the session working on the pull request view, by message. Not yet accepted.

### R1. Only GitHub is complete

- **Evidence:** GitLab and Bitbucket are limited to listing with CI state and posting a note. GitKraken, Tower, T3 Code and Orca document pull requests on more than one host.
- **Spec:** GitLab first: view the diff, create, approve and merge pinned to the reviewed commit, with the same safety checks as GitHub. Then Bitbucket. An action a host lacks is not shown for it.
- **Done when:** the pull request tests run against recorded GitLab responses for each action, including a head that moved after review.

## Accessibility

**Owner:** Product gaps, first run and UX polish (`AbpLxb-GwR4`). **Status:** assigned.

### X1. Screen reader support has not been walked by hand

- **Evidence:** screen reader mode follows VoiceOver, gives plain shells an editable command field and announces Git changes, but it was checked in a headless browser only, and support for a named screen reader is not documented as complete. T3 Code, Warp and GitHub Desktop document support.
- **Owner:** Product gaps, first run and UX polish (`AbpLxb-GwR4`).
- **Spec:** walk stage, commit, resolve a conflict, read the graph and answer an approval with VoiceOver, record what fails, and fix in that order.
- **Done when:** the walk passes with VoiceOver by hand and its checks run in the browser tests.

## Performance

**Owner:** Performance & commit-graph engine (`YgeXk1glU_s`) for F2–F6; Competitor parity for benchmark runs (F1). **Status:** assigned.

### F1. Most products are still not measured

- **Status:** the first run is done ([2026-12-25, Linux](runs/2026-12-25-linux.md)): Waylode, Sublime Merge and lazygit. Its page gives the reason for every product left out.
- **Owner:** the parity loop.
- **Spec:** try Vibe Kanban, VS Code and Zed next, after reading their licences. Tower, Fork and GitHub Desktop need a Mac or Windows machine. Time to merged result needs signed-in agents.
- **Done when:** each cell cites a committed run or the run's page says why the product could not be run.

### F2. The commit list waits for all of history

- **Evidence:** 32.5 s on the Linux kernel, against 0.61 s for Sublime Merge. The history read passes `--topo-order` (`src-tauri/src/engine/git_reader.rs`). On that clone, which has no commit-graph file, Git needed 19.5 s for the first 200 commits in that order and 0.02 s in its default order. What the other 13 s are spent on was not traced.
- **Spec:** show the first rows from the default order at once and put them in final order when the full walk is done, without moving the row the reader is on. Offer to write a commit-graph file, as lazygit does, and never write one unasked. Then trace the rest.
- **Done when:** the harness shows the commit list within 10% of the best app on all three repositories, and a test covers the change of order.

### F3. Starting is slow on small repositories too

- **Evidence:** the commit list takes 2.4 s with 2,382 commits, against 0.42 s and 0.14 s. The window itself appears after 0.3 s. The load gauge settles at about 6 s, which is what the cold start figure shows.
- **Spec:** trace from the first window to the first commit row, and move work the first screen does not need after it. Find out why the gauge needs about 6 s for its first reading.
- **Done when:** cold start and commit list are within 10% of the best app on ripgrep and Babel.

### F4. Scrolling is slow, and rows lose their text

- **Evidence:** 17 to 18 frames per second against more than 60, drawn in software. The screenshots taken as the scrolling stopped show rows with the graph and avatars but no text, on all three repositories.
- **Spec:** first measure on a machine with a graphics card, to see how much of the rate is the test machine. The missing text is a separate fault: draw a row's text with the row.
- **Done when:** the median rate is within 10% of the best app, and a browser test finds text in every visible row while scrolling.

### F5. Memory is several times higher

- **Evidence:** 694 MB on ripgrep, against 125 MB and 43 MB. On the Linux kernel, 1,464 MB against 1,793 MB and 686 MB.
- **Spec:** split the total by process and say which part is the web view, which cannot be removed, and which is ours.
- **Done when:** that split is written down with a target for our part, and a check fails when it is exceeded.

### F6. A changed file shows after about a second

- **Evidence:** 1.0 to 1.3 s, against 0.29 to 0.59 s for Sublime Merge.
- **Spec:** trace from the file event to the updated list, and shorten the longest wait.
- **Done when:** the harness shows it within 10% of the best app on all three repositories.
