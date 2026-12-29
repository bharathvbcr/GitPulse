# Research: 004 - Remote Agents From The Dock & Session Posture

## Verified in source (2026-11-28)

- **Agent kind:** `launcher_kind` keys on the program file stem (`src-tauri/src/terminal/mod.rs:2012`).
- **Hook fails open:** `waylode-hook` exits 0 with "no decision" on every failure (`src-tauri/src/bin/waylode-hook.rs`). With Manvi absent, a command "ran UNGATED" (`src-tauri/src/hooks/mod.rs:2536`).
- **agy has no gate:** no PreToolUse hook is registered (`src-tauri/src/workbench/agy_plugin.rs:36`). Antigravity ≤ 2.32.1 denies every non-`allow` answer.
- **Trust identity:** repository trust binds path + inode + birth time and fails closed without birth time (`src-tauri/src/repository_trust.rs:258`).
- **OSC 52:** parsed without regard to the session's origin (`src/lib/terminal/copyActions.ts` `parseOsc52`).
- **Manvi SSH bypass:** readiness requires only the acknowledgement (`src/lib/components/mavi/MaviNewThread.svelte:338`).
- **Unrestricted `send`:** `send` to a child whose launcher is not `shell` is ungated by design (`src-tauri/src/terminal/orchestrate.rs:5297`).
- **ssh is outside signal_guard:** `ssh` to another host is a stated, silent limit of `signal_guard` (`src-tauri/src/hooks/signal_guard.rs:166-171`).
- **Ledger versioning:** the session ledger refuses unknown versions per row (`src-tauri/src/terminal/session_ledger.rs:190`, `LEDGER_SCHEMA_VERSION = 1`).
- **Train `start_tick`:** on `train/2026-11-28-primary`, it has no caller (`runner/service.rs:2874`, re-export at `runner/mod.rs:30` only).
- **Train registry:** it rejects the whole file on an unknown version or launcher (`runner/registry.rs:271-275, 360`).
- **Train gate posture:** `RemotePosture::from_verified_manvi_hooks(bool)` takes a bare boolean (`runner/transport/mod.rs`).
- **Tauri is unconditional:** `tauri` is a non-optional dependency (`src-tauri/Cargo.toml:80`). The release workflow has `ubuntu-22.04` deb/AppImage legs.
- **Task runs are local-shaped (`HEAD` 330aa03b5):** the vendored store accepts only `kind` `external_terminal` or `managed` ("unsupported execution adapter", `dc-store/src/workbench/runs.rs:524`). It requires absolute `cwd`, `git_dir` and `git_common_dir` (`:557-559`). Main's staged, uncommitted edit to that file canonicalizes them on the local filesystem, which binds runs to this Mac more tightly still.
- **Task launch path:** `prepareTaskRun` (`src/lib/workbench/client.ts:643`) → `prepare_kind` (`src-tauri/src/workbench/terminal_launch.rs:365`) → `agent_worktree::provision` → `startPreparedAttempt` (`src/lib/workbench/taskTerminal.ts:522`) → `enqueueTaskTerminal`/`hostTabFor` (`src/lib/terminal/taskLaunches.ts:85,111`). Agent kickoffs enter through `dispatch_kickoff_spawn` (`src-tauri/src/mcp/a2a.rs:273`, staged edits pending), carrying a worktree path and a permission mode only.
- **Reconcile owners:** `native-{pid}-{nanos}-{seq}` and `manvi-{pid}-{nanos}-{token}` (`src-tauri/src/workbench/reconcile.rs:66-78`). A recorded `process_id` is judged by that process's liveness (`:126-143`), so a remote run must never record the local ssh client's pid. How today's code treats an unknown owner with no process is not yet pinned; `[T-30]` pins it.

## Remote host readiness: verified in source (2026-11-28, second research pass)

