# Security

Waylode is a **local-first** desktop app (no analytics dependency added — full network audit pending). It has no Waylode backend. Opt-in remote mobile control is off by default and is built to connect only to a user-configured relay over Noise `IK` end-to-end encryption and TLS/WSS (cleartext only on loopback); its relay runtime is not yet wired into a running daemon. See the [Privacy Notice](https://github.com/bharathvbcr/GitPulse/blob/main/PRIVACY.md) and [Telemetry Notice](https://github.com/bharathvbcr/GitPulse/blob/main/TELEMETRY.md). Inspect live permissions and trust anytime in **Settings → Privacy & Permissions** (or **Help → Privacy & Permissions…**); see [docs/ONBOARDING.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/ONBOARDING.md).

## 3-layer permission & trust model

1. **macOS Privacy & Security (on-demand; asks for no macOS permissions at launch):** Files & Folders (Desktop, Documents, Downloads) are requested by macOS only when you open a repo there; Notifications, optional Full Disk Access, Automation, and Login Items / Background Activity are opt-in or on-demand with System Settings deep links in **Settings → Privacy & Permissions**. Moving `Waylode.app` to `/Applications` avoids App Translocation so TCC permissions and `~/.local/bin` CLI links persist.
2. **Waylode Repository Trust (per-repository execution boundary):** Opening a repository requires an explicit **Trust and Open** decision covering Git hooks, helpers, `.gitpulse/hooks`, and MCP writes across that repository's common `.git` directory and linked worktrees. The MCP server never grants trust. On macOS only the desktop UI grants or revokes it (`Settings → Privacy & Permissions` or the tab context menu); on a headless Linux host (built from source; no Linux build is published) the person runs `waylode-mcp trust <path>` in a terminal, which refuses inside an agent session, though on a same-user host that check is a speed bump, not a gate. A repository whose own Git setup runs no program (inert) needs no approval for Git and the repository read tools; everything that runs its code, and the task board, still asks.
3. **Capabilities Waylode does not request:** Waylode does not request Camera, Microphone, Screen Recording, Accessibility / Input Monitoring (keylogging), or Contacts / Calendar / Photos.

**Product stack.** DevCouncil is components and modules. Manvi wraps them. Policy and agent hosting go through Manvi; code intelligence uses selected DevCouncil modules.

```mermaid
flowchart TD
    Webview["Tauri webview — CSP default-src 'self'"] --> IPC["IPC: cmd_* only"]
    IPC --> Engine["Rust: validated paths and command gates"]
    Engine --> Gh["gh CLI / OS keychain"]
    Engine --> AI["Local LLM on 127.0.0.1 / localhost / ::1"]
    Engine --> PTY["User shells and explicit agent sessions"]
    Engine --> Manvi["Profile Manvi / configured agent provider"]
```

## Security and network boundaries

**No remote phoning home.** Network-capable features follow user actions or opt-in settings, including scheduled release checks, automatic task suggestions, and the default-on GitHub alert scan. The webview does not load CDN scripts or trackers.

**GitHub credentials.** Waylode never requests, reads, stores, or transmits GitHub tokens. PR / Actions / Dependabot / code scanning features delegate to the `gh` CLI you already authenticated. Dependabot and code scanning alerts are fetched when a repository opens (Settings → Analysis; on by default). Critical and high findings warn; a check that did not run is not an all-clear.

**Local AI transport.** Built-in local completions and model probes reject remote base URLs; Waylode's own AI features go through Manvi's `work.assist.complete`, which follows Manvi's own `manvi use` setting (a local server, or the Claude API in cloud mode once someone chose it; the loopback client, with its consent dialog, is the fallback when Manvi is missing, too old, or has no mode chosen, since Manvi's unset default is cloud). Profile Manvi task suggestions and explicitly launched agents use their configured provider and run settings; the loopback restriction does not apply to those separate execution paths.

**Terminal sessions.** Local AI suggestions and the policy sidecar do not read/write ordinary shells. Explicit agent launchers and task handoffs start dedicated PTY sessions under the provider's permissions. Worktrees are not OS sandboxes. Remediation actions (`cmd_manvi_run_action`) use a command allowlist and require confirmation. See [Tasks and workspaces](https://github.com/bharathvbcr/GitPulse/blob/main/docs/TASKS_AND_WORKSPACES.md).

