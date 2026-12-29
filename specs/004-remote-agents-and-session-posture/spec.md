# Feature: 004 - Remote Agents From The Dock & Session Posture

> **Status (2026-11-30)**: Partly shipped. 17 of 58 tasks are on `main`, each ticked in `tasks.md` with its commit: the Phase 0 posture work (T-01, T-02, T-03, T-04, T-05, T-06), T-21 (gate proxy crate), T-25 and T-26 (headless split, rustls), T-30 and T-36 (reconcile pin, kickoff carries no placement), T-41 (OSC 7501 labelling), and the trust work T-49, T-52, T-53, T-56 and T-57. The SSH runner backend (`src-tauri/src/runner/*`, `src-tauri/src/commands/runners.rs`), the Runners panel and the Mac sign-in land with the Primary train (`remote/p7b-audit-fixes`); their tasks stay open until each is re-audited against that landing and ticked with its commit. The dock "Run on…" flow (T-19; `start_tick` is not started from app setup, T-12), remote tasks and the remote gate relay are not on `main`.
>
> - **Sources:** two read-only audits (first pass, then a second deeper pass), Opus spot-checks against source, and the Fable advisor's final rulings.
> - **Canonical owner:** **Waylode** (this repository).
> - **Isolation tiers** (OS sandbox, egress/credential proxy, container backends) are designed in parallel by the Antigravity isolation lane. They meet this spec only through the shared contract in `contracts/session-identity.schema.json`.
> - **The SSH runner** (`src-tauri/src/runner/*`) exists only on the unlanded branch `train/2026-11-28-primary`.

## 1. Problem Statement & Motivation

