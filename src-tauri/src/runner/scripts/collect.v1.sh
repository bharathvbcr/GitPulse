#!/bin/sh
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
  cd "$wt"
  real_index=$("$git" -c core.hooksPath=/dev/null rev-parse --git-path index 2>/dev/null || true)
  GIT_INDEX_FILE="$tmp/index"
  export GIT_INDEX_FILE

  head=$("$git" -c core.hooksPath=/dev/null rev-parse --verify HEAD)
  "$git" -c core.hooksPath=/dev/null read-tree HEAD
  "$git" -c core.hooksPath=/dev/null add -A
  # Capture submodule gitlink (160000) pointers declared in .gitmodules without
  # mutating the checkout's real index or executing hooks.
  if [ -f .gitmodules ] && [ ! -L .gitmodules ]; then
    "$git" -c core.hooksPath=/dev/null config -f .gitmodules --name-only --get-regexp '^submodule\..*\.path$' 2>/dev/null \
      | while IFS= read -r key; do
          subpath=$("$git" -c core.hooksPath=/dev/null config -f .gitmodules --get "$key" 2>/dev/null || true)
          case "$subpath" in
            ''|/*|..|../*|*/..|*/../*) continue ;;
          esac
          # Only preserve gitlinks for existing non-symlink directories; do not
          # overwrite deleted submodules or regular-file/symlink replacements
          # already captured by `git add -A`.
          if [ ! -d "$subpath" ] || [ -L "$subpath" ]; then
            continue
          fi
          sub_oid=''
          if [ -e "$subpath/.git" ]; then
            sub_oid=$("$git" -C "$subpath" -c core.hooksPath=/dev/null rev-parse --verify HEAD 2>/dev/null || true)
          fi
          if [ -z "$sub_oid" ] && [ -n "$real_index" ] && [ -f "$real_index" ]; then
            snap_mode=$("$git" -c core.hooksPath=/dev/null ls-files --stage -- "$subpath" 2>/dev/null | awk '{ print $1; exit }')
            if [ -z "$snap_mode" ] || [ "$snap_mode" = "160000" ]; then
              sub_oid=$(GIT_INDEX_FILE="$real_index" "$git" -c core.hooksPath=/dev/null ls-files --stage -- "$subpath" 2>/dev/null \
                | awk '$1 == "160000" { print $2; exit }')
            fi
          fi
          if [ -n "$sub_oid" ]; then
            "$git" -c core.hooksPath=/dev/null update-index --add --cacheinfo "160000,$sub_oid,$subpath"
          fi
        done
  fi
  tree=$("$git" -c core.hooksPath=/dev/null write-tree)
  head_tree=$("$git" -c core.hooksPath=/dev/null rev-parse --verify 'HEAD^{tree}')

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