- **No `.env*` rule in the runner snapshot:** `build_snapshot_into` (`runner/bundle.rs:917`, on the lane branch) stages with `add -A`, so `.gitignore` decides. A `.env` that is not ignored ships unless `check_for_secrets` (`:339`) trips on a credential-shaped line. US7's security statement and `[T-24]`/`[T-34]` describe a refusal that does not exist yet.
- **`.worktreeinclude` means the opposite remotely:** `apply_worktreeinclude` (`runner/bundle.rs:225-290`) resets each listed path to its `HEAD` content, or drops it. Locally the same file means "copy these ignored files in".
- **Gate timing fails open today:** the Claude plugin registers `command-gate` and `collision-guard` with `timeout: 10` (`plugins/waylode/hooks/hooks.json`). The gate proxy waits up to `DEFAULT_DEADLINE` = 30 s (`crates/waylode-gate-proxy/src/lib.rs:50`). Claude Code does not block a `PreToolUse` hook that times out, so a remote deny arriving after 10 s would be discarded.
- **Task lanes and the Cargo cache (corrected 2026-11-28):** `agent_worktree::provision` passes `CacheSelection::default()` (`workbench/agent_worktree.rs:177`), whose `max_target_clones` is 0, and 0 means "no limit" (`engine/cow_clone.rs:118-121`, guard at `:1752`). So task lanes DO clone `target/`; they only ignore the configured clone budget. An earlier note here said they skip it, which was wrong.
- **Managed Claude launches inject the Mac's own hook path:** `claude_hook::for_launch` (`workbench/claude_hook.rs:189`) resolves the hook beside `current_exe()`. Any remote launch must not reuse it.

## Remote host readiness: reported by research lanes (2026-11-28, not re-verified line by line)

- **Local "lazy copy" is copy-on-write, not on-demand:**
  - On macOS, tracked files are `clonefile`d from a clean donor and checked against their blobs (`engine/worktree.rs` `try_add_worktree_cow_macos`). The path falls back to `git worktree add` for submodules, a post-checkout hook (LFS), cross-device, or a failed probe.
  - Ignored caches (`node_modules`, `.turbo`, `target/`) are copy-on-write copies (`engine/cow_clone.rs`), bounded at 8 GiB with free-space re-reads. Linux uses `FICLONE` and does not clone `target/`.
- **The runner ships no ignored files:**
  - History is pushed to a bare mirror per root commit. Unpublished work goes as a snapshot bundle, capped at 64 MiB.
  - The remote worktree is a full `git worktree add`. There is no setup hook and no dependency cache.
  - Submodules and LFS are not handled.
  - Disk is bounded only by a free-space floor at probe time. There is no clean-up of old sessions or mirrors.
