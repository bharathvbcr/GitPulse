#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Makes room in memory on a Linux runner for src-tauri's builds, then runs
# the build given as arguments and reports what it left over.
#
#   bash scripts/ci-linux-rust-build.sh                 # swap and a reading
#   bash scripts/ci-linux-rust-build.sh cargo test ...  # the same, around a build
#
# Why: the library's test build is one very large rustc (14.7 GB measured with
# coverage instrumentation) on a 16 GB runner that comes with 3 GB of swap. Shards
# that built it next to the library itself lost their runner mid-build. So every
# job builds the library's unit tests on their own first, with a swap file added.
# The release build of the app is as large; its jobs only take the swap.
#
# Swap alone was not enough. The build still took 15.1 to 15.5 GB of the 16, and
# the runner's own agent had to share what was left: on 2026-12-27 six jobs
# "lost communication with the server" in the step that makes it. So it also gets a
# memory limit. Past it, the build's own pages go to swap, not the agent's.
# Measured on a machine of that size: 2.2 GB always left instead of 0.35, for 302
# seconds instead of 290.
#
# Exit status: the build's own. 1 also when the swap file cannot be added, so a
# job never goes on to build without the room it asked for.
set -euo pipefail

SWAP_FILE=/swap-ci
SWAP_GIB=10
# Left free for the build output after the swap file is made.
DISK_SPARE_GIB=10
MEMINFO="${CI_MEMINFO:-/proc/meminfo}"
SWAPS="${CI_SWAPS:-/proc/swaps}"
SAMPLE_SECONDS=2
CGROUPS="${CI_CGROUPS:-/sys/fs/cgroup}"
BUILD_GROUP=waylode-build
# Kept from the build, for the runner's agent and the rest of the system.
KEEP_FREE_MIB=3072

say() { printf '%s\n' "$*" >&2; }
die() { say "::error title=Linux build memory::$*"; exit 1; }

swap_is_on() {
  [[ -r "$SWAPS" ]] || die "cannot read $SWAPS, the list of swap areas"
  awk -v file="$SWAP_FILE" '$1 == file {found = 1} END {exit !found}' "$SWAPS"
}

add_swap() {
  if swap_is_on; then
    say "$SWAP_FILE is already on."
    return
  fi
  local free_kib need_kib
  free_kib="$(df -Pk / | awk 'NR == 2 {print $4}')"
  need_kib=$(((SWAP_GIB + DISK_SPARE_GIB) * 1024 * 1024))
  [[ "$free_kib" =~ ^[0-9]+$ ]] || die "cannot read the free disk space"
  ((free_kib >= need_kib)) || die "not enough disk for a ${SWAP_GIB} GiB swap file: $((free_kib / 1024 / 1024)) GiB free, $((need_kib / 1024 / 1024)) GiB needed"
  sudo fallocate -l "${SWAP_GIB}G" "$SWAP_FILE" || die "cannot allocate $SWAP_FILE"
  sudo chmod 600 "$SWAP_FILE" || die "cannot restrict $SWAP_FILE"
  sudo mkswap "$SWAP_FILE" >&2 || die "mkswap failed on $SWAP_FILE"
  sudo swapon "$SWAP_FILE" || die "swapon failed on $SWAP_FILE"
  swap_is_on || die "$SWAP_FILE is not listed as swap after swapon"
}

# Puts this script, and so the build it starts, in a control group with a memory
# limit. A build without the limit usually still passes, so a runner that cannot
# set one gets a warning on the run, not a failure.
limit_memory() {
  local group="$CGROUPS/$BUILD_GROUP" total_mib limit_mib
  total_mib="$(awk '/^MemTotal:/ {print int($2 / 1024)}' "$MEMINFO")"
  limit_mib=$((total_mib - KEEP_FREE_MIB))
  if ((limit_mib > KEEP_FREE_MIB)) &&
    grep -qw memory "$CGROUPS/cgroup.subtree_control" 2>/dev/null &&
    sudo mkdir -p "$group" &&
    echo "${limit_mib}M" | sudo tee "$group/memory.max" >/dev/null &&
    echo "$$" | sudo tee "$group/cgroup.procs" >/dev/null; then
    say "The build may use ${limit_mib} MiB of memory; the rest goes to swap."
  else
    say "::warning title=Linux build memory::no memory limit could be set, so the build can starve the runner"
  fi
}

# "<memory in use> <swap in use>", in MiB.
used_now() {
  awk '/^MemTotal:/ {t=$2} /^MemAvailable:/ {a=$2} /^SwapTotal:/ {st=$2} /^SwapFree:/ {sf=$2}
       END {printf "%d %d\n", (t - a) / 1024, (st - sf) / 1024}' "$MEMINFO"
}

# Keeps the highest of each reading in the file named by $1.
read_peak() {
  local peak_mem=0 peak_swap=0 mem swap
  [[ -s "$1" ]] && read -r peak_mem peak_swap <"$1"
  read -r mem swap < <(used_now)
  ((mem > peak_mem)) && peak_mem=$mem
  ((swap > peak_swap)) && peak_swap=$swap
  printf '%s %s\n' "$peak_mem" "$peak_swap" >"$1.next"
  mv "$1.next" "$1"
}
sample() {
  while :; do
    sleep "$SAMPLE_SECONDS"
    read_peak "$1"
  done
}

add_swap
free -m >&2
df -h / >&2
(($#)) || exit 0

limit_memory
peaks="$(mktemp)"
# One reading before the build starts, so a short build has one too.
read_peak "$peaks"
sample "$peaks" >/dev/null 2>&1 &
sampler=$!
trap 'kill "$sampler" 2>/dev/null || true; rm -f "$peaks" "$peaks.next"' EXIT

status=0
"$@" || status=$?

read -r peak_mem peak_swap <"$peaks" || { peak_mem=unknown; peak_swap=unknown; }
# A notice is an annotation on the run, readable without the job log.
say "::notice title=Linux build memory::exit ${status}; peak sampled: ${peak_mem} MiB of memory in use, ${peak_swap} MiB of swap in use; command: $*"
free -m >&2
exit "$status"
