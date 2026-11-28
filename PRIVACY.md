# Waylode Privacy Notice

**Scope.** This covers the Waylode desktop app on `main` (`src-tauri`, `src`) and the
helper binaries built from this repository (`waylode-mcp`, `waylode-hook`,
`waylode-ptyd`, `wayloded`, `waylode-worktree`). It does not cover the mobile
companion under `apps/mobile`, which is in development and not shipped with the
desktop app, or the separately licensed relay server.

**In short.**

- Waylode has no analytics, crash-reporting or telemetry SDK.
- Nothing on `main` needs an account. Labs settings carry a local sign-in flag,
  and we found no sign-in flow on `main` (this part is not fully audited).
- It does not send your code, diffs, paths or usage to a Waylode server.
- It does make network requests. Most happen only when you act, but a few run by
  default when you open a repository or a view.
- Every path we have traced is in the table below, with its default and the file
  that makes the call.
- Crash reports and performance logs may be added later, only to find and fix
  bugs. They would be opt-in: off until you turn them on. If they are added, they come with the safeguards in
  [TELEMETRY.md](TELEMETRY.md#4-if-crash-reporting-is-added), and this notice is
  updated before the release that ships them.

This table comes from a source audit of `main` on 2026-11-28. That audit is not
finished, and the open areas are listed at the end. If you find a network path
that is not listed here, report it as a security issue
([docs/SECURITY.md](docs/SECURITY.md#2-reporting-a-vulnerability)).

---

## 1. What runs without a click (default on)

These start when you open a repository or a view. Each one goes to a service your
repository already uses, through your own `gh` or package-manager setup.

| What | When | Destination and what is sent | Turn it off | Source |
| --- | --- | --- | --- | --- |
| **GitHub alert scan** (Dependabot, code scanning) | Opening a trusted repository with a GitHub remote | GitHub API, via your `gh` CLI and its login. Sends the repository owner and name. | Settings: **Check GitHub alerts on launch** | `src/lib/stores/interfaceStore.ts` (`autoScanGithubAlerts: true`), `src/App.svelte`, `src-tauri/src/commands/forge.rs` |
| **Author avatars** | Drawing the commit graph and commit table | Your webview loads `https://avatars.githubusercontent.com/...` directly, so GitHub's image CDN sees your IP address and user agent. For authors without a GitHub noreply address, `gh api graphql` asks the repository's GitHub host which account authored given commit hashes. It sends commit hashes, not email addresses. At most 5 queries per lookup. | Settings: **GitHub profile pictures** | `src/lib/authors/githubAvatars.ts`, `src-tauri/src/github/avatars.rs` |
| **Health dependency audit** | Showing **Insights → Health** (scheduled automatically; **Scan local** reruns it) | Runs each audit CLI that is installed. `npm audit`, `bun audit` and `npm outdated` send the dependency list to your npm registry. `cargo audit` runs with `--no-fetch` and never downloads its advisory database, so its results are only as current as your last `cargo audit` in a terminal (Health says so, and says how to get the database when it is missing). `pip-audit`, `govulncheck` and `composer audit` query their advisory services. `bundler-audit check` and `cargo deny --offline` use local data. `cargo crev verify` was not audited. | No setting found. Leave Health closed, or uninstall the CLI. | `src/lib/components/HealthPanel.svelte`, `src-tauri/src/analyzer/deps.rs` |
| **Work and GitHub panels** | Opening or refreshing the Work or GitHub panel. Workflow runs are polled while a run is in progress. | GitHub API via `gh`. Sends the repository owner, name and branch. | Do not open the panel. | `src/lib/work/load.ts`, `src/lib/components/GitHubPanel.svelte`, `src-tauri/src/commands/forge.rs` |
| **Agent CI watcher** | Background, only for trusted repositories that have an agent attempt branch (`gitpulse/…`) | GitHub Actions API via `gh`. Sends the repository and branch. Limited to 2 repositories per 5 s sweep and 40 calls per 10 minutes. | No setting found. It stays idle in repositories without attempt branches. | `src-tauri/src/workbench/ci_watch.rs` |
| **Manvi steward** | Every 180 s (`enabled: true`) when Manvi is configured. That includes Manvi's built-in cloud default when a Claude key or account is present. | Uses whatever model Manvi is set to, through `work.assist.complete`. Local mode stays on your machine. Cloud mode sends a host-load and disk summary to the Claude API. Under critical disk pressure it also sends a list of cleanup candidates. Whether calm ticks skip the model call is not yet verified. | Settings: **Manvi system steward**. Or keep Manvi in local mode (`manvi use`). | `src-tauri/src/tool_config.rs`, `src-tauri/src/harness/steward.rs` |

---

## 2. What runs only when you ask, or after you opt in

| What | Default | Destination and what is sent | Source |
| --- | --- | --- | --- |
| **Git fetch, pull, push, clone, PR checkout** | You click it | Your configured Git remotes, with your own Git credentials. `GIT_TERMINAL_PROMPT=0` is set. | `src-tauri/src/commands/remote.rs`, `src-tauri/src/github/pr_worktree.rs` |
| **Auto-fetch** | **Off** | Runs `git fetch --all` against your remotes every 10 minutes by default (5–240 min, slower for background tabs). | `src/lib/repos/autoFetch.ts`, `src-tauri/src/engine/git_writer.rs` |
| **Release check** | **Off** (Settings → Updates) | Sends one `git ls-remote --tags` to `https://github.com/bharathvbcr/GitPulse`. It runs outside any repository and ignores your Git config and credential helpers. It then sends an HTTPS `HEAD` for each of up to 5 newer release checksum files. There are no tokens, repository paths or hardware details, and the beta choice is applied locally. It runs at launch, then once a day after a check that finished. A check that fails is retried on the next hourly tick. | `src-tauri/src/updates/mod.rs`, `src/lib/updates/updateCheck.ts`, `src-tauri/src/tool_install/release.rs` |
| **GitHub actions** (create issue, view or diff a PR, run, rerun or cancel a workflow) | You click it | Your repository's GitHub host via `gh`, with the text you wrote. Diagnostics are never attached on their own. Posting verify status to GitHub is off until you turn it on per repository. | `src-tauri/src/commands/forge.rs`, `src-tauri/src/workbench/verify_status.rs` |
| **Firebase App Hosting** | You click it | Google Cloud via your `firebase` CLI. Listing can enable an API on your project, so it never runs on its own. | `src-tauri/src/firebase/mod.rs` |
| **Built-in AI** (commit messages, explanations, branch names, plans) | You click it | The built-in client is loopback-only and refuses a non-loopback address. Through Manvi, the diff leaves your machine only in Manvi's cloud mode (the Claude API), which you have to choose. | `src-tauri/src/ai/http.rs`, `src-tauri/src/ai/mod.rs` |
| **Optional tool installs** (DevCouncil, Manvi) | You click it | `cargo install --git https://github.com/bharathvbcr/DevCouncil.git` and `go install` for Manvi, from their public repositories. | `src-tauri/src/tool_install/mod.rs` |
| **Mavi, terminals and agent sessions** | You start them | The agent CLIs you run (`claude`, `codex`, …) and SSH hosts you name. The SSH connection uses `BatchMode=yes` and `StrictHostKeyChecking=yes`. These tools have their own network behavior and privacy terms. | `src-tauri/src/mavi/` |
| **HTML file preview** | You open an `.html` file | The preview frame may load `https:` images the file references, so those hosts see your IP. Scripts, forms and frames are blocked. | `src/lib/files/htmlPreview.ts` |
| **Markdown images** | Withheld | Remote images in repository Markdown render as placeholders and load only when you click one. | `src-tauri/src/markdown/mod.rs` |
| **Browser pane** (macOS) | You open it | Navigates to loopback addresses only. It is a plain webview with no access to Waylode commands. A local page you load can still fetch remote resources itself. | `src-tauri/src/browser/mod.rs` |
| **Links in Help and in the app** | You click them | They open in your system browser. Nothing is appended to the URL. | `src/App.svelte` |
| **Remote control and team features (Labs)** | **Off**. Remote control is disabled and the app runs in offline mode, which opens no socket and touches no Keychain item. | When enabled, signed and end-to-end encrypted requests go to the configured relay (default `wss://relay.gitpulse.dev`). Until the stable release, the relay runs on temporary domains, so the default address can change between preview builds; it is set in `src-tauri/src/remote/config.rs` (`DEFAULT_CLOUD_RELAY_URL`), and may differ from the relay that is live at any moment. With remote control on, terminal command blocks and agent activity can reach the paired session. These features are documented with the Labs edition, not here. | `src-tauri/src/remote/config.rs`, `src-tauri/src/remote/tunnel.rs`, `src-tauri/src/remote/relay_http.rs` |

What does **not** use the network:

- The secrets scan runs Kingfisher with `--no-validate --no-update-check`.
- Lappi uses a local socket only.
- **Open Diagnostics** copies a redacted report to your clipboard and uploads nothing.

---

## 3. What stays on your machine

| Data | Where |
| --- | --- |
| App settings, tool configuration, the profile task store (`workbench.sqlite`), remote-control settings | macOS `~/Library/Application Support/Waylode` · Windows `%APPDATA%\Waylode` · Linux `$XDG_CONFIG_HOME/waylode` (a legacy `GitPulse` folder is migrated) |
| Update-check cache and other caches | macOS `~/Library/Caches/Waylode` · Windows `%LOCALAPPDATA%\Waylode\Cache` · Linux `$XDG_CACHE_HOME/waylode` |
| Code index (DevMap) and DevCouncil state | `<repo>/.devcouncil/` |
| Agent lane claims and messages | `<git-common-dir>/gitpulse/lanes/` |
| Interface preferences, auto-fetch and diagnostics history | The app's webview local storage |
| Anthropic API key for Manvi cloud mode | The macOS Keychain |
| Logs | macOS `~/Library/Logs/Waylode` |

You can delete any of these. Repository trust is granted and revoked in
**Settings → Privacy & Permissions**, and revoking it stops hooks, watchers,
indexing and MCP writes for that repository.

The webview's Content Security Policy (`src-tauri/tauri.conf.json`) has
`connect-src 'self' ipc: http://ipc.localhost`. The page itself cannot make
network requests. The only remote loads it allows are `https:` images, which is
how avatars load.

---

## 4. Third parties you connect

Git hosts, GitHub (`gh`), Firebase, package registries, model providers (through
Manvi or the agent CLIs you run) and SSH hosts each receive what is described
above. Their own privacy terms apply. Waylode uses your existing logins for them
and does not copy or store your GitHub token or SSH keys.

---

## 5. Audit gaps

The audit has not yet traced these areas:

- the non-relay paths of `waylode-ptyd` and `wayloded`, and `waylode-hook`
- MCP tools other than the team tools, and the MCP configs under `plugins/`
- submodule update and remote prune
- the Fleet view's scan trigger
- the "automatic task suggestions" named in `docs/SECURITY.md`
- the steward's calm-tick path
- sign-in and account code (24 files matched a search and were not all read)
- which crate pulls `reqwest` into `src-tauri/Cargo.lock`
- Windows- and Linux-only code
- `apps/mobile` beyond its manifests

Treat these as unverified, not as clean.

See also: [Telemetry notice](TELEMETRY.md) · [Security model](docs/SECURITY.md) ·
[Legal checklist](docs/LEGAL_CHECKLIST.md) · [Notices](NOTICE) ·
[Trademarks](TRADEMARKS.md)
