# Waylode Security Model & Policy

> **Related notices:** [Privacy Notice](../PRIVACY.md) · [Telemetry Notice](../TELEMETRY.md) · [Legal Checklist](LEGAL_CHECKLIST.md) · [Third-Party Notices](../NOTICE) · [Trademarks](../TRADEMARKS.md)

Waylode is a **local-first** developer desktop application (no analytics dependency added — full network audit pending).
Repository and task state stay in local stores. Git remotes, GitHub operations,
optional tool installation, configured agent providers, and opt-in remote mobile
control can use the network.

**Product stack.** DevCouncil is components and modules. Manvi wraps them.
Waylode uses Manvi for policy, workbench, and agent hosting, and selected
DevCouncil modules for code intelligence. Take or update only the modules this
app needs.

```mermaid
flowchart TD
    subgraph Boundary["Security & Isolation Boundary"]
        direction TB
        Webview["Tauri Webview<br/>(Strict CSP: default-src 'self')"]
        IPCBoundary["Tauri IPC Seam<br/>(680 Registered cmd_* Handlers)"]
        LocalEngine["Rust Core Engine<br/>(Validated paths, git sandbox & policy gates)"]
        
        Webview -->|Typed IPC Only| IPCBoundary
        IPCBoundary --> LocalEngine
    end

    subgraph SidecarIsolation["Local Sidecar & Module Boundaries"]
        direction TB
        ManviSidecar["Manvi Sidecar (manvi serve)<br/>(Stdio NDJSON, 8 decision statuses)"]
        DevMapGate["DevMap Engine<br/>(Local .devmap/ in $GIT_COMMON_DIR/info/exclude)"]
    end

    subgraph ExternalSurfaces["External Surface Isolation"]
        direction TB
        LocalGH["Local gh CLI<br/>(Uses existing OS keychain)"]
        LocalFB["Local firebase CLI<br/>(Uses existing local login)"]
        LocalAI["Local LLM Server<br/>(Loopback 127.0.0.1 / localhost Only)"]
        PTY["User Shell / Explicit Agent PTYs<br/>(Separate OS process trees)"]
    end

    LocalEngine <-->|Stdio Only| ManviSidecar
    LocalEngine <-->|Local Store & Socket| DevMapGate
    LocalEngine --> LocalGH
    LocalEngine --> LocalFB
    LocalEngine --> LocalAI
    LocalEngine --> PTY
```

---

## 1. Core Security Guarantees

### Telemetry Posture & Network Behavior
- Waylode is local-first with no centralized backend and no analytics dependency added (a full network audit is pending). Opt-in remote mobile control is off by default and is built to connect only to a user-configured relay over end-to-end encrypted Noise `IK` tunnels (`GPTF` v1) and `https://`/`wss://` (loopback-only cleartext for local testing); its relay runtime is not yet wired into a running daemon (see *Remote Control & Mobile Transport Hardening* below). See [PRIVACY.md](../PRIVACY.md) and [TELEMETRY.md](../TELEMETRY.md).
- Network-capable features run through user actions, settings you turn on (such as
  scheduled release checks) or uses that are on by default, among them automatic
  task verification, automatic task suggestions and the GitHub alert scan
  (Dependabot and code scanning via the local `gh` CLI when a repository opens).
  [PRIVACY.md](../PRIVACY.md) lists the known ones. A failed GitHub check does not
  toast.
- Firebase App Hosting listings are user-action only, never automatic, because
  they can enable an API on your Google Cloud project. See *Local `firebase`
  Credential Safety* below.
- The webview does not load external CDN scripts, styles, or telemetry trackers.
- **Waylode Primary vs. Labs:** Waylode Primary never opens a relay socket or touches the Keychain for a cloud account. Optional **Waylode Labs** features (currently in active development and testing) only communicate with the hosted relay when you explicitly sign in and opt in.
- **Lappi (off by default):** when enabled in **Settings → Agents**, Lappi communicates only with a local Lappi process over a local socket on your machine and never uploads patches or commit messages.

### Explicit Repository Trust
- Opening a checkout first requires an explicit **Trust and Open** decision,
  except where the repository is *inert* (below), in which case Git and the
  repository read tools (not the task board) work without one and everything
  that runs the repository's own code still asks. Path inspection does not run Git; canceled or failed approval does not start
  watchers, status hydration, dependency scans, or code indexing. A tab whose
  open was refused for trust is marked as needing trust and is left out of live
  indexing, DevCouncil initialization, documentation refresh, metrics and status
  polling, so a refusal stays one state instead of a stream of failing calls. A
  workspace registry sync still writes the registry and reports such tabs as
  skipped for being untrusted.
- Trust permits the repository's Git hooks, helpers, and project tools to run
  with the user's account permissions, including code in submodules. It is an
  execution decision, not an OS sandbox or a claim that the project is safe:
  opening a checkout in `Native` posture (or creating a linked worktree) does
  not sandbox subprocesses. OS and container isolation are opted into separately
  under **Settings → Agents → Runtime isolation level** (`Contained` or
  `Container`).
- Waylode stores remembered grants in its application configuration directory,
  outside repository policy and task files. A grant binds the repository — the
  common Git directory, by canonical path and filesystem identity — together
  with the checkout that was approved. Replacing either, or redirecting a
  gitfile at a different repository, requires fresh approval.
- Identity is compared in a way that survives a reboot. On Unix it is the
  canonical path, the inode and the birth time; on Windows, the file identity.
  The device number is deliberately not compared, because macOS reassigns it at
  mount and a reboot renumbers it, which used to revoke every approval. The
  birth time still tells a replacement from the original when an inode is
  recycled. The trade-off is stated plainly: a same-user attacker who mounts a
  crafted volume over the exact approved path could match an approval, but that
  user can already edit the owner-only trust store, and nothing widens which
  repositories are trusted.
- Grant records are named by an FNV-1a hash of the path, which a Rust release
  cannot change (the earlier `DefaultHasher` names could). Lookup still reads
  the old names, and a bounded startup pass (at most 4,096 directory entries)
  renames what it finds, skipping symlinks, fifos, corrupt and oversized files.
  A damaged record under the stable name fails closed rather than falling back
  to an older one.
- One approval covers the repository, so a linked worktree is not a second
  decision. Every working tree shares one configuration, one hook directory and
  one object database, and that shared surface is the whole of what the
  decision is about; approving per checkout would ask the same question again
  for no additional authority. The approval dialog names that scope before it
  is granted.
- A checkout is covered only when the approved Git directory itself vouches for
  it: the repository is held inside it as a real `.git` directory, or its
  private Git directory is a registered entry under that common directory's
  `worktrees/` whose `gitdir` names this checkout back. A directory that merely
  points a gitfile or a symlink at a trusted common directory is making a
  claim, not presenting evidence, and is refused — forging what is read instead
  requires write access to the approved repository's own Git directory, where a
  `core.fsmonitor` would already run.
- Shared Git-directory discovery stays filesystem-only, and removing a worktree
  still admits the target in its own right because Git scans it internally. A
  target in the approved repository is answered by that same grant; a target in
  a repository nobody approved is refused before Git starts. A bare folder whose
  `HEAD` is a link is judged itself, not as part of the repository around it.
  As for Git, a link into `refs/` counts whether or not that branch exists; a
  link to anywhere else is refused. On Windows, a path
  in `.git`, `commondir` or a worktree's `gitdir` file that names a network share
  or a device is refused by its text, before the file system is asked about it.
  That includes `\\server\share` and `\\wsl.localhost`. A linked worktree,
  submodule or separate Git directory that is reached through such a path does
  not open; relative paths and drive letters work. For a linked worktree,
  `git worktree repair --relative-paths` in the main checkout (Git 2.48 or newer)
  makes the paths relative; a Git older than that no longer opens the repository
  afterwards. This covers the paths written in those files, not a `.git` that is
  itself a link.
- **Source builds of DevCouncil and Manvi.** An installed Waylode builds these
  tools only from a folder you chose: one named in `WAYLODE_DEVCOUNCIL_ROOT` or
  `WAYLODE_MANVI_ROOT`, or one cloned in the Source step of **Set up optional
  tools**. Waylode reads those variables from its own environment; from your login
  shell it takes only `PATH`. It does not search the folders above its own. Only a
  development build does.
- Revocation reaches the whole repository, including approvals recorded
  separately for its other working trees, so it is never partial. If the
  checkout has already been deleted it can no longer name its repository, so
  revocation falls back to the checkout's own path, which is all that remains
  to identify.
- Approvals stored before the repository became the unit are still honoured and
  are not widened by the change: each authorizes only the checkout it named,
  read from its own filename namespace so it cannot be replayed as a
  repository-wide one. Widening a decision taken under narrower terms is a
  decision to re-take, not to reinterpret, so the first approval granted after
  upgrading is the one that covers the family.
- That re-taking is offered rather than waited for. Trust is reported as a
  scope — none, inert, this checkout, the repository, or a trusted folder — not as a yes/no, because a
  single bit cannot distinguish a complete approval from a partial one, and a
  caller reading one reports "already trusted" for a repository whose every
  worktree is refused. Where a pre-repository approval leaves siblings
  unreadable, the worktrees panel says so and offers to extend it, and the
  refusal a linked worktree returns names the older scheme instead of telling
  someone to grant an approval they already granted. Extending is still the
  human's decision and still goes through the same dialog; nothing is widened
  by reading it.
