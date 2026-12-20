#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# GitPulse remote runner: make sure the repository's bare mirror exists (v1).
#
# Sent on stdin to `sh -s -- <git> <repo_key>`. <git> is the runner's recorded
# absolute git path; <repo_key> is the repository's root commit (40 or 64 hex).
# The mirror checks every object it receives and never runs a hook.

main() {
  exec </dev/null
  set -eu
  git=$1
  key=$2
  root="$HOME/.waylode-runner"
  umask 077
  mkdir -p "$root"
  chmod 700 "$root"
  mkdir -p "$root/mirrors" "$root/worktrees" "$root/sessions"
  mirror="$root/mirrors/$key.git"
  if [ ! -d "$mirror" ]; then
    "$git" init --bare -q "$mirror"
  fi
  "$git" --git-dir="$mirror" config receive.fsckObjects true
  "$git" --git-dir="$mirror" config transfer.fsckObjects true
  "$git" --git-dir="$mirror" config core.hooksPath /dev/null
  printf 'mirror=ok\n'
}

main "$@"
