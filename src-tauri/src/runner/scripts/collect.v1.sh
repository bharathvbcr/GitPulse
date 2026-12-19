#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# GitPulse remote runner: snapshot a session's checkout (v1).
#
# Sent on stdin to `sh -s -- <git> <repo_key> <sid> <mode>`. <mode> is
# `snapshot` (commit the checkout's state through a temporary index, point
# refs/waylode/out/<sid> in the mirror at it, print `tip=`) or `peek` (print
# the tree only, change nothing). The checkout's own index, HEAD and branch are
# never touched, and no hook can run: the mirror's hooks path is /dev/null.

main() {
  exec </dev/null
  set -eu
  git=$1
  key=$2
  sid=$3
  mode=$4
  root="$HOME/.waylode-runner"
  mirror="$root/mirrors/$key.git"
  wt="$root/worktrees/$sid"
  umask 077

  [ -d "$wt" ] || { echo "the session's checkout is gone" >&2; exit 5; }
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/wl-collect.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  GIT_INDEX_FILE="$tmp/index"
  export GIT_INDEX_FILE
  cd "$wt"

  head=$("$git" rev-parse --verify HEAD)
  "$git" read-tree HEAD
  "$git" add -A
  tree=$("$git" write-tree)
  head_tree=$("$git" rev-parse --verify 'HEAD^{tree}')

  if [ "$mode" = peek ]; then
    printf 'tree=%s\nhead=%s\n' "$tree" "$head"
    return 0
  fi
  [ "$mode" = snapshot ] || { echo "unknown mode" >&2; exit 2; }

  if [ "$tree" = "$head_tree" ]; then
    tip=$head
  else
    tip=$("$git" -c user.name=GitPulse -c user.email=gitpulse@localhost -c commit.gpgsign=false \
      commit-tree "$tree" -p "$head" -m 'gitpulse runner snapshot')
  fi
  "$git" --git-dir="$mirror" update-ref "refs/waylode/out/$sid" "$tip"
  printf 'tip=%s\ntree=%s\nhead=%s\n' "$tip" "$tree" "$head"
}

main "$@"
