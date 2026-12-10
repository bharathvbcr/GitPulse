# Cloud, SSH and Remote Control sessions

What a Claude Code session can use of Waylode when it is not running on your
Mac. Short version: DevMap yes (if installed). Waylode Insights only on a host
where you built the headless `waylode-mcp` from source and a person trusted the
repository there ([Headless host](#headless-host-build-from-source-unpublished));
no Linux build is published, so nothing installs it for you.

Platform facts below are cited to the Claude Code documentation as read on
2026-11-23 (`cloud-environments`, `settings`, `hooks`, `claude-code-on-the-web`
under `https://code.claude.com/docs/en/`). Anything not cited is under
[Unverified](#unverified).

## What works where

| Surface | Runs on | DevMap | `waylode-mcp` / Insights |
| --- | --- | --- | --- |
| Cloud session (claude.ai/code) | Anthropic VM, Ubuntu 24.04 x86_64 ([cloud-environments, What's available in cloud sessions](https://code.claude.com/docs/en/cloud-environments.md#whats-available-in-cloud-sessions)) | Yes, if the environment setup script installed it | No: the setup script does not install it |
| SSH session | Your Linux host, its own `~/.claude` | Yes, after running `scripts/cloud/setup.sh` there | Only if you built the headless `waylode-mcp` from source on that host and a person trusted the repository there |
| Remote Control | Your Mac; the phone/web is only a window ([claude-code-on-the-web](https://code.claude.com/docs/en/claude-code-on-the-web.md)) | Yes (it is your local session) | Yes (it is your local session) |

A cloud session reads the repository's committed `.claude/settings.json` (in a
session with one repository) and never your `~/.claude/settings.json`
([settings, Settings in cloud sessions](https://code.claude.com/docs/en/settings.md#settings-in-cloud-sessions)).
That is why the hook lives in the repository and the install lives in the
environment.

The SessionStart hook does **not** run in a session with several repositories,
or in a cloud thread inside a project; install DevMap in the setup script for
those and the agent will find it on PATH
([cloud-environments, Limitations in cloud sessions](https://code.claude.com/docs/en/cloud-environments.md#limitations-in-cloud-sessions)).

## Pieces

- `scripts/cloud/setup.sh`: installs `devmap` at the commit pinned by
  `DEVMAP_REV` in `.github/workflows/ci.yml` (the single source of truth; the
  script reads it, it does not copy it). Idempotent. It exits 0 even when the
  install fails, because a non-zero setup script stops the session from
  starting properly
  ([Script requirements](https://code.claude.com/docs/en/cloud-environments.md#script-requirements)).
  The last line is `devmap: AVAILABLE <version> ...` or
  `devmap: UNAVAILABLE: <reason>`, and it says where the pin came from. `--strict`
  exits 1 instead.
  - As root (a cloud VM) devmap is a real 0755 copy in `/usr/local/bin` and the
    stamp is in `/usr/local/share/gitpulse-devmap`, so the session user can run
    and check it. As a normal user it is `$HOME/.local/bin`.
  - Pass `--with-radar` (or set `WAYLODE_WITH_RADAR=1`) to also delegate to
    `scripts/install-radar.sh` for `waylode-hook` and the minimal Claude plugin
    bundle while keeping the non-blocking exit-0 cloud default (unless `--strict`
    is set).
- `scripts/install-radar.sh`: one-command headless installer and self-extracting
  Claude Code plugin bundle for `waylode-hook` (and optionally `waylode-mcp`
  with `--with-mcp`). Installs binaries into `~/.local/bin` (or `/usr/local/bin`
  as root), extracts the minimal `plugins/waylode/` hook manifests into
  `~/.local/share/waylode/plugin` without a full repository checkout, registers
  `waylode@waylode` via `claude plugin` when the `claude` CLI is on `PATH`, and
  supports `--demo` to verify `waylode-hook collision-guard` across two
  temporary worktrees.
- `scripts/cloud/session-start.sh`, wired as a `SessionStart` hook (matcher
  `startup|resume`, the matcher the cloud-environments page uses) in
  `.claude/settings.json`:
  - Does nothing unless `CLAUDE_CODE_REMOTE=true` or `GITPULSE_SESSION_BOOTSTRAP=1`.
  - Never downloads or installs anything.
  - Runs `devmap build --manifest` (bounded to 120 s).
  - Says what `waylode-mcp` (or the legacy `gitpulse-mcp`) is on this host,
    from what is on `PATH`: absent, it says it is not installed; present, it
    reports the bounded `--version` and the real outcome of one bounded
    read-only probe of this repository (`waylode_status`): it answered, it
    refused with `REPOSITORY_TRUST_REQUIRED`, it timed out, or it failed. An
    answer that says part of itself is incomplete (exit 3, which the real
    server gives while the code graph is not built yet) still counts as an
    answer. An answer is not a claim that the repository is trusted: a repository whose
    own Git setup runs nothing answers reads without approval. A probe that
    could not run is never reported as available. The hook never runs `trust`.
  - Compares the installed build's stamp with the pin in the repo's own `ci.yml`
    and tells the agent when it is NOT at the pin, is the stale release, or has
    no stamp. When devmap is missing it says DevMap is unavailable and to use source
    inspection; the separate `waylode-mcp` note follows and may say it answered.
- `.devcontainer/setup.sh` calls the same installer (`--strict`).

`.claude/settings.json` is un-ignored in `.gitignore` for this: it has to be
committed for a cloud session to see it.

## Cloud environment setup

1. At claude.ai/code open the environment settings and the **Setup script** row.
   You can paste the script or choose a file up to 64 KB
   ([Add a setup script](https://code.claude.com/docs/en/cloud-environments.md#add-a-setup-script)).
2. Paste the full contents of `scripts/cloud/setup.sh`. It is a Bash script run
   as root on Ubuntu 24.04 before Claude Code launches
   ([Setup scripts](https://code.claude.com/docs/en/cloud-environments.md#setup-scripts)).
   When the repository is not beside it, the script fetches `ci.yml` from
   `raw.githubusercontent.com` (on the default allowlist) to read the pin and
   says `pin ... from github main ci.yml`; set `DEVMAP_REV` at the top of the
   pasted script to avoid that.
3. Rust (`rustc` and `cargo`) and Go are preinstalled
   ([Installed tools](https://code.claude.com/docs/en/cloud-environments.md#installed-tools)),
   so there is no toolchain step. The install is a source build
   (`cargo install --git ... --rev <pin> --locked`), bounded by
   `DEVMAP_INSTALL_TIMEOUT` (default 1800 s).

### Caching: read this before relying on the build

The environment is cached only when the setup script finishes within roughly
five minutes; the snapshot is reused for later sessions and rebuilt after about
seven days or when the script or allowed hosts change
([Environment caching](https://code.claude.com/docs/en/cloud-environments.md#environment-caching)).
A cold `cargo install` of devmap may well take longer than five minutes on the
VM (not measured, see Unverified). If it does, the environment is **not**
cached, the build runs on every new session, and the 1800 s bound is what stops
it. Lowering `DEVMAP_INSTALL_TIMEOUT` below the cache limit does not help,
because a build that is cut off leaves devmap unavailable.

### The stale release fallback

The only Linux release is DevCouncil v0.2.3, x86_64 only, which writes store
schema 22 while the current schema is 29. `setup.sh` uses it only when you pass
`--allow-stale-release` (or `DEVMAP_ALLOW_STALE_RELEASE=1`), after the source
build failed, and only when the tarball's sha256 equals the value pinned in the
script (taken from the published `.sha256` and cross-checked against the GitHub
release asset's own digest). A mismatch discards the download and reports
UNAVAILABLE. The session hook warns the agent when the stale build is the one
installed.

## SSH hosts

An SSH session runs on your host with that host's `~/.claude`; the cloud
`CLAUDE_CODE_REMOTE` variable is not set there. To get the same index build:

1. Run `scripts/cloud/setup.sh` once on the host (as your user, it installs
   under `~/.local`).
2. Opt in to the hook by setting `GITPULSE_SESSION_BOOTSTRAP=1` for sessions on
   that host: either `export GITPULSE_SESSION_BOOTSTRAP=1` in the remote shell
   profile, or put it in the remote `~/.claude/settings.json` under the `env`
   key (`"env": { "GITPULSE_SESSION_BOOTSTRAP": "1" }`;
   [`env` is a documented settings key](https://code.claude.com/docs/en/settings-reference#env)).
   It is deliberately not keyed off `SSH_CONNECTION`.

The hook comes from the repository's committed `.claude/settings.json`, so the
checkout on the host needs it, and Claude Code asks you to trust that folder
first.

## Headless host (build from source, unpublished)

A host with no desktop (a Linux cloud VM or an SSH machine) can run the
headless `waylode-mcp` and `waylode-hook`. This is a manual procedure: no Linux
build is published (v0.2.0-beta.2 publishes `.deb` and `.AppImage` desktop installers, not a headless
bundle), `scripts/cloud/setup.sh` does not
install them, and nothing here is downloadable until the version-locked bundle
(T-27) and its toolchain probe (T-45) exist. Run these as the user the agent
sessions run as:

### One-command radar setup and `--demo` verification

If you want `waylode-hook` and Claude Code's edit-time collision radar hooks
without cloning the whole repository or copying binaries by hand, run the
self-extracting installer as the user the agent sessions run as:

```bash
curl -fsSL https://raw.githubusercontent.com/bharathvbcr/GitPulse/main/scripts/install-radar.sh | bash
```

Or from an existing checkout:

```bash
scripts/install-radar.sh          # installs waylode-hook + minimal plugin bundle
scripts/install-radar.sh --with-mcp  # also builds and installs waylode-mcp
scripts/install-radar.sh --demo   # verifies collision-guard across two temporary worktrees
```

What `scripts/install-radar.sh` does:

- Installs `waylode-hook` (and `waylode-mcp` when `--with-mcp` is passed) into
  `~/.local/bin` (or `/usr/local/bin` when run as root), reusing an existing
  install or local checkout build before falling back to a headless `cargo`
  source build (`--no-default-features`).
- Extracts only the minimal `plugins/waylode/` hook manifests
  (`PreToolUse` `collision-guard` and `command-gate` plus plugin metadata) into
  `~/.local/share/waylode/plugin`, so no full Git checkout is required.
- Idempotently runs `claude plugin marketplace add ~/.local/share/waylode/plugin`
  and `claude plugin install waylode@waylode` when the `claude` CLI is present
  (or prints the exact commands to run once `claude` is installed).
- With `--demo`, creates a temporary Git repository with two linked worktrees,
  edits a file in one worktree, pipes a synthetic `PreToolUse` payload for the
  second worktree into `waylode-hook collision-guard`, prints the warning and
  its `FileLevel` or symbol status, and removes the temporary directory on exit.

In cloud or SSH bootstrap scripts, pass `scripts/cloud/setup.sh --with-radar`
to run `scripts/install-radar.sh` alongside `devmap` while preserving the
non-blocking exit-0 cloud default.

### Manual build and registration steps

1. Build from a checkout of this repository, on the host or on one of the same
   architecture:
   `cargo build --release --locked --manifest-path src-tauri/Cargo.toml --no-default-features --bin waylode-hook --bin waylode-mcp --bin wayloded --bin waylode-ptyd`.
   `--no-default-features` leaves out the desktop (the `gui` feature), so no
   Tauri, GTK or WebKit is built. `bun run check:headless` compiles all four of them and runs in CI on
   Linux. The last end-to-end run was on
   2026-11-28, on an x86_64 Ubuntu 24.04 VM and in an arm64 container, before
   `waylode-ptyd` joined the check (`specs/004-remote-agents-and-session-posture/research.md`).
2. Put `waylode-mcp` and `waylode-hook` on that user's `PATH` (or let
   `scripts/install-radar.sh` place them in `~/.local/bin/`), for example
   `install -m 0755 src-tauri/target/release/waylode-mcp ~/.local/bin/`.
3. Add the plugin with Claude Code's own commands, again as that user (done
   automatically by `scripts/install-radar.sh` when `claude` is on `PATH`):
   `claude plugin marketplace add ~/.local/share/waylode/plugin` (or `<checkout>`)
   and `claude plugin install waylode@waylode`.
4. Trust each repository, in a terminal, by the person who owns the host:
   `waylode-mcp trust <path>` shows the repository and asks them to type its
   folder name (over ssh: `ssh -t <host> waylode-mcp trust <path>`).
   `waylode-mcp trust --folder <dir>` trusts every repository inside `<dir>`,
   including ones added later; `--list` shows each grant and who recorded it;
   `--revoke <path>` removes one. `trust` exists only in this headless build:
   the copy inside the desktop app says so and exits 1. Before any grant, a
   repository whose own Git setup runs no program (an *inert* one) still
   answers Git and the read tools; the other tools refuse and name this
   command. [Security](SECURITY.md#explicit-repository-trust) says what the
   command can and cannot prove on a host where the agent runs as the same
   user.
5. Opt the SessionStart hook in with `GITPULSE_SESSION_BOOTSTRAP=1`, as above.

An agent must not run `waylode-mcp trust`, and its grant forms refuse inside
an agent session (`--list` and `--revoke` are not gated: they grant nothing);
the person runs it. `waylode-mcp --help` lists every form.

## Where `waylode-mcp` is not provided

On a cloud session `waylode-mcp` is not provided at all, and on an SSH host it
is provided only as above:

- no Linux build is published, so `scripts/cloud/setup.sh` does not install it
  and says so in its output, and
- where it is built, it refuses repositories that are not approved, inside a
  trusted folder, or inert. That grant is the person's: the desktop app on
  macOS, `waylode-mcp trust` on a headless host.

## Unverified

- Whether `cargo install --git https://github.com/bharathvbcr/DevCouncil` works
  from the cloud VM. `github.com` and `static.crates.io`/`index.crates.io` are on
  the default allowlist, but GitHub traffic goes through a proxy scoped to the
  repositories attached to the session
  ([GitHub proxy](https://code.claude.com/docs/en/cloud-environments.md#github-proxy)),
  and DevCouncil is not one of them. The release download is likewise
  unconfirmed. If blocked the script reports `devmap: UNAVAILABLE: ...` and the
  session proceeds without it. Check the first session's setup log.
- How long the cold source build takes on the VM, and so whether the environment
  gets cached (see Caching).
- Whether the repository is already cloned when the setup script runs (the
  `ci.yml` fallback covers both cases).
- That `devmap build --manifest` finishes inside the hook's bound on a cold VM
  (about 20 s on an Apple-silicon Mac; not measured on the VM, and a run under
  amd64 emulation hit the 120 s bound).
- Whether `env` in a remote `~/.claude/settings.json` reaches hook processes (it
  is documented as a settings key; the hook-environment behaviour was not
  checked). The shell-profile route does not depend on it.
- The hook's worst case with the `waylode-mcp` note. The probe adds up to 10 s (`--version`) plus 20 s to the existing `devmap --version` (10 s) and build (120 s) bounds, about 160 s of the 180 s hook timeout in `.claude/settings.json`; not measured on a real host.
