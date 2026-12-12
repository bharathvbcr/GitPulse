#!/bin/sh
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
    "$git" -c core.hooksPath=/dev/null read-tree -m -u "$head" "$tip"
    "$git" -c core.hooksPath=/dev/null reset -q
    # Restore submodule gitlink (160000) entries from $tip declared in .gitmodules
    # without running hooks, since `git reset -q` resets the index back to $head.
    if [ -f .gitmodules ] && [ ! -L .gitmodules ]; then
      "$git" -c core.hooksPath=/dev/null config -f .gitmodules --name-only --get-regexp '^submodule\..*\.path$' 2>/dev/null \
        | while IFS= read -r key; do
            subpath=$("$git" -c core.hooksPath=/dev/null config -f .gitmodules --get "$key" 2>/dev/null || true)
            case "$subpath" in
              ''|/*|..|../*|*/..|*/../*) continue ;;
            esac
            entry=$("$git" -c core.hooksPath=/dev/null ls-tree -r "$tip" -- "$subpath" 2>/dev/null || true)
            case "$entry" in
              "160000 commit "*)
                rest=${entry#160000 commit }
                oid=$(printf '%s' "$rest" | awk '{ print $1 }')
                if [ -n "$oid" ]; then
                  "$git" -c core.hooksPath=/dev/null update-index --add --cacheinfo "160000,$oid,$subpath"
                fi
                ;;
            esac
          done
    fi
  fi
  printf 'prepared=ok\n'
}

main "$@"