- **Inert admission.** A repository whose own Git files name no program to run
  is admitted for Git and the repository read tools with no approval, and the
  desktop says "allowed automatically: nothing in its Git setup runs code".
  It is Unix only: the Windows build has no inert admission, so nothing there
  is admitted without an approval. The test is made without a Git process (Git
  is what is being kept from running code) and is repeated at every admission,
  with nothing cached, so a config edited between two calls changes the second.
  All of these must hold: the common Git directory, its `hooks` and `worktrees`
  directories (and each entry in `worktrees`) and `config` are owned by this
  user and writable by no one else (group write counts only for a user private
  group, below; other write never does); `config` is a regular file (never a
  symlink) under 128 KiB that parses; it has no `include` or `includeIf`; every
  key is on an allowlist that is case-insensitive on section and key and
  value-aware where a value can name a program (`remote.<n>.url`, `pushurl`
  and `submodule.<n>.url` must not start `ext::` or `fd::`, and
  `core.fsmonitor` is allowed only as a boolean, never a path or program);
  every key occurrence is judged, not the last one; no `config.worktree` with
  anything in it exists in the common directory or in any `worktrees/<name>/`;
  `hooks` is
  absent or a real directory of regular files that all end in `.sample`;
  `modules/` is absent, or a real, private and empty directory; and the working tree has no `.gitmodules`
  and its index holds no gitlink. A submodule or an embedded repository is
  not inert, because Git reads a nested repository's own configuration and
  runs what it names (a clean filter, say) during an ordinary `status`, so the
  outer repository being plain proves nothing about it; an index that cannot
  be read, is too large, or is split or sparse (so a gitlink could be out of
  sight) is not inert either. The repository must also be one Git itself would
  open: a valid `HEAD`, judged by its first 255 bytes as Git does, or a `HEAD`
  that is a link into `refs/`, and `objects` and `refs` directories that can be
  entered. This holds for every repository, approved or not, and one that fails
  it is reported as incomplete. Git started on inert admission gets the folder
  above the checkout as `GIT_CEILING_DIRECTORIES`, so it works with the
  repository that was judged or with none. That setting cannot hold a path with
  a `:`, so a repository inside a folder whose path contains one asks for an
  approval. Anything that cannot be read, bounded or
  understood is not inert, and the refusal names the first thing that decided
  it; the trust prompt and the `waylode-mcp trust` preview show that reason,
  and say when the repository asks because it was revoked. The checkout must
  also be a member of the repository, as for any grant, so a directory that
  only names an inert common directory is not admitted on its say-so.
  Inert admission covers Git and the repository read tools only. It never
  covers an agent, a terminal, a script run (`ci_local`), an install, a
  worktree's cache, `.worktreeinclude` or DevMap-seed copy, or anything else
  on `require`, which an inert repository does not satisfy; those prompt as
  before. At the process seam the only program covered is `git`, and only as an
  absolute path named `git` that resolves to a file named `git` outside the
  repository (a link named `git` that points at another program is refused),
  because a bare `git` is resolved by the child against its own `PATH`,
  relative entries included.
  Security impact: this widens who can run Git in a repository without
  asking, but only against a configuration that names no program, and a
  same-user process could already write the trust store, so it is not a
  boundary against one. A `core.hooksPath` in the user's own global Git
  configuration is not read by this test and is not pinned by Waylode's Git
  calls; it is the user's own.
  - **What the MCP server answers in an inert repository.** Every read-only
    tool answers except the ones named next: `waylode_status`,
    `waylode_insights`, the ledger, provenance and landed reads, the inbox
    reads (`waylode_inbox_read`, `waylode_worktree_inbox`), the code-graph
    reads (`devmap_*`, `waylode_codeintel_*`) and `waylode_task_view` all
    answer, and the last reports the refusal for the task board in its `board`
    section (`board.error`) because the board needs an approval. The terminal
    reads (`waylode_terminal_list`, `_read`, `_wait`) answer that there is no
    terminal, since one cannot be started. Refused with
    `REPOSITORY_TRUST_REQUIRED`: the agent-to-agent reads (`waylode_agent_peers`,
    `waylode_agent_peek`, `waylode_agent_status`, one agent reading another's
    screen and run state), the best-of-n reads (`waylode_best_of_n_list`,
    `waylode_best_of_n_compare`), the campaign reads (`waylode_campaign_list`,
    `waylode_campaign_status`) and the pull request reads (`waylode_pr_list`,
    `waylode_pr_view`, `waylode_pr_checks`, `waylode_pr_order`), which run
    `gh`. `waylode_stack_info` answers: it is Git reads plus
    one bounded plain read of the stack metadata file, and runs no repository
    program (owner decision, 2026-11-30); `waylode_stack_restack` is
    read-only too, since it only proposes a restack, but still needs the approval, so
    it is refused. No tool rewrites a stack or saves the person's choice about it
    (`land_queue.post_land_restack` in `tools.json`), and turning on `auto` in the app
    asks in a system dialog. `auto` counts for landings in the app only: one with
    `waylode_worktree_merge_batch` or `waylode-worktree land-batch` names the branches
    stacked on what landed, saves where each was cut, and moves none of them. The switch that settles conflicts by
    rule in single merges and restacks (`land_queue.auto_resolve_conflicts`, off by
    default) is the person's too: no tool or repository turns it on, and turning it on in
    the app asks in a system dialog. Unlike `auto`, it also counts for agents: once it is on,
    `waylode_worktree_merge` follows it and names the files it settled, in its answer and
    in the merge commit. Such a merge first has to pass the CI steps the merged tree itself
    defines, as in the Land Queue; a lane merged for a task has to pass the task's own
    verification instead. A check that leaves a tracked file changed or `HEAD` moved does
    not pass; the checkout is compared after the last step, so a change that a step takes
    back is not noticed. What agents can
    do without it is under [Settling conflicts](#settling-conflicts). It counts as off
    while an environment variable names the settings or state folder
    (`WAYLODE_CONFIG_DIR`, `WAYLODE_HOME` and the others, or on Linux an
    `XDG_CONFIG_HOME` or `XDG_STATE_HOME` that is not the usual one), because whoever
    starts a command chooses its environment. `HOME` (`APPDATA` on Windows) is not
    counted, because it moves the approved repositories together with the settings. A
    program that runs as the person can still write that file, as it can any other.
    Refused with
    `untrusted_repository`: the task board's reads, `waylode_list_tasks` and
    `waylode_get_task`, so a task read does not answer here even though it is
    read-only. On a machine with no task board at all, those two answer "no
    board" before the repository is looked at, so that answer says nothing
    about trust. Every tool that is not read-only is refused too: the task-board
    writes, the worktree, claim, merge and landing tools, the inbox and agent
    writes, `waylode_kickoff_agent`, terminal spawn, exec, send and close,
    `waylode_browser_open`, teardown and checkpoint restore. A sweep over
    every advertised read tool fails when a tool is added without being
    classified, and the matching sweep over the write tools fails when a write
    tool is added that an inert repository does not refuse. Two sweeps over
    every advertised tool, one per direction.
  - **Best-of-N races.** A race starts several agents, so a person consents to each
    one in the app. No MCP tool, daemon method or `wl` command starts, verifies,
    promotes, cancels or records a run of a race, whatever consent the call claims.
  - **Agents that start agents.** By default an agent can't start another one
    that may do more than it can. With **Hold agents that agents start to the same
    permissions** turned off it can, and you are told. An agent whose permission
    mode Waylode does not know counts as `ask`. The rule compares permission modes, not what an
    agent does: a command typed into a plain child shell is judged by the command
    check alone. The guard refuses a guarded agent's writes to `tools.json`
    within the limits given under **Waylode's own settings**; an agent without
    the guard is not held. A terminal session proves itself with its token. A Manvi
    thread only names itself, so it counts as `edit` at most, and only while it
    runs in the same repository and may start other threads.
  - **Agents that edit without asking.** After that consent, or a campaign's,
    Claude Code may edit files in its own worktree. With some Git hooks, you
    commit its work yourself. No agent is run where the Git settings name a
    filter or merge driver other than Git LFS or git-crypt, or a signing program
    that could take code from the worktree. Waylode's status reads run no hook.
    Treat a worktree an agent has worked in as untrusted until you have looked
    at it.
  - **On the desktop** an inert repository also gets the file watch (it only
    registers operating-system watches and runs a bounded `ls-files`) and Git
    reads. Staging, committing, stashing, scripts, agents and terminals still
    ask, and the surface that was refused offers the trust prompt.
- **Trusted folder.** One approval of a folder trusts every repository whose
  canonical common Git directory is inside it (a component-wise prefix),
  including repositories that appear later. It is a record in the same store,
  written through the same lock and publish as every grant, bound to the
  folder by path, inode and birth time and re-checked at every use, so a folder
  replaced by another directory at the same path admits nothing. The
  confirmation says so: every repository inside the folder, including ones
  added later, can run its hooks, scripts and tools. A folder cannot be the
  filesystem root, the home folder or any folder that contains it, a
  temporary or world-shared folder (`/tmp`, `/private/tmp`, `/var/folders`,
  `$TMPDIR`; `/Users/Shared` on macOS; `/var/tmp`, `/dev/shm` and `/run/user`
  on Linux), `~/Downloads`, `~/.Trash` (on Linux also the XDG downloads folder
  and `~/.local/share/Trash`), or a folder that holds drives (`/Volumes` on
  macOS; `/mnt`, `/media` and `/run/media` on Linux), and at most 32 can be
  trusted. On Unix a folder another account owns, or that any other account
  can write, cannot be trusted either (the sticky bit does not help: it stops
  others renaming your entries, not adding a repository of theirs; group write
  counts only for a user private group, below), and every admission asks the
  same of the folder and of the repository's own Git directory and checkout,
  so a folder opened up after it was trusted, or a repository another account
  placed inside it, is not covered. The Windows build has no ownership or
  mode to read, so a folder there admits on the record alone. Granting is the
  desktop's native confirmation, Settings → Agents → Trusted folders, or
  `waylode-mcp trust --folder <dir>` on a headless host. The desktop prompt
  for a repository offers `Trust <parent folder>` when the folder above it is
  one that may be trusted, and the headless refusal then names
  `waylode-mcp trust --folder <parent>` beside the command for the repository.
  Security impact: it fully trusts repositories added to the folder later,
  which is the trade the owner chose and the confirmation names.
- **Trust stays with the directory that was approved.** A repository that is
  moved, copied or restored asks again, and so does one that holds another
  repository's `.git/waylode-repo-id`: that ID joins up ledger, session and
  DevMap records and is never read as an approval. No archive carries an
  approval, a trusted folder or an "always ask": `waylode workspace export` and
  `pack` write none, and `import` and `unpack` ignore any in an older archive.
  None of the `waylode workspace` commands, `rebind` included, adds, moves or
  removes a trust record. Approve the repository again in Waylode afterwards.
- **Looking at a directory changes nothing.** A linked worktree belongs to a
  repository only when the worktree and the repository's registry already name
  each other. Waylode does not run `git worktree repair` by itself to make them
  agree. A moved worktree is listed as missing. Repair it in the Worktrees
  panel, or run `git worktree repair <path>` in its repository, only for a
  worktree you moved yourself: the folder then counts as part of the repository,
  approval included.
  After deleting a worktree folder by hand, run `git worktree prune`: until then a
  folder at that path counts as that worktree.
- **An archive does not choose where files go.** `import` and `unpack` put each
  store in its own place and refuse an archive that names another. They follow
  no symbolic link inside the repository, its Git directory or the profile, and
  look at every destination before writing the first. A state directory that is
  itself a link is refused for the same reason.
- **Granting on a host with no desktop.** `waylode-mcp trust` exists only in
  the headless build (built from source; no Linux build is published): the
  copy inside the desktop app says so and exits 1, and the MCP server never
  grants. Its forms are `trust <path>`, `trust --folder <dir>`, `trust --list`
  and `trust --revoke [--folder] <path>`. It is for the person who owns the
  host: it needs a terminal on stdin and stderr, shows the repository (or the
  folder) and why it asks, and has them type the folder name. `--yes` skips the
  terminal and the typed name for a setup script and records the grant as
  `cli_scripted`. Every grant form (`trust <path>` and `trust --folder <dir>`,
  with or without `--yes`) is refused inside an agent session, which it
  recognises by the environment the agent runs in (Claude Code; Codex, by
  its sandbox variables and by the thread and session ids it gives every
  command; Cursor's `CURSOR_AGENT`; Gemini CLI's `GEMINI_CLI`; OpenCode 2.x's
  `OPENCODE_SESSION_ID`; GitHub Copilot in VS Code (`COPILOT_AGENT`) and in
  its CLI (`COPILOT_AGENT_SESSION_ID`, `COPILOT_CLI`); Antigravity;
  and sessions Waylode launched; the full list is `AGENT_MARKERS` in
  `src-tauri/src/agent_env.rs`, with the source cited beside each new one), and
  no refusal an agent can read names `--yes`. `--list` and `--revoke [--folder]` are not
  gated: they grant nothing, and a revoke only makes the repository ask
  again. That check is a
  speed bump, not a boundary: an agent that clears its environment, or an
  agent with no variable that is both citable and agent-only (OpenCode 1.x,
  whose `OPENCODE`, `AGENT` and `OPENCODE_PID` are set in the whole process and
  so reach the person's own terminal too; Copilot's cloud coding agent; Windsurf,
  Aider and Amp, as of 2026-11-30), is not recognised, and on such a host the trust
  store is a plain file the same user can write. So the typed name stops only
  an accident; `--yes` and `--yes --folder` can be run by a same-user agent
  that gets past the marker check, and a grant there records how it was made
  (`--list` shows "scripted"), not who made it. `--yes --folder` also covers
  repositories cloned into the folder later. `--list` also shows when each
  grant, folder and always-ask record was made, and every grant, folder grant,
  revoke and ended always-ask writes one line to the durable log, so a host's
  owner can see afterwards what changed. Security impact: this adds no
  capability a same-user process lacked, and the command never runs from a
  hook or the MCP server.
- **Group write and the user private group (Linux).** Ubuntu and most
  distributions give every account a group of its own and default to
  `umask 002`, so every directory a user makes is mode 775. Mode bits alone
  read that as writable by someone else, and refused terminals and agents
  anywhere under the home folder with `REPOSITORY_DIRECTORY_IS_SHARED`. On
  Linux a group-write bit now counts as private only when the group is one
  that only this user can be in: it is this user's primary group, no other
  member is listed, no other local account has it as a primary group, this
  user is a local account in `/etc/passwd` with that primary group, and the
  group is written out in the local `/etc/group`. Other write never counts.
  Everything else answers "shared": a failed lookup, a `passwd` or `group`
  line that cannot be read, a NIS compat (`+` or `-`) line, a file over 4 MiB,
  and every platform other than Linux (on macOS membership is resolved by
  Directory Services, including nested groups, so a group of one cannot be
  proved). A verdict is remembered for 30 seconds per group, so a group that
  gains a member is noticed within that long. It does not see three things, so
  a group that passes can still be wider than it looks: an account served only
  by a directory service (LDAP, sssd) whose primary group is this one, a group
  password in `gshadow` that lets anyone `newgrp` into it, and POSIX ACLs.
  One predicate answers "is this ours alone" for inert admission, trusted
  folders and the terminal check below, so the three cannot drift apart.
- **Revoke means "always ask".** Revoking a repository removes its grants and
  also records, bound to its common Git directory, that it is to be asked
  about. That record is checked after a person's explicit approval and before
  both inert admission and a trusted folder, so it overrides both: Git and the
  read tools stop working in it too. Only a later explicit grant of that
  repository ends it, and `--list` shows it. The new
  record kinds are named `*.trusted-folder` and `*.always-ask` and carry fields
  that parse as neither older record shape, so an older build lists, migrates
  and revokes around them (and, having no such rules, admits nothing on them).
- Native Git, background analysis, DevMap, PTY startup, and MCP reads enforce
  trust. MCP cannot grant it. A refusal is an explicit error or unavailable
  result, never a successful empty scan.
- Global tool probes run from a neutral filesystem root. Local source-tool
  installation requires approval for the checkout used to build the tool.
- Approval binds a directory, not a path. Because the operating system resolves
  a working-directory path again when a child starts, Waylode pins the
  approved directory and starts the child on that pinned directory, so
  renaming a path component and leaving a link in its place cannot divert a
  Git or tool process into a checkout that was never approved. Where the whole
  path is already beyond other users' reach — every component owned by this
  user or root, and not writable by group or other unless it is sticky — the
  pin is redundant and is skipped, which keeps the common case on the fast
  process-launch path.
- On that pinned path the repository a child belongs to is read back through
  the pinned directory itself rather than by walking the path a second time,
  and the approval must name that same repository. A rename that briefly
  substitutes a directory and puts it back can otherwise leave the two
  descriptions disagreeing, with the child anchored to one checkout while the
  approval was granted for another.
- A terminal is the one child that cannot be re-anchored after it starts, so it
  is refused outright when a directory holding some component of the checkout's
  path is writable by other users (on Linux, group write by a user private
  group is not other users, see above). That refusal names the directory to change
  and is deliberately distinct from a trust refusal: approving the repository
  again cannot resolve it.
- Use the repository tab's **Revoke repository trust** action to close the tab
  and block subsequent operations for that repository and every worktree of it.
  Already-started terminals and agent tasks retain the authority they were
  given; stop them separately when needed.
- Filesystems that cannot supply a stable creation identity are refused with
  an explanation. Trust decisions are local to this installation and are not
  portable project metadata.

### File Save Boundaries
- Ordinary editor and documentation saves replace file entries atomically
  under pinned, symlink-free parent directories. Saving one hard link does
  not truncate the inode shared by its other names.
- Saves enforce the existing 8 MiB file budget. Nested paths, empty files,
  internal symlinks, and executable permissions remain supported; external
  symlinks and special files are refused.
- macOS metadata copying, Linux ownership and extended-attribute copying,
  and Windows replacement preserve supported file metadata. If preservation
  fails, the save fails rather than silently dropping that metadata. Linux
  saves clear set-id and file-capability privileges as ordinary content writes
  do; metadata work is bounded to 512 attributes and 1 MiB of values.
- Concurrent changes can make a save fail. If a change races publication,
  the error identifies retained recovery content for review. This is not an
  OS sandbox against another process already running with the user's rights.

- The app's editor and the native window prototype save through one function
  (`engine/file_save.rs`): the write gate judges the path first, then the file
  is written only if it still has the content the draft started from.

### VS Code Extensions: Declared Parts Only

Waylode reads what a VS Code extension declares and **never runs what it
ships**. There is no extension host: JavaScript, native modules and programs in
an extension are not loaded, and its `main`, `browser` and activation entries
are only listed as parts that will not work. Extensions that need code stay
refused until a security review (spec 005, US6).

- **What is read:** color themes, snippets, language associations and language
  settings (`src-tauri/crates/waylode-explorer/src/vscode/`). A theme goes
  through the same importer as a theme file you paste.
- **Local files only.** You name a `.vsix` file on this computer. Waylode does
  not contact a marketplace and does not check a publisher's signature, so a
  card's name and publisher are what the file claims about itself.
- **Never unpacked.** The original archive is kept as one file and read in
  memory each time. No name inside it becomes a path on disk, and a link inside
  it is not followed.
- **Limits:** 32 MB per `.vsix`, 20,000 files in one, 4 MB per file read and
  48 MB read in all, and 32 extensions. A file is unpacked no further than the
  size it declares, and its size and checksum have to match. An archive with
  two extension files of one name or a damaged file list is refused. A single
  file that is damaged, encrypted, too large or nested past 128 levels of JSON
  is left out, and the card says so.
- **Consent is to exact content.** A new extension is off. Enabling carries the
  SHA-256 of the file the card showed and is refused if the file changed since.
  A file that changes later turns off until you review it. If the saved
  approvals cannot be read, every extension is off and Settings says so. Mods
  safe mode turns every extension off.
- **Limits of this:** a theme or snippet you enable can still mislead, for
  example by hiding text in similar colors or by inserting code you did not
  read. Another program running as you can change both the file and the saved
  approval.

### File Previews Read Untrusted Files

Tables, notebooks and archives in a repository are untrusted. Their readers
(`src-tauri/crates/waylode-explorer/src/formats/`) work on files inside the viewer's
8 MiB file budget, extract nothing, and stop reading a compressed tar after 256 MB of unpacked data and say
the list is partial. Notebook HTML, SVG and script outputs are dropped in Rust
and never reach the webview. A file is read through the same contained read as
opening it, so a preview cannot reach outside the repository or the opened folder.

### Local `gh` Credential Safety
- Waylode never requests, reads, stores, or transmits your GitHub personal access tokens or passwords.
- All GitHub operations (PR inspection, workflow dispatch, Dependabot and code scanning queries) delegate exclusively to your locally installed and authenticated `gh` CLI.

### Local `firebase` Credential Safety
- The same rule holds for Firebase: Waylode never requests, reads, stores or
  transmits your Google credentials. App Hosting reads delegate to your locally
  installed and authenticated `firebase` CLI, which owns the login.
- Detecting that a repository uses Firebase is a local file read (`.firebaserc`,
  `firebase.json`) and reaches no network. Those paths are resolved through the
  repository sandbox, so a symlinked `.firebaserc` cannot be used to read a file
  outside the checkout — including the CLI's own credential store.
- **Listing backends or rollouts can enable an API on your Google Cloud
  project.** The Firebase CLI runs `ensureApiEnabled` before those listings and
  turns the App Hosting API on when it is off. App Hosting publishes no
  read-only OAuth scope, so this is not avoidable by asking differently. Waylode
  therefore treats those listings as mutations: they never run on their own, only
  from an explicit action, the panel states the side effect before the button,
  and the exact command line is judged by the policy gate before any process
  starts. Every invocation passes `--json`, which the CLI treats as implying
  non-interactive, so a prompt fails loudly instead of enabling something quietly.
- A listing that could not run is reported as a reason, never as a backend with
  no deployments.
- **What the CLI can do is asked, not assumed.** `apphosting:rollouts:list` is
  registered upstream only behind the `internaltesting` experiment, which is off
  by default, and an unregistered subcommand exits non-zero having written
  nothing to either stream. Waylode therefore probes the installed CLI — by
  listing a command *group*, which needs no login, no project and no network —
  and offers the rollout action only when the subcommand is really there. A
  capability that could not be probed is reported as unknown rather than as
  absent: the two have different remedies.
- Only three `firebase` subcommands can ever be spawned, each built by a single
  argv builder that includes the program name, so the line the policy gate judges
  is the line that runs. A contract test reads the module and fails on any
  subcommand literal outside that allow-list, on any flag the subcommand does not
  declare, and on `--token`, which would place a credential on a command line
  that other local processes can read.

#### Creating A Rollout Is The One Firebase Action That Changes Production
- `apphosting:rollouts:create` is the only command in this module that changes
  what the user's production traffic serves. It is **not reversible from
  Waylode** — App Hosting publishes no rollback verb, so undoing a rollout
  means creating another against an earlier commit — and it is **not
  idempotent**: upstream allocates a new rollout id per call, so running it
  twice deploys twice.
- It is therefore behind two steps, not one. The commit must be a full
  40-character SHA (an abbreviation is an ambiguous target for something that
  reaches production, and is refused with the reason), and the panel spells out
  the exact project, backend and commit — plus the fact that Waylode cannot
  undo it — before the deploying button exists at all. Changing any part of that
  target disarms the confirmation, so the values sent are always the values
  reviewed.
- The gate runs before the process. A refused verdict returns an error and
  nothing is spawned; a contract test asserts that ordering directly, because
  this command's argv is built in the Firebase module rather than spelled out in
  the handler and is therefore exempt from the literal-argv comparison.
- `--force` is never passed. Upstream prompts only when neither a branch nor a
  commit was named, and Waylode always names a commit, so nothing here
  suppresses a confirmation the user would otherwise have seen.
- A rollout that started is never reported as failed. If the CLI exits zero
  without confirming the result, the panel says the rollout started but could
  not be confirmed, and warns against a blind retry — because a false failure is
  what turns one deployment into two.

### Loopback-Only Local AI Transport (and the Claude route)
- Built-in local AI completions (commit messages, explanations and branch names)
  and local model probes restrict their transport to loopback addresses
  (`127.0.0.1`, `localhost`, `[::1]`); remote base URLs are rejected on that path.
- Loopback keeps the prompt on the machine; it does not keep it within the
  user. When the model server is not running, any other local account can bind
  its port, so before sending, Waylode verifies the listener's owner
  (`ai::http::connect_verified`, using `listeners::listener_owner`).
  It connects, then asks about the connected peer address, and writes nothing
  unless the listener on that port is one of the user's own processes. Every
  request through the loopback client is covered, the model listing and the
  completion alike, and so is the pre-flight before the harness's capability
  probe (`verify_listener`). On macOS an unprivileged process can read only
  its own uid's sockets, so a port that accepts and is not a listening socket
  of one of our processes is another account's (or root's). On Linux the uid
  column of `/proc/net/tcp{,6}` decides, and the refusal names the uid and
  user. A listener of another user is refused and the message says to run the
  model server as your own user; there is no per-port allow list yet, so a
  system service such as `ollama.service` must be started by hand
  (`ollama serve`) or served on the Manvi route. An unreadable socket table
  also refuses. Remaining limits: Windows does not inspect socket owners and
  behaves as before; the harness's own connection (the capability probe, and
  the Manvi route's local mode) is a separate process that connects after the
  pre-flight, so a listener swapped in between is not caught; a connection
  that has not been accepted yet is held by no process, so the check names the
  listener on the port, not the connection, leaving a window of microseconds
  between the check and the first write; and a listener of the same uid is
  trusted, because the user's own processes are not a boundary here.
