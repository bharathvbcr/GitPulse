# Portable environments

Pack a working Waylode environment into one file, and rebuild it on another
machine: a Linux host, a VM from any provider or hypervisor, or a container. The
tool is a shell script, [`scripts/cloud/portable.sh`](../scripts/cloud/portable.sh).
It talks to no Waylode service and needs no account.

## Move or rebuild a machine

On the machine you have, inside the repository:

```sh
scripts/cloud/portable.sh pack --out ~/env.tar --agent claude
```

It prints the file's SHA-256 and the command for the other side. Copy the file across
in any way you like (`scp`, a volume, a USB stick), then run that command on the new
machine, with the folder you want:

```sh
echo '<sha256>  env.tar' | sha256sum -c - && tar -xof - < env.tar &&
  waylode-portable/portable.sh up --dest ~/work/repo
```

Keep the first part. The bundle holds programs that `up` runs, so check that the file
is the one you packed before you run anything in it. With a `portable.sh` you already
have there, `portable.sh up env.tar --dest ~/work/repo --expect <sha256>` does the same.

Two steps stay yours, because neither may travel in a file:

- approve the repository: `waylode-mcp trust ~/work/repo`, in your own terminal;
- sign in to the agents you use.

`--trust` on `up` approves the folder without asking, for a setup script you run
yourself. It is refused inside an agent session.

## What is carried

| Carried | Not carried |
| --- | --- |
| The headless suite: Waylode, DevCouncil and Manvi | The desktop app |
| Every branch, tag and commit, pushed or not | Uncommitted changes, ignored files, stashes, commits on no branch, and the `refs/gitpulse/*` and `refs/waylode/*` stash backups and snapshot refs Waylode keeps (excluded from `repo.bundle`) |
| Remote addresses, upstream branches, commit name and email | Passwords in remote addresses, remotes that need a helper program, hooks, aliases, every other Git setting |
| Tasks, ledger, terminal history, campaigns and restack records | Approvals; the code index, which `up` builds |
| The name and exact version of each `--agent` | The agents' own files, settings and sign-ins |

- **Uncommitted work.** `pack` stops and lists what it would leave behind, in every
  worktree and submodule, and any worktree it cannot read. Commit it, or pass
  `--leave-uncommitted`. It does not list ignored files, such as `.env`.
- **One repository per bundle.** The task board, terminal history, and campaign and
  restack records belong to your Waylode profile, so the bundle holds those of *every*
  repository in it. Records that an older version left as files and this one has not read
  yet travel too, for the packed repository only. The records are re-keyed and their paths
  changed to `--dest`, but the Git snapshots that restack records name
  (`refs/gitpulse/*` and `refs/waylode/*`) are not in `repo.bundle`.
- **Submodules and Git LFS files** are not in the bundle; `pack` says so when a
  repository has them. Push a submodule's commits first: the target downloads them.
- **Treat the file as private.** It holds your code and task history, and is not
  scanned for secrets or encrypted. It is written so that only you can read it.

## The suite in the bundle

By default `pack` carries the binaries installed on this machine, and says that they are
unverified. A bundle made on an x86_64 host runs on x86_64. Binaries built with `bootstrap.sh --from-source` also
need a target whose C library is at least as new as this machine's. `up` starts them
before it installs them, and installs nothing if one fails.

To cover both architectures, or to pack on a Mac, pass release archives, once per
architecture:

```sh
scripts/cloud/portable.sh pack --out env.tar \
  --suite waylode-suite-<version>-x86_64-unknown-linux-musl.tar.gz \
  --suite waylode-suite-<version>-aarch64-unknown-linux-musl.tar.gz
```

An archive is checked against `Waylode_<version>_SHA256SUMS.txt` when that file is in
the same folder; otherwise `pack` says it is unverified. The signature beside it
(`.asc`) is carried too, and a target that has the release key asks for it: there, a
suite taken from a machine needs `--allow-unsigned-suite`. By default,
`scripts/cloud/bootstrap.sh` downloads the prebuilt signed Linux musl suite archive
and checksums from GitHub Releases; pass `scripts/cloud/bootstrap.sh --from-source`
when building offline or from a custom revision.

