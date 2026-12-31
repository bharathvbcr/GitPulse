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

- `scripts/cloud/setup.sh`: installs `devmap`, in one of two ways. Idempotent.
  - By default it downloads the prebuilt archive of DevCouncil v0.3.2 for Linux
    x86_64 or aarch64, checks it against the release's own `.sha256` file and
    installs `devmap`, `dcstore`, `dcverify` and `dcgrep`. A mismatch installs
    nothing. `DEVMAP_VERSION` picks another release tag.
  - With `--from-source` (or `DEVMAP_FROM_SOURCE=1`) it builds `devmap` with
    `cargo install` at the commit pinned by `DEVMAP_REV` in
    `.github/workflows/ci.yml` (the script reads the pin, it does not copy it),
    and the last line says where the pin came from.
  - Only the source build is known to be at the pin. Nothing in this repository
    says which commit a release was built from, so after a default install both
    the last line and the session hook say it was not checked against the pin.
  - It exits 0 even when the install fails, because a non-zero setup script
    stops the session from starting properly
    ([Script requirements](https://code.claude.com/docs/en/cloud-environments.md#script-requirements)).
    The last line is `devmap: AVAILABLE <version> ...` or
    `devmap: UNAVAILABLE: <reason>`. An argument it does not know is one such
    reason: it is named, and nothing is installed. `--strict` (or
    `DEVMAP_SETUP_STRICT=1`) exits 1 instead.
  - As root (a cloud VM) devmap is a real 0755 copy in `/usr/local/bin` and the
    stamp is in `/usr/local/share/waylode-devmap`, so the session user can run
    and check it. As a normal user it is `$HOME/.local/bin` and
    `$HOME/.local/share/waylode-devmap`. A stamp an earlier version left in a
    `gitpulse-devmap` directory beside it is still read.
- `scripts/cloud/session-start.sh`, wired as a `SessionStart` hook (matcher
  `startup|resume`, the matcher the cloud-environments page uses) in
  `.claude/settings.json`:
  - Does nothing unless `CLAUDE_CODE_REMOTE=true` or `WAYLODE_SESSION_BOOTSTRAP=1`
    (`GITPULSE_SESSION_BOOTSTRAP=1` is the older name and still works).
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
  - Reads the stamp `setup.sh` left and tells the agent what is installed: a
    source build that is at the pin in the repo's own `ci.yml`, one that is NOT,
    a release archive (named, with its match to the pin unverified), or a
    `devmap` with no stamp. Only a source build at the pin is called available
    without a caution. When devmap is missing it says DevMap is unavailable and to use source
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
   The default install needs no Rust: it downloads one archive and its checksum
   from the DevCouncil release on `github.com`, each bounded by
   `DEVMAP_DOWNLOAD_TIMEOUT` (default 120 s).
3. To build the pinned commit instead, set `DEVMAP_FROM_SOURCE=1` at the top of
   the pasted script. Rust (`rustc` and `cargo`) and Go are preinstalled
   ([Installed tools](https://code.claude.com/docs/en/cloud-environments.md#installed-tools)),
   so there is no toolchain step. The build is
   `cargo install --git ... --rev <pin> --locked`, bounded by
   `DEVMAP_INSTALL_TIMEOUT` (default 1800 s). When the repository is not beside
   it, the script fetches `ci.yml` from `raw.githubusercontent.com` (on the
   default allowlist) to read the pin and says
   `pin ... from github main ci.yml`; set `DEVMAP_REV` too to avoid that.

### Caching: read this before building from source

The environment is cached only when the setup script finishes within roughly
five minutes; the snapshot is reused for later sessions and rebuilt after about
seven days or when the script or allowed hosts change
([Environment caching](https://code.claude.com/docs/en/cloud-environments.md#environment-caching)).
The default download should fit (not measured on the VM). A
cold `cargo install` of devmap (`--from-source`) may well take longer than five
minutes on the VM (not measured, see Unverified). If it does, the environment is **not**
cached, the build runs on every new session, and the 1800 s bound is what stops
it. Lowering `DEVMAP_INSTALL_TIMEOUT` below the cache limit does not help,
because a build that is cut off leaves devmap unavailable.

### The default release is not the pin

The two ways to install do not replace each other: when the download fails, the
script reports UNAVAILABLE and does not start a source build, and the other way
round. The DevMap index has a schema of its own, and a `devmap` built from a commit
other than the one this repository expects can refuse to write an index the app made,
or leave one the app rebuilds. So the hook tells the agent to treat the answers
of a release build as unverified. Use `--from-source` where that matters more
than a short setup.

## SSH hosts

An SSH session runs on your host with that host's `~/.claude`; the cloud
`CLAUDE_CODE_REMOTE` variable is not set there. To get the same index build:

1. Run `scripts/cloud/setup.sh` once on the host (as your user, it installs
   under `~/.local`).
2. Opt in to the hook by setting `WAYLODE_SESSION_BOOTSTRAP=1` for sessions on
   that host: either `export WAYLODE_SESSION_BOOTSTRAP=1` in the remote shell
   profile, or put it in the remote `~/.claude/settings.json` under the `env`
   key (`"env": { "WAYLODE_SESSION_BOOTSTRAP": "1" }`;
   [`env` is a documented settings key](https://code.claude.com/docs/en/settings-reference#env)).
   It is deliberately not keyed off `SSH_CONNECTION`.

The hook comes from the repository's committed `.claude/settings.json`, so the
checkout on the host needs it, and Claude Code asks you to trust that folder
first.

## Headless host (build from source, unpublished)

A host with no desktop (a Linux cloud VM or an SSH machine) can run the
headless `waylode-mcp` and `waylode-hook`. This is a manual procedure: no Linux
build is published (v0.2.0-beta.2, not yet published, has `.deb` and `.AppImage` desktop installers, not a headless
bundle), `scripts/cloud/setup.sh` does not
install them, and nothing here is downloadable until the version-locked bundle
(T-27) and its toolchain probe (T-45) exist. Run these as the user the agent
sessions run as:

1. Build from a checkout of this repository, on the host or on one of the same
   architecture:
   `cargo build --release --locked --manifest-path src-tauri/Cargo.toml --no-default-features --bin waylode-hook --bin waylode-mcp --bin wayloded --bin waylode-ptyd --bin wl`.
   `--no-default-features` leaves out the desktop (the `gui` feature), so no
   Tauri, GTK or WebKit is built. `wl` is the headless Waylode CLI (`wl status`,
   `wl doctor`, `wl worktree`, ...). `bun run check:headless` compiles all five of them and runs in CI on
   Linux. The last end-to-end run was on
   2026-11-28, on an x86_64 Ubuntu 24.04 VM and in an arm64 container, before
   `waylode-ptyd` and `wl` joined the check (`specs/004-remote-agents-and-session-posture/research.md`).
2. Put `waylode-mcp` and `waylode-hook` on that user's `PATH`, for example
   `install -m 0755 src-tauri/target/release/waylode-mcp ~/.local/bin/`.
3. Add the plugin with Claude Code's own commands, again as that user:
   `claude plugin marketplace add <checkout>` and
   `claude plugin install waylode@waylode`.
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
5. Opt the SessionStart hook in with `WAYLODE_SESSION_BOOTSTRAP=1`
   (`GITPULSE_SESSION_BOOTSTRAP=1` works too), as above.

An agent must not run `waylode-mcp trust`, and its grant forms refuse inside
an agent session (`--list` and `--revoke` are not gated: they grant nothing);
the person runs it. `waylode-mcp --help` lists every form.

To move a set-up host, or rebuild it elsewhere, pack it into one file instead of
repeating these steps: [Portable environments](PORTABLE_ENVIRONMENTS.md).

## Where `waylode-mcp` is not provided

On a cloud session `waylode-mcp` is not provided at all, and on an SSH host it
is provided only as above:

- no Linux build is published, so `scripts/cloud/setup.sh` does not install it
  and says so in its output, and
- where it is built, it refuses repositories that are not approved, inside a
  trusted folder, or inert. That grant is the person's: the desktop app on
  macOS, `waylode-mcp trust` on a headless host.

## Agents on two hosts

A cloud session, an SSH host and your Mac each have a clone of their own, and
the agent bus ends at one clone. Being in the same Claude project does not join
them.

- **What reaches another host.** Messages, their change briefs, read receipts
  and the names of the agents there, and only when a person carries a packet
  with `wl a2a export` and `wl a2a import`
  ([Agents](AGENTS_GUIDE.md#agent-to-agent-messaging)). Waylode has no network
  carrier: nothing is sent by itself, and an agent that is not listed is not
  known to be absent.
- **What Git carries.** Commits, once pushed and fetched. After a fetch,
  `waylode_merge_conflicts` also compares the remote-tracking branches with your
  worktrees and says how old that fetch is.
- **What stays.** Claims, handoffs, uncommitted files, the code graph and running
  sessions. A structured ask to an agent on another host crosses as a message, but
  whether it is open or answered is known only where it was asked: the answer that
  comes back does not close it.
- **A cloud session has neither end of this.** `wl` and `waylode-mcp` are in no
  published Linux build, so there is nothing to export or import with until one
  is published or you build them there from source. Until then, work with it
  through Git: it pushes a branch, you fetch.

## Unverified

- Whether the default release download, or `cargo install --git
  https://github.com/bharathvbcr/DevCouncil`, works from the cloud VM. `github.com` and `static.crates.io`/`index.crates.io` are on
  the default allowlist, but GitHub traffic goes through a proxy scoped to the
  repositories attached to the session
  ([GitHub proxy](https://code.claude.com/docs/en/cloud-environments.md#github-proxy)),
  and DevCouncil is not one of them. If blocked the script reports `devmap: UNAVAILABLE: ...` and the
  session proceeds without it. Check the first session's setup log.
- Which DevCouncil commit release v0.3.2 was built from, and so whether it writes
  the index schema this repository expects.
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
