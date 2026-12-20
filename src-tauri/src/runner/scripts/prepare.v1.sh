#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# GitPulse remote runner: make the session's checkout (v1).
#
# Sent on stdin to `sh -s -- <git> <repo_key> <sid> <head> <tip>`. <head> is the
# laptop's HEAD commit; <tip> is the snapshot commit of everything unpublished
# (its bundle is already at sessions/<sid>/lane.bundle) or `-` when there is
# none. The checkout equals the laptop's: commits the laptop had not pushed are
# present, and its uncommitted and untracked changes arrive uncommitted.

main() {
  exec </dev/null
  set -eu
  git=$1
  key=$2
  sid=$3
  head=$4
  tip=$5
  root="$HOME/.waylode-runner"
  mirror="$root/mirrors/$key.git"
  wt="$root/worktrees/$sid"
  sess="$root/sessions/$sid"
  umask 077

  [ -d "$mirror" ] || { echo "the mirror for this repository is missing" >&2; exit 3; }
  [ ! -e "$wt" ] || { echo "this session's checkout already exists" >&2; exit 3; }

  if [ "$tip" != "-" ]; then
    # Objects are checked on the way in; the bundle must carry exactly one head.
    "$git" --git-dir="$mirror" -c transfer.fsckObjects=true fetch --no-tags -q \
      "$sess/lane.bundle" "+refs/heads/*:refs/waylode/in/$sid/fetched/*"
    got=$("$git" --git-dir="$mirror" for-each-ref --format='%(objectname)' "refs/waylode/in/$sid/fetched/")
    count=$(printf '%s\n' "$got" | grep -c . || true)
    [ "$count" = 1 ] || { echo "the bundle must carry exactly one head" >&2; exit 4; }
    [ "$got" = "$tip" ] || { echo "the bundle's head is not the commit that was announced" >&2; exit 4; }
    "$git" --git-dir="$mirror" update-ref "refs/waylode/in/$sid/tip" "$tip"
  fi

  "$git" --git-dir="$mirror" cat-file -e "$head^{commit}" || { echo "the base commit is not in the mirror" >&2; exit 5; }
  "$git" --git-dir="$mirror" worktree add -q -b "waylode/$sid" "$wt" "$head"

  if [ "$tip" != "-" ]; then
    cd "$wt"
    "$git" read-tree -m -u "$head" "$tip"
    "$git" reset -q
  fi
  printf 'prepared=ok\n'
}

main "$@"