- **Cloud sessions:** the provider clones the repository. `scripts/cloud/setup.sh` installs only `devmap`, and its stale fallback still names `gitpulse-mcp`.
- **Tools on a remote:**
  - `waylode-mcp` refuses every repository-scoped tool without trust, and only the desktop grants trust. (superseded by `[T-49]` on 2026-11-29: `waylode-mcp trust` grants on a headless host, `[T-52]` admits an inert repository's Git and read tools, `[T-53]` a trusted folder; the MCP server still never grants)
  - Desktop delivery (`reach_desktop_agent_deliver`) is macOS-only and returns nothing elsewhere.
  - Marketplaces are local-directory sources.
  - Generated devmap and Codex/Cursor configs embed this Mac's absolute paths.
  - DevCouncil ships no Linux `devcouncil`/`dcstore`.
- **Schema parity today has only Mac rows:** an absent remote reader passes. `[T-28]` makes an unreachable remote bundle `unverifiable`.

## External documentation: remote hosts (fetched 2026-11-28, not exercised)

**Claude Code** (code.claude.com docs):
- **Sign-in on a headless host:** the user copies a URL to their own browser and pastes the code back. `claude setup-token` makes a one-year token used as `CLAUDE_CODE_OAUTH_TOKEN`, but it cannot run Remote Control.
- **Where credentials live:** `~/.claude/.credentials.json` (0600) on Linux. `CLAUDE_CONFIG_DIR` carries the login, settings, history, plugins and MCP configuration.
- **Hooks:** a missing or failing hook is non-blocking unless it sets `"onFailure": "block"` (v2.1.295+), and a `PreToolUse` timeout never blocks.
- **Managed settings:** `/etc/claude-code/managed-settings.json` outranks user settings. An unreadable file fails open, and an administrator can always edit it.
- **Plugins:** marketplaces install non-interactively from a git or URL source.
- **tmux:** it needs `allow-passthrough` and the extended-keys settings. Claude's OSC 7501 status asks tmux, not the outer terminal, whether it is supported.
- **Vendor remote modes:** Claude Desktop has its own SSH sessions, and Remote Control runs inside tmux.

**Antigravity `agy`** (antigravity.google docs; local `agy --version` is 1.5.19):
- **Platform:** Linux x86_64/arm64. The App's remote server needs glibc 2.26 or later.
- **Sign-in:** over SSH it prints a URL and the user pastes the code back. Credentials go in the Secret Service keyring, which needs D-Bus and a keyring daemon. `GEMINI_API_KEY` with `modelProvider: gemini`, or application-default credentials, avoids the keyring.
- **Plugins:** the documented install is `agy plugin install <dir>` with `validate --strict`. The installed plugin directory is described as read-only.
- **Hooks:** a hook that exits non-zero is logged and ignored. The documented decisions are `allow|auto_approve|deny|ask|force_ask|deny_unless_prior_grant`.
- **Vendor remote mode:** the Antigravity App (2.33+) has its own SSH mode that runs agents, worktrees, hooks and MCP on the host.
- **Terminal output:** `agy` emits OSC 52 and its own OSC 7501 status, but not OSC 7.
- **Resume:** sessions resume per workspace (`-c`, `-r <id>`), never across hosts.

## Reported by audit lanes (file:line in the lane reports, not re-verified)

- Batch ssh calls lack keepalive; `ControlPersist=120`.
- tmux "error connecting to" is read as no sessions.
- Quoting is ASCII-only.
- A started runner session is never a dock tab.
- The cloud cap is not real.
- `native-tls` blocks a musl build.
- About 35–45 files reference `tauri::`.
- Manvi ships static musl Linux builds.

## External documentation (fetched 2026-11-28, not exercised)

- **Claude Desktop SSH:**
  - installs a helper under remote `~/.claude/remote/`;
  - shows the host-key fingerprint;
  - auto-reconnects only with non-interactive login;
  - resolves hooks, MCP and skills from the remote `~/.claude`.
  - https://code.claude.com/docs/en/desktop.md
- **Claude inside tmux:** needs `allow-passthrough`, `focus-events` and `extended-keys` (https://code.claude.com/docs/en/terminal-config.md).
- **Antigravity:**
  - resume with `agy --conversation <id>`;
  - `agy --remote-control` and `agy --remote-agent` exist;
  - hooks live in `~/.gemini/config/hooks.json`.
  - https://antigravity.google/docs/cli/headless/ and https://antigravity.google/docs/ssh/

## Second audit: host portability, vendor apps, peers (2026-11-28)

**Verified here:**
- **Headless build on Linux:** `cargo build --no-default-features --bin waylode-hook --bin waylode-mcp --bin wayloded` on `remote/p4-headless` (9c3107cda) finished in a podman `ubuntu:22.04` arm64 container (3 min 14 s, exit 0). `x86_64` built natively on an EC2 c7i.2xlarge Ubuntu 24.04 VM (kernel 7.0.0-1018-aws) from `remote/p5-headless-trust` in 1 min 52 s.
- **Trust identity on Linux:** `stat` reports a birth time on overlayfs (kernel 7.2, Fedora CoreOS VM). The headless `waylode-mcp` answers an untrusted repository with `REPOSITORY_TRUST_REQUIRED` and exit 1, not with an identity error. A cloud provider's kernel or filesystem may differ; that is not verified.
- **Headless trust on a real cloud host (2026-11-28, EC2 x86_64, ext4):** ext4 reports birth time. The headless `waylode-mcp` refuses an untrusted repository naming `waylode-mcp trust` (exit 1). `trust` refuses with no terminal and refuses with `CLAUDECODE` set (exit 1). `trust --yes` records `cli_scripted`, and a repository tool then answers (exit 0). `--list` shows the provenance, and `--revoke` restores the refusal. The transcript is in the session scratchpad (`awsvm/trust_e2e.txt`).
- **Claude Code on a remote host, end to end (2026-11-28, EC2 x86_64 Ubuntu 24.04):**
  - Setup: Claude Code 2.1.332 from the official installer, signed in once with `claude auth login` (copy URL, paste code) on the owner's subscription. The login is kept in `~/.claude/.credentials.json` (mode 600), and `claude auth status` exits 0 signed in and 1 signed out. Its text names a sign-in end date about four weeks out.
  - Waylode side: the headless `waylode-hook`/`waylode-mcp` sit on PATH, and the Waylode plugin was added from a local marketplace (`claude plugin marketplace add <dir>`, `claude plugin install waylode@waylode`, user scope).
  - Result: inside the runner's own tmux server (`-L waylode`, tmux 3.4, with `allow-passthrough`, `extended-keys`, `focus-events` and `set-clipboard` on), `claude -p` in a repository trusted by `waylode-mcp trust --yes` received the SessionStart brief, `claude mcp list` showed `plugin:waylode:waylode` connected, and the agent called `waylode_status`, which returned the branch.
  - Two headless text gaps: the brief still says "GitPulse brief", and the command gate tells the person to trust the repository in the app rather than naming `waylode-mcp trust` (`[T-56]`).
- **Refusals already exit non-zero:** on the installed `waylode-mcp`, an untrusted repository exits 1 (`waylode_status`, `waylode_provenance`, `waylode_landed`) or 3 (`waylode_insights`, `waylode_change_context`, `waylode_codeintel_search`, `devmap_status`, `devmap_search`). The earlier lane report that such refusals exit 0 was wrong. The `devmap_*` rows needed `WAYLODE_MCP_NO_DEVMAP` unset.
- **Kickoff on a host with no desktop:** `reach_desktop_agent_deliver` (`mcp/a2a.rs:230`) returns `None` off macOS, and a kickoff then reports `owner_offline_queued`. On a headless host no desktop will ever come online, so that outcome promises a delivery that cannot happen. Fixed with `[T-49]`.

**Friction when a host changes (runner source, `remote/p1-runner-correctness`):**
- A new host needs an `~/.ssh/config` alias, a fingerprint comparison, the add confirm and two approvals.
- Hosts behind `ProxyJump`/`ProxyCommand` (SSM, bastions) are refused by the key scan (`hostkey.rs:97-110`).
- A replaced instance's new key is a hard refusal. The only path is remove and re-add, which loses the runner id and sessions (`service.rs:858-925`).
- The target hash includes the hostname, so a new address re-asks.
- Each new host gets a cold mirror and a full push, and each session gets a cold dependency install.
- The probe does not look for `agy`, `waylode-hook`, `devmap` or the bundle version (`probe.v1.sh:56-62`).
- `cloud.rs` accepts no AMI, user-data or volume field, and its helper source is absent.

**External (fetched 2026-11-28, not exercised):**
- **Host certificates:** a `@cert-authority` line trusts any host certificate that CA signed, so a re-created host verifies with no prompt. Someone must sign at boot, and Waylode must never hold the CA key.
- **AWS SSM** carries SSH inside an IAM-gated tunnel with no inbound port, but the host key still applies. EC2 Instance Connect removes key distribution, not host-key trust.
- **DevPod** injects git and Docker credentials by default, which conflicts with this spec's no-credential rule. Borrow its typed provider options and "single machine" reuse; don't adopt it.
- **Claude Desktop SSH:**
  - It uses the Mac's OpenSSH and `~/.ssh/config`, deploys a helper over SFTP into `~/.claude/remote/` with a mode-600 socket and no network port, and forwards nothing.
  - Its documented deep link is `claude://code/new?ssh_host=&ssh_port=&ssh_folder=&q=`; it always confirms and never sends `q`.
  - No CLI flag starts an SSH session. Its saved-host store is undocumented.
- **Antigravity App SSH:**
  - It forces `ControlMaster=no` and needs `AllowTcpForwarding`. Its server lives in `~/.antigravity-hub-server/` and outlives the window.
  - Its OAuth is done in the local browser and saved on the host. It is Linux glibc ≥ 2.26 only.
  - Its URL scheme has no documented host or folder grammar.
- **T3 Code:**
  - It installs a checksummed runtime per version on the host and reaches it through `ssh -L`.
  - It uses per-instance `CLAUDE_CONFIG_DIR`/`CODEX_HOME` with no automatic account switcher.
  - It treats routes as untrusted hints and never falls back to loopback. Its pairing tokens are scoped and revocable.
- **Orca:**
  - "Run on" is chosen per worktree. It imports `~/.ssh/config`.
  - A managed host server survives disconnects, and losing contact is not taken as evidence that work stopped.
  - `sharedDirectories` symlinks `node_modules`. Cloud providers are recipes that return SSH details. Credentials stay on the host.
  - It has a known issue: `SSH_AUTH_SOCK` goes stale after a reconnect.

## Checked against OpenSSH 10.5p1 (2026-11-29, [T-06])

- `-o SendEnv=-*` does not clear the `SendEnv` names a config file adds. `ssh -G -F cfg -o 'SendEnv=-*' host` still lists the config's `sendenv` entries, because command-line options are read before the config files and `-*` removes only names already on the list. `Match command` and `Match sessiontype exec` blocks add names that a bare `ssh -G host` does not show, and a `ProxyJump` host applies its own block. So Manvi starts ssh with its environment cleared to `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `SSH_AUTH_SOCK` and the locale (`mavi::ssh::confine_env`); a `ProxyCommand` that needs another variable has to set it in the ssh config.

## Unverified

- The provider hook timeout under tmux.
- Remote birth-time support on target filesystems.
- musl builds of devmap and tree-sitter.
- agy under tmux on a headless host.
- The Claude managed-settings keys that `Enforced` depends on.
