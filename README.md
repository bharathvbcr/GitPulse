# Waylode

<p align="center">
  <a href="https://waylode.vbcr.dev/"><img src="https://img.shields.io/badge/website-waylode.vbcr.dev-38BDF8?style=flat&logo=safari&logoColor=white" alt="Website"></a>
  <a href="https://github.com/bharathvbcr/GitPulse/actions/workflows/ci.yml"><img src="https://github.com/bharathvbcr/GitPulse/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/bharathvbcr/GitPulse/actions/workflows/coverage.yml"><img src="https://github.com/bharathvbcr/GitPulse/actions/workflows/coverage.yml/badge.svg" alt="Coverage"></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/bharathvbcr/GitPulse"><img src="https://api.scorecard.dev/projects/github.com/bharathvbcr/GitPulse/badge" alt="OpenSSF Scorecard"></a>
  <a href="https://github.com/bharathvbcr/GitPulse/releases"><img src="https://img.shields.io/github/v/release/bharathvbcr/GitPulse?include_prereleases&sort=semver" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
  <img src="https://img.shields.io/badge/tested%20on-macOS-lightgrey" alt="Tested on macOS; beta.2 Windows and Linux installers are CI-built, with one scripted Windows 11 x64 run">
  <img src="https://img.shields.io/badge/built%20with-Tauri%202%20%7C%20Rust%20%7C%20Svelte%205-orange" alt="Tech Stack">
</p>

**A workspace, not a chat window.** Waylode is a local-first desktop app for running several coding
agents across several repositories, with a full Git client in the same window. It launches Claude Code,
Codex, Manvi, Grok and Antigravity side by side, shows you what each one is changing, and gives the agents
the same view of your work over MCP.

It is a native Rust and Tauri 2 app, free and open source.

