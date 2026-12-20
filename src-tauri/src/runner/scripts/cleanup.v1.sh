#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# GitPulse remote runner: remove one session's files (v1).
#
# Sent on stdin to `sh -s -- <git> <repo_key> <sid>`. Removes the session's
# checkout and branch, its hidden refs in the mirror and its session folder.
# The mirror itself (and the other sessions) stay.

main() {
  exec </dev/null
  set -eu
  git=$1
  key=$2
  sid=$3
  root="$HOME/.waylode-runner"
  mirror="$root/mirrors/$key.git"
  wt="$root/worktrees/$sid"

  if [ -d "$mirror" ]; then
    if [ -e "$wt" ]; then
      "$git" --git-dir="$mirror" worktree remove --force "$wt"
    fi
    "$git" --git-dir="$mirror" worktree prune
    if "$git" --git-dir="$mirror" show-ref --verify --quiet "refs/heads/waylode/$sid"; then
      "$git" --git-dir="$mirror" branch -D -q "waylode/$sid"
    fi
    "$git" --git-dir="$mirror" for-each-ref --format='%(refname)' "refs/waylode/in/$sid/" "refs/waylode/out/$sid" |
      while read -r ref; do
        "$git" --git-dir="$mirror" update-ref -d "$ref"
      done
  fi
  rm -rf "$root/sessions/$sid"
  [ ! -e "$wt" ] || { echo "the checkout could not be removed" >&2; exit 6; }
  printf 'cleaned=ok\n'
}

main "$@"