- Manvi's own config (`manvi use --json`) owns the local/cloud switch. In both modes
  the same features go through Manvi's `work.assist.complete`; that route never
  sweeps, probes or falls back to loopback after a failed call. In cloud mode the
  request reaches the Claude API. Manvi does not redact the prompt (`redactions` is
  always 0), so the staged diff or commit goes as Waylode built it. Cloud mode is
  followed only when someone chose it (saved config, `MANVI_*` environment or a
  flag): an unset config answers cloud with `provider_from: default`, which Waylode
  reads as `not_chosen` and does not route to Manvi. Waylode's own loopback client
  (and its consent flow) is used then, and when Manvi is not installed or lacks the
  op, with a warning saying why. The one write path, `cmd_manvi_use`, runs
  `manvi use cloud|local` only on a human action: the Manvi pane's cloud/local
  toggle and Claude model picker, and picking a local model in the Manvi pill or
  the Local model servers card (which switches Manvi to local for every program
  that starts it). The loopback consent dialog never writes it.
- Commit messages are classified in the app from the staged patch. When no
  loopback model is selected, a supported Mac may ask Apple Intelligence only
  for the subject, and only from that classified brief — the patch itself is
  not sent. If that model is unavailable or its subject fails those checks, the
  message is the one the app already wrote. Explanations, branch names, and
  remediation plans still require a loopback model.
- Task enhancement and agent execution use the separately configured profile Manvi
  provider or agent CLI. Their network and filesystem access follow that provider
  and the selected run settings. The local-completion transport restriction does
  not establish containment for an explicitly launched agent.
