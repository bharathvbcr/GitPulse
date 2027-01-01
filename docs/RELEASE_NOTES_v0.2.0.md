# Waylode 0.2.0 (beta 2)

<!-- BEGIN GENERATED: gitpulse-v020-stack-status -->
> **Stack manifest parity (`protocols/release-train/v1.json`):**
> - Latest published GitHub pre-release: [`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) (macos only); `v0.2.0-beta.2` is pending cross-platform release publication.
> - Current `main` schemas: workbench schema **20**, `dc-store` schema **12**, `MIN_READER_SCHEMA_VERSION` **48** (DevMap store **48**), and host contract **4**.
> - Upstream published tags: DevCouncil `v0.2.3` (target `v0.2.5`), Manvi `v0.0.5` (target `v0.1.0`).
<!-- END GENERATED: gitpulse-v020-stack-status -->

Waylode 0.2.0 is a major release of the desktop workspace, agentic control plane, and terminal host. Its first beta, `v0.2.0-beta.1`, was a GitHub pre-release for macOS only. The second, `v0.2.0-beta.2`, adds Windows and Linux installers (see [Install](INSTALLATION.md)). **What is new in beta 2** and **Upgrade to beta 2** come first. The highlights after them were written for beta 1. The [CHANGELOG](../CHANGELOG.md) has every change. It is also the first release under a new version scheme: versions restart at 0.x because only macOS is tested so far, 1.0.0 is kept for the first release tested on all three systems, and releases come on two channels, betas tagged `vX.Y.Z-beta.N` and stable releases tagged `vX.Y.Z` (see [Versions and channels](INSTALLATION.md#versions-and-channels)). Every earlier release, `v0.0.2` to `v1.3.1`, has been withdrawn. This one follows `v1.3.1`, the last published under the old numbering, and incorporates all changes from the unpublished `v1.3.5`, `v1.4.0`, `v1.5.0` and `1.99.0` cycles.

A 1.x build's own release check compares version numbers and will never offer a 0.2.0 beta, which sorts below 1.x, so install it from the [release page](https://github.com/bharathvbcr/GitPulse/releases). To upgrade from `v1.3.1`, install this build and read **Breaking changes & upgrade** below: the task profile moves one way (workbench schema 20, with Inbox merged into Backlog), the DevMap store moves one way to schema 48 (install a `devmap` that reads schema 30 or newer), the ledger bumps to writer generation 2, the terminal host (`waylode-ptyd`, protocol 3) is unconditional on Unix, and `waylode-mcp` and `waylode-hook` need reinstalling (legacy `gitpulse-*` symlinks/aliases are preserved alongside them).

## What is new in beta 2

### Your work is safer

These are the most important changes. Several of them stop Waylode from removing something that exists nowhere else.

- **Commits in submodules are kept.** Merging a worktree and removing it could destroy commits made inside a submodule that were never pushed. Beta 1 does this too. Waylode now keeps such a worktree and its branch, and says what to do.
- **Removing a worktree looks more carefully first.** Waylode asks Git itself, right before the removal, whether anything is unsaved. It also notices changes that `git status` is set to hide. If a removal is cut short, the files are put back or kept.
- **A branch with newer commits stays.** If a branch gets a new commit after it landed, clearing up no longer deletes the branch or its worktree.
- **Landing several branches removes only what landed.** A worktree that is not on the branch that landed is kept.
- **A protected branch keeps its worktree.** Branches protected in `.waylode/ci.toml`, locked in the Git settings, or under `archive/` cannot be deleted, renamed or moved through Waylode or its agent hook. "Allow once" does not change that. The message names what protects the branch.
- **Database files are left alone.** Waylode no longer opens `.sqlite`, `.sqlite3` and `.db` files in your folder for status, diff, search or the secret scan. Opening one that was in use could lose a task that had just been saved. Waylode says which files it left out. A database that you stage or push is still scanned from Git's copy.
- **The task board and the code index keep their locks.** Another program writing at the same moment could lose a saved task or damage the index.
- **Restore file asks first.** You can restore one file from a commit. If that would overwrite something Git has no copy of, you see what it is and decide. If the commit has no earlier version of the file, nothing changes.
- **Fetch no longer deletes tags because of a Git setting.** Beta 1 followed that setting and could delete tags you had never pushed. Now tags are deleted only when you choose it, see their names and agree.
- **Agents that compete on one task keep their results.** When you pick a winner or cancel, Waylode saves the commits and changed files of the other attempts in the repository first. It shows the command that brings them back. What cannot be saved is not removed.

### Terminals

- **Terminals use a new engine, written in Rust.** It is on by default. It draws and keeps the history separately from the rest of the window. Scrolling moves smoothly instead of row by row. The text you are reading stays in place while new output arrives and when the window's width changes.
- **A link shows where it really leads,** and a click opens exactly that address.
- **You can switch back.** Turn off **Settings → Terminal → Rust terminal engine**. This applies to terminals you open afterwards; they use xterm.js, as in beta 1.
- **Waylode switches to xterm.js by itself** if the system cannot run the new engine, if GPU terminal rendering is off, if the screen-reader tree is on, or if the engine stops. The same settings row says which engine your terminals use, and why.
- **Saved terminal output is encrypted,** and passwords and keys that Waylode recognizes are masked before it is saved.

### Working with agents

- **Manvi** is a new view for conversations with Claude Code. You see what the agent changes in each turn, answer its questions in place, and can go on after a restart. It also works on your own SSH hosts.
- **Several agents can try the same task.** You compare the results and land the one you want.
- **Choose how strongly agents are contained.** **Settings → Agents → Runtime isolation level** offers Native, Contained and Container. [Security](SECURITY.md) lists what each level protects and what it does not.
- **Commits show which AI session they came from.** Waylode says whether it recorded this itself or whether only the commit message claims it. `wl provenance` and `wl landed` give the same answers in a terminal.
- **Folder permissions cover less.** A permission for a folder now covers only a short list of file commands that stay inside it. Scripts, builds and shells ask again.

### Branches, worktrees and landing

- **Land several branches in one step** from the Worktrees panel. By default Waylode runs your checks on the combined result before the branch moves.
- **Simple conflicts can be resolved for you.** This covers imports added to the same group, packages added to a lockfile by both sides, different keys in `.json` and `.toml` files, and separate edits to different functions. The result goes through your checks before it lands. Everything else waits for you.
- **More tests run when they are needed.** If the code map does not match the branch you land on, Waylode runs the full test suite instead of a selection.
- **More choices when fetching.** The Remotes panel offers prune, tags, deepen and unshallow.
- **Worktrees survive a move.** With Git 2.48 or newer you can move the folder that holds a repository and its worktrees keep working. See "Upgrade to beta 2" for the effect on older Git.
- **The commit graph keeps its lane colours** when new commits arrive, also with many parallel lanes. A branch limit of 32 or 64 now takes effect and stays after a restart.

### App

- **The app is now called Waylode.** The old `gitpulse` command names still work.
- **Installers for Windows and Linux.** The macOS app is signed with a Developer ID and notarized by Apple.
- **The window can be used sooner.** You no longer have to wait until all repositories have been scanned.
- **Less work in the background** when nothing is happening. **Keep Awake** (macOS) still starts at once.
- **Trusted folders.** You can trust every repository in a folder at once. A repository whose Git settings start no program opens without a question on macOS and Linux; anything that runs its code still asks.
- **Turn off what you do not need.** Views and features can be hidden or switched off in Settings.
- **A code map in another format says so.** If an older version built it, Waylode offers **Rebuild**. If a newer one built it, Waylode asks you to update. The collision radar and the launch check say when they did not check symbols because a code map could not be read.

### Fixed on Windows

- Connecting an agent works.
- Moving a workspace that contains a stacked worktree works.
- Project hooks no longer tell every session that the safety hooks are off. The session brief runs again. Reinstall the hooks once, see below.
- If the record of which agent works where cannot be read, Waylode stops and says so. It used to go on as if nobody was working.

## Upgrade to beta 2

On a Mac, beta 2 needs Apple silicon (M1 or later). Beta 1 also ran on Intel Macs; there is no newer version for them. On an Intel Mac, skip the steps below: the other programs upgrade the task board, and beta 1 cannot open it afterwards.

**Before you upgrade from beta 1**

1. In projects with submodules, do not let beta 1 remove a worktree after a merge. Keep the worktree, or push the submodule's commits first.
2. Finish or stop your terminal and agent sessions. Then quit the app completely.
3. Update everything that uses the task board together: Waylode, Manvi, `dcstore` and DevCouncil. The board is upgraded once and for good, to store schema 12 and workbench schema 20. Older programs refuse it. Waylode keeps a backup beside the board.

**Install**

1. Download the installer for your computer from the [release page](https://github.com/bharathvbcr/GitPulse/releases). Beta 1 cannot install it for you. [Install](INSTALLATION.md) says which file you need.
2. On macOS, beta 1 is called `GitPulse.app` and this version is `Waylode.app`. Remove the old app when the new one works.
3. At the first start Waylode copies your settings, tasks and approvals from the old `GitPulse` folder. The old folder is not changed. macOS asks again for notifications and for access to protected folders, because it sees a new app.
4. Update a separately installed `devmap`. The code index moves to store schema 48, and a program needs reader schema 48 or newer to open it. The `devmap` from beta 1 cannot.
5. Open **Settings → Agents → Connect your agent** again, so that your agents start the programs that come with this version. If you built them yourself, run `bun run mcp:install`.
6. On Windows, run `waylode-hook install` once more, with the options you used before, if you set up the hooks with an earlier build. This also removes duplicate entries.

**Good to know**

- Waylode needs Git 2.36 or newer. Cloning needs 2.45.1, and submodules need 2.50.1.
- With Git 2.48 or newer, a worktree that Waylode creates changes a setting in the repository. Git older than 2.48 then refuses to open that repository. If you also use an older Git there, read [how to undo it](ZERO_COPY_AGENTIC_WORKTREES.md#relative-worktree-links-and-older-git).
- Terminals that still run in the older version are listed under Sessions. You can read their output and stop them, but not type into them. What they print is saved without encryption until they end.
- If you go back to an older version, it cannot read terminal output that this version saved.
- To hear about new betas, turn on **Include beta releases** in **Settings → Updates**. Waylode tells you about an update; you download it yourself.
- On Linux, Contained sessions in a repository need the program `bubblewrap`. Without it Waylode refuses to start them and says what to do.

## Known limits in beta 2

**Worktrees and branches**

- A worktree with initialized submodules stays after every merge, even when nothing would be lost. Push the submodule commits, then remove the worktree yourself.
- With Manvi installed, a worktree that Waylode made for `claude --worktree` stays when Claude Code asks to remove it. Remove it in the **Worktrees** panel, then delete its branch separately.
- With Manvi installed, an agent can use `git -C` in another session's worktree only to read, fetch, add and commit. Anything else there, such as discarding or restoring files, is refused, even for files its task planned.
- A mistake in `.waylode/ci.toml` stops every branch delete and rename until it is corrected. The message names the line.
- Pull still follows Git's own setting for deleting tags. If you use `fetch.pruneTags`, push your tags before you pull, or turn the setting off.
- Restoring a turn checkpoint can overwrite an ignored file, such as `.env`, if the checkpoint contains it. Copy such a file first.
- If you keep ignore rules in an included Git settings file, the worktree list can miss a new file after you change them. Removing a worktree asks Git and is not affected.
- With many worktrees, `waylode_merge_conflicts` can reach its limit of 25 seconds. It then reports the pairs it did not check. Ask about fewer worktrees at a time.

**Landing**

- Merge commits that the landing queue writes are not signed, even if you sign your commits. If your project requires signatures, merge those branches yourself.
- Waylode does not land where a Git commit hook is set up, because the hook would not run. It says so; merge with Git instead.
- Waylode remembers that a change failed its tests only within the same batch. If you submit it again, a smaller selection of tests may run. To run all tests every time, set `scratch_verification_policy = "require_full_suite"` under `[land_queue]` in `.waylode/ci.toml`.
- Automatic conflict resolution cannot see that two edits depend on each other if the text does not show it. Only your tests can find that.
- If you turn on "Settle simple conflicts by rule" (off by default), a restack does not run the repository checks on what it settled. A merge does, and in a repository without check steps it settles nothing. Check the files Waylode names.

**With Manvi installed**

Manvi refuses these actions, also when you click them. Waylode shows the refusal and changes nothing. Most of them are one Git command that you can run in your own terminal instead.

- **Submodules**: **Add submodule** and **Update from remote**.
- **Stash**: **Create branch**, and **Apply & remove** with **Restore staged state**. **Apply** with that option works, and so does **Delete** afterwards.
- **Bisect**: **Start bisect from here…**, **Good**, **Bad** and **Skip**. Ending a bisect works.
- **Runners**: **Accept onto branch**. The work stays where it was brought back to.
- **Tags**: **Delete from remote…**.
- **Commit**: **Skip hooks** and **Don't sign this commit**.
- **Provenance settings**: `wl provenance config --notes-sync` and `--trailers`, on and off. The message names the `git config` line to run.

**Agents**

- When several agents tried one task, files that Git ignores are not saved with the attempts you did not pick. A program that an agent started and detached can still write after the last check. Stop such programs before you pick a winner or cancel.
- A rebase that would run a command is not continued by Waylode. Continue it in a terminal, or use Abort.
- An agent that registered under another name than its terminal's, for example Codex in a Manvi tab, now sees messages from other agents, but Waylode may keep listing them as unread for the sender and in that agent's inbox. A fix is planned for beta 3.
- The policy check tools of the separate `devcouncil` program give advice only; the gate in Manvi decides.

**Code index**

- In very large projects (over 5,000 files, 64 MB or 2,000 API calls), `devmap breaking-check` now searches the changed files first. If one of them was left out and nothing breaking was found, it answers `degraded`. Unchanged clients past these limits are still not searched. Files over 1 MB are not in the index and are left out without a message.
- `devmap breaking-check` compares API responses only when the client file changed. If you change only the server side, it does not check whether a client still reads a field you removed.
- DevMap can, rarely, link a call to the wrong Python function. This needs a function with a written return type under a called decorator such as `@many()`, a call on what that function returns, and a file that DevMap reads from its cache. A fix is planned for after beta 2.
- An index of Go's own source code misses many links between its packages. Rooted at Go's src folder, it had about 8 % fewer links in our test than with a slightly older DevMap. Ordinary Go projects are not affected. There is no workaround; a fix is planned for after beta 2.

**Terminals**

- If the new engine crashes, only the newest 512 KiB of output come back. A session that has ended, or one on another computer, loses its earlier output. Programs keep running.
- If you scrolled up before you opened a full-screen program, you can lose your place if the window's size changes meanwhile. The history is still there.
- Links longer than 8 KiB are shown as plain text.
- Alt+click does not move the shell's cursor. On Linux, a middle click does not paste the selected text. The number of matches in Find is counted when you search. Switch the engine off if you need one of these.
- The new engine has been tried by hand on macOS only. On Windows and Linux, tell us what you see; the switch back is in Settings.
- Masking finds common kinds of passwords and keys, not every one. Do not rely on it for output you want to share.
- On Linux, saved terminal output normally does not survive logging out. Copy what you need first.

**Platforms**

- The Windows installers are not signed, so Windows shows a SmartScreen warning. Compare the checksum on the release page first, then choose **More info → Run anyway**.
- On Windows, **Clone source** in the setup for optional tools cannot finish. Clone the project with Git and choose its folder instead.
- On Windows, the advice about `PATH` after connecting an agent shows commands for macOS and Linux. Add the folder it names in the Windows environment settings.
- On macOS and Windows, file status can be up to 60 seconds old if the system does not report a change. Waylode then reads it again by itself.

## Highlights

### UI Overhaul, Appearance & Workspace Navigation
- **Streamlined 4-view, 11-section layout and floating panes.**
  - **Work (`Overview · Remote · Tasks`)**: Resolve and Policy fold into the surfaces they act on. The 3-way conflict editor leads **Overview** whenever a merge, rebase, cherry-pick, or revert is parked; *Branch and tag cleanup* and *Policy activity* live as disclosures on Overview; and *Outgoing commits*, *Issues to Tasks*, and *Push release tag…* live on **Remote**.
  - **Code (`Explorer · Map`)**: Search and Blame are inline toggles inside Explorer, while **Map** opens on an overview of repository size, caps, and critical files with live build progress (`[n/5]`) and hover tooltips across files, symbols, and subsystems.
  - **History (`Graph · Diff`)**: Reflog (*HEAD moves*) and regression *Suspects* fold into Graph's `Commits | HEAD moves | Suspects` switcher above one shared commit-details pane (`reset --keep` and branch creation). **Diff** gains a **History (`⌥H`)** rail tab drawing the solved commit graph beside the diff, with rich commit hover cards (full body, `git notes`, recorded verification) and `Shift+click` `older..newer` commit-to-commit comparisons.
  - **Insights (`Pulse · Coverage · Health · Storage`)**: Secrets folds into **Health** under a single health verdict, and long report lists across Health, Storage, Hygiene, Pulse, Fleet, Coverage, and Map open on their first five rows with a **Show all N** control.
  - **Floating cards, avatars & roomier Settings**: Sidebars and workspace panes float as rounded cards on the window ground, graph rows render GitHub author avatars with initials fallback, Settings expands to `1024×736` (`208px` category rail) with grouped `gp-card` sections, repository tab context menus are streamlined with icons, Theme/Pulse SVG exports use the native save panel, and double-clicking a page header or empty background minimizes an expanded terminal dock.
- **Theme preset gallery, My themes shelf & macOS window wallpapers.**
  - **17 built-in theme presets (`src/lib/ui/appearance/presets.ts`)**: Standard (*Neural HUD*, *Reactor*, *Pure Black*, *Crimson*, *Phosphor*, *Synthwave*, *Paper*), Developer (*Amber CRT*, *Blueprint*, *Midnight IDE*, *Arctic*, *Solar Dark*, *Daylight*), and Science Fiction (*Nebula*, *Orbital*, *Neon City*, *Hyperspace*), each validated against the contrast guard and palette-derived material floor.
  - **My themes shelf (`savedThemes.ts`)**: Save the active look or retain up to 24 imported `waylode-theme/1` (or legacy `gitpulse-theme/1`) files across appearance resets.
  - **Window wallpapers (`backdrops.ts`, `wallpaperStore.ts`, macOS)**: Eleven seeded static SVG backdrops (*Mesh*, *Aurora*, *Topography*, *Prism*, *Dusk*, *CRT scanlines*, *Blueprint*, *Nebula*, *Orbit*, *Skyline*, *Warp*) or a custom raster image re-encoded to a `<= 2560px` JPEG in IndexedDB, painted beneath `--mac-shell-veil` and cleared under Reduce Transparency or increased contrast.
- **Stacked worktree tabs & collapsible repository groups.** Checkouts of one repository share a stacked tab with a checkout switcher, and inactive repository groups (and inactive tabs within groups) can collapse in the tab bar, via Settings → Layout, or through the Command Palette.

### Terminal Host, Manvi Hosting & Session Recovery
- **Unconditional Unix terminal host (`waylode-ptyd`, protocol 3) & default-on hosted Manvi.**
  - On Unix (`#[cfg(unix)]`), PTY sessions always live in `waylode-ptyd` ([Terminal host](TERMINAL_HOST.md)), surviving app quit or crash and saving scrollback transcripts to disk for takeover (`512 KiB` output buffer). Quitting asks whether to leave or stop active sessions.
  - **Settings → Agents → Keep managed agent runs running when Waylode quits** (`keep_terminals_running`) defaults to on, hosting managed Codex and Claude runs in a detached `manvi serve --listen` process.
  - **Durable terminal session ledger (`terminal-sessions.v1.jsonl`)**: Bounded 64-row JSONL recovery log and `TerminalResume` (`--fork` support) across restarts and unexpected exits.
- **GPU terminal rendering (`@xterm/addon-webgl`), DEC 2026 sync & Unicode 11.** Visible terminals draw through WebGL (holding up to 8 contexts, keeping hidden contexts for 5 minutes to eliminate tab-switch lag, with 3-strike DOM fallback), delimit writes around DEC 2026 synchronized-output frames, load `@xterm/addon-unicode11` for wide emoji alignment, and expose **Count a terminal bell as waiting for you** (default off) in Settings → Agents.
- **Low-idle kernel waits & dedicated terminal executor.** PTY readers sleep in kernel waits (`kqueue` on macOS, `epoll`/`pidfd` on Linux) rather than 10 Hz `waitpid` polling, typing and resizing run on a dedicated per-session thread rather than behind Git commands, output travels on raw-byte per-session `Channel`s (up to 64 KiB), and **Send to agent** wakes live Claude sessions via an `asyncRewake` `deliver` hook or continues managed Manvi runs.

### Pre-Operation Undo, Turn Checkpoints & Codex/MCP Control Plane
- **Pre-operation Git snapshots (`refs/gitpulse/ops/<n>`) & agent turn checkpoints (`refs/gitpulse/turns/`).**
  - Allowed agent Git mutations record pre-operation snapshots via the desktop single-instance mailbox (`src-tauri/src/engine/git_writer.rs`), with CAS-verified restore (`cmd_undo_op_snapshot`) and dirty-worktree confirmation in Reflog.
  - When `turn_checkpoints.enabled` is set, hooks capture working-tree state at turn start and end via a private index preserving real index `mtime` and omitting `.env*` untracked files; agents inspect checkpoints and bounded patches via `waylode_turn_checkpoints`.
- **Zero-copy agentic worktrees, `.worktreeinclude` & instant DevMap seeding.**
  - Eleven `waylode_worktree_*` MCP tools (`create`, `switch`, `isolate`, `prune`, `merge`, `claim`, `release`, `send_message`, `overlay_sync`, `inbox`, `radar`) plus the `waylode-worktree` CLI and `waylode-rustc` CoW build-cache wrapper give parallel agents isolated checkouts and coordination over `<git-common-dir>/gitpulse/lanes/`.
  - Claude Code's `WorktreeCreate` and `WorktreeRemove` hooks (`claude --worktree`, `EnterWorktree`, isolated subagents) use Waylode's CoW caches, approved `post_create` hooks, `.worktreeinclude` file copying, and a copy-on-write clone of the anchor's DevMap store (`seedDevmap`, query-ready in `~1.2 s` vs `~7.6 s` cold).
- **Live agent sessions (`waylode_sessions`, `agents.live`), per-run timelines & thread trees.**
  - `waylode_sessions` discovers running sessions (`is_caller`, `run_id`, `task_id`, `state`, `state_source`, `state_age_s`) with zero `git` spawns, and `waylode_insights` reports `agents.live` across Claude Code, Codex, Antigravity, DevCouncil, and Manvi plus `served_by` shared app-read metadata. Agents appear in per-run activity timelines (`session.state`) and a parent/child thread tree.
- **Codex ledger ingestion, commit provenance, landing checks & merge-conflict quarantine.**
  - Transcript catch-up ingests Codex rollouts (`$CODEX_HOME/sessions/**/rollout-*.jsonl`, including bounded `tree-sitter-javascript` code-mode calls) alongside Claude Code transcripts.
  - `waylode_merge_conflicts` checks pairwise worktree mergeability in a temporary object quarantine (`merge_tree_candidate`), `waylode_landed` proves how a commit reached a base branch (`merge`, `ff`, `squash`, `rebase`, `tree`), and `waylode_provenance` reports `verified` status and base distance (`landed_on_base`, `ahead`, `behind`). Ledgers bind to their checkout inode and volume UUID (`cmd_adopt_ledger` for deliberate takeover).

### Task Board (Schema 17), Agent Handoffs & Diagnostics
- **Workbench schema 17, five-column Tasks board & automatic fill.**
  - **Inbox merged into Backlog** (schema 16): five columns (*Backlog*, *Ready*, *In progress*, *Review*, *Done*), with `status:inbox` searches, saved views, and `tasks/` briefs automatically mapped to `backlog`. Schema 17 (`dc-store` at `b5215026`) adds cross-repo queues, a two-way GitHub issue sync outbox, and DAG launch readiness.
  - **Automatic column fill & `liveOnScreen` refresh**: After reading the initial 30 cards per column, `fillBoard` pages remaining cards in 200-card chunks up to 2,000 cards while the column cursor matches, and live task surfaces stay active whenever the window is on screen (even unfocused).
  - **Two-row header, Inbox dismiss/restore & MCP safeguards**: Two-row Tasks header, **Dismiss**/**Restore** on attention inbox notices, **Merge…** card folding on the board, `expected_revision` CAS protection on `waylode_add_task`, `reviewed_related` duplicate gating, `verdict_memo` caching, subtask parent progress, due-date/status filters, hidden-repository notices naming the repo, multi-agent concurrency limits (1–64 runs; 32–128 terminals), and CI watching on agent branches.
- **Manvi Anthropic account registry, Claude per-launch models & Firebase diagnostics.**
  - When `~/.anthropic-accounts` exists, Waylode launches `manvi serve` via `anthropic-account exec --no-fallback --repo $HOME -- manvi` without reading or storing an Anthropic API key in Waylode, showing `Cloud · <model>` on the status-bar pill (`HarnessBadge.svelte`).
  - Settings → Agents configures default models per agent CLI, task handoffs choose model/effort/advisor per launch, and the **Proposals** panel surfaces Manvi scan/refine proposals and opt-in `devcouncil/verify` GitHub commit statuses.
  - The Firebase App Hosting panel classifies CLI failures with redacted *Copy diagnostics*, isolates `firebase-debug.log` in temporary storage, and leaves timed-out rollouts as unknown outcomes so users never double-deploy.
- **Pull requests, search, reflog recovery, dead-branch cleanup, secrets scan & host-load governor.**
  - View, review, approve, and merge PRs via `gh`; search file contents repository-wide (`git grep`); scan and clean stale branches with durable tip backups; run a secrets scan (Waylode's own in-process scanner, with Kingfisher as an optional second opinion); trigger Storage `git commit-graph write --reachable --changed-paths`; and govern agent launches under severe host memory pressure (`sysload::governor`, with human **Admit anyway**) plus class-tiered Git spawn budgets (`spawn-budget.v2`) and single-snapshot tab caching. Banners are also offered best-effort to Graft's local socket.

## Fixes & Hardening

- **Task-scope fences, path folding & hook protocol hardening:** `command-gate` fences argument-writing commands (`sed -i`, `tee`, `cp`, `mv`, `rm`, `truncate`, `touch`, `dd of=`, `perl -i`, `install`, `ln`, `rsync`, `patch`) and refuses `scope.other_checkout`; collision checks fold file-vs-directory, case-insensitive volume, and submodule paths (`ft-9cfd5574`), ask the running app first (`session-brief`, `collision-guard`), wait for the shared spawn budget (`deferred_worktree`), and log timed notification misses to `<socket>.drops`.
- **Antigravity (`agy`) hook compatibility:** Stopped registering `PreToolUse` hooks (`collision-guard`, `command-gate`) for Antigravity (`plugins/waylode/hooks/hooks.json`, `plugins/waylode-agy/hooks/hooks.json`) because Antigravity IDE 2.32.1 denied tool calls when a hook returned `{}` without `"decision":"allow"`. Informational notices without a permission decision now render as `{"reason": ...}` rather than `{"decision": "ask"}`.
- **Bypass mode & out-of-repo operands (Claude Code):** `bypassPermissions` sessions report what gates would have blocked without overriding the host, and `command.operand.unverifiable` is left to the host in unbound checkouts when `manvi` marks `policy.unreadable_only`.
- **Expanded secret redaction & supply-chain security:** Vendored `dc-redact` at DevCouncil `cbd51369` redacts Google OAuth (`ya29.`, `1//`, `GOCSPX-`), 25-char GitLab (`gldt-`/`glft-`/`glrt-`/`glwt-`), Slack `xoxe-`, AWS `ABIA`/`ACCA`/`A3T`, HuggingFace `api_org_`, and `curl` CLI passwords while dropping false positives; `zstd 0.14.3` and `pulldown-cmark 0.13.5` address RUSTSEC advisories; npm/bun scanners run under allowlisted environments; remote Markdown images stay withheld until clicked (`https:` parsed URL only); and signal guards (`procguard::signal`) enforce Linux `pkill`/`pgrep`/`killall`/`pidof` permission rules.
- **Process isolation, ACLs & file safety:** Strict command ACLs per window (main vs status popover), native dialogs for repository trust/tool repointing, gitdir spelling/symlink traversal blocks, non-blocking `git` credential separation from the webview, compare-and-save file editing without rewriting non-UTF-8/line-ending files, process-umask-respecting file/folder creation, and non-panic FSEvents/UTF-8 handling.
- **Health, Coverage, Pulse, Graph, Diff & Ledger fixes:** Health automatic scans wait for settle, skip fresh results, and report signal-killed secret scanners cleanly; bare `git push` planning reads branch upstream config without falling back to `-u` on error; dependency/coverage scans enforce a 90 s budget and mark cut scans incomplete; failed reads never display as empty; Pulse DORA/velocity/ownership handle empty priors, `.mailmap`, and area sampling; Diff/History keep selections pinned across reloads, separate range diffs from working-tree files, and allow Go-to-line; read-only hook ledger binding lookups (`read_active_task_binding`) ignore unimported sibling traffic unless `SourceAuthority` keeps a bind/unbind; and ledger catch-up enforces occurred-time watermarks, transcript fingerprints, deterministic IDs, and bounded `ts_utc` waits.
- **CI, crash windows & release integrity (`Rust 1.100`, `Go 1.27.4`):** Release bundles (`tar.gz`, `.deb`, `.msi`, `.nsis`) are opened and checked for all 5 workspace binaries (`waylode`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`, `wayloded`) with tokens stripped from 7-Zip; every workflow pins actions by SHA and forbids skippable release-gate jobs/steps (`check:workflows`); `scripts/crash-windows.json` pins crash-recovery invariants; `ci:local` detects working-tree drift mid-run; and `bun run test:tz` covers DST/timezone boundaries.

## Breaking Changes & Upgrade

- **Task profile migrates one way to `dc-store` store schema 11 and workbench schema 17 in beta 1, and to 12 and 20 in beta 2.** Hosts built against older schemas refuse migrated profiles (`schema_unsupported`); backups are kept beside the profile (e.g., `<profile>.pre-schema-14.bak`). Schema 16 rewrites `inbox` tasks to `backlog` (archived and deleted included), and schema 17 adds cross-repo queues, GitHub issue sync outbox, and DAG readiness. Rebuild Waylode, Manvi, `dcstore`, and DevCouncil from the same `dc-store` together before opening the profile.
- **DevMap store migrates one way to schema 29 in beta 1 (`zstd`-compressed) and to schema 48 in beta 2, which programs with reader schema 48 or newer can open, and `devmap_*` MCP tools default to depth 3 (down from 10).** Rebuild/reinstall the `devmap` CLI alongside Waylode.
- **Ledger schema bumps to writer generation 2 (OD 1).** Rebuild and reinstall `wayloded` and `waylode-mcp` together; gen-1 writers refuse migrated ledgers.
- **Reinstall `waylode-mcp` and `waylode-hook` (`bun run mcp:install`)** so hooks (`deliver`, `worktree-create`, `worktree-remove`, `peer-inbox`, `stop-or-notify`) and store schemas match, and verify all 5 binaries build cleanly (including `waylode-ptyd` on Unix, now unconditional under protocol 3, with hosted Manvi `keep_terminals_running` defaulting on). In released apps, a missing `waylode-hook` now blocks guarded agent calls instead of letting them through.
- **Toolchains & Git floors:** Building from source requires **Rust 1.100+** and **Go 1.27.5+** for the DevCouncil and Manvi parts (`waylode-rustc` supports Cargo 1.100's `build/<pkg>/<hash>/` layout). Runtime requires **Git 2.36+** (with **2.45.1+** for clones and **2.50.1+** for recursive submodules; force push uses `--force-with-lease --force-if-includes`). With Git 2.48+, creating a worktree sets `extensions.relativeWorktrees` on the repository; it stays after the worktree is removed, and Git older than 2.48 then refuses to open that repository ([how to undo it](ZERO_COPY_AGENTIC_WORKTREES.md#relative-worktree-links-and-older-git)).
- **Behavioral & security changes:** Dead `cmd_stash_pop` is removed (`cmd_stash_action` replaces it); child processes drop relative `PATH` entries and Manvi uses an allowlisted environment; `waylode_complete_task(done)` requires a passed Manvi verification on HEAD (otherwise moves to Review); `waylode_add_task` enforces open-work similarity checks (`reviewed_related`) and optional `expected_revision`; `.gitpulse/hooks*` require explicit user approval per edit; hook notifications from unknown terminal sessions are refused; and **Option as Meta** in terminals defaults on for macOS (disable in Settings → Terminal if Option types characters like `@`).

## Known Issues

- **GPU terminal rendering:** Terminals draw with the GPU by default. If text looks wrong, turn off **Settings → Terminal → GPU terminal rendering**; terminals then use xterm.js without the GPU.
- **Hidden-repository tasks filter is a reader preference:** Store totals and per-column paging still count hidden repositories' tasks, and archive/inbox/badges include them.
- **Platform signing & installer inspection limits:** the macOS app, DMG and `.pkg` are signed with a Developer ID and notarized by Apple from beta 2 on (beta 1 was ad-hoc signed). The macOS programs in the `waylode-cli-*` and `waylode-suite-*` archives are not Developer ID signed. Windows builds are unsigned; `.dmg`, `.rpm`, and AppImage bundles have checksums verified in `release.yml` but are not unpacked to inspect internal binaries. Prebuilt remote tool installs remain unavailable (installs build from source).
- **Platform observation & ledger boundaries:** On Windows without a process scan, live Codex/Antigravity/DevCouncil/Manvi sessions report unknown rather than zero (Codex history still ingests via rollouts afterwards); non-Unix ledgers fall back to the roots-only rule; and identical reflog entries outside the 200-entry window or deleted mid-chain can misalign ordinals.
- **Legacy schema-mismatch hazard:** Running an older `waylode-mcp` / `waylode-hook` (or legacy `gitpulse-mcp` / `gitpulse-hook`) against a migrated profile will fail until `bun run mcp:install` is re-run.
