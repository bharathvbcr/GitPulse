# Feature: 004 - Remote Agents From The Dock & Session Posture

> **Status (2026-11-28)**: Specified. Nothing here has shipped.
>
> - **Sources:** two read-only audits (first pass, then a second deeper pass), Opus spot-checks against source, and the Fable advisor's final rulings.
> - **Canonical owner:** **Waylode** (`/Users/bharath/Code/devtools/GitPulse`).
> - **Isolation tiers** (OS sandbox, egress/credential proxy, container backends) are designed in parallel by the Antigravity isolation lane. They meet this spec only through the shared contract in `contracts/session-identity.schema.json`.
> - **The SSH runner** (`src-tauri/src/runner/*`) exists only on the unlanded branch `train/2026-11-28-primary`.

## 1. Problem Statement & Motivation

The terminal dock has no way to run Claude Code or Antigravity (`agy`) on another machine. Today a user opens a Shell tab, types `ssh host`, and starts the agent by hand. Waylode then records a plain shell (`launcher_kind` keys on the spawned program's file stem, `src-tauri/src/terminal/mod.rs:2012`). The session gets:

- no agent row and no resume binding
- no command gate, and no sign that the gate is missing

Three SSH implementations already exist, and none of them is the dock:

- **Mavi threads:** `src-tauri/src/mavi/ssh.rs`. Mavi allows bypass over SSH with only an acknowledgement (`MaviNewThread.svelte:338`).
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
| **Owns** | The session identity types and the permission-mode table with a placement axis (`src-tauri/src/workbench/terminal_command.rs`). Remote approvals (Approved host / Approved folder). The single SSH transport owner (`runner::ssh` + `runner/transport`). The dock "Run on…" flow. Remote rows in the session ledger. The `remote_unobserved` Insights facet. The terminal-layer PTY-output trust class (OSC 52 and OSC 7). The `waylode-gate-proxy` crate. | `/Users/bharath/Code/devtools/GitPulse` |
| **Delegates To** | Evidence for `isolation` and `egress` (OS sandbox, egress/credential proxy, `ContainerBackend`, devcontainer gate, `<git-common-dir>` protection) → the Antigravity isolation lane. Command-policy rules → **Manvi**. DevMap and schema owners → **DevCouncil**. Provider login and remote settings → each host's `claude` / `agy`. | Isolation lane, `Manvi`, `DevCouncil` |
| **Non-Goals / Forbidden Overlaps** | Never claim "gated" or "trusted" for a host where the agent shares the uid. Never offer auto_review, preapproved or bypass on a remote user host. Never let MCP, an agent, a repo file or env approve a host or folder, or widen a mode. Never build an ssh command outside `runner::ssh`. Never store or proxy the user's SSH or provider credentials. Never add a cloud/EC2 adapter, time-bound bypass allows, cached remote policy, containers as tool packaging, or auto-answering of agent prompts. Never put remote fields in DevCouncil-owned `work_runs`. | `plan.md`, `data-model.md` |

## 3. User Stories & Acceptance Scenarios

### US1: A Single, Correct SSH Transport (Priority: P1)
As a Waylode maintainer,
I want one SSH owner whose sessions survive sleep, never lose a live session, and tolerate newer files,
So that the dock, Mavi and the runner all build on the same hardened transport.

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
- **Scenario 1: Mavi SSH refuses unattended modes**
  - **Given** a Mavi thread with `where = ssh`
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

### US6: Remote Toolchain Without The GUI (Priority: P3)
As a maintainer,
I want `waylode-hook`, `waylode-mcp` and `wayloded` to build without Tauri for a glibc-2.35 Linux floor,
So that remote hosts can carry a version-locked bundle that `check:schema-parity` verifies.

**Acceptance Scenarios**:
- **Scenario 1: A configured but unreachable bundle fails parity**
  - **Given** a configured remote bundle row that cannot be read
  - **When** `bun run check:schema-parity` runs
  - **Then** it reports `unverifiable` and exits 1, never `absent` with a pass.

## 4. Success Metrics & Testability Criteria

- **SC-001**: `bun run vitest run src/lib/terminal/commandBlocks.test.ts` passes, including the new cases for a foreign OSC 7 host.
- **SC-002**: `cargo test --manifest-path src-tauri/Cargo.toml --lib osc7_with_a_foreign_host_is_ignored` runs at least 1 test and passes.
- **SC-003**: `bun run vitest run src/lib/terminal/copyActions.test.ts` passes, including the OSC 52 consent-policy cases.
- **SC-004**: On the runner lane, `cargo test --manifest-path src-tauri/Cargo.toml --lib runner::` passes. It includes the new tests named in `tasks.md` (`registry_tolerates_unknown_launcher_per_session`, `tmux_permission_denied_is_not_no_sessions`, `batch_argv_carries_keepalive_and_short_persist`, `remote_dir_quoting_accepts_real_folders`).
- **SC-005**: `cargo test --manifest-path crates/waylode-gate-proxy/Cargo.toml` passes, with a test proving every non-verified path answers deny.
- **SC-006**: `devcouncil spec validate 004 --strict --project-root /Users/bharath/Code/devtools/GitPulse` returns `"valid": true`.
- **SC-007**: Each test filter named in `tasks.md` runs at least one test (a filter that matches zero tests exits 0 and does not count).

## 5. Edge Cases, Exclusions & Open Questions

- **Edge Case - Same-uid hosts:** on a host where the agent runs as the user, no approval or gate can be an isolation boundary. Approvals promise consent plus host identity only, and the gate is at most `Advisory`.
- **Edge Case - Birth time:** remote inode and birth time are a change detector. Their absence (common on NFS) re-asks and does not fail closed.
- **Edge Case - Raw `ssh` from an agent's Bash:** it stays unobserved until the remote-execution ask class exists (`[T-23]`). The monotonic-children rule does not cover it before then.
- **Exclusion - Cloud VMs:** `runner/cloud.rs` has no helper source in the tree. It stays out until reviewed.
- **Exclusion - Tier 3 bypass:** refused in this version. It needs five independently evidenced conditions (see `data-model.md`).
- **Open - Runner identifiers:** renaming `-L gitpulse`, `gp-<sid>`, `~/.gitpulse-runner` and `refs/gitpulse/*` is safe only if no host has live runner sessions. `[T-11]` waits on the owner's confirmation.
- **Decided - rustls (2026-11-28):** the owner approved `rustls` in place of `native-tls` for the headless split (`[T-26]`). Only `tokio-tungstenite` pulls `native-tls` today, so the change is confined to the relay client's TLS stack. It keeps the OS root store, so trust stays what `native-tls` gave.
- **Open - Staged work on `main`:** `TerminalSession.svelte`, `tabs.ts`, `dockAgents.ts`, `DockAgentsSection.svelte`, `MaviNewThread.svelte`, `mavi/*`, `terminal/{mod,orchestrate,session_ledger}.rs`, `terminal_command.rs`, `hooks/mod.rs` and `insights/live_sessions.rs` carry another session's staged, uncommitted edits. Tasks that touch them wait for that work to land.