- When `~/.anthropic-accounts` is present (Manvi's `anthropic-account` registry),
  Waylode launches `manvi serve` via `anthropic-account exec --no-fallback --credential-fd --repo $HOME -- manvi`
  (`src-tauri/src/harness/anthropic_account.rs`), which passes the key on an
  inherited pipe descriptor named by `MANVI_CREDENTIAL_FD` and never sets
  `ANTHROPIC_API_KEY` in Manvi's environment. Waylode never reads or stores
  that Anthropic API key; if the registry exists but cannot be read, Waylode
  fails closed rather than falling back to a saved in-app key that may belong to
  another organisation. Manvi's promise to withhold `ANTHROPIC_API_KEY` from its
  child processes and its `accepts_credential_fd` (credential fd v1) in
  `manvi version --json` are verified before spawn, and the withholding
  promise again at the handshake; a Manvi without `accepts_credential_fd` gets
  neither route ("Update Manvi").

### Terminal & Process Isolation
- The embedded interactive terminal (`src-tauri/src/terminal/`) runs user shell processes directly via `portable-pty`.
- Local AI suggestions and the policy sidecar do not read/write ordinary shell
  sessions. Explicit Claude, Manvi, Codex and task launches create dedicated PTY
  sessions; the launched process receives that session's input.
- Terminal handoffs remain user-controlled. Managed runs (Codex and Claude Code) use the separate
  Manvi configuration/decision protocol. Under `Native` posture, repository trust and Git worktrees
  are not an OS sandbox, and native launch validation alone does not prove the provider's effective policy.
  See [Tasks and workspaces](TASKS_AND_WORKSPACES.md) for the verification limits.
- **Opt-In Runtime Isolation Postures (`src-tauri/src/isolation/`):** Waylode supports three monotonic postures under **Settings → Agents → Runtime isolation level**:
  - `Native`: existing Waylode trust, command, and hook gates only (not an OS sandbox).
  - `Contained`: provider-first containment — delegates to each provider's native controls without outer OS double-sandboxing where supported, and wraps sandbox-less launchers (`grok` and raw shells) in `/usr/bin/sandbox-exec` (macOS SBPL) or `/usr/bin/bwrap` (Linux), failing closed if unavailable:
    - **Claude Code:** injects lane-scoped `--settings` JSON combining `permissions.deny` rules (`Read(//...)` / `Edit(//...)` / `WebFetch` for protected credential and `.git` admin paths), `permissions.disableBypassPermissionsMode: "disable"`, and Claude Code's built-in Bash sandbox (`sandbox.filesystem.denyRead`/`denyWrite`, `network.allowedDomains`) while leaving outer `claude` able to read macOS Keychain OAuth tokens. `deny` and `ask` rules in the settings a session is started with stay in force beside these. A Contained Claude Code session still loads the project's settings files (`.claude/settings.json` and `.claude/settings.local.json`), and programs named there, such as hooks, a status line command or an `apiKeyHelper` script, run outside the Bash sandbox. So do local MCP servers that the project's `.mcp.json` names. The settings files can also allow commands without asking, and add folders and web addresses for Claude Code's own file and web tools, which run outside that sandbox too. The paths and tools Waylode denies stay denied. Use Claude Code 2.1.285 or later: according to its documentation, a session started the way Waylode starts it then ignores writable folders and network domains that a project adds to the sandbox itself. For a project you do not trust that far, turn the project and local files off under **Settings → Agents → Claude Code settings files**; the project's `CLAUDE.md`, skills and MCP servers are then not loaded either (see [Terminal](TERMINAL.md)). That choice covers Claude Code in terminals and task runs on this computer. A Claude Code thread in Manvi, and a Claude Code session on a remote runner, always load the project's files, so do not start one for such a project.
    - **Codex & Antigravity (`agy`):** pass native `--sandbox` flags. Codex enforces its CLI sandbox (`workspace-write`/`read-only`); Antigravity's `--sandbox` enforces terminal command restrictions only (not filesystem/network isolation), and Waylode reports only what each CLI actually enforces rather than claiming full `deny_read` or egress allowlisting for Codex or Agy.
    - **Grok & raw shells:** wrapped via Waylode OS sandbox (`sandbox-exec`/`bwrap`), denying reads to protected credential paths (`~/.ssh`, `~/.aws`, Waylode config, shell and REPL histories (`~/.zsh_history`, `~/.zsh_sessions`, `~/.bash_history`, fish, Python, Node, psql and MySQL histories, which routinely hold pasted secrets — so a contained shell starts without history recall), the `pass` store `~/.password-store`, and on Linux the keyring stores `~/.local/share/keyrings` and `~/.local/share/kwalletd`), denying writes to `.git/hooks`, `.git/config`, and `<git-common-dir>` admin paths, and blocking Unix domain sockets (`SSH_AUTH_SOCK`, `DOCKER_HOST`) in both `Allowlist` and `DenyAll` modes. On Linux the root is bind-mounted read-only, which does not stop `connect(2)` to a socket, so the profile also overlays an empty tmpfs on `/run/user/<uid>` (the D-Bus session bus that fronts Secret Service, gnome-keyring and KWallet, `gcr/ssh`, the gpg and keyring sockets), on `/run/dbus`, and on the folders that hold Waylode's own sockets (its runtime directory, which is under the state directory without `XDG_RUNTIME_DIR` and wherever `WAYLODE_RUNTIME_DIR` or `WAYLODE_HOME` says, and those of the terminal hosts of earlier versions), and masks `/run/docker.sock` (also reached as `/var/run/docker.sock`) with `/dev/null`. The wrapped shell's environment loses the variables that name those channels (`SSH_AUTH_SOCK`, `DOCKER_HOST`, `DBUS_SESSION_BUS_ADDRESS`, `DBUS_SYSTEM_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `GNOME_KEYRING_CONTROL`, `GPG_AGENT_INFO`, `KRB5CCNAME`, `SESSION_MANAGER`) and, on macOS and Linux alike, every inherited variable whose name says it is a credential (`GH_TOKEN`, `AWS_SECRET_ACCESS_KEY`, `NPM_TOKEN`, `*_API_KEY`, `*_TOKEN`, `*_SECRET`, ...), classified by `is_credential_env_name`. A variable the launcher passes explicitly (a provider key for the CLI being run) is kept, and a key bound to the egress proxy arrives as its placeholder. On macOS the profile also denies `mach-lookup` of `com.apple.SecurityServer` in every egress mode, so a wrapped lane cannot query any keychain: an item whose access list trusts `/usr/bin/security` would otherwise be readable by running that tool. Keychain-backed credential helpers (git's `osxkeychain`) therefore do not work inside these lanes. The macOS profile also denies opening through LaunchServices, creating launchd jobs and sending Apple events in every egress mode, because a program started that way would not carry the profile. `open`, and AppleScript that controls another app, therefore fail there. A tool that signs in through the browser cannot open it: copy the address it prints, or sign in outside the contained session. On Linux a session that Waylode wraps in bwrap (Grok, a raw shell or a custom launcher) holds no capabilities, also when Waylode itself runs as root. This does not apply to Claude Code, Codex and Antigravity, which use their own sandboxes. A session without capabilities cannot write files that belong to another user unless their permissions allow it, so run Waylode as the owner of the checkout.
    - **The repository's `.env` files are readable, and Waylode's tokens are inherited, until you say otherwise.** Two switches appear below the level when it is `Contained`. Both are off, and turning one off again, or excepting a repository, asks in a system dialog.
      - **Hide .env files from Contained sessions** (`protect_repo_env` in `isolation-policy.json`) adds each `.env` and `.env.*` file in the checkout, except names ending in `.example`, `.sample` or `.template`, to the paths a session may not read. For a linked worktree the main checkout is searched as well, and for a link the file it leads to is hidden too. It works for Claude Code, Grok and shells. Codex and Antigravity cannot hide a file, and a container has its own copy of the repository, so those sessions say that the switch does not cover them. One repository can be excepted (`repo_env_readable`, by its shared Git directory).
      - It is not complete. `node_modules`, `target`, `dist`, `build`, `.next`, `vendor`, `.venv` and `__pycache__` are not searched, nor `.envrc` or other secret files (name those in `deny_read`). At most 4,096 folders and 64 files per checkout are covered, and the session says when that cut the list. A hard link to the file stays readable, and so does its content in Git's history if it was ever committed. In a Grok or shell session on macOS, the folder a hidden file is in, and the folders above it, cannot be renamed, removed or cloned as a whole. On Linux, in such a session, a hidden file that you or a program outside replaces while it runs, as many editors do when they save, becomes readable, a file created after it starts stays readable and so does a `.env` that is a named pipe (as some password managers make), and where only Landlock is available the session is refused.
      - **Do not pass my tokens to Claude, Codex and Antigravity** (`scrub_agent_credentials`) removes inherited variables whose names look like credentials, as Waylode's own sandbox already does. What Waylode sets for the launch stays, and so do `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` and `CLAUDE_CODE_OAUTH_TOKEN` for Claude, `OPENAI_API_KEY` and `CODEX_API_KEY` for Codex, and `GEMINI_API_KEY` and `GOOGLE_API_KEY` for Antigravity. Claude on Bedrock or Vertex loses its cloud credentials. A terminal host left over from an earlier version does not know this switch.
    - **What the macOS sandbox of Waylode is not:** the profile for Grok, raw shells and custom launchers allows everything that it does not name. What this document lists as refused, read-only or hidden is what it holds. That keeps ordinary tools and honest mistakes away from these files. It is not a complete barrier against a program that sets out to get around it, so run code you do not trust in a container, a virtual machine or another account.
    - **What is protected in `.git`, for Grok and raw shells:** the settings (`config`, `config.worktree`, `commondir`), files those settings include, the hooks folder they name, the folders above all of these, and nested repositories that the index lists. A session can read them and not change them, and it cannot replace or move the checkout folder that holds them. Commits, branches and stashes work.
      - **macOS (Seatbelt):** a protected name is denied even when it does not exist yet. Making a repository or a worktree inside the checkout is denied too, so `git init`, `git clone`, `git submodule add` and `git worktree add` there fail with "Operation not permitted". Clones in temporary folders work. This stops the usual ways and not all of them: a folder made elsewhere and moved in can bring a repository along, which the check below looks for. No volume, disk image or snapshot can be mounted from a session, so the usual ways of building a DMG fail in one.
      - **What campaigns, races and restacks are recorded in:** `gitpulse/campaigns`, `gitpulse/races` and `gitpulse/restacks` in the shared Git directory, and `campaigns` and `restacks` in Waylode's state folder, wherever `WAYLODE_STATE_DIR`, `WAYLODE_HOME` or `XDG_STATE_HOME` puts it, cannot be written from Grok, a raw shell or Claude Code in a Contained session, because Waylode lands and undoes by what they say. The rest of `gitpulse` can be: the file claims, the agents' messages and the locks there are written from inside a session. Waylode makes these folders, empty, when a Grok or shell session starts and they are missing (on macOS only `gitpulse`). This rule does not stop them from being read.
      - **Records from earlier versions:** early builds of 0.2.0-beta.2 recorded a campaign in `gitpulse/campaigns`, which an agent could write. Such a campaign is listed as `imported`. It can be cancelled, and it is never started, continued or landed, whatever its record says. A restack that a crash cut short and that is recorded in `gitpulse/restacks` is shown and can be put aside, not undone. Waylode deletes neither kind of file. The state folder keeps the records by the path of the shared Git directory, so a repository that you move to another folder shows none of its earlier ones there.
      - **Linux (bwrap):** only what exists can be protected, so Waylode adds what is missing just before a contained session starts: in the shared Git directory, `commondir` containing `.`, an empty `config.worktree`, and empty `hooks`, `modules` and `worktrees` folders; in each linked worktree's own directory, an empty `config.worktree`; and the folder `core.hooksPath` names. Git reads these as it reads their absence. Nothing already there is replaced. They stay afterwards, because another session may depend on them, and can be deleted when no contained session is running. While `commondir` is there, git ignores `core.bare` and `core.worktree`: delete it if you set either one later. `git worktree add` fails with "Read-only file system". A new nested repository can be made, and is noticed afterwards.
      - **When a session does not start:** the folder is a bare repository opened directly (for every provider; open one of its worktrees instead, where a session does start unless, on Linux, an extra writable folder contains the bare repository), `core.bare` or `core.worktree` is set, `commondir` holds something neither git nor Waylode writes, an included settings file is missing (Linux) or cannot be read, `.git` is a symbolic link (Linux), a protected path of your own does not exist (Linux), or the index is split or leaves out folders.
      - **bwrap is required for a repository on Linux:** Landlock alone cannot keep part of a writable folder read-only, so the session is refused and the message says how to allow bwrap. On Ubuntu 23.10 and later that is usually an AppArmor profile allowing `userns` for `/usr/bin/bwrap`.
    - **Nested repositories after a contained session, for every provider:** before the first contained session in a repository, Waylode saves which nested repositories its index lists, in its own settings folder. The sandboxes that limit where a session can write keep it from changing that list. Antigravity's does not limit files, so there the list is no protection from the session itself. Each time Waylode is about to run Git there, it compares. Before it goes to another branch or commit, it also compares what that one lists, because `git switch` and `git checkout` enter those in the same command. If one is new or different, or this cannot be checked, Waylode does not run Git in that checkout until a person trusts the repository again.
      - **What counts as different:** another folder or `.git` in its place, and changes to its hooks, to files its settings include, and to settings that can start a program or send Git to another address. Changes to other settings, such as those of `git push -u`, do not ask.
      - **The prompt** says how many there are and names the first ones; when there are more than ten, it names a file with all of them. Trusting accepts every nested repository that is there at that moment, and is refused if something changed after the prompt opened. Nothing is deleted.
      - **It asks once more than you may expect** after you add a submodule yourself, when you go to a branch whose submodules were not on the list, and when another repository, such as a fresh clone, takes the place of one that had a contained session.
      - **`gh pr checkout`, and merging a pull request with its branch deleted,** run Git by themselves, and Waylode cannot see the branch beforehand. After a contained session they are refused while the checkout holds a repository that is not on the list. Move it out, or use a separate worktree; merging without deleting the branch works. Trusting the repository again does not change this.
      - **The same holds for Git commands whose target cannot be seen beforehand:** pulling, ending or continuing a merge, rebase, pick, revert or bisect, a commit while a merge left saved changes, and any command Waylode has not classified. Fetching, pushing and showing changes are held to it only when your settings make Git go into submodules (submodules in use, `push.recurseSubmodules`, `submodule.recurse`, `diff.submodule=diff`). In a checkout without such a repository nothing changes.
      - **Trusted folders** do not cover a repository inside such a checkout unless it is on the list, unchanged. They do not cover one below a folder whose `.git` cannot be followed or looked up either. For a worktree, the folders around its repository's shared Git directory count as well.
    - **What this does not cover:**
      - Changes you make to a protected file on Linux while a Grok or shell session runs. The protection holds for the file that was there when the session started. Before you change this repository's Git settings (`git config`, `git push -u`) or renew a login kept in a single file (`~/.netrc`, `~/.npmrc`, `~/.git-credentials`), end the Contained sessions you do not trust, and start them again afterwards.
      - Local services on Linux that listen in a place not named above, such as Docker Desktop, Incus or libvirt. A Grok or shell session runs with your user account and can talk to those your account may use. Stop them first, or use the `Container` level.
      - Other macOS services that start programs. A Grok or shell session cannot use the three ways named above, but it can still reach other services of the system, and a program such a service starts does not run in the sandbox.
      - Your own terminal, editor and other tools. They run Git without asking Waylode.
      - Codex and Antigravity use only their own sandboxes, so of the above only the check of nested repositories applies to them. Claude Code's own sandbox gets the settings, the files they include and the hooks folders from Waylode as paths it may not write, and nothing about new or nested repositories.
      - Files in the checkout that a build, a script or a configured Git filter runs.
      - A nested repository that neither the index nor the branch you go to lists is not reported. Outside Waylode, `git switch` or `git checkout` to a branch that lists it enters it at once.
      - `.git/info/attributes` is not protected. It cannot name a program, but it can keep a change out of a diff, so a review after a contained session should not rely on the diff alone.
      - While a session is still running, something can change between Waylode's check and the Git command that follows it. That includes the steps of a rebase, pick or revert, which Waylode checks before it continues one. Finish or stop the session first. The code map's background process, once started, reads with Git on its own and is not checked again; the Git commands it is built with do not start Git inside nested repositories, unless you set `diff.submodule=diff`.
  - `Container`: runs lanes inside ephemeral OCI containers or Apple microVMs against an Option A 1-commit isolated shallow clone (never RW-mounting host `<git-common-dir>`), with hardened `.devcontainer.json` auditing, cgroup/microVM resource limits, orphan lane reconciliation (`waylode.managed=true` + `boot_id`), and a host loopback HTTP/`CONNECT` egress proxy. Note two explicit v1 limits: on default OCI bridge networks, proxy env vars (`HTTP_PROXY`/`ALL_PROXY`) are advisory only (`curl --noproxy '*'` bypasses them unless `--network=none` / `DenyAll` is selected, so effective egress under default-bridge `Allowlist` degrades to `Open` with `degraded_reason`); and host proxy credential injection covers `http://` (and local reverse-proxy) origins only—HTTPS `CONNECT` tunnels pass through end-to-end encrypted without MITM header injection. Provider CLIs in `Container` posture require an admitted `.devcontainer/devcontainer.json` image containing that CLI. For a plain `http://` request the proxy sends the address it checked as `Host`, whatever the client wrote there, so a bound credential goes out only under the name it is bound to.
  - **Manvi threads** on this computer follow the level. Claude Code and Codex threads use their provider's own sandbox under `Contained` and are refused under `Container`. Codex's sandbox does not enforce a custom `deny_read` or an egress allowlist, and a Codex thread says so when it starts. A custom ACP agent runs in Waylode's OS sandbox under `Contained` (macOS and Linux), without the variables a wrapped shell loses; it is refused under `Container`, with an egress allowlist or credential bindings (a thread has no egress proxy), and when its program is named like a CLI that has its own sandbox. A refusal names the level that would start it. While the level is `Contained` or `Container`, a running thread cannot be switched into bypass, and Claude Code is started without the flag that would allow it. A thread on an SSH host runs there as that host is set up; this setting does not cover it.
  - **Commit signing from the sandbox** (**Settings → Agents → Commit signing**, off by default): the terminal sessions Waylode sandboxes itself (those whose program brings no sandbox of its own) and sessions in containers have commits and tags signed outside it, by the program and key you confirmed in a system dialog. With signing on, such a session that cannot sign says so, and a commit there that git is told to sign fails. This covers those sessions only. Sessions sandboxed by their provider (Claude Code, Codex, Antigravity), Manvi threads and Native sessions do not use this signer. Outside Waylode's own sandbox, git there follows the git settings in force there, including the repository's own, which can choose the signing program, as in any terminal. The commits Waylode makes itself do the same. In a Manvi thread that Waylode sandboxes itself (a custom ACP agent), a commit that needs a signature fails while signing is on. A repository's own `commit.gpgsign=false` gives an unsigned commit, as in plain git. What this does not protect against: a change to the signing program in the moment between its check and its start; an agent running without a sandbox, which can change Waylode's saved settings; and changes to the libraries the program loads from Homebrew's folders, so do not give any session write access to them.
  - Orchestration child spawns (`WAYLODE_SESSION_TOKEN` `Spawn`/`Exec`) carry their session `isolation_posture` and enforce monotonic containment (`can_spawn_child`) plus `can_execute_host_mutation` for unsandboxed child execution. A caller that presents no session token has no sandbox of its own to report and is held to the effective configured posture, never assumed `Native`. An agent prompt is data: it reaches a launcher only through `terminal_command::prompt_args`, behind `--` for Claude Code and Grok, as the value of `--prompt-interactive` for Antigravity, and refused when it starts with `-` for a CLI not confirmed to end options at `--` (Codex, Manvi). Managed Manvi runs (`workbench/managed_run.rs`) refuse fail-closed when `Contained` or `Container` posture is active. Manvi chat threads (`src-tauri/src/mavi/`) follow the level as described above. If a verified signed `EnterprisePostureFloor` bundle from an admin-owned system path is active, weaker local selections are clamped fail-closed; local users require zero sign-in or entitlement to choose any posture.
- Model-assisted remediation actions (`cmd_manvi_run_action`) are restricted to a strict command allowlist and require explicit user confirmation.
- On Unix (`#[cfg(unix)]`), the PTYs live in a separate process, `waylode-ptyd` (legacy alias `gitpulse-ptyd`), reached over a
  unix socket that only the same user can connect to (`0700` directory, `0600` socket, peer uid
  checked on every connection). Repository validation, trust and `require_unsubstitutable_dir`
  run in that process, where the fork happens; a session-only trust grant never reaches it.
  **Settings → Agents → Keep managed agent runs running when Waylode quits** (`keep_terminals_running`,
  on by default) governs whether managed agent runs also live in a detached `manvi serve --listen`
  process across app restarts. What this widens and why it grants a same-user process nothing it
  did not already have is documented in the signed-off security-impact statement in
  [Terminal host](TERMINAL_HOST.md#security-impact-statement).

### GitHub Alert Scans
- Opening a repository fetches Dependabot and code scanning alerts through the
  locally authenticated `gh` CLI. This is on by default under **Settings →
  Analysis**. Waylode still does not read or store GitHub tokens.
- Only critical and high findings raise a warning. A check that could not run
  (missing `gh`, not a GitHub remote, API error) is listed in Health and recorded
  in diagnostics, never presented as an all-clear.
- **Scan local** on the Health panel does not call GitHub. The **Check GitHub
  alerts** button remains a manual refresh.

### CI Results on Agent Branches
- `workbench/ci_watch.rs` polls GitHub Actions through the same locally
  authenticated `gh` loader the Remote panel uses, for repositories that have
  a live or just-finished agent attempt branch (`gitpulse/<task>-<id>`). It
  asks only repositories the user has trusted; an untrusted repository is
  reported as untrusted and is never asked, and a trust store that cannot be
  read is its own state, not "untrusted" and not a `gh` fault. It makes at most
  two asks per five-second sweep and forty per ten minutes, backs a failing
  repository off to ten minutes, and keeps its queues bounded. The run table
  that says which branches to watch is re-read every thirty seconds, not on
  every sweep.
- A finish is attributed through the repository the checkout's git remote
  names (a local git read, no `gh` call, made only for a trusted checkout and
  at most once per idle period), and is recorded only for a repository that is
  trusted at that moment. It is attributed to an attempt only by the attempt
  branch GitHub says the run ran on; a signal never names a branch the run
  was not on, and CI on the commit an attempt started from (the base branch's
  own run) is nobody's result. A repository with no GitHub remote cannot be
  watched, which is reported as its own state and is not a fault. The shared baseline also folds in
  the Remote panel's own listings, so a finish can exist for a repository this
  watcher never asked; it is not recorded unless the trust gate admits it.
- It records a result with `signals.record`, a store method that is
  **host-only**: the renderer is refused it (`host_only`), so no page can write
  a "your branch passed CI" notice that GitHub never sent. A signal is a fact
  the store was told; it never changes a task, a run or a proposal. Its log
  block on a failed task names the workflow, the run URL, the head commit and
  the conclusion, and never the run's output.
- `gh` missing or signed out, a capped listing and an unreadable trust store
  are reported (Diagnostics lists the first; the Remote panel shows `truncated`),
  never presented as "no CI". A run already finished when first seen is
  history, not news.
- Security impact: no new network endpoint, credential, process or permission.
  The watcher widens nothing that can run; it adds one reader of `gh` output
  inside the existing trust gate and one writer of a notice-only store method.

### Send to Agent: The Mailbox and the Waiting Hook
- **Send to agent** puts a CI result, or a person's note, back into the agent
  that pushed the branch. It is never automatic: the panel shows the exact
  text and the route a send would take (live session, resume, managed
  follow-up, or unavailable with the reason), and sends only on an explicit
  confirm of that route. The host re-decides the route at confirm time and
  refuses (`route_changed`, nothing sent) if it is no longer the one shown.
  Text from the producer (a workflow or branch name, a run URL) has control
  and bidirectional characters made visible before it is composed, and the
  message is held to 8 KiB, plain text with line breaks and tabs only.
- A live Claude session is reached through a **filesystem mailbox**, not a
  socket: `<config dir>/agent-mailbox/<session uuid>/`. Directories are
  `0700`, files `0600`, every open is `O_NOFOLLOW`, the mailbox root and each
  session directory are refused if they are symlinks (the ancestors above the
  Waylode config directory are the user's own and are not checked), and an
  object not owned by the current user or wider than its mode is refused and
  never read. Writes are temp-file plus
  `rename`-without-replace; a claim is a second atomic rename, so a message is
  delivered once even though the plugin's hook and the `--settings` copy both
  run. Per session: 8 pending messages, 2 waiting hooks; 64 sessions and 16
  waiting hooks overall; pending messages expire after 2 hours, claimed ones
  after 10 minutes. The session cap and the waiter caps count every Claude
  session in any Waylode terminal (`WAYLODE_SESSION_ID` / legacy `GITPULSE_SESSION_ID` is set on plain
  terminals too), not only task attempts, so many plain `claude` tabs can fill
  them, after which a send answers `mailbox_full`.
- The newest hooks on a session take precedence: a later stop's two hooks
  displace an earlier stop's at their next 250 ms look (they exit 0), so a
  session is listening from its latest stop and not deaf from its first stop's
  timeout. A hook that claims a message but cannot write it to stderr still
  exits 2 with the message lost; it is logged, and the message is reported as
  claimed ("picked up"), never as read.
- Delivery is a second `Stop` hook entry, `waylode-hook deliver`, registered
  with `asyncRewake: true` and a 1800 s timeout (Claude Code hooks reference,
  https://code.claude.com/docs/en/hooks.md: an `asyncRewake` hook runs in the
  background and wakes the session on exit 2, showing stderr as a system
  reminder). It waits at most 1740 s with a bounded 250 ms poll, claims one
  message, writes it to stderr and exits 2. Every other outcome (timeout,
  unknown session, full caps, an untrusted mailbox, any I/O error) exits 0. Only
  a session Waylode launched has a mailbox: the hook acts only when
  `WAYLODE_SESSION_ID` (or `GITPULSE_SESSION_ID`) is set and the payload's `session_id` is a canonical
  UUID, and an unknown session creates nothing on disk. Every stop waits,
  `stop_hook_active` or not: the turn an `asyncRewake` wake starts is itself a
  stop-hook continuation (inferred from the Claude Code 2.1.317 binary, where
  the wake is queued with `stopHookActive: true`; no real turn was run), so a
  hook that declined to wait there would leave a just-woken session with no
  waiter until the person types. This is not a self-sustaining loop: a waiter
  wakes Claude only on a message a person confirmed, and the waiter caps and
  Claude Code's own cap on consecutive continuations bound it.
- A **queued** message is not **read**: the panel says queued, picked up, or
  delivered, and never that the agent read or acted on it. A managed follow-up
  goes through Manvi's `work.runs.managed.continue`; a Manvi that does not
  advertise it is reported as "this Manvi version cannot take follow-ups", and
  a run not prepared for follow-ups as that, neither as a run failure. "Nothing
  was sent" is said only for the refusal codes Manvi documents as writing
  nothing (`E_TURN_IN_FLIGHT`, `E_CONTINUE_RATE`, `E_CONTINUE_LIMIT`,
  `E_RUN_ENDED`, `E_DEPENDENCY`, `E_BAD_REQUEST`, `E_CONTINUE_UNSUPPORTED`). An
  outcome that may have been written is its own state with `sent: null`:
  `pending` (`E_CONTINUE_PENDING`; Confirm stays armed and asks again with the
  same request id, which returns the first answer and never sends twice),
  `unresolved` (`E_CONTINUE_UNRESOLVED`, or an answered `unresolved` state;
  never resent) and `unconfirmed` (an `E_` code this build does not know). The
  note editor warns that a different note is a new message sent in addition.
  When no hook is waiting on a live session the preview says only that, and
  that Waylode cannot see why.
- Security impact: a same-uid process could always type into an agent's
  terminal, so the mailbox widens nothing a local user could not already do; it
  adds one new way for text to reach an agent's context, and that text is only
  what a person previewed and confirmed. No new network endpoint, credential,
  socket or Tauri command (the host method is `runs.send_to_agent` on the
  existing workbench seam). The hook adds a background process per idle
  Waylode-launched Claude session, bounded by the waiter caps and the
  timeout. Expired entries are removed by the deposit and claim paths
  themselves, not by a daemon.
- Reading another agent's inbox over MCP is a peek. `waylode_agent_inbox` and
  `waylode_agent_wait` with `ack` claim mailbox entries and acknowledge bus
  rows *as the named reader*, so they are held to the caller-identity evidence
  a send is (`refuse_spoofed_sender`, plus the caller's session id against the
  reader's). A mailbox goes by the session id alone, so a session that Claude
  Code's own list shows in another process, in any repository, is only peeked at
  as well. A caller bound to another session or process gets a peek from
  `waylode_agent_wait` (whose default is to acknowledge) and a
  `reader_spoof_refused` error from an explicit `ack: true`. A caller with no
  identity evidence at all (a person's shell, a script) is treated as for a send.
- **What counts as identity evidence.** Only the caller's own agent ancestor
  process: the walk up the process table from the MCP server finds the agent
  (Claude, Codex, Cursor, Grok, Antigravity, Manvi) that launched it, and that
  process is evidence for a peer only when a *live* peer is registered under
  the same pid and, where both sides recorded one, the same process start
  stamp (a reused pid has another). The caller's environment is a claim, not
  evidence: `WAYLODE_SESSION_ID` / `GITPULSE_SESSION_ID` and
  `WAYLODE_TERMINAL_SESSION` / `GITPULSE_TERMINAL_SESSION` name ids that
  `waylode_agent_peers` lists to every caller, and a process writes its own
  environment, so a plain shell could present any live peer's ids. They no
  longer prove a session for a send, handoff, update, result, acknowledgement,
  registration update or deregistration. A caller that proves it is another
  session is refused as that peer whatever its liveness; one that proves
  nothing is refused as a *live* peer bound to a provider session (a
  `sender_spoof_refused` for a send, a peek for a read), and keeps access to a
  peer that is exited, has no bound session, or is owned by the serving process
  itself. A session capability token (`WAYLODE_SESSION_TOKEN`) is verified
  inside the desktop app and is not consulted by this check. Not covered: a
  same-uid process can still spawn under, or ptrace, an agent process and so
  acquire that agent's ancestry; Claude Code sessions that one `claude`
  process starts as its own children are all recorded with that process, so
  while they run one can pass for another. For one that `/clear` or `/resume`
  ended there, one of them can pass when it is the only one listed, or when
  Claude Code's own session list shows that process running a session itself;
  and an agent registered without a pid has no
  process to prove (it is treated as having no evidence, so it can be peeked
  but not acknowledged as itself until it registers with its pid).
  A `SessionEnd` that no hook could record leaves the session listed as if it
  still ran. Where Claude Code's session list shows which session the process
  runs, that record does not count as a second one. Where it does not show the
  process, or cannot be read, the process is taken to hold several sessions: an
  agent cleared there is refused its earlier name, and a kickoff may take that
  name and its claims. A claim is written without looking at the session list,
  so one that such an agent makes before it registers again is bound to neither
  its session nor its process, and lasts until it is released or expires.
  The hooks take the session id from their input and do not check who calls
  them. A same-uid process that runs `waylode-hook peer-inbox` with the id of
  another session gets that session's pending messages, and its own process is
  recorded as that peer's. It then passes as the peer until a hook of the peer
  itself runs, unless Claude Code's session list shows it running another
  session.
  Two limits: an agent that reaches a remote or shared MCP server has no agent process above
  the call, so it cannot show who it is and can only refresh its record. Sessions that share
  one app process cannot be told apart by it, so one of them can change another's record.

### Local Dependency Scans Read, They Do Not Build
- Health's local dependency scan runs whichever audit CLIs are already on
  PATH, and each is invoked so that it reads dependency metadata instead of
  running the checkout: npm with `ignore-scripts`, Composer with
  `--no-plugins --no-scripts` so the project's own `vendor/` plugins are not
  activated, pip-audit with `--no-deps --disable-pip`, cargo-audit through its
  subcommand binary so an `[alias]` in the checkout's Cargo configuration
  cannot shadow it, and govulncheck with `GOTOOLCHAIN=local` so a module's own
  `toolchain` line cannot choose which Go toolchain is downloaded and run.
  Supply-chain health parsers (`cargo deny` SARIF and `cargo crev` JSONL)
  similarly parse static artifact outputs without executing unverified code.
- A scan that cannot complete is reported as a failed check, never as a clean
  result. These are bounded read-only invocations, not a sandbox: each scanner
  still parses repository-supplied files with the user's account permissions.

### Secrets Scanner Privacy & Fail-Closed Reporting
- Insights → Health scans the working tree for exposed API keys, access tokens,
  and credentials with Waylode's own in-process scanner (`leak_scan`, the
  vendored `dc-redact` credential table). It reads every tracked file and every
  untracked file git does not ignore, in this process, with a per-file cap, a
  byte budget and a time limit; every input it could not read is listed and
  makes the scan partial. Text is read as UTF-8 and, where a line holds zero
  bytes, as UTF-16 in either byte order. It matches fewer credential shapes than Kingfisher
  (recall is measured in `docs/PERFORMANCE.md`), so a clean result is weaker
  than a corroborated one: the green "No secrets reported" headline needs
  Kingfisher's second opinion to have run to completion as well, and a complete
  in-process scan alone reads "No known secret shapes matched". A scan that
  left nested repositories unread is partial. Findings carry the rule, path,
  line and Git location only; no confidence, value grouping or version is
  invented for them.
- Kingfisher is the second opinion, run only on an explicit Rescan click (an
  automatic scan starts no process) and only when it is installed. Its rows are
  merged into the in-process findings, a row at a path and line both engines
  report is kept once, and the report states whether the second opinion was
  not installed, not run, unavailable (with the reason) or ran. A Kingfisher
  that fails, is killed, times out or is truncated never changes the in-process
  result. It has no option to honour `.gitignore`, so it also reads ignored
  files (wholly ignored build, dependency and scratch trees are excluded by
  Waylode). It runs with `--redact` and `--no-validate`, a scrubbed environment
  (`PATH`, `HOME`, `NO_COLOR` only), and a fixed argv that never loads a
  repository config. Findings cross IPC as rule ID and name, repo-relative
  path, line, confidence, Git location, and a per-scan ordinal grouping rows
  that hold the same value. Secret values, matched strings, context lines,
  Kingfisher fingerprints and redaction hashes are dropped in the backend and
  never cached or persisted.
- Scanner standard output is unlogged in diagnostics to eliminate accidental
  secret disclosure in application logs or bug reports.
- Fail-closed reporting: scans that time out, error, abort, or truncate are
  reported as unverified / not clean, never as an all-clear. The in-process scan
  reports any file over its cap, past its budget, unreadable, or not reached
  before its time limit as a skip, and a scan with a skip, or with a nested
  repository it did not read, is partial. Kingfisher exits
  0 when it cannot read a file, so completeness is taken from its audit
  record; a scan it marks partial, or one that carries no audit, is never
  shown as clean.

### Going On Past the Secret Scan
- "Commit anyway", "Push anyway" and "Publish anyway" cover the findings the
  refusal showed, not whatever is there when the button is pressed. The scan runs
  again, and a finding that was not shown (a file an agent staged in the
  meantime) refuses again with the new list. A scan that cannot finish can still
  be gone past.

### Secret Scan as Git Hooks
- The commit and push gate stands in front of what Waylode runs itself. A person
  can put the same scan in a repository's Git hooks, for commits and pushes made
  in a shell or by an agent: `waylode-hook install-pre-push --secret-scan`. It is
  off until someone runs that, and no part of the app or the MCP server does.
- `pre-commit` reads what the commit adds, from the index Git names, so
  `git commit -a` and `git commit <file>` are read too. `commit-msg` reads the
  message. `pre-push` reads every commit and annotated tag the remote does not
  have. It runs on this computer and sends nothing. What cannot be read stops
  the commit or push. So does a hook file whose `waylode-hook` is missing, or
  does not answer that the scan passed (an older build, for one): the hook files
  run only the program they name, never one found on `PATH`, and the refusal
  says how to repair or remove them. Waylode writes stale hook files again when
  it starts or the repository is opened, and says so when the repository is
  opened if it cannot. The program the files name stays while it runs and
  identifies itself; only `install-pre-push` changes it otherwise. One too old
  for the current files gives way to an installed app's, not to a build's. The collision
  check before a push also runs only the named program; where it cannot run it
  says so and the push goes on.
- It uses the collision check's installer and folder: `core.hooksPath` is set in
  the repository's local config, no hook file of yours is changed, and your own
  hooks run after the scan. `waylode-hook uninstall-pre-push` ends both.
- It catches mistakes and is not a boundary. `--no-verify` skips every hook, and
  `WAYLODE_SKIP_SECRET_SCAN=1` skips the scan alone; "Commit anyway" and "Push
  anyway" set that for their one command. Git runs no `pre-commit` for a merge it
  completes itself or for a rebase; the push reads those commits.

### Dead-Branch Cleanup & Destructive Action Authorization
- Dead-branch cleanup identifies merged, stale, or squashed branches using
  `git merge-tree` to verify merge status safely.
- Before executing any deletion, Waylode generates explicit git commands
  (`git branch -d/-D`, `git push --delete`) and requires user authorization.
  A refusal halts the entire batch before any branch is removed.
- Durable tip backups: prior to any branch deletion, a restorable tip backup is
  written to disk and recorded in the event ledger, allowing recovery via the
  Restore action.

### Worktree Lifecycle Hooks & Trust Gating
- `.gitpulse/hooks.toml` supports `post_create`, `pre_merge`, `post_merge` and
  `pre_remove` lifecycle commands. `pre_remove` runs in a worktree right before
  it is removed. When it fails, or when it is approved but may not run for the
  one who asks (see below), the worktree is kept unless the removal is forced.
- Lifecycle commands run with the user's permissions and are strictly gated on
  explicit repository trust. Untrusted checkouts unconditionally refuse to
  execute lifecycle hooks.
- Approval covers the text of the hooks file, not the scripts it calls, and
  hooks run on the host. So when an agent asks for the worktree action, or a
  cleanup removes a worktree, also when a person started the cleanup, approved
  hooks run only at the `Native` isolation level, the same rule as for
  `execute_command` of `waylode_worktree_create`. At any other level, or when the
  file that holds the level is damaged, no hook runs and the answer says so. A
  worktree is still created and a merge still lands, but a worktree with an approved `pre_remove` hook is kept
  with its branch until a person removes it in the app. A forced removal goes
  ahead without the hook and says so, and so does the undo of a worktree whose
  creation has just failed. A forced removal includes `waylode_worktree_prune` with
  `force`, which Manvi refuses where it is installed. A hooks file nobody approved keeps no worktree.
- This covers the MCP tools, Claude Code's worktree hooks, task and thread
  worktrees an agent asked for, the sweep of expired task worktrees, the storage
  cleaner, and the `waylode-worktree` command line, which cannot tell a person
  from an agent. What a person does to a worktree itself in the app runs approved
  hooks at every level; a cleaner run started by hand does not count as that. What the sweep kept, or removed without its hook, is listed in the
  repository's agent activity under **Work → Overview**.
- On Windows, hooks run through `cmd /C` and the command gate admits only plain
  words joined by `&`, `&&`, `|`, `||` with the redirections `>`, `>>`, `<`,
  `N>&M`. It refuses, hard, `:` (so absolute drive paths), `\`, quotes, `%`
  expansions and built-ins it does not model (`type`, `set`, `start`). Name
  files in the hook's working directory (the repository root for `post_merge`)
  rather than by an absolute path, and create a marker file with `echo x> file`
  (it writes `x`) instead of `type nul > C:\...`. Tracked in DevCouncil
  issue #71 (https://github.com/bharathvbcr/DevCouncil/issues/71).
- Hooks are bounded: each command has a 15-minute wall-clock deadline, keeps at
  most 1 MiB of its output, and has its whole process tree killed at the
  deadline, so a hung hook cannot hang worktree creation. The deadline limits
  duration, not authority: a trusted hook still runs with the user's rights.
- A hook that fails, times out or is refused is reported, never discarded: the
  Worktrees panel says the worktree exists but was not set up, a teardown says
  its `post_merge` cleanup did not run, and an agent's worktree whose
  `post_create` failed is removed and the agent is not started.
- Merge & teardown asks the policy gate about every git command it runs, as it
  runs it: the merge of the worktree's own branch, the squash commit, the forced
  worktree removal and the branch deletion. It refuses when the main checkout is
  not on the target branch, and a squash whose commit fails stops before the
  worktree or branch is touched.

### Claude Code worktree hooks and `.worktreeinclude`

- **What changed.** The plugin's `waylode-hook` becomes a git writer:
  `worktree-create` runs `git worktree add`, and `worktree-remove` runs
  `git worktree remove` and `git branch -d`, from the agent's session. At the
  `Native` isolation level it also runs the repository's approved `post_create`
  and `pre_remove` hooks. Manvi refuses the
  removal today, so where Manvi is installed the worktree and its branch stay.
- **Every write is judged and recorded.** Each of those git commands (and the
  removal and branch delete that undo a worktree whose `post_create` failed)
  goes to the command gate first, through `harness::judge_command`, which writes
  the ledger row before it answers. A rule that fires refuses the operation.
  Reads (`status`, `rev-list`, `check-ignore`, `ls-files`) are not gated, as in
  the app.
- **Removal discards confirmed work.** Claude Code asks the user before it
  removes a worktree that holds uncommitted or untracked files or commits no
  other branch or remote holds, and never sends the hook `discard_changes`.
  So the hook forces such a removal (`git worktree remove --force`, then
  `git branch -D`) and names what it discarded. A check that cannot run keeps
  the worktree. A forced removal does not wait for a `pre_remove` hook that
  failed or that the isolation level keeps from running.
- **Consent and level.** `post_create` and `pre_remove` commands run only when
  the exact hooks file was approved in the Worktrees panel, and only at the
  `Native` isolation level, because Claude Code's request is an agent's.
  Otherwise nothing runs and the hook says why on stderr. When the level kept
  `post_create` from running, the session's start-up brief says it as well.
  When it kept an approved `pre_remove` from running, an unforced removal keeps
  the worktree and its branch, and a person can remove it in the Worktrees
  panel.
- **Untrusted repositories** (owner decision): Waylode runs nothing in them;
  `procguard` admits no child process whose working directory is in an
  untrusted repository. The binary exits 75 untouched, and the plugin's launcher
  runs the plain `git worktree add` Claude Code would have run, with no hooks,
  caches or `.worktreeinclude`. Removal there takes the same road, with the same
  checks done in the launcher; it keeps the branch, so no commit is lost.
- **No path to a worktree that is not ready.** A git failure, a policy
  refusal or the 540 s deadline all exit non-zero with nothing on stdout. A
  `post_create` failure keeps the worktree, as the Worktrees panel does; it is
  recorded in the worktree's git directory and the session's start-up brief
  warns the agent, because Claude Code does not show a successful hook's stderr. A Waylode failure
  before any write exits 75 so plain git can still make the worktree.
- **`.worktreeinclude` can copy secrets.** It copies the files the
  repository's owner listed and ignored, which in practice means `.env`,
  `.env.local`, private keys (`*.pem`, `*.key`) and cloud credential files.
  This is accepted because the copy stays on the same machine, under the same
  user and on the same volume, with the source's permission bits; the copy is
  ignored in the new worktree too (checked with that worktree's own rules), so
  it is no easier to commit than the original; nothing is copied without a
  `.worktreeinclude` naming it; and an agent in the worktree could already read
  the original through the main checkout. Links are never followed on either
  side, existing files are never overwritten, and what is copied is logged by
  path, never by content.

### Stacked Worktree Leases, Agent Bus & Build Cache Boundaries
- **Cross-repository lease & legacy pointer validation**: Canonical `StackedStore` leases (`stack_lease.json` referencing a sealed `0444` `base.sqlite` snapshot and lazy `delta.sqlite`) are accepted only when `resolve_git_common_dir` and `same_registered_repo` prove the linked worktree and `source_repo_root` share the exact canonical Git common directory and contain no `..` traversal components (`codeintel/worktree_overlay.rs`, `codeintel/mod.rs`). Retired `base_store_ref.json` pointers are actively refused fail-closed by `refuse_legacy_base_store_ref` without auto-upgrading, and crafted leases targeting unrelated repositories or arbitrary SQLite databases fail closed.
- **Managed lane directory reservation**: `.gitpulse/worktrees/` is reserved for Waylode-managed task-attempt lanes; manual UI, CLI, and MCP worktree creation inside that directory is refused (`refuse_gitpulse_lane_target`).
- **Bounded, lock-serialized agent coordination bus**: `<git-common-dir>/gitpulse/lanes/` serializes reads and writes under `flock(2)` on `.bus.lock`, rejects absolute and drive-qualified paths, `..` traversal segments, and NUL bytes (`sanitize_claim_paths`), and enforces hard caps on active lanes (64), claimed paths/symbols per lane (128), retained messages (256), message body bytes (16 KiB), and `waylode_worktree_radar` wire size (64 KiB, reporting `truncated: true` when cut).
- **Messages between clones**: `wl a2a export` writes a packet for one other clone and `wl a2a import` reads one. Neither opens a connection. A packet is **not signed and not encrypted**: whoever can write to the channel can write a packet, so use one that only you can write to, such as `ssh`. That is why everything imported is shown as an untrusted agent's. It holds the live agents' public fields, the messages for that host (with the change brief a sender asked for: its branch, head commit and uncommitted files, the symbols, files and tests DevMap says they reach, the commit DevMap's index was built from, and the files other checkouts of this clone also changed, with the branch names of those checkouts; names that look like credentials are left out), receipts, a random host id with the label you set, and digests of the repository's remotes and root commits. Text that matches a known credential pattern is masked, so a secret in a form Waylode does not know is sent as written: look at a packet before you share it. Message ids are not masked, because both hosts match on them: a message whose id looks like a credential is not sent to another host, and such an id is left out of the receipts and out of what a message says it answers. The paths of this machine's checkouts and home folder are written as `.` and `~`, on macOS and Windows in any letter case (in a web address only as the folder itself is spelled), and process ids, the machine's name, transcripts and claims are left out. An agent's id is sent, and unless it chose another one that is `<provider>:<session id>`, so the other host learns the session ids of the agents listed. What an agent writes in a message's text beyond that is sent as written, a path outside those folders included. Import refuses a packet over 4 MiB, of a newer version, from this clone, for another host, of another repository, or stamped more than 5 minutes after this machine's clock. It refuses a message from a name reserved for you, the steward or Waylode, or with hidden characters. It records every message in a replay ledger before it posts it, gives it an id of its own, stores it under `remote_<kind>` (a `note` stays `note`) on a thread of its own, with a `remote` field that says where it is from, and never wakes an idle agent with it. At most 64 unread messages from other hosts are on the bus and 4 in one mailbox. The state is in `<git-common-dir>/gitpulse/lanes/` (`a2a_host.json`, `remote_peers.json` with at most 2 MiB of other hosts' agents, the longest unheard-of host going first, `remote_ledger.json`, `remote_outbox.json`, mode `0600`), and a link in place of one of these files is refused.
- **Refs only Waylode writes**: a guarded agent's shell, and the app's own branch and tag actions, refuse to create, move, push to or delete `refs/gitpulse/*`, `refs/waylode/retired/*` and `refs/waylode/handoffs/*`, because the last two hold the only copy of someone's work. Reading them, and making a branch from one, stay allowed. A handoff snapshot from another clone goes to `refs/waylode/imported/<name>`: `git fetch <remote> refs/waylode/handoffs/<id>:refs/waylode/imported/<id>`. **`git push --mirror` sends all of these to the remote**, the uncommitted work shared with a handoff included; a push of branches, or `--all`, does not.
- **Fetches nobody clicked ask nothing**: the automatic fetch runs with the terminal question off, no askpass program (`core.askPass`, `SSH_ASKPASS`) and OpenSSH in `BatchMode`, so it never opens a credential window. Credential helpers and the ssh agent still answer. With an ssh command that is not OpenSSH, or whose program Waylode cannot tell (`env ... ssh`, a `$(...)`, a `${...}` that holds more than a name), `BatchMode` is left out unless `ssh.variant` is `ssh`; the askpass settings still hold. A fetch you click can still ask.
- **MCP write & Git mutation gates**: Read tools (`readOnlyHint: true`, including `waylode_worktree_inbox` and `waylode_worktree_radar`) never mutate Git or task state. Mutating `waylode_worktree_*` tools (and legacy `gitpulse_worktree_*` aliases) require explicit repository trust (`repository_trust::require`), canonical path containment within the repository's worktree family, and Manvi policy-harness checks (`harness::guard_command`) on Git mutations.
- **Files an agent's command may not write**: where Waylode judges an agent's command, it refuses one that writes `.git/hooks`, `.claude/settings*.json`, the repository's `.mcp.json` and `.codex` folder (outside a repository, `.codex/config.toml` and `.codex/hooks.json`), `.waylode/ci.toml`, `.waylode/hooks.*`, `.waylode/capability-grants.json`, `.gitpulse/ci.toml`, `.gitpulse/hooks.*` or `.devcouncil/harness-grants.json`, by redirection or by one of the file commands it reads, including a copy or move into the folder that would create one and a move that takes one away. In `.waylode`, `.gitpulse`, `.devcouncil`, `.claude` and `.codex`, in Git's hooks folder, and for `.mcp.json`, a target with `*`, `?` or `[` that could name one is refused too; for patterns, the hook files are `hooks.toml` and `hooks.json` and the Claude settings `settings.json` and `settings.local.json`, the files that are read, and a pattern longer than 256 bytes is taken to name one. A command that copies or moves more than 1024 files into folders, or into a folder path longer than 1024 bytes, is refused. The guard reads the command line. It does not judge what a program the command runs writes.
- **Waylode's own settings**: a guarded agent may read, and may not write by a file tool or by the command forms above, the files in Waylode's data folders that say what agents may do: `tools.json`, `isolation-policy.json`, `spend-breakers.json`, `external-sources.json`, `runners.json`, `cloud-vms.json`, `managed/policy.json`, and the `repository-trust-v1`, `worktree-hook-approvals-v1`, `runner-approvals-v1`, `runner-ssh-configs` and `runner-known-hosts` folders. The folders are known by their usual names, including those of the earlier product name, by `WAYLODE_HOME`, the folder variables and `WAYLODE_TOOL_CONFIG`, and through links. It holds outside a repository too. As with the files above, in Claude Code's bypass mode the guard only says what it would have refused, and a session without the guard is not held. This stops the file tools and those command forms from writing these files. It is not a sandbox: deleting or moving the whole data folder is not covered. The guard judges the command, not the programs it starts; isolation, where it is on, is what limits those.
- **Undoing a whole operation is a person's**: `waylode_checkpoint_restore` refuses an operation snapshot (`op_snapshot_ref`), with or without `force`, before it reads or changes anything and whether or not Manvi is installed, because that moves every branch and tag back and deletes the ones made since. A person does it in the app under Graph › HEAD moves. Agents can still list the snapshots and restore a turn checkpoint.
- **What `waylode-rustc` will and will not reuse**: it hands rustc, untouched, build scripts, tests, incremental units, `dylib`/`cdylib`/`staticlib` crates, `--sysroot`, `-Z` and custom target files, nested wrappers and any proc-macro not on its list, which names registry crates at the versions whose source was read. Debug information in a reused artifact can carry the paths of the worktree that first built it. A compiler wrapper from the environment (`CARGO_BUILD_RUSTC_WRAPPER`) or from cargo's configuration for the folder you build in (`build.rustc-wrapper`) is run in its place; one set with `cargo --config`, or configured only for a folder cargo was started in without the shell changing into it, is not seen. A hit re-verifies every `.d` file dependency and `# env-dep:` variable and every blob digest. The cache is a per-user folder (`build-cache` in Waylode's state folder, mode 0700, refused if others may write it). The cache is not a boundary against programs running as you. A proc-macro reached only through another crate's re-export may not be checked. **If the app is moved or removed** while a terminal is open, Rust builds there fail on the missing wrapper (and may for a moment while an update replaces it): open a new terminal, or `unset RUSTC_WRAPPER` in that one.

### Settling conflicts
The switch `land_queue.auto_resolve_conflicts` covers **single merges and restacks** only.
In a repository a person has approved, these work whether it is on or off. An organization's
lock on it stops the first of them as well, not the other two:

- **In a checkout**: `waylode_resolve_conflicts` with `apply: true` and `waylode conflict apply`
  write the files the rules settle and stage them. They commit nothing, take only the revisions
  a preview showed, and ask the file check and the command check for each file. Where Manvi is
  installed it refuses the write, so both only preview. The same holds under an organization's
  lock, and while its policy cannot be applied.
- **Landing a batch, and landing the winner of a race**: conflicts are settled by the same rules,
  the repository's checks run on the result, and the files are named. An agent can land a batch
  with `waylode_worktree_merge_batch`; only a person decides a race.
- **Landing a parked proposal**: `waylode_land_proposals` lands a side, the proposal or the
  caller's own text for each conflicting file, after the repository's checks pass on the result.
  Each file that gets the caller's own text is put to the file check first, as a write of that
  file, and one refusal refuses the whole landing.

On a command line, `waylode proposals` and `waylode-worktree proposals` put every ref they move or
delete to the command check: `land`, `drop` and `sweep`. Where Manvi is installed it refuses them.

### Spend Caps That Stop Agents
- Off until the person turns on **Settings → Agents → Stop agents at these caps** (`enforce` in `spend-breakers.json`); a file saved before that switch existed, or one that cannot be parsed, never turns it on.
- On, `insights/spend.rs` is asked before an agent run is prepared, before a follow-up to a managed run or a requested terminal agent, and by the `command-gate` and `collision-guard` hooks. A reached cap refuses (`spend_breaker_tripped`), also in bypass mode. Caps that are not valid, or a usage ledger that cannot be read, refuse too (`spend_breaker_unreadable`) and name the way out. A settings file that cannot be read applies no limit. A repository nobody trusted is let through with a notice.
- While on, the app process reads agents' usage into the ledger once a minute (`insights/spend_refresh.rs`), whatever its windows are doing: for each trusted repository that is open in the app, or that a terminal, a live Manvi thread on this computer or an agent process seen by the host-load scan is in. It does not run while the app is closed.
- It is a brake, not a budget: costs are list-price estimates from usage already read into the ledger, a session started without Waylode's hooks is stopped only at a launch or follow-up, and read-only tools are not held.
- While on, and only when Claude is Manvi's model, `manvi serve` is started with the caps (`MANVI_BUDGET_DAILY_USD`, `MANVI_BUDGET_RUN_USD`, `MANVI_BUDGET_LEDGER`). A lower limit set in the shell stays. Whether Manvi holds to them is Manvi's own doing, and an older one may ignore them; its count is separate from Waylode's.

### Process Signal Guard (Linux & macOS Models)
- The signal guard protects Waylode, `waylode-ptyd`, and child agent sessions from accidental mass-termination by external tools (e.g. `pkill`, `killall`, `pgrep`, `pidof`).
- **Linux Tool Modeling**: On Linux, the signal guard directly models `procps pkill`/`pgrep`, `psmisc killall`, and `sysvinit pidof` (`ft-06723bb7`, `d9954240`, `1ba087a0`).
  - Matches process names against both `comm` and `argv[0]`'s basename (union with macOS reading).
  - Inspects real, effective, and saved UIDs from `/proc/<pid>/status` and applies exact `kill(2)` permission checks.
  - Correctly counts ancestors for `procps pkill`.
  - Non-effect classes (multiple patterns, `-h`/`-V`, `killall -l`, signal 0) pass silently without signaling.
  - Any unmodelled `psmisc killall` option escalates to an explicit user confirmation prompt rather than permitting unverified termination.

### Darwin Background Band Pre-Exec Isolation
- Background-class processes (such as background Git commands and watcher index builders) enter Darwin's background QoS scheduling band (`PRIO_DARWIN_PROCESS`) in the child process *before* `exec` via a `pre_exec` hook (`procguard::spawn_background`, `ft-b597add5`).
- This eliminates the race window in post-spawn parent demotion where rapidly execing binaries (`sh -c`, `git` wrappers) created new tasks before demotion arrived.
- If a background child fails to enter the band (such as under sandbox policies that deny `system-sched`), the spawn fails explicitly with a tagged errno ("could not enter the background band: <errno>") rather than silently running at normal priority.

### Hook Notify Transport & Durable Drop Records
- Agent hook notifications (`waylode-hook`) communicate over a private, non-blocking Unix domain socket with strict deadlines (300 ms for `SessionEnd`, 1.5 s for other events).
- The socket is private to your user and is not a boundary against your own programs; isolation is.
- If a reply deadline expires or the bridge closes without responding, the hook appends a durable drop record (`{"v":1,"at":<unix_ms>,"event":...,"session":...}`) to `<socket>.drops` beside the socket (`ft-6d8ff969`, `ft-878db72b`).
- Records are tightened to `0600` best-effort through the file handle (`fchmod`), never as a blocking precondition.
- Single-owner rotation renames `.drops` to `.prev` when exceeding 32 KiB, halting appending at 64 KiB.
- The reader uses `.prev`'s `ctime` as an immutable rotation clock to allow lower-bound warning notes in Settings to expire after 7 days.
- When Unix domain sockets are unavailable (such as on Windows), `notify` reports `unsupported` once per invocation and exits 0 cleanly.

### CI & Release Pipeline Integrity
- **Release Bundle Verification**: `release.yml` and `scripts/check-release-assets.mjs` download installer packages by asset ID and inspect archive contents across platforms (arm64 Mach-O in macOS archives, ELF in Debian packages, and PE binaries extracted via 7z in Windows MSIs/NSIS installers) to ensure every declared `[[bin]]` from `Cargo.toml` exists.
- **Workflow Pipeline Safety**: `check-workflows.mjs` enforces the `no-pipe-to-shell` rule, rejecting any workflow that pipes downloaded scripts directly into a shell. Actionlint installation is pinned by SHA-256 release tarball checksums.

### Fuzzing
- `src-tauri/crates/waylode-protocol/fuzz` holds six [cargo-fuzz](https://rust-fuzz.github.io/book/cargo-fuzz.html) (libFuzzer) targets for the bytes that cross the trust boundary between a phone, the relay and the desktop: `wire_decode` (every `wire.rs` type decoded from bytes, with an encode/decode round trip), `noise_responder` (a Noise IK responder reading an attacker-chosen first message; a failed handshake stays failed), `tunnel_decrypt` (a real handshake, then arbitrary, tampered, replayed and reordered frames against the replay window), `canonical` (canonical JSON and signing-byte construction; canonical output must be a fixed point), `verify_signed` (the approval and steering verifiers on near-valid documents; nothing but the signed document may verify) and `preview_relay` (sealed wake-push previews and relay request signatures).
- The crate has its own `[workspace]` and `Cargo.lock`, so `libfuzzer-sys` is not in the shipped build or in `cargo deny`'s graph. It needs a nightly toolchain and `cargo install cargo-fuzz --locked`; run one target with `cd src-tauri/crates/waylode-protocol && cargo +nightly fuzz run <target> -- -max_total_time=60 -rss_limit_mb=2048`.
- `.github/workflows/fuzz.yml` runs each target for five minutes every week and on demand, and for ten seconds on a pull request that touches the crate. A crash uploads its input as a `fuzz-crash-<target>` artifact. Fix the code at its owner and keep the input as a regression test in the crate's normal tests (stable toolchain); the first run found that `serde_json` without `float_roundtrip` parsed `2e-60` one ulp high, so canonical bytes differed from the validated literal.

### Strongly Typed IPC Errors
- Command runners propagate errors as strongly typed `CommandError` instances directly to the command edge across Tauri IPC (`2bac9304`).
- This eliminates the legacy thread-local error store (`take_last_error`), preventing ambient error state from leaking across concurrent command invocations or worker threads.

### Opt-In Release Checks
- Automatic application release checks are off by default; Waylode does not
  automatically install application updates.
- When explicitly enabled under **Settings → Updates**, and on **Check now**, Waylode
  makes one HTTPS `GET` for the signed manifest of its update channel:
  `https://github.com/bharathvbcr/WayLode/releases/download/update-channels/<channel>.json`,
  at most once a day for the automatic check. Its signature is verified against
  the public keys built into the app. An enterprise `policy.json` can move this to
  its own HTTPS address (`custom_update_base_url`) or turn it off (`updates_disabled`).
  It can also lock some settings; see [Organization policy](ORGANIZATION_POLICY.md).
- On the open-source channels (`oss-stable`, `oss-beta`) the request carries no
  token, account, repository path, install ID or hardware telemetry. GitHub sees
  what any download shows it: your IP address, the time, and the file asked for.
  **Include beta releases** chooses between the stable and beta manifest, so that
  choice is visible in the address.
- The app's release check only notifies, with a link to GitHub releases. A payload is
  downloaded only when an update is applied (`wl update apply`, or the app's updater
  commands), over HTTPS from this project's GitHub releases, the enterprise address
  or, on a Labs channel, the entitlement broker. Only the headless Linux suite is
  updated in place; every other install is refused before a download. That request carries no token
  either. The payload's SHA-256 and signature are verified before it is staged.
- **When `wayloded --listen` is running, it makes the swap.** `wl update apply` hands it
  the staged update over its private socket (never over `--serve-stdio`). It checks the
  policy, paths, digest and signature again (the minisign signature, or the signed
  `suite-lock.json` that pins the archive, with `cosign`), never goes back to an older
  version, waits for running requests, and refuses while
  builds, agents, campaigns or Git writes run. `--force` skips only that last refusal. It
  then restarts as the new version; if it does not answer as that version, the previous
  binaries are put back. A daemon too old for this is replaced only with `--force`.
- **The one case where a token is sent: a Labs channel.** It needs both
  `WAYLODE_UPDATER_BROKER_URL` (an HTTPS address) and `WAYLODE_ACCOUNT_SESSION_TOKEN`
  set in the app's environment; with either missing, no token is sent. The account
  session token then goes, as a bearer token, to that broker address and nowhere
  else: a redirect to another host does not carry it. It is sent
  - to `/v1/entitlement`, when you choose a Labs channel, when an updater check asks
    for a Labs channel or runs while the install is on one (including a check for
    an open-source channel, because a revoked entitlement is what lets the install
    go back), and before a Labs payload is downloaded;
  - to `/v1/updates/channels/<labs channel>.json`, for the Labs manifest, unless an
    enterprise update address is set.

  Choosing an open-source channel, checking while on one, and downloading an
  open-source payload send the broker nothing. When policy disables updates, or the
  policy file fails validation, nothing is sent on any channel. The daily check
  above and `wl update` never send the token.
- An administrator's `policy.json` is read from `/Library/Application Support/Waylode/managed`
  on macOS, `/etc/waylode` on Linux and `Waylode\managed` in the machine's `ProgramData`
  folder on Windows. The file, its folder and the folder above must belong to an administrator
  and be writable by no one else. On Windows a new folder in `ProgramData` normally lets every
  user add files: turn off inheritance on `Waylode` and give `Users` read access only.
  A file there that does not belong to an administrator is ignored, so a user cannot refuse
  the policy for everyone on the machine.
- `locked_tool_config` in that file holds settings in the form `tools.json` has. They are in
  force over the person's own, and `tools.json` keeps the person's values. While the policy
  is refused, or a locked value cannot be applied, the settings cannot be read, safe defaults
  apply, and every MCP tool a family can switch off is refused.
- Optional-tool setup is a separate, explicitly requested install/update workflow.

### Stored Keys, Archives, Opened Files and Temporary Directories
- **Claude API key.** The key is an app-owned login-Keychain item
  (`src-tauri/src/harness/claude_key.rs`, service
  `dev.vbcr.waylode.anthropic-api-key.app`), created and read in-process
  through `Security.framework` (`src-tauri/src/secitem.rs`), never through
  `/usr/bin/security`. Its access list therefore trusts only the signed
  Waylode app: another process asking for it meets the Keychain's own prompt,
  where an item made by `security` would trust that tool and let any process
  of the same user read the key silently. Items an older build wrote with
  `security` are read once, copied into the app-owned item, and deleted only
  after the copy reads back.
  Only the app may use the key. `Keychain::system()` is the one constructor,
  and it refuses, before any Keychain or `security` call, a process that has
  not declared itself the app (`declare_key_owner()`, called from `run()` and
  held there by a contract test). The headless binaries (`waylode-mcp`,
  `wayloded`, `waylode-hook`, `waylode-ptyd`) never declare it, so they never
  read the key: a Claude selection started from them uses the
  `~/.anthropic-accounts` registry, or fails with a message saying so, and a
  status probe there reports an error rather than "no key saved".
  Seatbelt-wrapped Contained lanes (grok and raw shells on macOS) also cannot
  reach the Keychain daemon, because their profile denies it (see *Terminal &
  Process Isolation*).
  **On a Linux desktop** the key goes into the desktop's keyring instead
  (GNOME Keyring or KWallet, through `secret-tool`;
  `src-tauri/src/secret_tool.rs`), and only when a person saves one. This is a
  weaker place: an unlocked keyring gives the key to any process of the same
  user without asking, an agent at the Native level included. The Manvi pane
  says so beside the button. The key goes to `secret-tool` on stdin, never in
  its arguments. A status check never asks to unlock the keyring, and an answer
  Waylode doesn't recognise is shown as an error rather than "no key saved".
  Reading the key, when Manvi starts or its credential is first checked, can
  raise the keyring's own unlock prompt. A provisioned headless source still
  wins, the headless binaries never reach the keyring, and `claude setup-token`
  tokens are not kept there. Windows stores no Claude key.
  The key does not travel in Manvi's environment. Waylode writes one JSON
  object (`{"ANTHROPIC_API_KEY": ...}`, at most 16 KiB) into a pipe, closes the
  write end, and gives `manvi serve` the read end as descriptor 3, named by the
  non-secret `MANVI_CREDENTIAL_FD` (credential fd v1, `harness/sidecar.rs`
  `attach_claude_key`, `procguard::pipe_holding` / `inherit_fd_at`). Both ends
  are close-on-exec, made so under the inheritance lock every spawn takes, so no
  other child Waylode starts inherits it; the parent's copy is closed once the
  spawn returns. A Manvi that does not report `accepts_credential_fd` is
  refused the key, and on Windows the saved key is refused outright. Reason: on
  macOS a Contained lane can read other same-user processes' environment
  through `sysctl KERN_PROCARGS2` (verified 2026-12-01; Seatbelt
  `sysctl-read` / `process-info` denies do not stop it), so a key in the
  environment of `manvi serve` was readable from inside a lane. Linux bwrap
  lanes have their own PID namespace.
  Residuals: while a Claude-selected `manvi serve` runs it holds the key in
  memory; Waylode starts it only after Manvi promises (`manvi version
  --json`) to withhold that variable from the programs it starts, but the
  promise is Manvi's, not enforced here. Ad-hoc development builds (`tauri
  dev`, a cargo-installed binary) are signed differently on every rebuild, so
  the Keychain prompts again, or the key must be saved again, after each one.
  `is_safe_relative_path`, which refuses `:` (drive prefixes such as `C:/x` and
  `C:x`, for which Windows `Path::join` discards the base, and alternate data
  streams), backslashes, NUL, empty, `.` and `..` segments, and any
  non-`Normal` path component. The extractor also checks that each joined
  target stays under the staging directory before it writes.
- **Prebuilt tool archives.** Locating the binary in an unpacked release never
  follows a link, and a symlinked binary is refused.
- **Opening a repository file with the OS.** `cmd_open_worktree_path` asks
  first for a file the OS would run rather than show. On Windows that is any
  extension not on a short viewer allow-list (text, source, images, PDF), with
  trailing dots and spaces trimmed as Windows does, because a deny-list there
  misses script hosts such as `.js`, `.cpl`, `.msc` and `.chm`.
- **Clone URLs.** `validate_clone_url` and inert admission share one
  classifier, `repository_trust::url_shape`: only schemes Git speaks itself,
  scp-like `host:path` and local paths are accepted, so neither a
  `<scheme>::` pseudo-transport nor an unknown `scheme://` (which runs
  `git-remote-<scheme>`) is cloned. Merge-and-teardown validates the lane's
  branch name as it does the target's.
- **Temporary directories.** State kept under the system temporary directory
  (Firebase CLI debug logs, hook notice markers) lives in a directory named
  for the uid, created `0700`, and refused if it is a symlink, owned by another
  user or open to group or other. If the Firebase log root is refused, the
  refusal is logged and the CLI's debug log goes to a fresh directory made with
  a random name and mode `0700` under the temporary directory, removed after
  the run; only if that cannot be made does the CLI run without
  `FIREBASE_DEBUG_PATH`, writing `firebase-debug.log` into its working
  directory.
- **Child agent prompts** are data, so the argv that carries one ends option
  parsing first: `--` before the prompt for Claude Code, Grok and Codex (for
  Codex it also keeps a prompt such as `resume` from being read as a
  subcommand), and the value of `--prompt-interactive` for Antigravity. Manvi's
  CLI reads its first argument as a subcommand and takes no opening prompt, so
  a prompt for a `manvi` launch is refused. Any other launcher refuses a
  prompt that starts with `-`.
- **Forwarded frontend logs** are redacted before they are length-bounded, so
  a token cannot be split across the truncation marker into halves no
  detector matches.
- **Relay handshake (not yet wired into a running daemon).** A msg1 digest
  enters the replay guard only after the Noise read authenticates it, so junk
  frames cannot evict genuine entries; a frame whose `stream_id` carries no
  parseable host epoch is refused; org policy bundles are verified with strict
  Ed25519.

### Installing Other Tools From Setup
- The setup wizard can install a program it did not find (`tool_install/runtime_catalog.rs`). The page sends
  only which one. The command is a constant of the app, run without a shell, from a temporary folder, for at
  most 10 minutes, and one install runs at a time.
- Before anything starts, a system dialog shows the exact command with the program's full path and says whether
  it downloads from Homebrew, npm or Apple. The page cannot answer that dialog.
- Only `brew install`, `npm install -g` and `xcode-select --install` can be started. Waylode never runs `sudo`,
  `winget` or the `rustup` script: it shows those commands to be copied.
- Like the same command in a terminal, `brew` and `npm` run the package's own install code with the user's
  permissions.

### Webview Content Security Policy (CSP)
The webview operates under a strict CSP configured in `src-tauri/tauri.conf.json`:
- `default-src 'self'`
- `connect-src 'self' ipc: http://ipc.localhost`
- `img-src 'self' data: blob: https:` — pictures, and only pictures, may load
  from an https origin, but none loads unasked. Rendered Markdown withholds
  every remote picture (`data-withheld-src`) until the reader clicks it, and
  the HTML file preview injects its own `img-src data: blob:` policy, so a
  repository file cannot act as a tracking pixel. The automatic exceptions are
  GitHub avatars from `avatars.githubusercontent.com`, only when that setting
  is on. A fetched picture reveals the viewer's IP address and the time to that
  host; rendered `<img>` elements carry `referrerpolicy="no-referrer"`,
  and plain-http pictures are not fetched. No directive other than `img-src`
  admits an `https:` source or a wildcard (`scripts/dev-port.test.ts` holds the
  CSP to exactly this).
- `script-src 'self'` — remote scripts, inline scripts and `eval` are disallowed.
- `style-src 'self' 'unsafe-inline'` — stylesheets load only from the app itself;
  inline styles are allowed.
  This is the only directive that permits inline content, and it still admits
  no remote stylesheet. `dangerousDisableAssetCspModification: ["style-src"]`
  keeps Tauri from adding a nonce for the inline `<style>` blocks of
  `index.html` to this directive: a nonce makes the webview ignore
  `'unsafe-inline'`, which in release builds refused every style added at run
  time (a mod's CSS) and every inline style of
  the sandboxed HTML preview, whose `srcdoc` inherits the app's policy.
  `script-src` is not exempted and stays under Tauri's control
  (`scripts/dev-port.test.ts` holds both).
- `font-src 'self' data:`, `base-uri 'none'` and `object-src 'none'` — no remote
  fonts, no `<base>` rewriting of relative URLs, and no plugin embeds.
- The development policy (`devCsp`) adds only the local Vite server's `http` and
  `ws` origins on loopback; release builds never carry them.

Rendered repository Markdown is untrusted content in the app's own document.
MarkDev's renderer escapes raw HTML and refuses active URL schemes; Waylode
then namespaces every rendered id, replaces any picture that would resolve
against the app's own origin, and handles every link itself — the webview
never follows one (`src/lib/files/markdownLinks.ts`, guarded by
`harness/markdown.html`). Markdown parsing enables `ENABLE_WIKILINKS`, so the lockfile pins `pulldown-cmark`
0.13.6, which carries the fixes for `RUSTSEC-2026-0414` (exponential event
duplication from malformed wikilinks such as `[[a|]]`) and `RUSTSEC-2026-0433`
(quadratic parsing of nested `![[`); `cargo deny check advisories` fails if the
lockfile ever resolves an older 0.13 release. Pictures beside a note are read only from inside its
repository, through the same containment check as `cmd_get_file_blob`.

### Policy Console: A Local Page That Changes Nothing

**Open more controls in browser** and `wl policy console` start a small web server
(`src-tauri/src/enterprise_console.rs`) for the [organization policy](ORGANIZATION_POLICY.md)
page. Nothing listens until someone opens it.

- It binds `127.0.0.1` on a port the system picks, and stops after 30 minutes without use.
- It has no request that changes anything. It answers with the policy status, a check of
  a policy it is sent, and the isolation logs.
- The address holds a random code after `#`. It works once and for two minutes; the page
  trades it for a random token it sends in a header. There are no cookies.
- Launching a browser can put the address on a command line, which other accounts on a
  Linux machine can read. There, a code opened from the app is refused from a client of
  another account (`/proc/net/tcp`; not checked if that cannot be read). On macOS the app
  opens the address without a command line.
- A `Host` header other than its own address is refused (DNS rebinding), and so is an
  `Origin` of another site.
- The page loads only its own files (`default-src 'none'`), cannot be framed, and shows
  log entries as text, because a sandboxed program chose what is in them.
- It is not a boundary against your own programs: one running as you, outside a
  sandbox, can already read these files.

Binary files opened in the asset viewer are untrusted too. Rust reads their
headers (`src-tauri/src/asset`) through a reader that caps one read at 4 MiB, an
inspection at 16 MiB and 20,000 reads, and refuses a texture or a 3D model by its stated
size before allocating it. Text found inside a file (tags, titles, entry names) is
stripped of control and direction-changing characters and shown as text.
`cmd_read_asset_bytes` passes the same containment check, hands out only files
the viewer can play or draw, up to 64 MiB, and the page gives them to an
`<audio>`, `<video>`, `<img>` or `FontFace` under a MIME type chosen by Waylode,
never one read from the file. Nothing in an archive is extracted.

### Browser Sessions: Pages With No Route to Waylode

A Browser session in the terminal dock (macOS) shows a web page
in a native webview laid over the tab (`src-tauri/src/browser`). That brings
web content into the process that holds git and the terminals, so the webview
is built to have no way back in:

- **No IPC bridge.** It is built with wry directly, not as a Tauri webview.
  Tauri gives every webview it manages the invoke script, the `ipc` message
  handler and the `ipc://` scheme, and its capability check matches the
  *window* as well as the webview, so a Tauri child of the main window would
  inherit every command grant; in a dev build `devUrl` (`localhost:5173`) is
  also treated as the app's own origin. The browser webview gets no IPC
  handler, no custom scheme and no injected script.
  `src-tauri/tests/browser_pane_isolation.rs` checks, against Tauri's own
  webview in the same window as a control, that a page on the `devUrl` origin
  and on another origin finds no `__TAURI_INTERNALS__`, no `window.ipc`, no
  `ipc` handler, and cannot `fetch("ipc://…")`; giving the pane an IPC handler
  turns it red.
- **Web addresses only, and optionally loopback only.** By default any
  `http`/`https` page loads; files, app schemes and script URLs never do.
  **Settings → Terminal → Browser → Only open local addresses**
  (`browser.local_only` in `tools.json`) limits pages to `localhost`,
  `127.0.0.0/8` and `::1` (and `about:blank`). A `browser` block or a
  `tools.json` that cannot be read counts as limited. The rule is applied to
  every frame's navigations, so the limit refuses a remote iframe too, and a
  refusal is shown in the session. Subresource requests (`fetch`, images) are
  not navigations and are not filtered, so the limit is not a network filter. A
  website can also send requests to servers on this machine or network, as it
  can in any browser, subject to WebKit's cross-origin rules.
- **No camera or microphone.** The webview refuses every capture request; wry
  grants them when no handler is installed.
- **Location.** Waylode's own code asks for none; the location text in
  `Info.plist` is for reading the Wi-Fi network name in Keep Awake's hotspot
  failover. The pane installs no handler for a page's location request, and
  what a page gets in the installed app is not yet checked.
- **Plain `http` in web content.** `Info.plist` sets
  `NSAllowsArbitraryLoadsInWebContent` so `http://` websites load. It covers web
  views only; Waylode's own page stays under its content security policy.
- **Its own storage.** Each session uses a non-persistent data store, so a page
  on the app's own dev origin cannot read Waylode's localStorage or cookies,
  and the page writes nothing to disk. Waylode keeps the last address opened for
  the address bar, and a split tab's address for restoring it, without a
  website's sign-in, query or fragment. A local address (`localhost`,
  `127.0.0.0/8`, `[::1]`) is stored whole, a token in it included. A split tab
  also keeps the page's title.
- **Lookups and connections.** Before a load, Waylode checks that something
  answers: for a website, one name lookup and up to four connection attempts,
  whether or not the page then loads. An address can carry data to the site it
  names, and looking its name up tells the resolver that name.
- **At most 8 sessions**, and every session is closed when the main page
  reloads (both tested). New-window requests are denied and no download
  handler is installed, so wry cancels downloads; both are configuration
  (`browser/pane.rs`), not yet exercised by a test.
- **Page text is data.** The URL and title a page reports are capped in the
  backend, and the title goes through the tab-title sanitizer.
- **Picked page text goes to agents only.** It is typed, unsubmitted, into a
  tab started as Claude, Codex, Grok, Antigravity or Manvi, never into a plain
  shell or a tab whose launcher is unknown, and never attaches a file there. The
  decision goes by what the tab was started as. A tab you chose to receive sends
  is not swapped for another, also once it has ended: the send is refused and
  you choose. Waylode starts an agent's CLI
  with no shell waiting behind it, so the tab ends when the CLI does.
- **Agents can open, not drive.** `waylode_browser_open` (legacy alias `gitpulse_browser_open`) lets an agent ask the
  running app to open a session. It refuses an untrusted repository and any
  URL that is not loopback, whatever the setting above says, and reaches the app
  only through the single-instance mailbox, which accepts this user's processes
  alone (peer uid checked) and validates the request again (absolute repository,
  loopback URL). The limit is on the address an agent opens. A page on this
  computer can still lead to a website, unless the setting above limits browser
  sessions to local addresses. The app comes to the front to show it. There is no tool to read the page, run script
  in it, navigate it elsewhere or close it; that wider control (board card M2)
  is not approved.

Once the page has keyboard focus it receives keystrokes, as any browser does;
nothing typed there reaches Waylode.

### Remote Runners: Signing In to a Host

**Sign in…** on a runner's row opens ssh in a terminal tab, and you answer the host's prompts there. ssh keeps that
connection open so the calls after it need no new sign-in.

- **How long:** it can be reused for up to 10 minutes after its last use, and stays open while a session uses it.
- **Who can use it:** your user account. Its socket is in a folder that must belong to you and be closed to every
  other account; otherwise no connection is shared and no sign-in tab is opened.
- **Ending it:** **End sign-in** on the same row closes the connection at once. Sessions that use it disconnect, and
  their agents keep running on the host. The next sign-in asks again.
- **What it carries:** host keys are checked as strictly as for every other call, and no agent, port or X11 is
  forwarded.

### Remote Runners: The Mac Sign-In Token

A remote runner can use the Mac's Claude sign-in, per approved host, behind a switch that is off by default.
Turning it on is a grant and asks in a native dialog.

- **Where the token lives:** `claude setup-token` produces it and it is saved as an app-owned login-Keychain item
  (`src-tauri/src/harness/claude_key.rs`, service `dev.vbcr.waylode.claude-setup-token.app`), created and read
  in-process through `Security.framework` (`src-tauri/src/secitem.rs`), never through `/usr/bin/security`, the same
  way as the Claude API key (see *Stored Keys, Archives, Opened Files and Temporary Directories*). Its access list
  trusts only the signed Waylode app, so another process asking for it meets the Keychain's own prompt, and only the
  app may use it (`Keychain::system()` refuses a process that has not called `declare_key_owner()`). A token an
  older build saved in the `security`-made item `dev.vbcr.waylode.claude-setup-token` is read once through
  `security`, copied into the app-owned item, and that item deleted only after the copy reads back. Storage is
  unchanged by the switch.
- **How it travels:** once, through a pipe to the agent Waylode starts on that host, never on a command line and
  never in a file. Waylode's own Rust buffers for it are wiped on a best-effort basis; the page, the IPC argument and
  the pipe of that one-time `security` read of an older item are not.
- **What it does not do:** it is not hidden from the host. Other processes running as that user, or a compromised
  host, can take it. Claude Code can strip it from the commands the agent runs (its subprocess scrub, one layer and
  not a guarantee), so a start is refused when the host's Claude Code is older than the version that has the scrub or
  its version is unknown. A runner session goes by the version the runner check recorded; a chat thread's start also
  asks the `claude` that is about to run on the host, before it takes the token. The token lasts a year and the
  provider documents no way to revoke it.
- **Several accounts:** besides the unnamed token, tokens can be saved under names (lowercase letters, digits and
  `-`, at most 32 accounts), each its own app-owned Keychain item (`dev.vbcr.waylode.claude-setup-token.app.<name>`), created and read
  in-process like the unnamed one and never through `security` (no older `security`-made item ever held a named one).
  Only the names are listed outside the Keychain, in `runner-signin-accounts.json` (mode 0600) in Waylode's settings
  folder, created through a temporary file opened `O_EXCL` under an unpredictable name and changed only while an
  advisory lock beside it is held. Each approved host hands over the account picked beside its switch; turning the
  switch on or moving it to another account asks in the native dialog. A start may pick another saved account, and
  that widens what reaches the host: an account none of the host's holding approvals names is a new grant, so the
  native dialog asks every time (a page, a popout window included, cannot answer it), and only the accounts the
  host was confirmed for are used without a question. A host approved at host level and for a folder with
  different accounts is not guessed between: a start with no account picked is refused. Picking an account for one
  start never turns the switch on: on a host that is off, or whose approval no longer holds, that start is refused.
  A host set to an account whose token is gone is refused, never given another account's token.

### Remote Control & Mobile Transport Hardening (`main`)

Waylode Primary (`main`) includes an opt-in remote mobile control plane that is **off by default** and has zero Waylode-operated backend servers:

- **Mandatory Noise `IK` E2EE + Ed25519 signing:** `apps/mobile/src/client/noiseRelayTransport.ts` and `@waylode/core` (`ControlPlaneClient`) wrap all relay frames in `Noise_IK_25519_ChaChaPoly_SHA256` (`noise_ik_gptf_v1`, `GPTF` v1) ciphertext and sign every relay HTTP/WebSocket request with per-device Ed25519 headers (`X-GitPulse-Device`, `X-GitPulse-Timestamp`, `X-GitPulse-Signature`). There is no plaintext WebSocket transport fallback on remote relays.
- **Stream binding (`src-tauri/crates/waylode-protocol`):** the Noise prologue binds every tunnel to `<host_id>:<host_epoch>`, and each frame number is accepted once. The phone also refuses an outer frame whose stream or sender is not the paired host's. Waylode Primary contains no desktop relay host: `wayloded --relay` refuses to start.
- **Manvi chat from a phone is off by default and checked on the host:** `mavi_chat_enabled` in `remote-control.json` is separate from `remote_control_enabled`, and has no effect in Waylode Primary, whose edition has no remote control. `MaviChatGate` (`src-tauri/src/remote/mavi_chat.rs`) refuses every chat request and withholds every transcript, summary and diff while it is off. While it is on, a phone can start and write to threads only in `inspect`, `ask` and `plan`, and an answer to a permission request may be applied only after its P-256 signature was verified for that request's input. Transcript lines and diffs are redacted by the desktop before they are kept, and streaming fragments, which are not redacted one by one, are never sent. No relay host calls the gate yet. The text of a message a phone sends is authenticated by the tunnel, not signed on its own.
- **Revocation cannot be rolled back by the relay while the app runs:** the phone passes the newest revocation list version it has verified to native code, which refuses an older one. The mark is not yet stored, so it starts again from zero when the app restarts.
- **Loopback-Only Cleartext URL Guard:** Both desktop remote clients and mobile/core relay clients enforce `https://` / `wss://` for any non-loopback host, admitting cleartext `http://` / `ws://` strictly for local loopback testing (`127.0.0.1`, `localhost`, `[::1]`).
- **Two-Key Mobile Hardware Isolation (Planned / Unshipped Native Binding):** The design places non-exportable P-256 hardware approval/steering keys in iOS Secure Enclave / Android StrongBox requiring biometric verification, and Ed25519/X25519 identity keys in native Keychain/Keystore behind `src-tauri/crates/waylode-protocol`. Native UniFFI/JNI bindings and `wayloded --relay` runtime wiring remain unshipped and gated off in the current build (the mobile app tests run against JS transport/keystore mocks). See [apps/mobile/README.md](../apps/mobile/README.md).

---

## 2. Reporting a Vulnerability

Do **not** report a security vulnerability in a public issue, pull request or
discussion. Report it privately through GitHub's private vulnerability reporting:

👉 **[Open a private Security Advisory](https://github.com/bharathvbcr/GitPulse/security/advisories/new)**

This is the only reporting channel. Waylode does not publish a security email
address. Include the version (or commit), the platform, what you expected, what
happened, and the smallest steps that reproduce it. If you cannot use GitHub's
form, say so in a private message to the maintainer, [@bharathvbcr](https://github.com/bharathvbcr),
through the contact options on their GitHub profile. Do not put details in the
message; ask for a private channel.

### Supported versions

Security fixes are made against the **latest published release** (the newest
tag on the [Releases page](https://github.com/bharathvbcr/GitPulse/releases),
beta or stable) and against `main`. Older releases are not patched; the fix is
to update to the latest release. The opt-in release check (see *Opt-In Release
Checks* above) announces a new version once its checksums are published.

### What to expect

Waylode is maintained by one person, so these are targets, not guarantees:

- **Acknowledgement** within 5 business days of your report.
- **Assessment** (accepted, needs more information, or not a vulnerability) within
  14 days of the acknowledgement, with the reason.
- **Fix and disclosure.** For a confirmed issue, the maintainer works with you on
  a fix and a disclosure date, and publishes the advisory (with a CVE where one
  applies) when a patched release is available. Please give a reasonable window,
  by default up to 90 days from the report, before disclosing details yourself.
  You are credited in the advisory unless you ask not to be.

Reports about the trust model described in this document (a way to run commands
or write files without the repository trust, policy gate or confirmation the
document promises) are in scope. Findings that need a machine you already
control, or that only restate an accepted limit documented here, are usually not.

## 3. Dependency Advisory Status

The September 2026 GTK migration replaced the old `glib 0.18.5` dependency
with `glib 0.22.9`; the previous unresolved RUSTSEC-2024-0429 note no longer
matches the lockfile. The maintained GTK consumer patches and their validation
are documented in [Dependency Health](DEPENDENCY_HEALTH.md).

On 2026-11-30, `cargo deny check advisories` for `src-tauri` passes with one
new reasoned exception, RUSTSEC-2026-0620 (curve25519-dalek AVX-512 backend):
release builds use the stable toolchain and set no AVX-512 cfg or target
feature, so that backend is not compiled, and the 4.1.3 copy under `snow` uses
only x-only X25519, which the advisory exempts (see `src-tauri/deny.toml`).
On 2026-12-03, once the fixed 5.1.0 cleared the publish cooldown, the 5.x copy
(under `ed25519-dalek` 3 and `x25519-dalek` 3) moved to it in every lockfile
that carries it; the exception then covered only `snow`'s 4.1.3, for which no
fixed 4.x release exists. On 2026-12-04 `snow` moved to 0.10.3, which depends on
curve25519-dalek 5.1, so 4.1.3 left every lockfile and the exception was removed.
`cookie` moved to 0.18.3 and its exception was removed. In `apps/mobile`,
`overrides` pin `zod` to `^4.6.7`, `minimatch@^10` dependents to `11.0.25`
(GHSA-p9q2-3w37-w9wr, first release with all fixes),
`cross-spawn@^7` to `7.1.1` (GHSA-ghv9-86vm-4v8m, patched since 7.1.0) and
`glob@^13` to `14.0.6` (GHSA-qxr8-q827-836c; no 13.x release is patched, and the
Expo tooling only calls `glob`, `globSync` and `glob.sync`, which 14.x keeps;
`glob@7` stays below the affected range);
`decode-uri-component` (GHSA-qr28-fpjm-wq7f, GHSA-vcc3-ghjq-m6fr) no longer resolves
in `apps/mobile`: Expo SDK 58's `expo-router` dropped `query-string`, so the bun patch
that ported the 0.5.1 decoder to CommonJS (it was needed while `query-string@7` required
the unpatched 0.2.2) was removed with its `patchedDependencies` entry. The same SDK moved
`@expo/config-plugins` to `tinyglobby` and dropped `zod`, so `glob` and `zod` no longer
resolve either; their overrides stay as floors should either return, and
`apps/mobile/__tests__/dependency-advisories.test.ts` asserts all of this on the lockfile
(`bun audit` in `apps/mobile` reports no vulnerabilities).

On 2026-12-01, RUSTSEC-2026-0626 (`snow` restores its symmetric state but not
its cipher key after a bad handshake message) is handled in Waylode's own code:
`waylode-protocol`'s `NoiseHandshake` refuses every message after its first
failure, so no handshake state processes a message after a tampered one. On
2026-12-04, past the publish cooldown, `snow` moved to 0.10.3 in all four
lockfiles that carry it and the `deny.toml` exception was removed;
`scripts/advisory-lockfile-contract.test.ts` fails if any of them returns below
0.10.3 or to curve25519-dalek 4.

OpenSSF Scorecard's Vulnerabilities check runs OSV-Scanner over each lockfile and
reads neither `deny.toml` nor `audit.toml`; it honours only an `osv-scanner.toml`
in the lockfile's own directory. The reasoned Rust exceptions above are
therefore repeated, with their reasons, in `src-tauri/osv-scanner.toml` and
`crates/waylode-worktree/osv-scanner.toml`. `apps/mobile/bun.lock` has no OSV
exception: `decode-uri-component`, the only package its ignores covered, no
longer resolves there, so `apps/mobile/osv-scanner.toml` was removed with it.
The same contract test fails when a Rust OSV ignore has no matching cargo-deny or
cargo-audit exception, when a lockfile holds an excepted package with no ignore
beside it, and when an ignore outlives its package in that lockfile.

On 2026-12-01, the nine `heapless` 0.8.0 soundness advisories that `cargo audit`
reports as warnings (RUSTSEC-2026-0574 to -0582, via `faster-hex` 0.10 under
`gix-hash` 0.28) were first checked for reachability: `faster-hex` used `heapless`
only under `cfg(not(feature = "alloc"))`, and `gix` enables `alloc` through `std`,
so none of that code was compiled into Waylode. The crate was still in the lockfile
because Cargo does not evaluate feature cfgs in target-dependency tables, so
Scorecard's OSV check kept reporting it. `gix` 0.91 moves `gix-hash` to `faster-hex`
2.x, which depends on the patched `heapless` 0.9.4, and both `src-tauri/Cargo.lock`
and `crates/waylode-worktree/Cargo.lock` now carry that line; `scripts/advisory-lockfile-contract.test.ts`
fails if either returns to `heapless` 0.8. The same change moves `crates/waylode-worktree`
`rustix` to 1.1.6 (RUSTSEC-2026-0486). `chrono` (RUSTSEC-2026-0543, unmaintained)
has no replacement release and stays.

On 2026-12-30, `src-tauri/Cargo.lock` moved to zbus 5.19.2 and zvariant 5.15.2,
which fix RUSTSEC-2026-0724, -0740 and -0741: on Linux, a message on D-Bus could
cut Waylode off from the bus or use up its memory. The exception for
RUSTSEC-2026-0724, made on 2026-12-27 while zbus 5 had no fixed release, is gone,
and `scripts/advisory-lockfile-contract.test.ts` fails if either crate goes below
those versions. The three `crates/waylode-gpui-*` prototype lockfiles still hold
older versions, so they carry no OSV ignore for these advisories and stay reported.

On 2026-09-12, the pinned revision `ac84b24` passed `cargo audit --deny warnings`
for 550 Rust dependencies and `npm audit` for 175 npm dependencies, with no
reported advisories. These are dated advisory-database checks, not exhaustive
source or runtime security verification. Re-run both checks for a release.

## Posting verification results to GitHub

Waylode writes to GitHub in one new way: a commit status (`devcouncil/verify`) and an
optional pull-request comment carrying a task's verification verdict, through the user's
own `gh` login (owner-approved option A). The boundaries are enforced in
`src-tauri/src/workbench/verify_status.rs` and pinned by its tests. It is off per
repository until the person opts in (`verify_status` in `tools.json`; an unreadable block
is off). It runs only from the desktop commands `cmd_verify_status_post` and
`cmd_verify_status_save`; no MCP tool calls it. `success` needs a settled `passed` record
for the commit it names and a clean worktree at that commit; anything not established posts
`error`, and a verdict that cannot be tied to the commit posts nothing. The content is a
fixed vocabulary, counts and criterion numbers: no command output, environment, diff hunks
or free text. The request is `gh api`; Waylode never reads, stores or logs the token.

Without a model chosen in Manvi, Waylode sends a finished task to Claude to be checked only
after you allow it, and only the app's window records that answer: no MCP tool, workbench
method or config import does. The command gate refuses an agent's `manvi use cloud`,
`local` or `bedrock` and its writes to `tools.json` and Manvi's user config. A process that
does not pass through that gate can still change either file.

## macOS Keep Awake & Lid-Closed Power Boundary

When enabled on macOS under **Settings → Keep Awake**, Waylode keeps the host awake for active work — optionally with the laptop lid closed — under strict least-privilege, crash-recovery, and hardware-safety invariants (`src-tauri/src/desktop/awake/`):

- **4-command `/etc/sudoers.d/waylode-awake` boundary**: Waylode never asks for or stores an admin password and never grants blanket root access. Lid-closed sleep prevention uses an explicit, user-installed `0440` sudoers rule validated with `visudo -cf` that permits `/usr/bin/sudo -n` to run ONLY four exact `/usr/bin/pmset` invocations:
  - `/usr/bin/pmset -a disablesleep 1`
  - `/usr/bin/pmset -a disablesleep 0`
  - `/usr/bin/pmset -b lowpowermode 1`
  - `/usr/bin/pmset -b lowpowermode 0`
- **No silent overwrites & safe uninstall**: Before enabling `disablesleep 1`, Waylode probes `pmset -g`; if `SleepDisabled 1` is already set externally (`foreign_sleep_disabled`), Waylode refuses to overwrite foreign system state. The uninstall helper verifies `SleepDisabled == 0` (restoring it first if needed) and confirms no dirty recovery journal exists before removing `/etc/sudoers.d/waylode-awake`.
- **Serialized recovery lock & LaunchAgent backstop**: Privileged `pmset` calls require a held `flock(2)` on `<config>/awake/.recovery.lock` (`O_RDWR | O_CREAT | O_CLOEXEC`, `0600`, never unlinked, fd inherited by child), run with a 20 s timeout followed by `SIGTERM` + 3 s grace (never `SIGKILL` against a privileged `pmset` process), and journal state atomically before/after hardware mutations. A per-user LaunchAgent backstop (`dev.vbcr.waylode.awake.plist`, 60 s interval) acquires the recovery lock (`exit 75` if held) and restores `disablesleep 0`, `lowpowermode 0`, frozen processes, and `NSAppSleepDisabled` overrides if Waylode exits unexpectedly or safety floors trip.
- **Private framework version & encoding gates**: Built-in display dimming (`DisplayServices.framework`) is gated to measured macOS major versions (`[14, 15, 26, 27]`), and keyboard backlight dimming (`CoreBrightness.framework` `KeyboardBrightnessClient`) verifies Objective-C method type encodings (`B@:Q` on arm64 and `c@:Q` on Intel) before instantiation. Unmeasured OS versions or changed encodings fail closed with a clear refusal notice rather than invoking unverified private selectors.
- **Process freezing & App Nap isolation**: Lid-closed process pausing routes `SIGSTOP`/`SIGCONT` exclusively through `procguard::signal::signal_process` (re-checking PPID and boot session), enforces a hard denylist (`com.apple.*`, Waylode and suite binaries, `com.docker.docker`, and configured `agent_list` entries), skips processes already in `SSTOP` or recorded in `sysload::relief`'s `journal.v1.json`, and checks `NSAppSleepDisabled` bundle IDs (`is_restorable_bundle_id`, rejecting `NSGlobalDomain` and non-boolean prior values).
- **Keychain hotspot secret & opt-in Location Services**: iPhone Hotspot failover passwords are stored and retrieved directly via macOS `Security.framework` Keychain C FFI (`SecItemAdd`, `SecItemCopyMatching`, `SecItemUpdate`, `SecItemDelete`) — never passed on command-line `argv`, never written to `tools.json`, and never echoed back to the UI. Open/unencrypted lookalike networks are refused (WPA2/WPA3 required). Reading the active Wi-Fi SSID via CoreWLAN to verify failover uses macOS's opt-in Location Services permission only when hotspot failover is enabled; no location coordinates are read, stored, or transmitted.

## Repository Secret Scanning & Push Protection

Both `bharathvbcr/GitPulse` and `bharathvbcr/GitPulse-labs` run automated CI secret scanning via `.github/workflows/secret-scan.yml` (`gitleaks/gitleaks-action`, pinned by commit SHA) on every pull request and branch push.

GitHub-hosted **Secret Scanning** and **Push Protection** are repository-level controls that cannot be enabled from code and must be configured by a repository administrator on both `bharathvbcr/GitPulse` and `bharathvbcr/GitPulse-labs`:

1. Open the repository on GitHub and navigate to **Settings → Code security** (or **Settings → Security → Code security and analysis**).
2. Under **Secret scanning**, click **Enable** to detect leaked credentials across commits and repository history.
3. Under **Push protection**, click **Enable** so GitHub blocks `git push` attempts containing recognized tokens or private keys before they reach the remote.
4. Where available, enable **Validity checks** and **Non-provider patterns** for broader secret coverage.
5. Verify both settings via the GitHub API:
   ```bash
   gh api repos/bharathvbcr/GitPulse --jq '.security_and_analysis | {secret_scanning, secret_scanning_push_protection}'
   gh api repos/bharathvbcr/GitPulse-labs --jq '.security_and_analysis | {secret_scanning, secret_scanning_push_protection}'
   ```
   Both fields should report `"status": "enabled"`.