## Which programs it uses

`pack` and `up` use programs from absolute `PATH` entries only, and none that lies in the
repository they are about, in one of its worktrees, or in the repository you run them
from. A link that leads there counts as lying there, and a folder in which one of the
basic tools is such a link is passed over. If a program they need is only there, they stop
and name it. `up` holds its own program folder, `~/.local/bin` or `/usr/local/bin`, to the
same rule; a folder you pass yourself with `--bin-dir` is used as it is.

If your home folder is itself a Git repository, run them from another folder: everything
in it, `~/.local/bin` included, belongs to the repository you run them from.

## What `up` needs and does

The target needs `git`, `tar`, and `npm` if the bundle names an agent. Only the agent
install uses the network.

On Linux, contained agent sessions also require host containment packages:

- **`bubblewrap` (`/usr/bin/bwrap`)** for mount/PID/network namespaces and secret-path
  masking.
- **`passt` (`/usr/bin/pasta`)** for `EgressMode::Allowlist` network-namespace proxy
  forwarding.
- **Non-root execution**: both Waylode and Manvi refuse native Landlock fallback when
  real, effective, or saved UID is `0` (root), because Landlock does not restrict
  `chmod` or signals on root-owned files and processes. Root sessions without working
  `bwrap` therefore fail closed on all modes. Run workloads as an ordinary unprivileged
  user (such as `waylode`).

`Containerfile.headless` bundles both packages, and the cloud-init templates install
`bubblewrap` (plus `passt` on distributions whose package repositories provide it, such
as Debian 12 and Ubuntu 24.04). On manual Linux hosts, install both with your
distribution's package manager (for example `apt-get install bubblewrap passt`).

Validate host readiness before running workloads with `wl doctor` (or `wl doctor --json`),
which probes base `bwrap`, `pasta` allowlist transport, and Landlock fallback eligibility
separately.

1. Checks every file against the bundle's checksums, which shows that it is undamaged.
2. Installs the suite. A Waylode, DevCouncil or Manvi program that is already
   there and differs is left alone unless you pass `--replace-suite`; `--skip-suite`
   uses what is installed.
3. Restores the repository into `--dest`, which must be new or empty. A mounted volume
   works.
4. Restores Waylode's state and moves it to the new path. If this host already has
   tasks, terminal history, or campaign or restack records, it stops:
   `--replace-profile` replaces those of every repository on it.
5. Installs the agents, each version in its own folder, and builds the code index.

Run `up` again after a failure. Finished steps are skipped, and a repository it has
restored is never overwritten. If it was killed while restoring the state, it asks for
`--replace-profile`, because it cannot tell its own half-restored tasks from yours.

## Containers

The headless image already includes the suite, `bubblewrap` (`/usr/bin/bwrap`), and
`passt` (`/usr/bin/pasta`), and defaults to the unprivileged `waylode` user. Pack with
`--no-suite` and use `--skip-suite`:

```sh
podman build -f Containerfile.headless -t waylode-headless .
podman run -d --name work \
  --security-opt label=disable \
  --security-opt seccomp=unconfined \
  waylode-headless
podman exec -i work tar -xof - -C /tmp < env.tar
podman exec work /tmp/waylode-portable/portable.sh up --skip-suite --dest /home/waylode/workspace/repo
podman exec work wl doctor --json
```

Running `bwrap` and `pasta` inside a container requires the container runtime to permit
unprivileged user, mount, and network namespaces. Default Docker and Podman seccomp and
AppArmor/SELinux profiles block `clone(CLONE_NEWUSER)` and `mount`, so pass
`--security-opt seccomp=unconfined --security-opt apparmor=unconfined` on Docker (or
`--security-opt label=disable --security-opt seccomp=unconfined` on Podman), or supply a
custom seccomp profile that allows user-namespace creation without granting
`--privileged`. Hosts that set `kernel.apparmor_restrict_unprivileged_userns=1` (Ubuntu
23.10 and later) need the same, or an AppArmor profile that permits `userns` for
`/usr/bin/bwrap` and `/usr/bin/pasta`. Keep the container user non-root (`waylode`)
rather than UID `0`.

The image has no Node.js, so add it to your own image before you name agents.