The terminal dock has no way to run Claude Code or Antigravity (`agy`) on another machine. Today a user opens a Shell tab, types `ssh host`, and starts the agent by hand. Waylode then records a plain shell (`launcher_kind` keys on the spawned program's file stem, `src-tauri/src/terminal/mod.rs:2012`). The session gets:

- no agent row and no resume binding
- no command gate, and no sign that the gate is missing

Three SSH implementations already exist, and none of them is the dock:

- **Manvi threads:** `src-tauri/src/mavi/ssh.rs`. Manvi allows bypass over SSH with only an acknowledgement (`MaviNewThread.svelte:338`).
- **The train's BYOK runner:** it has two blockers. `start_tick` has no caller, and a started session never becomes a tab.
- **Labs mobile Direct SSH.**

The gate is weaker than the UI implies, even locally:

- `waylode-hook` fails open on every error (`src-tauri/src/bin/waylode-hook.rs`).
- With Manvi absent the command runs "UNGATED" (`src-tauri/src/hooks/mod.rs:2536`).
- `agy` registers no PreToolUse hook at all (`src-tauri/src/workbench/agy_plugin.rs:36`).

Remote PTY output is trusted like local output:

- OSC 52 clipboard writes are honoured from any PTY (`src/lib/terminal/copyActions.ts`).
- OSC 7 drops the host, so a remote cwd is read as a local path.

The failures this spec prevents:

- an ungated remote session that looks gated
- bypass reachable on a host Waylode cannot police
- a hostile host writing the Mac clipboard or steering local file panes
- a fourth SSH implementation
- remote work that is invisible to Insights while Insights reports clean

## 2. Canonical Ownership & Non-Overlap Boundary

| Boundary | Surfaces & Responsibilities | Source of Truth |
| --- | --- | --- |
| **Owns** | The session identity types and the permission-mode table with a placement axis (`src-tauri/src/workbench/terminal_command.rs`). Remote approvals (Approved host / Approved folder). The single SSH transport owner (`runner::ssh` + `runner/transport`). The dock "Run on…" flow. Remote rows in the session ledger. The `remote_unobserved` Insights facet. The terminal-layer PTY-output trust class (OSC 52 and OSC 7). The `waylode-gate-proxy` crate. | this repository |
| **Delegates To** | Evidence for `isolation` and `egress` (OS sandbox, egress/credential proxy, `ContainerBackend`, devcontainer gate, `<git-common-dir>` protection) → the Antigravity isolation lane. Command-policy rules → **Manvi**. DevMap and schema owners → **DevCouncil**. Provider login and remote settings → each host's `claude` / `agy`. | Isolation lane, `Manvi`, `DevCouncil` |
| **Non-Goals / Forbidden Overlaps** | Never claim "gated" or "trusted" for a host where the agent shares the uid. Never offer auto_review, preapproved or bypass on a remote user host. Never let MCP, an agent, a repo file or env approve a host or folder, or widen a mode. (Repository trust granted on a headless host, `[T-49]`, governs only that host's own Waylode tools, records where it came from, and is shown as a label, not a claim that the host is trusted; approving a host or folder stays human-only on the Mac.) Never build an ssh command outside `runner::ssh`. Never store or proxy the user's SSH or provider credentials. Never add a cloud/EC2 adapter, time-bound bypass allows, cached remote policy, containers as tool packaging, or auto-answering of agent prompts. Never put remote fields in DevCouncil-owned `work_runs`. | `plan.md`, `data-model.md` |

## 3. User Stories & Acceptance Scenarios

### US1: A Single, Correct SSH Transport (Priority: P1)
As a Waylode maintainer,
I want one SSH owner whose sessions survive sleep, never lose a live session, and tolerate newer files,
So that the dock, Manvi and the runner all build on the same hardened transport.

**Acceptance Scenarios**:
- **Scenario 1: A newer runners file does not brick older builds**
  - **Given** `runners.json` where one session has an unknown launcher such as `agy`, or an unknown field
  - **When** an older build loads it
  - **Then** that session is reported as unsupported, and every other runner and session stays usable.
- **Scenario 2: A tmux error is not "no sessions"**
  - **Given** `tmux list-sessions` fails with `error connecting to … (Permission denied)`
  - **When** liveness is refreshed
  - **Then** the result is "could not check". No miss is recorded, and the session is not marked Ended.
- **Scenario 3: Background calls cannot hang on a stale master**
  - **Given** a batch ssh call after the laptop slept
  - **When** it runs
  - **Then** it carries `ServerAliveInterval`, its ControlMaster persists at most 10 s, and the interactive tab argv carries no ControlMaster.

### US2: Honest Gate Posture And Remote Modes (Priority: P1)
As a developer,
I want every session to show what actually gates it, and remote hosts to refuse unattended modes,
So that I never run bypass on a machine Waylode cannot police while believing it is gated.

**Acceptance Scenarios**:
- **Scenario 1: Manvi SSH refuses unattended modes**
  - **Given** a Manvi thread with `where = ssh`
  - **When** `auto_review`, `preapproved` or `bypass` is requested, even with the acknowledgement
  - **Then** the start is refused with a "Waylode's command gate does not run on this host" error, and the local column is unchanged.
- **Scenario 2: Local agy is labelled**
  - **Given** a local `agy` tab
  - **When** the dock renders its tab and Agents row
  - **Then** both show "No gate", and a local Claude tab shows no new badge.

### US3: Remote Output Cannot Act On The Mac (Priority: P1)
As a developer connected to a host I do not fully control,
I want terminal escape sequences from that host to be unable to write my clipboard silently or steer local file panes,
So that a compromised host cannot reach my Mac through the dock.

**Acceptance Scenarios**:
- **Scenario 1: OSC 7 with a foreign host is ignored**
  - **Given** `ESC]7;file://otherhost/Users/me/repo/sub BEL`
  - **When** the frontend parser and the Rust scanner read it
  - **Then** both yield no cwd. `file:///path`, `file://localhost/path` and the Mac's own hostname still resolve.
- **Scenario 2: OSC 52 writes need consent**
  - **Given** an OSC 52 write from a tab whose foreground is not a known local launcher
  - **When** the policy decides it
  - **Then** the first write in that tab asks, and later writes follow the answer for that tab only.

### US4: Run An Agent On An Approved Remote Folder From The Dock (Priority: P2)
As a developer,
I want to pick a host and folder from the dock and get a real agent tab that reconnects,
So that remote Claude and agy sessions are first-class, visible and resumable.

**Acceptance Scenarios**:
- **Scenario 1: Approval is human-only and host-bound**
  - **Given** a host whose key changed, or whose `ssh -G` target changed, since approval
  - **When** a launch is attempted
  - **Then** it is refused and the approval is asked again. MCP spawn arguments have no field that can name a host.
- **Scenario 2: The tab is an agent and survives a drop**
  - **Given** a remote `claude` tab whose ssh drops
  - **When** the user reattaches
  - **Then** the tab reattaches to the same tmux session. The ledger row is `v:2` with the logical launcher. Older builds refuse that row instead of offering a local resume.
- **Scenario 3: Insights does not read remote absence as clean**
  - **Given** one remote session
  - **When** `waylode_insights` runs
  - **Then** collisions carry `remote_unobserved.sessions = 1` and `coverage = "local_only"`, with `ok = true`.

### US5: A Remote Gate That Fails Closed (Priority: P3)
As a developer running agents on my own hosts,
I want remote tool calls judged by the Mac and denied when the Mac cannot answer,
So that a remote session is Advisory-gated rather than ungated.

**Acceptance Scenarios**:
- **Scenario 1: No valid verdict means deny**
  - **Given** the gate proxy receives no verdict within the deadline, or a verdict whose signature, session, nonce or input hash does not match
  - **When** the hook asks
  - **Then** the proxy answers deny with a reason, and never allow.
- **Scenario 2: The deny reaches the agent before the host gives up**
  - **Given** a remote hook registered to call the gate proxy
  - **When** the Mac does not answer
  - **Then** the proxy's deadline expires strictly before the agent host's hook timeout. The hook is registered so that its own failure blocks: `onFailure: "block"` for Claude Code, used only once the remote `claude` version is probed to support it.
  - **And** a remote session whose host cannot meet both conditions is shown as gate `None`, never `Advisory`. Today the plugin timeout is 10 s and the proxy deadline 30 s, so the condition does not hold. Remote `agy` registers no `PreToolUse` hook, so it is `None`.

### US6: Remote Toolchain Without The GUI (Priority: P3)
As a maintainer,
I want `waylode-hook`, `waylode-mcp` and `wayloded` to build without Tauri for a glibc-2.35 Linux floor,
So that remote hosts can carry a version-locked bundle that `check:schema-parity` verifies.

**Acceptance Scenarios**:
- **Scenario 1: A configured but unreachable bundle fails parity**
  - **Given** a configured remote bundle row that cannot be read
  - **When** `bun run check:schema-parity` runs
  - **Then** it reports `unverifiable` and exits 1, never `absent` with a pass.

### US7: Launch A Board Task On This Mac Or On An Approved Host (Priority: P2)
As a developer starting a task from the task board,
I want to choose whether its agent runs on this Mac or on an approved SSH host, with the same posture, limits and review flow either way,
So that a task can use a bigger machine without becoming an invisible, ungated or unreviewable run.

**How a task launches today, on this Mac (verified at `HEAD` 330aa03b5):**
1. The board prepares an attempt: `prepareTaskRun` in `src/lib/workbench/client.ts` calls `runs.prepare_terminal` or `runs.prepare_managed`.
2. `prepare_kind` (`src-tauri/src/workbench/terminal_launch.rs:365`) can give the attempt a fresh lane worktree through `agent_worktree::provision`. The branch is `gitpulse/<slug>-<id>` (`agent_worktree.rs:149-155`).
3. The store records the run in DevCouncil's `work_runs`:
   - `kind` is `external_terminal` or `managed`. Any other kind is refused as "unsupported execution adapter".
   - `cwd`, `git_dir` and `git_common_dir` are required absolute paths on this Mac (vendored `dc-store/src/workbench/runs.rs`, `HEAD` lines 524 and 557–559).
4. `startPreparedAttempt` (`src/lib/workbench/taskTerminal.ts:522`) does one of two things:
   - The terminal lane queues the request (`enqueueTaskTerminal`), and `hostTabFor` picks the dock tab that hosts it.
   - The managed lane hands the attempt to Manvi.
5. Agents start the same path through `waylode_kickoff_agent` (`dispatch_kickoff_spawn`, `src-tauri/src/mcp/a2a.rs:273`). Only a worktree path and a permission mode reach it.
6. Reconcile releases a run only when its owner is provably gone (`src-tauri/src/workbench/reconcile.rs`). There are two owner forms:
   - `native-{pid}-{nanos}-{seq}` for a terminal run;
   - `manvi-{pid}-{nanos}-{token}` for a managed run.

**Acceptance Scenarios**:
- **Scenario 1: One placement control, defaulting to this Mac**
  - **Given** the task start sheet
  - **When** it renders
  - **Then** it shows the same "Run on…" control as the dock (one component, `[T-19]`'s owner), set to "This Mac".
  - **And** a local start behaves exactly as today.
- **Scenario 2: A remote task never inherits an unattended default**
  - **Given** a stored default of `bypass`, `auto_review` or `preapproved` for the chosen provider
  - **When** the placement is an SSH host
  - **Then** the sheet shows the effective mode as `edit` at most, and names the reason.
  - **And** the backend refuses any unattended mode for an SSH placement even if the request names it.
- **Scenario 3: The remote run has a real local checkout**
  - **Given** a task started on an approved host
  - **When** it is prepared
  - **Then** the `work_runs` row records a real lane worktree on this Mac, with kind `external_terminal`.
  - **And** the runner ships that worktree to the host's runner workspace as a snapshot, excluding `.env*`.
  - **And** the remote placement is recorded only on Waylode's side, keyed by run id. `work_runs` gains no remote field.
- **Scenario 4: A dropped connection does not end the task**
  - **Given** a running remote task whose ssh client exits
  - **When** reconcile runs
  - **Then** the run is kept.
  - **And** it is released only on a verified tmux "no such session" or a collected exit status. "Could not check" never releases it.
- **Scenario 5: Results come back for review**
  - **Given** the remote session ends
  - **When** Waylode collects it
  - **Then** `refs/waylode/out/*` lands on the lane branch on this Mac, and the run records the remote exit status.
  - **And** the task shows the diff for review as a local run does. Nothing is merged automatically.
  - **And** a failed collect leaves the run `unresolved` and keeps the remote workspace.
- **Scenario 6: Agents cannot send a task to a remote host**
  - **Given** an agent calling `waylode_kickoff_agent`
  - **When** it starts a task
  - **Then** the task runs on this Mac. The kickoff schema has no host or placement field.

## 4. Success Metrics & Testability Criteria

- **SC-001**: `bun run vitest run src/lib/terminal/commandBlocks.test.ts` passes, including the new cases for a foreign OSC 7 host.
- **SC-002**: `cargo test --manifest-path src-tauri/Cargo.toml --lib osc7_with_a_foreign_host_is_ignored` runs at least 1 test and passes.
- **SC-003**: `bun run vitest run src/lib/terminal/copyActions.test.ts` passes, including the OSC 52 consent-policy cases.
- **SC-004**: On the runner lane, `cargo test --manifest-path src-tauri/Cargo.toml --lib runner::` passes. It includes the new tests named in `tasks.md` (`registry_tolerates_unknown_launcher_per_session`, `tmux_permission_denied_is_not_no_sessions`, `batch_argv_carries_keepalive_and_short_persist`, `remote_dir_quoting_accepts_real_folders`).
- **SC-005**: `cargo test --manifest-path crates/waylode-gate-proxy/Cargo.toml` passes, with a test proving every non-verified path answers deny.
- **SC-006**: `devcouncil spec validate 004 --strict --project-root .` returns `"valid": true`.
- **SC-007**: Each test filter named in `tasks.md` runs at least one test (a filter that matches zero tests exits 0 and does not count).
- **SC-008**: `cargo test --manifest-path src-tauri/Cargo.toml --lib reconcile_keeps_a_runner_owned_run_without_evidence` passes. On today's reconcile and on the changed one, it shows a run owned by `runner-…` with no recorded process is kept rather than released.

## 5. Edge Cases, Exclusions & Open Questions

- **Edge Case - Same-uid hosts:** on a host where the agent runs as the user, no approval or gate can be an isolation boundary. Approvals promise consent plus host identity only, and the gate is at most `Advisory`.
- **Edge Case - Birth time:** remote inode and birth time are a change detector. Their absence (common on NFS) re-asks and does not fail closed.
- **Edge Case - Raw `ssh` from an agent's Bash:** it stays unobserved until the remote-execution ask class exists (`[T-23]`). The monotonic-children rule does not cover it before then.
- **Edge Case - Remote task limits:** a remote task run holds a `work_runs` row like any other. So it counts against "Agents running at once" (`max_live_runs`) and per-attempt exclusivity (`workbench/in_flight.rs`) with no new rule. Its dock tab is one local ssh client.
- **Edge Case - Older builds and remote task runs:**
  - An older build sees a real local lane worktree, so it never shows a remote path as a local checkout.
  - It cannot offer a local resume, because the session's ledger row is `v:2` and older builds refuse it (`[T-15]`).
  - Its reconcile keeps a `runner-…`-owned run with no recorded process; SC-008 pins this.
- **Exclusion - Managed lane over SSH:** v1 runs remote tasks through the terminal lane only, inside tmux, which survives a drop. A managed (Manvi stream-json) task stays on this Mac, and the sheet says so when an SSH host is chosen.
- **Exclusion - Open-folder task runs:** board repositories are folders on this Mac, so a remote task always runs from a snapshot of a local lane worktree. Running a task in an existing remote folder would need a new `work_runs` adapter kind. That is a DevCouncil-owned workbench schema change, and it is out of v1.
- **Security impact (US7):**
  - **What widens:** agent code can now run on the user's own SSH hosts.
  - **What does not widen:** who can authorise it.
    - Host approval stays human-only (`[T-17]`).
    - Unattended modes are refused for SSH.
    - Agents and MCP cannot choose a remote placement.
  - **Data and results:** snapshots must exclude `.env*`. The runner does not enforce that by name yet: today `.gitignore` and the secret scan decide. `[T-37]` adds the rule, and until it lands this protection is a requirement, not a fact. Results return as a branch for human review.
  - **Credentials:** none are stored or proxied.
- **Exclusion - Cloud VMs:** `runner/cloud.rs` has no helper source in the tree. It stays out until reviewed.
- **Exclusion - Tier 3 bypass:** refused in this version. It needs five independently evidenced conditions (see `data-model.md`).
- **Decided - Runner identifiers (2026-11-28):** the owner confirmed that no host has live runner sessions, so `[T-11]` renames the remote identifiers (`-L waylode`, `wl-<sid>`, `~/.waylode-runner`, `refs/waylode/*`). The local rows wait for the repo-wide rename (see `data-model.md`).
- **Decided - rustls (2026-11-28):** the owner approved `rustls` in place of `native-tls` for the headless split (`[T-26]`). Only `tokio-tungstenite` pulls `native-tls` today, so the change is confined to the relay client's TLS stack. It keeps the OS root store, so trust stays what `native-tls` gave.
- **Open - Contract v2 (2026-11-28):** the isolation lane's commit `ffa7d42d9` (branch `feat/isolation-tiers`) implements `IsolationPosture` (`native|contained|container`), a combined `SandboxOwner`, and `EgressMode` (`open|allowlist|deny_all`). These differ from contract v1's `isolation`, `provider_sandbox` and `egress`. No `SessionIdentity` code exists yet, so v2 is proposed to adopt the lane's names, with `placement`, `gate` and `observed` unchanged (asked on thread `remote-session-contract`). `[T-14]` waits for that answer. `SandboxOwner::RemoteContainer` overlaps `[T-29]`: bypass stays refused for any ssh placement until `[T-29]` lands.
- **Decided - Relaying coordination tools to a remote agent (2026-11-28, ruled by the advisor at the owner's request):** relay none of them in v1. `waylode_agent_send`, the inbox and the task board stay local, and Insights keeps `coverage: local_only`. A same-uid host is unpoliced, and §2 forbids an agent or MCP widening anything. This widens nothing.
- **Decided - Which account a remote session uses (owner, 2026-11-28; supersedes the advisor ruling):** remote agents use the owner's **subscriptions through each provider's own terminal sign-in** on the host, not API keys. Waylode reports sign-in state per host and opens that sign-in in the remote tab (`[T-40]`):
  - Claude: `/login` prints a URL to open on the Mac and takes the code back; on Linux the login is kept in `~/.claude/.credentials.json` (mode 0600) when no keychain accepts it.
  - `agy`: the URL-and-code sign-in, which on headless Linux needs a D-Bus session and a running Secret Service keyring daemon (Antigravity docs, CLI troubleshooting); no file fallback is documented. The runner provides that session for `agy` tabs (`[T-55]`).
  - The sign-in stays on the host, so it is done once per host, and once per host lineage for cloud hosts on a persistent volume (`[T-46]`).
  - **Opt-in per host (off by default): use the Mac sign-in.** For an approved host, the owner can let Waylode pass one provider credential from the Mac Keychain to the agents it starts there: a `claude setup-token` token (one year, subscription plans; it cannot start Remote Control or fetch claude.ai connectors). `agy` documents no exportable subscription token, so it has no forwarding option; a Gemini API key is not offered because it bills outside the subscription.
  - **How the credential is handled.** Waylode never writes it to the host disk, a command line, shell history or the tmux environment. It reaches only the agent process. The host is shown as "uses your Mac sign-in".
  - **Cloud hosts Waylode creates** keep their login on the persistent volume instead (`[T-46]`).
  - **Security impact:** any process running as that user on the host can read the token from the agent environment while it runs, and a compromised host could take a long-lived token. That is why it is per host, off by default and labelled, and why the docs do not say how to revoke a setup token (verify before shipping). `[T-54]`
- **Decided - No `PreToolUse` hook for `agy` (2026-11-28, ruled by the advisor at the owner's request):** `agy` stays at gate `None`, labelled by `[T-05]`. Antigravity IDE ≤ 2.32.1 denies any answer that is not `allow`, so a working hook would reverse the 11-15 ruling that Waylode does not block agents. `scripts/plugin-contract.test.ts` already fails if the hook returns. Reopen only when an Antigravity build is shown to pass a no-decision answer.
- **Decided - Remote workspace lifecycle rule (2026-11-28, ruled by the advisor at the owner's request):** the directory names `[T-47]` adds (mirror and session garbage collection, dependency cache) go into `runner::wire` before `[T-12]` makes the runner reachable. Phase 1 need not wait for them, because no host has live runner sessions. Submodules and LFS are refused by name.
- **Decided - Vendor overlap (2026-11-28, ruled by the advisor at the owner's request):** closed by "Vendor SSH modes are neighbours, not engines" below.
- **Decided - Headless trust (owner, 2026-11-28):** the headless build gets three ways to grant repository trust. The Mac app and the MCP server are unchanged; the MCP server never grants.
  - `waylode-mcp trust <path>` needs a terminal, refuses under an agent, and asks the person to type the folder name.
  - `waylode-mcp trust --yes <path>` is for unattended setup scripts. It is recorded as scripted, because an agent on that host could run it too, so trust there is a label and not a gate. (Amended 2026-11-29: it now refuses under any agent marker like the other forms; the marker check is a speed bump, since an agent that clears its environment is not recognised, so the label is still not a gate.)
  - A runner host gets host-side trust from the Approved folder already confirmed on the Mac (`[T-50]`, after `[T-17]`).
  - Each grant records where it came from (desktop, CLI, scripted, runner), and the headless refusal names the CLI instead of an app that is not there.
  - Security impact: on a same-uid host the trust store is plain JSON that uid can already write, so no path adds a capability a same-uid process lacked. The terminal and agent checks are speed bumps, not a boundary. `[T-49]`
- **Decided - Fewer trust prompts (owner, 2026-11-28):** two more ways in, on the Mac and on headless hosts. The MCP server still never grants.
  - **Inert repositories, git and read tools only:** a repository is admitted without a prompt when:
    - its own git config holds only keys from an explicit, value-aware list (no `include`/`includeIf`, no hooks path, no filters, drivers, aliases, credential helpers, `ext::` or `fd::` URLs, or a `core.fsmonitor` that names a program);
    - its hooks folder holds only `.sample` files;
    - it has no per-worktree `config.worktree` and no `modules/` submodule git folders;
    - you own it.
    It is re-checked on every admission.
  - **What inert admission does not cover:** it proves only that git runs nothing. It does not unlock what the repository's tracked files control, and these still ask once with today's prompt:
    - starting an agent or a terminal there;
    - running its `npm`/`cargo` checks (`ci_local.rs`);
    - installing its tools (`tool_install`);
    - copying caches, `.worktreeinclude` and the DevMap seed into a new worktree.
  - **Measured on the owner's Mac:** with that list, 48 of 62 repositories qualify. The other 14 carry Git LFS hooks, a `core.hooksPath`, an alias, a per-worktree config, or submodules, all installed by the owner's own tools.
  - **Trusted folder:** one human approval of a folder (for example `~/Code`) fully trusts every repository whose Git directory lies inside it, including repositories that appear there later. The approval is a native confirm on the Mac and `waylode-mcp trust --folder` on a headless host.
    - It refuses the filesystem root, the home folder and its ancestors, temporary folders, Downloads and the Trash.
    - Folder records go through the same save, list, revoke and migrate paths as repository grants.
    - It is not called "Approved folder", which names a remote approval in this spec.
  - **Revoke means always ask:** revoking a repository records "always ask". That record overrides both inert admission and a trusted folder until the person trusts the repository again.
  - **Security impact:**
    - A trusted folder admits a repository that is later unzipped or cloned into it, and that admission includes running its scripts. That is the trade the owner chose, so the folder approval names it.
    - Inert admission runs only git, against a configuration that names no program.
    - Neither admission is a boundary against a process running as the same user, which could already write the trust store. `[T-52]` `[T-53]`
- **Decided - Trust tightening (owner, 2026-11-29):** the audit of the two admissions above, ruled by the owner. The MCP server still never grants, and nothing else widens access.
  - **Folders and inert admission refuse what another account owns or can write.** A trusted folder, a repository inside one, and an inert repository's Git directory, `hooks`, `worktrees` and `config` must be owned by this user and writable by no one else. Group write counts only for a group this user alone can be in (`fs_entry::private_group`, `[T-57]`, Linux only); other write never does. A folder opened up after it was trusted admits nothing.
  - **`waylode-mcp trust --yes` refuses under any agent marker** (Claude Code, Codex's sandbox and thread variables, Cursor, Gemini CLI, OpenCode 2.x via `OPENCODE_SESSION_ID`, Copilot in VS Code via `COPILOT_AGENT` and Copilot CLI via `COPILOT_AGENT_SESSION_ID` and `COPILOT_CLI`, Antigravity, the runner's own marker, sessions Waylode launched), in the repository and the folder form, and nothing an agent can read names `--yes`: not the refusal, the `trust` usage or `--help` (2026-11-30, markers extended 2026-11-30). OpenCode 1.x (its `OPENCODE`/`AGENT` reach the person's terminal too), Copilot's cloud coding agent, Windsurf, Aider and Amp set no cited agent-only marker and are not recognised. The marker check is a speed bump, not a boundary.
  - **The desktop file watch runs on inert repositories** (it uses the same Git-safe admission as a Git read); Git writes (stage, commit, stash) stay behind full trust.
  - **The Trust prompt offers `Trust <parent folder>`** when the parent is allowed, and the headless refusal then names `waylode-mcp trust --folder <parent>`.
  - **`waylode_stack_info` answers for an inert repository (owner decision, 2026-11-30).** It is Git reads plus a bounded plain read of `<common>/gitpulse/stacks.json` (a symlink or non-regular file is refused, the size is capped, nothing is created) and runs no repository program. `waylode_agent_peers`, `waylode_agent_peek` and `waylode_agent_status` stay on full trust, and so does `waylode_stack_restack` (it wrote then; since it only proposes a restack it is read-only and still needs the approval).
  - **Inert admission stays Git and the read tools only**: not the task board, the agent-to-agent reads, any write, a terminal, an agent, a script or an install. An embedded repository or submodule is not inert.
  - **The remote runner work is held** (`remote/p7-mac-signin`, `remote/p7b-audit-fixes`: `[T-54]`, `[T-58]`) and is never merged into the integration branch.
- **Decided - Packaging is a checksummed bundle, not a container image (2026-11-28 audit):** keep D10's tarball (`[T-27]`). An image would give one digest and an identical toolchain, but a checksummed, version-locked bundle gives both. The image would also need a daemon, a root-equivalent `docker` group (which undercuts the same-uid Advisory model), image pulls on every new instance, and provider logins in volumes. `tmux`, `ssh` and the tab model all assume a host process. A container enters only as isolation evidence (`Container{image_digest, disposable}`, Phase 5), never as the way the tools ship.
- **Decided - Vendor SSH modes are neighbours, not engines (2026-11-28 audit):**
  - `~/.ssh/config` stays the only host list; Claude Desktop and the Antigravity App read it too.
  - Waylode does not reuse `~/.claude/remote/` or `~/.antigravity-hub-server/` binaries, which are version-pinned internals.
  - It does not promise a login shared with those apps; Claude Desktop appears to pipe its sign-in to the host rather than leave one there (inferred from the app bundle, not documented).
  - An optional "Open in Claude app" action builds Claude Desktop's documented `claude://code/new?ssh_host=…&ssh_folder=…` link from an already-approved host and folder. It is labelled ungated and unrecorded, because it creates no Waylode session (`[T-51]`).
  - The Antigravity App's `--ssh-host` argument exists in its bundle but is undocumented, so it waits.
- **Decided - Replacing a host is one confirm, never automatic (2026-11-28 audit):** cloud instances are meant to be replaced, so a new host key is the common case.
  - "Replace host" keeps the runner id, sessions and approvals and re-pins the key the person confirms (`[T-43]`).
  - The approval's target hash splits into a stable part (alias, user, port, proxy kind, host-key alias) and a volatile part (hostname, IP) that no longer re-asks (`[T-44]`).
  - A host-CA pin is an opt-in second pin kind (`[T-48]`).
  - A changed key without a Replace click still refuses. An instance tag is never identity. A Tailscale name is an alias keyed on the host key, as today.
- **Closed - Staged work on `main` (2026-11-28, ruled by the advisor at the owner's request):** the files it named are committed on main (at `71b931be8`), so `[T-04]`, `[T-05]`, `[T-06]`, `[T-14]`, `[T-32]` and `[T-36]` are no longer blocked by it. Landing the lane branches is now a merge onto committed main, with conflicts in the files it named.