**Opt-in release checks.** Off by default. When enabled: one HTTPS request for the signed channel manifest on GitHub, at most once a day. No tokens, repo paths, or hardware telemetry; the address names the channel (stable or beta). The check never downloads an installer: that happens only when an update is applied, over HTTPS and without a token. The one exception is a Labs channel: with both `WAYLODE_UPDATER_BROKER_URL` and `WAYLODE_ACCOUNT_SESSION_TOKEN` set in the environment, the updater sends that session token to that broker and no other host. An enterprise policy that disables updates stops all of it. Details: [SECURITY.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/SECURITY.md).

**CSP** (from `src-tauri/tauri.conf.json`): `default-src 'self'`; `connect-src 'self' ipc: http://ipc.localhost`. Remote scripts and `eval` are disallowed.

**Policy fail-closed.** A missing MANVI harness yields **unchecked**, not **allowed**. A check that could not run must never look like a check that passed. See [[Policy and AI]].

**Redacted secret scanning.** Insights → Health scans for secrets in-process with Waylode's own scanner; Kingfisher is an optional second opinion, run only on an explicit Rescan when it is installed, with `--redact` and no validation. Findings keep rule, repo-relative path, line, confidence, Git location and a per-scan grouping ordinal; secret values, context lines, fingerprints and redaction hashes are dropped in the backend and never persisted. Scanner stdout is unlogged, and a partial, truncated or failed scan is never shown as clean.

**Dead-branch cleanup authorization & backups.** Destructive deletions generate explicit git commands requiring authorization before execution; durable restorable tip backups are written to disk and recorded in the ledger prior to any branch removal.

**Lifecycle hooks require repository trust.** Worktree lifecycle hooks declared in `.gitpulse/hooks.toml` are strictly gated on repository trust; untrusted checkouts refuse execution.

**Linux signal guard protects processes.** On Linux, the signal guard models Linux inspection tools (`pkill`, `pgrep`, `killall`, `pidof`), checking `/proc/<pid>/status` UIDs with real `kill(2)` permission rules and prompting on unmodelled options to protect Waylode and agent sessions from accidental termination.

**Durable hook notify drop records.** When hook notifications miss their deadline, timed records are appended to `<socket>.drops` beside the socket with single-owner rotation to `.prev`, best-effort `0600` permissions, and 7-day expiration.

**Darwin background band isolation.** Background Git and index processes on macOS enter Darwin's background QoS band in the child process before `exec` (`procguard::spawn_background`), preventing priority demotion races and failing closed if sandbox restrictions apply.

**Markdown parser memory safety.** `pulldown-cmark` 0.13.5 mitigates `RUSTSEC-2026-0414`, preventing event duplication and memory exhaustion from malformed wikilinks under `ENABLE_WIKILINKS`.

**Workflow and bundle integrity.** Workflows enforce `no-pipe-to-shell` rules with pinned actionlint checksums, and CI release verification unpacks installers across platforms to assert every declared binary exists.

**MCP write & worktree boundaries.** Read tools (`readOnlyHint: true`) never mutate git or task state. Writes on `waylode-mcp` (legacy alias `gitpulse-mcp`) are restricted to the task-board tools (`waylode_add_task`, `waylode_import_tasks`, `waylode_complete_task`, `waylode_delete_task`, `waylode_merge_tasks`) and the worktree lifecycle & coordination tools (`waylode_worktree_create`, `waylode_worktree_switch`, `waylode_worktree_isolate`, `waylode_worktree_overlay_sync`, `waylode_worktree_claim`, `waylode_worktree_release`, `waylode_worktree_send_message`, `waylode_worktree_merge`, `waylode_worktree_prune`; legacy `gitpulse_*` aliases resolve too), all gated on explicit repository trust and Manvi policy checks (`harness::guard_command`) for git mutations; destructive operations carry `destructiveHint: true`. One tool acts on the running app rather than on state: `waylode_browser_open` asks it, through its this-user-only single-instance mailbox, to open a Browser session on a loopback URL in a trusted repository's dock, and can open a page and nothing more. Canonical `StackedStore` DevMap leases (`stack_lease.json` + sealed `0444` `base.sqlite` + lazy `delta.sqlite`) verify shared `<git-common-dir>` ancestry before opening an anchor SQLite store, while `refuse_legacy_base_store_ref` rejects retired `base_store_ref.json` pointers. `.gitpulse/worktrees/` is reserved for managed task lanes, and `<git-common-dir>/gitpulse/lanes/` enforces `flock` serialization, path-traversal rejection, and strict payload bounds. See [[MCP and Agents]].

## Reporting a vulnerability

Do not open a public issue.

**[Open a GitHub Security Advisory](https://github.com/bharathvbcr/GitPulse/security/advisories/new)**

Full policy: [docs/SECURITY.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/SECURITY.md).
