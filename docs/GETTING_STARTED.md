# Your first repository

[Documentation index](README.md) · [Onboarding & permissions](ONBOARDING.md) · [Installation](INSTALLATION.md) · [Feature reference](FEATURES.md)

## First-time setup & macOS permissions

Before opening your first repository:

1. **Install in `/Applications` (macOS):** Drag `Waylode.app` out of the DMG into
   `/Applications` before launching so macOS does not run it under temporary App
   Translocation (which breaks permission persistence and blocks CLI agent linking).
   Builds from beta.2 on are signed and notarized by Apple; for beta.1, see
   [Install](INSTALLATION.md#macos).
2. **Take the 9-step interactive walkthrough:** It opens automatically on first launch
   and covers repository trust, all 5 views, **Fleet**, **Agents**, the **Terminal Dock**,
   the shared task board, connecting agents, privacy & permissions, and `⌘K` power tips.
   Replay or jump to any chapter anytime via **Help → Guided Walkthrough…** or
   **Settings → Appearance → Guided walkthrough**.
3. **Review Privacy & Permissions:** Open **Help → Privacy & Permissions…** (or
   **Settings → Privacy & Permissions**) to check live macOS permission status, System
   Settings deep links, trusted repositories, and capabilities Waylode does not request
   (asks for no macOS permissions at launch; no camera, mic, screen recording, or accessibility entitlements; local-first with no analytics dependency added).

See [Onboarding and permissions](ONBOARDING.md) for the full chapter guide and
macOS TCC / signing details.

## 1. Open and trust a repository

Install Waylode and Git, launch the app, and use the Open control to choose a
repository. Read **Trust and Open** before approving it: repository hooks,
helpers, and project tools can run under your account. Trust is not an OS
sandbox or a guarantee about the repository's contents.

A repository whose own Git setup names no program to run (no hooks but samples,
no submodule) opens with no prompt ("Allowed automatically: nothing in its Git setup runs
code"): Git and the read tools work, the sidebar says so and offers **Trust**,
and Waylode asks the first time something would run the repository's own code
(staging, committing, stashing, a terminal, an agent, a script or an install). To trust many
repositories at once, trust their folder from **Settings → Agents → Trusted
folders** or the `Trust <parent folder>` choice in the prompt. Revoking a
repository makes it ask every time until you trust it again.

When a trust prompt is shown at open, canceling it does not open the
repository. If the OS denies folder
access, see [Onboarding and permissions](ONBOARDING.md). Repository trust and OS
permissions are separate decisions. The repository tab's **Revoke repository
trust** action closes access when you no longer want to trust it; the full scope
is documented in [Security](SECURITY.md).

The guided walkthrough can take you through the controls. It opens by itself on a
first run; **Settings → Appearance → Guided walkthrough → Replay Tour** resumes a
deferred tour or replays a finished one.

## 2. Find the right view

| Question | Go to | Shortcut |
| --- | --- | --- |
| What is in flight, blocked, or ready to push? | **Work → Dashboard / Remote / Tasks** | `F10` |
| How is a coding agent conversation progressing, and what did each turn change? | **Manvi** | `⌥⌘4` / `Ctrl+Shift+4` |
| Where is this code, and who changed it? | **Code → Explorer** (Search & Blame toggles) · **Map** | `⌥⌘1` / `Ctrl+Shift+1` |
| What changed in this commit, reflog, or suspect rank? | **History → Graph**, select a commit, then **Diff** | `⌥⌘2` / `Ctrl+Shift+2` |
| What do the repository's measurements say? | **Insights → Pulse / Coverage / Health / Storage** | `⌥⌘3` / `Ctrl+Shift+3` |
| How do all my open repositories look together? | **Fleet** | `⌘⇧F` / `Ctrl+Shift+F` |
| Which live agent sessions, worktrees, and messages are active? | **Agents** | `⌘⇧A` / `Ctrl+Shift+A` |
| Where do I run interactive shells, agent launches, or localhost previews? | **Terminal Dock** | `⌃\`` / `Ctrl+\`` |

Use `⌘K` / `Ctrl+K` to open the command palette. Search by name, or use its
[prefix modes](COMMAND_PALETTE.md) for files, commits, branches, and symbols.
Use `⌥1`–`⌥4` (`Alt+1`–`4`) to switch sections inside the active view, or use the
native **Go** menu to jump to any of the 11 sections directly.

## 3. Review a change

Open **History → Graph** and select a commit. Switch to **Diff** to inspect its
files without losing the selected commit. Choose unified or side-by-side layout,
search the diff, and use the file rail to move between changes.

For your uncommitted work, review staged and unstaged changes before staging.
Selective patch staging is available in the diff. Check the staged result before
committing; a failed or partially completed operation needs its reported recovery
step, not an assumption that everything succeeded.

For a parked merge or rebase, open **Work → Dashboard**, which leads with the conflict
editor while one is parked. Review the conflict chunks
and remaining operation state before continuing. See the [feature reference](FEATURES.md)
for stash, worktree, stack, and recovery controls.

## 4. Capture the next task

Open **Tasks** beside Fleet for global or saved-workspace boards, or **Work → Tasks**
for the current repository. These scopes share task records.

Start with a sentence in Quick add. For example:

```text
Review parser edge cases #testing :: Cover empty and duplicate inputs
```

The parsed chips show the fields before creation. Use the task sheet for detail,
or the board's handoff action to choose an agent, checkout, and permissions.
Drafting suggestions require review and acceptance. Read
[Tasks and workspaces](TASKS_AND_WORKSPACES.md) for the complete token syntax,
loaded-page filtering, multi-selection, archive, and run boundaries.

## 5. Run your first two agents

This path starts two agents on two tasks in one repository, each in its own
worktree, and shows you what Waylode reports while they work. It needs a
repository you have trusted and at least one agent CLI installed (Claude Code,
Codex, Antigravity or Manvi). Agents run under their own permissions, so read the
[agents guide](AGENTS_GUIDE.md) first if you are unsure what Waylode does and does
not guard.

1. **Connect the agent.** Open **Settings → Agents → Connect your agent** and apply
   the plan (see step 6 for what it does). Without it, agents still launch, but they
   cannot call Waylode's MCP tools or the hooks that guard them.
2. **Write two tasks.** In **Work → Tasks**, use Quick add to create two small,
   independent tasks. Give each an acceptance criterion; the agent's brief includes it.
3. **Launch the first.** Choose **Send to agent** on the first card. Pick the agent,
   the working checkout and the permission mode, and tick **Run in a new worktree**.
   Optionally set the model, effort and advisor for this launch. Waylode creates
   `.gitpulse/worktrees/<task>-<id>` on a new `gitpulse/<task>-<id>` branch and opens
   a terminal for the attempt in the dock.
4. **Launch the second** the same way, with a different agent if you have one. The
   form tells you when a checkout already holds an agent and selects a new worktree
   for you.
5. **Watch them.** The Agents plane (`⌘⇧A`) shows the checkouts, terminals and task attempts
   in one tree. **Work → Dashboard** shows them as a card, and its **Work in flight** card has one row per
   worktree and sorts blocked ones first.
6. **Check for overlap.** If both tasks touch the same file, the collision radar and
   the edit hook warn the agent that edits it second. The agents can also send each
   other messages. [Collisions and messaging](AGENTS_GUIDE.md#agent-to-agent-messaging)
   explains both.
7. **Finish.** An agent calls `waylode_complete_task` when its work is done and
   verified. The card moves to Done only when Manvi has recorded a passed verification
   for the head the worktree is still on; otherwise it moves to Review, and you decide. With no model chosen in Manvi, Waylode asks before it has the work checked. Merge or remove the worktree from
   **Worktrees** when you have reviewed the result.

## 6. Add optional capabilities when you need them

Waylode works without any of these. The code-map views (Health, Suspects, diff
impact and palette symbol search) stay open without DevMap and say what is
missing, with a **Set up code map** or **Build index** button in place; the
Manvi card and status pill do the same for Manvi.

- **Connect your agent:** **Settings → Agents → Connect your agent** (also on the
  first-run card and the setup wizard's last step) links the `waylode-mcp` and
  `waylode-hook` that ship inside the app into `~/.local/bin` (with legacy
  `gitpulse-mcp`/`gitpulse-hook` compat links where needed) and registers the
  MCP server with Claude Code and Codex through their own `mcp add`. It shows
  the plan first and changes nothing until you apply it; anything already set
  up differently is left alone and reported, with the commands to switch it.
  **Copy setup prompt** gives your agent the same steps to carry out instead,
  plus the optional Claude Code plugin that adds Waylode's hooks and skills.
  The plugin also provides the `waylode` server, so use it or the direct
  registration, not both; Connect skips the Claude Code registration when the
  plugin is enabled. No source checkout or Rust toolchain is needed.
- **GitHub:** install and authenticate `gh` for pull requests, issues, and Actions.
- **Code Map:** use **Help → Set Up Optional Tools** for DevMap, the default
  module. There is no prebuilt DevMap this version can read yet, so the wizard
  builds it from source, which needs a Rust toolchain.
- **AI assistance:** configure a local model server for built-in assistance;
  supported Mac builds also offer Apple Intelligence for task drafting and, for
  commit messages, to phrase a subject the app has already classified. With no
  model at all, a commit message is still written from the staged change.
- **Agents and policy:** set up Manvi from **Help → Set Up Optional Tools** (it builds from
  source or `go install ...@latest`, which needs a Go toolchain; also install DevCouncil's
  **Analysis suite** preset so `dcstore`, `dcverify`, and `dcgrep` are on `PATH`), then run
  `manvi use local` (or `manvi use cloud`) and `manvi doctor` to verify readiness. See
  [Setting up DevCouncil and Manvi](INSTALLATION.md#setting-up-devcouncil-and-manvi).
  Without Manvi, Git actions run unchecked and say so. Explicit agent sessions
  have their own permissions and network behavior.

Ordinary terminal sessions are separate from built-in AI suggestions. The
[terminal guide](TERMINAL.md) explains session persistence and recovery.

## Read a result's status

A missing coverage report is not zero coverage. An unavailable scanner is not a
clean audit. An unchecked policy decision is not an allowed verdict. Read errors,
scan age, loaded/total counts, and truncation notices before acting on a result.

For help, use [Troubleshooting](../wiki/Troubleshooting.md) and include the app
version, OS, exact error, and reproduction steps when reporting an issue. See
[open qualification](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md) for platform and provider checks that
remain separate from local tests.