<!-- BEGIN GENERATED: gitpulse-readme-download-link -->
[Download v0.2.0-beta.1](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) ·
<!-- END GENERATED: gitpulse-readme-download-link -->
[Getting started](docs/GETTING_STARTED.md) ·
[Documentation](docs/README.md) ·
[Agents guide](docs/AGENTS_GUIDE.md) ·
[Why Waylode](docs/WHY_WAYLODE.md) ·
[Changelog](CHANGELOG.md) ·
[Website](https://waylode.vbcr.dev/)

![Waylode on macOS: a Claude Code agent fixing two wiki pages in a worktree, with Follow agent showing each file it edits beside its terminal](docs/assets/hero-agents.webp)

## What it does

- **Shows every agent in one place.** Live sessions across your repositories, including ones Waylode did not
  launch, sit next to their worktrees and tasks.
- **Catches collisions early.** Agents can claim files and message each other, and Claude Code asks before
  editing a file that another worktree has changed.
- **Shows what an edit could break.** With the separate `devmap` CLI installed, you and your agents can look
  up callers, blast radius and affected tests.
- **Limits the damage.** Commands from Claude Code (and Cursor, if you turn that on) pass through a policy gate, and commits and pushes made in
  Waylode are scanned for secrets.
- **Keeps the machine usable.** Terminal and task agent launches are refused when memory or disk runs low, and heavy builds
  wait their turn.
- **Tracks the work.** Agents file follow-up tasks on a shared board, and can mark one Done only after
  verification passes.
- **Includes the Git client.** Commit graph, diffs, staging, conflict editor, stacked branches, reflog, pull
  requests and Actions.

Some of these work only with certain agents or on macOS. The [feature reference](docs/FEATURES.md) gives the
details and limits, and [Why Waylode](docs/WHY_WAYLODE.md) compares it with other tools.

| Task board | Agents |
| --- | --- |
| ![Task board with backlog, ready, in-progress, review and done columns](docs/assets/tasks-board.webp) | ![Agents view listing every agent session and its checkout](docs/assets/agents-tree.webp) |
| **Blast radius** | **Conflict editor** |
| ![Diff view with the blast radius of a change](docs/assets/blast-radius.webp) | ![Three-way conflict editor resolving a README merge conflict](docs/assets/conflicts.webp) |

## Install

<!-- BEGIN GENERATED: gitpulse-readme-release-status -->
The latest published GitHub pre-release is [`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) (macos only). `v0.2.0-beta.2` (adding macos, windows, linux installers) is not yet published on GitHub Releases; see [Releases](https://github.com/bharathvbcr/GitPulse/releases) for current downloads.
<!-- END GENERATED: gitpulse-readme-release-status -->

| Platform | Status |
| --- | --- |
| macOS | Developed and tested here. Signed and notarized from beta.2, which needs a Mac with Apple silicon |
| Windows | From beta.2. Built and tested in CI, with one scripted run on Windows 11 x64. Not code-signed |
| Linux | From beta.2. Built and tested in CI, never tested by hand |

1. [Install Waylode](docs/INSTALLATION.md) and Git. On macOS, move the app to `/Applications` before opening it.
   beta.1 installs as `GitPulse.app` and is not notarized, so follow the [macOS steps](docs/INSTALLATION.md#macos) to open it.
2. Open a repository and choose **Trust and Open**. Trust lets its hooks and project tools run with your
   account's permissions.
3. Connect your agents in **Settings → Agents → Connect your agent**.

DevMap, Manvi, the GitHub CLI and local model servers are optional; add them from
**Help → Set Up Optional Tools**. [Getting started](docs/GETTING_STARTED.md) covers your first repository, and
[Build from source](docs/BUILD_FROM_SOURCE.md) sets up the whole toolchain.

## Find your way around

Waylode has 5 views. **Fleet**, **Tasks**, **Agents** and the terminal dock are available from all of them.

| View | What you do there |
| --- | --- |
| **Work** | Track work in flight, resolve conflicts, manage worktrees and tasks |
| **Manvi** *(from beta.2)* | Talk to a coding agent (Claude Code, Codex or your own ACP agent), approve its tool calls, review each turn's changes and delegate work to other agents |
| **Code** | Browse, search and blame files; explore the code map |
| **History** | Follow commits, review diffs, find recovery points |
| **Insights** | Check activity, coverage, dependencies, secrets and disk use |

The [view reference](docs/VIEW_REFERENCE.md) describes each one.

## Privacy and trust

- Repository and task state stay on your machine, and no analytics dependency is included. A full network audit
  is still pending. Waylode uses the network for Git remotes, GitHub, release checks, tool downloads and the
  providers you configure.
- Hooks, helpers and MCP changes stay off until you trust a repository. Only a person can grant trust, in the
  app or with `waylode-mcp trust` on a headless Linux host; the MCP server never grants it.
- A worktree is not an OS sandbox. Read [security and trust](docs/SECURITY.md) before you give agents wide access.

See also [permissions](docs/ONBOARDING.md), [privacy](PRIVACY.md) and [telemetry](TELEMETRY.md).

## Performance

Published commit-graph timings are generated exclusively from CI-attested schema-2 telemetry manifests in `docs/perf-snapshots/*.json` (never from local-laptop copies).

<!-- perf-table:start commit-graph-summary -->
| Host class | Mode | CI Run | Commit | Load1 | Bench | Row | min-of-N | p50 | p95 | spread | noise floor | Counters |
| --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| `dedicated-macos-aarch64` | pending attestation | — | — | — | — | _Awaiting fresh Tier 2 CI run on dedicated-macos-aarch64 (local-laptop timings are no longer reused)_ | — | — | — | — | — | — |
| `linux-x86_64` | pending attestation | — | — | — | — | _Awaiting fresh Tier 1 CI run emitting schema-2 dispersion and harness-wide noise_floor_ns_ | — | — | — | — | — | — |

_Generated by `node scripts/generate-perf-docs.mjs` from CI-attested schema-2 manifests in `docs/perf-snapshots/*.json`. Full methodology, host load, stub disclosure, and real-repository / soak harnesses live in [docs/PERFORMANCE.md](docs/PERFORMANCE.md)._
<!-- perf-table:end -->

## How it fits together

[DevCouncil](https://github.com/bharathvbcr/DevCouncil) is a set of components and modules for code
intelligence and verification. [Manvi](https://github.com/bharathvbcr/Manvi) wraps them in an agent harness.
Waylode uses Manvi for policy, tasks and agent hosting, and reads DevCouncil's code index directly. See
[architecture](docs/ARCHITECTURE.md) and [module integration](docs/MODULE_INTEGRATION.md).

The desktop app is free and needs no account. [Waylode Labs](docs/LABS.md), an optional hosted service for
teams and device sync, is in development.

## Contribute

You need Bun 1.4.2, Node.js 22.12 or newer (22.x), Rust 1.100+, Go 1.27 (`go/go.mod`: `go 1.27.0`, `toolchain go1.27.5`) and your platform's native build tools.

```sh
git clone https://github.com/bharathvbcr/GitPulse.git
cd GitPulse
bun install --frozen-lockfile
git config core.hooksPath .githooks
bun run tauri dev
```

Run `bun run ci:local` before opening a pull request. [CONTRIBUTING.md](CONTRIBUTING.md) lists every command,
and there are [good first issues](docs/GOOD_FIRST_ISSUES.md). For questions and bug reports, see
[SUPPORT.md](SUPPORT.md). Report vulnerabilities [privately](docs/SECURITY.md), not in a public issue.

### Contributors

Every kind of contribution counts. [Recognition](CONTRIBUTING.md#recognition) explains how to be added here.

<!-- ALL-CONTRIBUTORS-LIST:START - Do not remove or modify this section -->
<!-- prettier-ignore-start -->
<!-- markdownlint-disable -->
<!-- ALL-CONTRIBUTORS-LIST:END -->
<!-- markdownlint-restore -->
<!-- prettier-ignore-end -->

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option. Third-party credits are
in [NOTICE](NOTICE). The Waylode name, its former name `GitPulse`, and their logos are
[trademarks](TRADEMARKS.md) and are not covered by those licenses.

© 2026 Bharath Chandra Vaddaram
