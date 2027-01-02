#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# One file that rebuilds a Waylode environment on another machine: the headless
# suite (Waylode, DevCouncil, Manvi), one repository with its unpushed commits,
# its Waylode state, and the agent versions it uses. `up` needs no Waylode
# checkout, no account and no hypervisor API; it needs the network only for the
# agents. docs/PORTABLE_ENVIRONMENTS.md is the guide.
#
# Usage:
#   portable.sh pack --out <file.tar> [options]
#     --repo <dir>          Repository to carry (default: the current one)
#     --suite <archive>     waylode-suite-<version>-<target>.tar.gz to carry; repeat
#                           it, once per architecture, for a bundle that runs on both
#     --bin-dir <dir>       Carry the suite installed in <dir> (default: found on PATH)
#     --no-suite            Carry no suite; the target must have one already
#     --no-state            Carry no tasks, ledger or terminal history
#     --agent <name>[@<v>]  Agent to install on the target: claude or codex, repeatable
#                           (default version: the one installed here)
#     --leave-uncommitted   Pack although uncommitted changes, stashes or commits on
#                           no branch stay behind
#   portable.sh check <file.tar>
#   portable.sh up [<file.tar>] --dest <dir> [options]
#     --expect <sha256>     Refuse a file whose SHA-256 is not the one `pack` printed
#     --bin-dir <dir>       Install directory (default: /usr/local/bin as root, else ~/.local/bin)
#     --skip-suite          Use the Waylode already installed here
#     --replace-suite       Replace an installed suite of another version
#     --allow-unsigned-suite  Install a suite no release signed, on a host that has the
#                           release key and so asks for a signature
#     --replace-profile     Replace the tasks and terminal history already on this host
#     --skip-agents         Do not install the agents the bundle names
#     --trust               Trust <dir> for Waylode's tools (refused in an agent session)
#
# `up` can be run again: finished steps are skipped, and a repository it already
# restored is never overwritten. A bundle never holds approvals, sign-ins, remote
# passwords, hooks or Git settings that name a program. It does hold your code and
# your task history: treat it as private.

set -eu
umask 077
# A caller's CDPATH would make `cd` print, and its Git environment would send every command below to its own repository.
unset CDPATH GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY GIT_NAMESPACE GIT_PREFIX 2>/dev/null || :

TOP=waylode-portable
SUITE_BINS="wl wayloded waylode-mcp waylode-hook waylode-ptyd devmap dcstore dcverify dcgrep manvi manvi-proxy-bridge"
BROKER_BIN=waylode-cred-broker # carried when it is there: releases up to v0.2.0-beta.2 have none
NL='
'
TMP_DIR=""
STAGE_OUT=""
STAGE_REPO=""
STAGE_BIN=""

say() { printf 'portable.sh: %s\n' "$*"; }
die() { printf 'portable.sh: %s\n' "$*" >&2; exit 1; }
usage_error() { printf 'portable.sh: %s (see --help)\n' "$*" >&2; exit 2; }
# --- which programs run ------------------------------------------------------
# From absolute PATH entries only, and none that lies in the repository this is about or
# the one the caller stands in, or gets there through a link. Any checkout of one counts.
# A folder in which one of the tools below is such a link is left out as a whole.
# Until `settle_path` has run, which needs the arguments, only shell builtins do.

GIVEN_PATH="${PATH:-/usr/bin:/bin}"
PATH="$GIVEN_PATH"
STANDS_IN=""  # the checkout the current folder is in
ABOUT=""      # the checkout that is packed, or the folder that is restored
LEFT_OUT=""   # why the first folder of PATH with a linked tool was left out
ELSEWHERE=""  # further advice, where the repository is only the one the caller stands in
BIN_GIVEN=1   # whether the person named the folder BIN_DIR
TOOLS="awk basename cat chmod cp cut dirname find git grep head id ln ls mkdir mktemp mv readlink rm rmdir sed sort tar tr uname wc"
# Not needed everywhere, or started by one of those or by an agent's script.
MORE_TOOLS="env git-lfs gzip node sh sha256sum shasum"
NOT_USED="is not used: programs come from absolute PATH entries outside the repository"

checkout_of() { # prints the checkout that holds the folder $1, or nothing
  at="$(cd "$1" 2>/dev/null && pwd -P && printf x)" || return 0
  at="${at%"$NL"x}"
  while [ ! -e "$at/.git" ]; do
    [ -n "$at" ] || return 0
    at="${at%/*}"
  done
  case "$at" in *"$NL") die "the path of this repository ends in a line break, which cannot be handled: $at" ;; esac
  printf '%s\n' "${at:-/}"
}

shared_git() { # prints the Git folder that the checkout $1 shares with its worktrees
  at="$1/.git"
  if [ -f "$at" ]; then
    IFS= read -r at < "$at" || [ -n "$at" ] || return 1
    case "$at" in "gitdir: "?*) at="${at#gitdir: }" ;; *) return 1 ;; esac
    case "$at" in /*) ;; *) at="$1/$at" ;; esac
  fi
  [ -d "$at" ] || return 1
  if [ -f "$at/commondir" ]; then
    up=""
    IFS= read -r up < "$at/commondir" || :
    [ -n "$up" ] || return 1
    case "$up" in /*) at="$up" ;; *) at="$at/$up" ;; esac
  elif [ -f "$at/gitdir" ]; then
    return 1 # a worktree's record that does not say whose it is
  else
    case "$at" in */worktrees/*) if [ "${at%/worktrees/*}/worktrees/${at##*/}" = "$at" ] && [ -f "${at%/worktrees/*}/HEAD" ]; then return 1; fi ;; esac
  fi
  printf '%s\n' "$at"
}

# shellcheck disable=SC3013 # -ef: dash, bash and busybox have it, and it sees through case and mounts
on_record() { # whether the folder $1 is a worktree that the Git folder $2 lists, whatever its own .git says
  # $3 is not empty for a checkout: a record that cannot be read could be that one's.
  for record in "$2"/worktrees/*/gitdir; do
    [ -f "$record" ] || continue
    at=""
    IFS= read -r at < "$record" 2>/dev/null || :
    if [ -z "$at" ]; then
      [ -z "$3" ] || return 0
      continue
    fi
    case "$at" in /*) ;; *) at="${record%/gitdir}/$at" ;; esac
    if [ "$1" -ef "${at%/.git}" ]; then return 0; fi
  done
  return 1
}

find_readlink() { # sets READLINK, which reads the links that decide what PATH may hold, itself included
  for READLINK in /usr/bin/readlink /bin/readlink; do
    if [ -x "$READLINK" ]; then return 0; fi
  done
  # Some systems keep none there. Then one from PATH: a file, or a link in a folder that
  # only the system writes, since nothing could say yet where another link leads.
  left="$GIVEN_PATH:"
  while [ -n "$left" ]; do
    entry="${left%%:*}"
    left="${left#*:}"
    case "$entry" in /*) ;; *) continue ;; esac
    folder="$(cd "$entry" 2>/dev/null && pwd -P && printf x)" || continue
    folder="${folder%"$NL"x}"
    READLINK="$folder/readlink"
    if [ ! -f "$READLINK" ] || [ ! -x "$READLINK" ]; then continue; fi
    if [ -L "$READLINK" ] && [ -w "$folder" ]; then continue; fi
    if ! in_repository "$folder"; then return 0; fi
  done
  die "readlink is needed: in /usr/bin or /bin, or as a file in a folder of PATH outside the repository"
}

link_target() { # sets `target_of_link`
  target_of_link="$("$READLINK" "$1" && printf x)" || return 1
  target_of_link="${target_of_link%"$NL"x}"
  [ -n "$target_of_link" ]
}

# shellcheck disable=SC3013
in_repository() { # $1 = an absolute path; walks it, links and all. What cannot be told counts as in.
  rest="$1" step="" links=0
  while [ -n "$rest" ]; do
    part="${rest%%/*}"
    case "$rest" in */*) rest="${rest#*/}" ;; *) rest="" ;; esac
    case "$part" in
      ''|.) continue ;;
      ..) step="${step%/*}"; continue ;;
    esac
    if [ -L "$step/$part" ]; then
      links=$((links + 1))
      [ "$links" -le 40 ] || return 0
      link_target "$step/$part" || return 0
      case "$target_of_link" in /*) step="" ;; esac
      rest="$target_of_link${rest:+/$rest}"
      continue
    fi
    step="$step/$part"
    [ -d "$step" ] || continue
    git_there=""
    if [ -e "$step/.git" ] && [ -n "$STANDS_IN$ABOUT" ]; then git_there="$(shared_git "$step")" || return 0; fi
    for top in "$STANDS_IN" "$ABOUT"; do
      [ -n "$top" ] || continue
      if [ "$step" -ef "$top" ]; then return 0; fi
      if [ "$top" = "$STANDS_IN" ]; then git_here="$STANDS_IN_GIT"; else git_here="$ABOUT_GIT"; fi
      [ -n "$git_here" ] || continue
      if [ "$step" -ef "$git_here" ]; then return 0; fi
      if [ -n "$git_there" ] && [ "$git_there" -ef "$git_here" ]; then return 0; fi
      if on_record "$step" "$git_here" "$git_there"; then return 0; fi
    done
  done
  return 1
}

holds_linked_tool() { # whether a tool in the folder $1 is a link into the repository, or to nothing yet
  for tool in $TOOLS $MORE_TOOLS; do
    [ -L "$1/$tool" ] || continue
    if [ ! -e "$1/$tool" ]; then
      LEFT_OUT="${LEFT_OUT:-$1/$tool is a link to nothing}"
      return 0
    fi
    if in_repository "$1/$tool"; then
      LEFT_OUT="${LEFT_OUT:-$1/$tool is a link into the repository}"
      return 0
    fi
  done
  return 1
}

# shellcheck disable=SC3013
settle_path() { # for everything called by name from here on, and what that starts
  STANDS_IN="$(checkout_of .)"
  STANDS_IN_GIT="" ABOUT_GIT=""
  [ -z "$STANDS_IN" ] || STANDS_IN_GIT="$(shared_git "$STANDS_IN")" || die "cannot tell which repository $STANDS_IN belongs to"
  [ ! -e "$ABOUT/.git" ] || ABOUT_GIT="$(shared_git "$ABOUT")" || die "cannot tell which repository $ABOUT belongs to"
  if [ -n "$STANDS_IN" ] && ! [ "$STANDS_IN_GIT" -ef "$ABOUT_GIT" ]; then
    ELSEWHERE=" Or run it from another folder: this one is in the repository $STANDS_IN."
  fi
  find_readlink
  left="$GIVEN_PATH:" kept=""
  while [ -n "$left" ]; do
    entry="${left%%:*}"
    left="${left#*:}"
    case "$entry" in /*) ;; *) continue ;; esac
    # One that is not there yet could turn up with the repository.
    if [ ! -d "$entry" ] || in_repository "$entry" || holds_linked_tool "$entry"; then continue; fi
    kept="${kept:+$kept:}$entry"
  done
  [ -n "$kept" ] || die "PATH names no folder that can be used: ${LEFT_OUT:-none is outside the repository and given as an absolute path}.$ELSEWHERE"
  PATH="$kept"
  export PATH
}

find_program() { # $1 = what helps, then names; prints the first one's path. 1: there is none, 2: said why not
  help="$1" held=""
  shift
  for wanted in "$@"; do
    left="$GIVEN_PATH:"
    while [ -n "$left" ]; do
      entry="${left%%:*}"
      left="${left#*:}"
      if [ ! -f "$entry/$wanted" ] || [ ! -x "$entry/$wanted" ]; then continue; fi
      case "$entry" in
        /*) if ! in_repository "$entry/$wanted"; then printf '%s\n' "$entry/$wanted"; return 0; fi ;;
      esac
      held="${held:-$entry/$wanted}"
    done
  done
  [ -n "$held" ] || return 1
  say "$held $NOT_USED. $help$ELSEWHERE" >&2
  return 2
}

need_tools() { # what is called by name
  for tool in $TOOLS; do
    if command -v "$tool" >/dev/null 2>&1; then continue; fi
    take_program "$tool is required" "Take that folder off PATH, and install $tool outside it." "$tool" >/dev/null
    die "$tool is only in a folder of PATH that is left out, because $LEFT_OUT. Remove that link.$ELSEWHERE"
  done
}

refuse_linked() { # dies if $1 in the default program folder leads into the repository
  if [ "$BIN_GIVEN" = 1 ] || ! in_repository "$BIN_DIR/$1"; then return 0; fi
  die "$BIN_DIR/$1 $NOT_USED. Remove it, or pass --bin-dir.$ELSEWHERE"
}

take_program() { # $1 = said when there is none, then as find_program; for $(...), which it ends
  none="$1"
  shift
  find_program "$@" || { [ $? = 2 ] || die "$none"; exit 1; }
}


cleanup() {
  for path in "$TMP_DIR" "$STAGE_OUT" "$STAGE_REPO" "$STAGE_BIN"; do
    [ -z "$path" ] || rm -rf "$path"
  done
}
trap cleanup EXIT
trap 'exit 130' HUP INT TERM

case "$0" in */*) SCRIPT_DIR="${0%/*}/" ;; *) SCRIPT_DIR=. ;; esac
SCRIPT_DIR="$(cd "$SCRIPT_DIR" && pwd -P)"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum < "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 < "$1" | cut -d' ' -f1
  else
    die "sha256sum or shasum is required"
  fi
}

# Git with no repository hook, for a repository that came out of a bundle.
quiet_git() { git -c core.hooksPath=/dev/null "$@"; }

portable_value() { # $1 setting, $2 value: prints what a bundle may carry of it, or fails and says why
  value="$2"
  case "$1" in
    remote.*.url|remote.*.pushurl|branch.*.remote) # `git push -u <address>` stores the address here
      value="$(printf '%s\n' "$value" | sed -E \
        -e 's#^([Hh][Tt][Tt][Pp][Ss]?://)[^/]*@#\1#' \
        -e 's#^([A-Za-z][A-Za-z0-9+.-]*://[^/:@]*):[^/]*@#\1@#')"
      # `<helper>::<address>` runs the program git-remote-<helper>.
      if printf '%s\n' "$value" | grep -Eq '^(-|[A-Za-z0-9+.-]+::)'; then
        say "left out $1: $value names a program" >&2
        return 1
      fi
      case "$1:$value" in
        branch.*|*:/*|*.url:*:*|*.pushurl:*:*) ;;
        *) say "left out $1: $value is relative to the old folder" >&2; return 1 ;;
      esac
      ;;
    remote.*.fetch) case "$value" in -*) say "left out $1: $value" >&2; return 1 ;; esac ;;
    branch.*.merge) case "$value" in refs/*) ;; *) say "left out $1: $value" >&2; return 1 ;; esac ;;
  esac
  printf '%s\n' "$value"
}

is_version() { printf '%s\n' "$1" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-+.][0-9A-Za-z.-]+)?$'; }
first_version() { grep -Eo '[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?' | head -n 1; }

agent_package() {
  case "$1" in
    claude) printf '@anthropic-ai/claude-code\n' ;;
    codex) printf '@openai/codex\n' ;;
    *) return 1 ;;
  esac
}

suite_target() {
  case "$(uname -m)" in
    x86_64|amd64) printf 'x86_64-unknown-linux-musl\n' ;;
    aarch64|arm64) printf 'aarch64-unknown-linux-musl\n' ;;
    *) die "no Waylode suite is built for $(uname -m)" ;;
  esac
}

unpack() { # $1 = archive, $2 = folder, $3 = z if compressed. Plain files and folders only:
  # a link in an archive could send a later member anywhere.
  # Read from stdin: GNU tar takes a name with a colon in it for another host's.
  tar "-t${3:-}f" - < "$1" > "$TMP_DIR/names" 2>/dev/null || die "not a readable archive: $1"
  tar "-t${3:-}vf" - < "$1" > "$TMP_DIR/types"
  if grep -Eq '^/|(^|/)\.\.(/|$)' "$TMP_DIR/names" || grep -Eq '^[^-d]| -> | link to ' "$TMP_DIR/types"; then
    die "$1 holds something other than plain files"
  fi
  tar "-x${3:-}of" - -C "$2" < "$1"
}

find_wl() { # the CLI that has `workspace`: the headless one, else the desktop app's
  if [ -n "${1:-}" ] && [ -x "$1/wl" ]; then refuse_linked wl; printf '%s\n' "$1/wl"; return; fi
  take_program "wl (or the app's waylode command) is needed for Waylode's state, and is not installed" \
    "Install Waylode outside it." wl waylode
}

# --- pack -------------------------------------------------------------------

listed_sum() { awk -v f="$2" '{ n = $2; sub(/^\*/, "", n); if (n == f) print $1 }' "$1"; }

add_suite_archive() { # $1 = archive, into the layout of a release
  file="$(basename "$1")"
  [ -f "$1" ] || die "no such suite archive: $1"
  target="$(printf '%s\n' "$file" | grep -Eo '(x86_64|aarch64)-unknown-linux-musl' | head -n 1 || :)"
  version="${file#waylode-suite-}"
  version="${version%-"$target".tar.gz}"
  if [ -z "$target" ] || [ "$file" != "waylode-suite-$version-$target.tar.gz" ] || ! is_version "$version"; then
    die "not a Linux suite archive name: $file"
  fi
  if [ -n "$SUITE_VERSION" ] && [ "$SUITE_VERSION" != "$version" ]; then
    die "suite archives of two versions: $SUITE_VERSION and $version"
  fi
  SUITE_VERSION="$version"
  sum="$(sha256_of "$1")"
  release="$STAGE/suite/v$version"
  sums="Waylode_${version}_SHA256SUMS.txt"
  mkdir -p "$release"
  [ ! -e "$release/$file" ] || die "$file was given twice"
  published="$(dirname "$1")/$sums"
  if [ -f "$published" ]; then # carried as it is, or its signature would not match
    [ "$(listed_sum "$published" "$file")" = "$sum" ] || die "$file does not match $published"
    if [ -f "$release/$sums" ] && [ "$(sha256_of "$release/$sums")" != "$(sha256_of "$published")" ]; then
      die "the suite archives come with different checksum files"
    fi
    cp "$published" "$release/$sums"
    [ ! -f "$published.asc" ] || cp "$published.asc" "$release/$sums.asc"
    say "$file matches its release checksums"
  else
    say "$file is carried unverified (no $sums beside it); sha256 $sum"
  fi
  cp "$1" "$release/$file"
}

suite_from_host() { # an archive of the binaries installed here, named as a release names it
  [ "$(uname -s)" = Linux ] \
    || die "the suite installed here does not run on Linux; pass --suite <archive>, or --no-suite"
  collected="$STAGE_OUT/host-suite"
  mkdir -p "$collected"
  carried=""
  for bin in $SUITE_BINS $BROKER_BIN; do
    missing="$bin is not installed here; run scripts/cloud/bootstrap.sh, pass --suite <archive>, or --no-suite"
    if [ -n "$BIN_DIR" ]; then
      from="$BIN_DIR/$bin"
      if [ "$bin" = "$BROKER_BIN" ] && [ ! -e "$from" ]; then continue; fi
      [ -x "$from" ] || die "$missing"
    elif [ "$bin" = "$BROKER_BIN" ]; then
      from="$(find_program "Pass --suite <archive>, or --bin-dir with the absolute path of the suite to carry." "$bin")" \
        || { [ $? = 1 ] || exit 1; continue; }
    else
      from="$(take_program "$missing" "Pass --suite <archive>, or --bin-dir with the absolute path of the suite to carry." "$bin")"
    fi
    cp -L "$from" "$collected/$bin"
    chmod 0755 "$collected/$bin"
    carried="$carried $bin"
  done
  version="$("$collected/wl" --version | first_version || :)"
  is_version "$version" || die "cannot read the version of the installed wl"
  archive="$STAGE_OUT/waylode-suite-$version-$(suite_target).tar.gz"
  # shellcheck disable=SC2086 # the list of names is meant to split
  tar -czf "$archive" -C "$collected" $carried
  add_suite_archive "$archive"
}

look_in_modules() { # $1 = a checkout; prints what submodules hold and no remote has
  # From the index, not .gitmodules: a repository added by accident has no entry there.
  git -c core.quotePath=false -C "$1" ls-files -s | sed -n 's/^160000 [0-9a-f]* 0[[:space:]]//p' | while IFS= read -r name; do
    [ -e "$1/$name/.git" ] || continue
    # What a shallow clone starts from came from the remote, on a branch or not.
    # shellcheck disable=SC2046 # one commit a line, meant to split
    if unpushed="$(cd "$1/$name" && git rev-list -n 1 HEAD --branches --not --remotes --tags \
        $(cat "$(git rev-parse --git-path shallow)" 2>/dev/null || :) 2>/dev/null)" \
      && stashed="$(git -C "$1/$name" stash list 2>/dev/null)"; then
      [ -z "$unpushed" ] || printf '  commits not known to be pushed in submodule %s\n' "$1/$name"
      [ -z "$stashed" ] || printf '  stashes in submodule %s\n' "$1/$name"
      look_in_modules "$1/$name"
    else
      printf '  %s, which Git cannot read here\n' "$1/$name"
    fi
  done
}

hides_changes() { # $1 = a checkout; edits in files that `git status` was told to pass over
  git -C "$1" ls-files -v | grep -q '^[a-zS]' || return 1
  (cd "$1" && cp "$(git rev-parse --git-path index)" "$TMP_DIR/index") || return 0
  (
    export GIT_INDEX_FILE="$TMP_DIR/index"
    cd "$1"
    for flag in --no-skip-worktree --no-assume-unchanged; do
      git ls-files -z | git update-index "$flag" -z --stdin
    done
    git update-index -q --refresh >/dev/null || :
    # Not the missing ones: a sparse checkout leaves files out on purpose.
    [ -n "$(git diff-files --name-only --diff-filter=MT)" ]
  )
}

look_in() { # $1 = a checkout; prints the work in it that no commit holds
  if ! git -C "$1" status --porcelain -z --untracked-files=all --ignore-submodules=none > "$TMP_DIR/status" 2>/dev/null; then
    printf '  %s, which Git cannot read here\n' "$1"
    return 0
  fi
  tr '\0' '\n' < "$TMP_DIR/status" > "$TMP_DIR/changes"
  dirty=0
  while IFS= read -r line; do
    case "$line" in
      # Generated folders, but a file Git tracks in them is work like any other.
      '?? .devmap/'*|'?? .devcouncil/'*) continue ;;
      # A worktree kept inside this one, which is looked at by itself.
      '?? '*/) if printf '%s\n' "$1/${line#'?? '}" | sed 's#/$##' | grep -Fqx -f - "$TMP_DIR/paths"; then continue; fi ;;
    esac
    dirty=1
    break
  done < "$TMP_DIR/changes"
  if [ "$dirty" = 1 ] || hides_changes "$1"; then printf '  uncommitted changes in %s\n' "$1"; fi
  for held in rebase-merge/autostash rebase-apply/autostash MERGE_AUTOSTASH; do
    ! (cd "$1" && [ -s "$(git rev-parse --git-path "$held")" ]) \
      || printf '  changes set aside by an unfinished rebase or merge in %s\n' "$1"
  done
  look_in_modules "$1"
}

refuse_what_a_bundle_drops() { # what no ref reaches cannot travel in a Git bundle
  left="$TMP_DIR/left"
  : > "$left"
  git -C "$REPO" worktree list --porcelain > "$TMP_DIR/worktrees"
  # A line of no known kind is the rest of a path with a line break in it.
  awk '/^worktree / { tree = substr($0, 10); tip = "-"; bare = gone = odd = 0; next }
       /^HEAD / { oid = $2; next } /^detached$/ { tip = oid; next } /^bare$/ { bare = 1; next }
       /^prunable/ { gone = 1; next } /^(branch|locked)/ { next }
       /^$/ { if (!bare) print tip, (odd ? "odd" : gone ? "gone" : "-"), tree; next } { odd = 1 }' \
    "$TMP_DIR/worktrees" > "$TMP_DIR/trees"
  sed -n 's/^worktree //p' "$TMP_DIR/worktrees" > "$TMP_DIR/paths"
  while IFS= read -r line; do
    tip="${line%% *}"
    line="${line#* }"
    tree="${line#* }"
    if [ "${line%% *}" != odd ] && [ -d "$tree" ]; then
      look_in "$tree" >> "$left"
    elif [ "${line%% *}" = gone ]; then
      say "note: the worktree $tree is gone; if it still exists elsewhere, changes in it are not carried"
    else
      printf '  %s, a worktree that cannot be reached here (if it was moved, run git worktree repair <its new path>; prune only if it is really gone)\n' "$tree" >> "$left"
    fi
    # Not refs/stash or Waylode's own refs: those stay behind.
    if [ "$tip" != - ] && ! git -C "$REPO" merge-base --is-ancestor "$tip" HEAD \
      && [ -z "$(git -C "$REPO" for-each-ref --count=1 --contains "$tip" refs/heads refs/tags refs/remotes)" ]; then
      printf '  commits on no branch in %s\n' "$tree" >> "$left"
    fi
  done < "$TMP_DIR/trees"
  stashes="$(git -C "$REPO" stash list | wc -l | tr -d ' ')"
  [ "$stashes" = 0 ] || printf '  %s stash entries\n' "$stashes" >> "$left"
  own="$(git -C "$REPO" for-each-ref --format=x refs/gitpulse refs/waylode | wc -l | tr -d ' ')"
  [ "$own" = 0 ] || say "note: $own of Waylode's own refs (cleared stashes, snapshots, handoffs) are not carried"
  [ -s "$left" ] || return 0
  if [ "$LEAVE" = 1 ]; then
    say "left behind, not in the bundle:"
    cat "$left"
    return 0
  fi
  cat "$left" >&2
  die "a bundle carries commits only. Commit or push these, or pass --leave-uncommitted"
}

portable_config() { # only settings that name no program, with no password in an address
  out="$STAGE/repo.config"
  : > "$out"
  git -C "$REPO" config --local --name-only --get-regexp \
    '^(remote\..*\.(url|pushurl|fetch)|branch\..*\.(remote|merge)|user\.(name|email))$' 2>/dev/null \
    | awk '!seen[$0]++' | while IFS= read -r key; do
    git -C "$REPO" config --local --get-all "$key" | while IFS= read -r value; do
      if value="$(portable_value "$key" "$value")"; then git config -f "$out" --add "$key" "$value"; fi
    done
  done
}

agent_line() { # $1 = name[@version]; prints "name version"
  name="${1%%@*}"
  agent_package "$name" >/dev/null || die "unknown agent: $name (claude or codex)"
  case "$1" in
    *@*) version="${1#*@}" ;;
    *)
      agent="$(take_program "$name is not installed here; name a version: --agent $name@<version>" \
        "Name a version: --agent $name@<version>." "$name")" || exit 1
      version="$("$agent" --version 2>/dev/null </dev/null | first_version || :)"
      ;;
  esac
  is_version "$version" || die "--agent $name needs an exact version, such as $name@1.2.3"
  printf '%s %s\n' "$name" "$version"
}

cmd_pack() {
  OUT="" REPO="" SUITES="" BIN_DIR="" NO_SUITE=0 NO_STATE=0 LEAVE=0 ASKED_AGENTS="" AGENTS="" SUITE_VERSION=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --out|--repo|--suite|--bin-dir|--agent)
        if [ $# -lt 2 ] || [ -z "$2" ]; then usage_error "$1 needs a value"; fi
        case "$1" in
          --out) OUT="$2" ;;
          --repo) REPO="$2" ;;
          --suite) SUITES="$SUITES$2$NL" ;;
          --bin-dir) BIN_DIR="$2" ;;
          --agent) ASKED_AGENTS="$ASKED_AGENTS$2$NL" ;;
        esac
        shift 2
        ;;
      --no-suite) NO_SUITE=1; shift ;;
      --no-state) NO_STATE=1; shift ;;
      --leave-uncommitted) LEAVE=1; shift ;;
      *) usage_error "unknown option for pack: $1" ;;
    esac
  done
  [ -n "$OUT" ] || usage_error "pack needs --out <file.tar>"
  [ ! -e "$OUT" ] || die "$OUT already exists"
  if [ "$NO_SUITE" = 1 ] && [ -n "$SUITES$BIN_DIR" ]; then
    usage_error "--no-suite cannot be combined with --suite or --bin-dir"
  fi
  asked="${REPO:-.}"
  ABOUT="$(checkout_of "$asked")"
  settle_path
  need_tools
  while [ -n "$ASKED_AGENTS" ]; do
    line="$(agent_line "${ASKED_AGENTS%%"$NL"*}")" || exit 1
    AGENTS="$AGENTS$line$NL"
    ASKED_AGENTS="${ASKED_AGENTS#*"$NL"}"
  done

  REPO="$(git -C "$asked" rev-parse --show-toplevel 2>/dev/null)" || die "not a Git checkout: $asked"
  REPO="$(cd "$REPO" && pwd -P)"
  case "$REPO" in *"$NL"*) die "a repository path with a line break cannot be packed" ;; esac
  COMMON_GIT_DIR="$(git -C "$REPO" rev-parse --git-common-dir 2>/dev/null && printf x)" \
    || die "could not resolve common Git directory for $REPO"
  COMMON_GIT_DIR="${COMMON_GIT_DIR%"$NL"x}"
  case "$COMMON_GIT_DIR" in /*) ;; *) COMMON_GIT_DIR="$REPO/$COMMON_GIT_DIR" ;; esac
  COMMON_GIT_DIR="$(cd "$COMMON_GIT_DIR" && pwd -P && printf x)" \
    || die "could not resolve common Git directory for $REPO"
  COMMON_GIT_DIR="${COMMON_GIT_DIR%"$NL"x}"
  case "$COMMON_GIT_DIR" in *"$NL"*) die "a common Git directory path with a line break cannot be packed" ;; esac
  git -C "$REPO" rev-parse -q --verify 'HEAD^{commit}' >/dev/null || die "$REPO has no commit yet"
  [ "$(git -C "$REPO" rev-parse --is-shallow-repository)" = false ] \
    || die "$REPO is a shallow clone, whose history is incomplete; run: git fetch --unshallow"
  ! git -C "$REPO" show-ref -q --verify refs/heads/HEAD || die "a branch named HEAD cannot be carried; rename it"

  OUT_DIR="$(cd "$(dirname "$OUT")" && pwd -P)" || die "no such folder: $(dirname "$OUT")"
  OUT="$OUT_DIR/$(basename "$OUT")"
  TMP_DIR="$(mktemp -d)"
  refuse_what_a_bundle_drops # before the next folder, which may be inside the repository
  # Beside the output: it is as large, and a private folder until it is renamed.
  STAGE_OUT="$(mktemp -d "$OUT_DIR/.waylode-portable.XXXXXX")"
  STAGE="$STAGE_OUT/$TOP"
  mkdir "$STAGE"

  if [ -n "$SUITES" ]; then
    printf '%s' "$SUITES" > "$TMP_DIR/suites"
    while IFS= read -r archive; do add_suite_archive "$archive"; done < "$TMP_DIR/suites"
  elif [ "$NO_SUITE" = 0 ]; then
    suite_from_host
  fi

  say "packing $REPO"
  # Waylode's own refs hold cleared stashes and snapshots of uncommitted work.
  git -C "$REPO" bundle create -q "$STAGE/repo.bundle" HEAD --single-worktree --exclude=refs/stash \
    --exclude='refs/gitpulse/*' --exclude='refs/waylode/*' --exclude='refs/remotes/*/HEAD' --all
  portable_config
  exclude="$(cd "$REPO" && git rev-parse --git-path info/exclude)"
  case "$exclude" in /*) ;; *) exclude="$REPO/$exclude" ;; esac
  [ ! -f "$exclude" ] || cp "$exclude" "$STAGE/repo.exclude"
  if git -C "$REPO" ls-files -s | grep -q '^160000 '; then
    say "note: submodules are not carried; run git submodule update --init on the target"
  fi
  if git -C "$REPO" grep -q 'filter=lfs' HEAD -- ':(top,glob)**/.gitattributes' 2>/dev/null; then
    say "note: Git LFS files are not carried; run git lfs pull on the target"
  fi

  if [ "$NO_STATE" = 0 ]; then
    wl="$(find_wl "$BIN_DIR")"
    # Without the code index: `up` builds it, and a large one is over the archive's limit.
    "$wl" workspace export --repo "$REPO" --output "$STAGE/state.tar" --no-index >/dev/null \
      || die "could not export Waylode's state (--no-state packs without it)"
  fi

  head_ref="$(git -C "$REPO" symbolic-ref -q HEAD || :)"
  {
    printf 'format=1\n'
    printf 'source_root=%s\n' "$REPO"
    printf 'source_common_git_dir=%s\n' "$COMMON_GIT_DIR"
    printf 'object_format=%s\n' "$(git -C "$REPO" rev-parse --show-object-format 2>/dev/null || printf 'sha1')"
    printf 'head_ref=%s\n' "$head_ref"
    printf 'head_oid=%s\n' "$(git -C "$REPO" rev-parse HEAD)"
    printf 'suite_version=%s\n' "$SUITE_VERSION"
    printf '%s' "$AGENTS" | sed 's/^/agent=/'
  } > "$STAGE/manifest"

  cp "$SCRIPT_DIR/portable.sh" "$STAGE/"
  chmod 0755 "$STAGE/portable.sh"
  (cd "$STAGE" && find . -type f ! -path ./SHA256SUMS | sed 's#^\./##' | LC_ALL=C sort) > "$TMP_DIR/files"
  while IFS= read -r file; do
    printf '%s  %s\n' "$(sha256_of "$STAGE/$file")" "$file"
  done < "$TMP_DIR/files" > "$TMP_DIR/sums"
  mv "$TMP_DIR/sums" "$STAGE/SHA256SUMS"

  COPYFILE_DISABLE=1 tar -cf "$STAGE_OUT/bundle.tar" -C "$STAGE_OUT" "$TOP"
  sum="$(sha256_of "$STAGE_OUT/bundle.tar")"
  mv "$STAGE_OUT/bundle.tar" "$OUT"
  file="$(basename "$OUT")"
  say "wrote $OUT"
  say "sha256 $sum"
  say "on the target, this checks the file before anything in it runs:"
  # -o: files that root unpacks are root's, not those of whoever has the packer's user ID.
  printf "  echo '%s  %s' | sha256sum -c - && tar -xof - < '%s' && %s/portable.sh up --dest <dir>\n" "$sum" "$file" "$file" "$TOP"
}

# --- check ------------------------------------------------------------------

open_bundle() { # $1 = bundle file or unpacked folder; sets BUNDLE, FILE_SUM and ID after every check
  FILE_SUM=""
  if [ -d "$1" ]; then
    BUNDLE="$(cd "$1" && pwd -P)"
  else
    [ -f "$1" ] || die "no such bundle: $1"
    FILE_SUM="$(sha256_of "$1")"
    if [ -n "${EXPECT:-}" ] && [ "$EXPECT" != "$FILE_SUM" ]; then die "this file's SHA-256 is $FILE_SUM, not the expected $EXPECT"; fi
    mkdir "$TMP_DIR/bundle"
    unpack "$1" "$TMP_DIR/bundle"
    BUNDLE="$TMP_DIR/bundle/$TOP"
  fi
  if [ ! -f "$BUNDLE/manifest" ] || [ ! -f "$BUNDLE/SHA256SUMS" ]; then die "not a bundle: $1"; fi
  [ -z "$(find "$BUNDLE" ! -type f ! -type d)" ] || die "the bundle holds a link or a device"
  (cd "$BUNDLE" && find . -type f ! -path ./SHA256SUMS | sed 's#^\./##' | LC_ALL=C sort) > "$TMP_DIR/found"
  sed 's/^[0-9a-f]*  //' "$BUNDLE/SHA256SUMS" > "$TMP_DIR/listed"
  [ "$(cat "$TMP_DIR/found")" = "$(cat "$TMP_DIR/listed")" ] || die "the bundle's files are not the ones it lists"
  while IFS= read -r line; do
    [ "$(sha256_of "$BUNDLE/${line#*  }")" = "${line%%  *}" ] || die "checksum mismatch: ${line#*  }"
  done < "$BUNDLE/SHA256SUMS"
  [ "$(field format)" = 1 ] || die "this bundle's format is not one this script reads"
  ID="$(sha256_of "$BUNDLE/SHA256SUMS")"
}

field() { sed -n "s/^$1=//p" "$BUNDLE/manifest" | head -n 1; }

cmd_check() {
  [ $# -eq 1 ] || usage_error "check takes one bundle"
  settle_path
  TMP_DIR="$(mktemp -d)"
  open_bundle "$1"
  [ -z "$FILE_SUM" ] || say "sha256 $FILE_SUM"
  say "repository $(field source_root) at $(field head_oid)"
  suites="$(cd "$BUNDLE" && find . -name 'waylode-suite-*.tar.gz' | sed 's#.*/##' | LC_ALL=C sort)"
  say "suite ${suites:-none}"
  if [ -f "$BUNDLE/state.tar" ]; then say "Waylode state included"; else say "Waylode state not included"; fi
  sed -n 's/^agent=/portable.sh: agent /p' "$BUNDLE/manifest"
}

# --- up ---------------------------------------------------------------------

check_signature() { # $1 = checksum file, $2 = archive. A host set up to ask for signed releases still does.
  key="${WAYLODE_RELEASE_GPG_KEY:-}"
  if [ -z "$key" ]; then
    key=/usr/local/share/waylode/WAYLODE_RELEASE_GPG.asc
    [ -f "$key" ] || return 0
  fi
  if [ "$ALLOW_UNSIGNED" = 1 ]; then return 0; fi
  [ -f "$key" ] || die "release key not found: $key"
  gpg="$(take_program "gpg is required" "Install gpg outside it." gpg)"
  [ -f "$1.asc" ] || die "this host takes signed releases only, and the bundle's suite is not signed; pack a signed release with --suite, or pass --allow-unsigned-suite"
  mkdir "$TMP_DIR/gnupg"
  GNUPGHOME="$TMP_DIR/gnupg" "$gpg" --batch --quiet --import "$key" 2>/dev/null || die "cannot read the release key $key"
  GNUPGHOME="$TMP_DIR/gnupg" "$gpg" --batch --quiet --verify "$1.asc" "$1" 2>/dev/null \
    || die "the suite's checksums are not signed by the release key $key"
  [ "$(listed_sum "$1" "${2##*/}")" = "$(sha256_of "$2")" ] || die "the signed release checksums do not cover ${2##*/}"
}

check_installed_suite() { # $1 = version, $2 = unpacked suite; refuses to replace a binary that is not the same
  [ "$REPLACE_SUITE" = 0 ] || return 0
  # A run stopped between two of them left some of each.
  [ "$(cat "$SHARE_DIR/suite" 2>/dev/null || :)" != "installing $ID" ] || return 0
  for bin in $SUITE_BINS; do
    [ -e "$BIN_DIR/$bin" ] || continue
    [ "$(sha256_of "$BIN_DIR/$bin")" != "$(sha256_of "$2/$bin")" ] || continue
    refuse_linked "$bin"
    present="$("$BIN_DIR/$bin" --version 2>/dev/null </dev/null | first_version || :)"
    die "$BIN_DIR has another $bin (${present:-unknown version}) than the bundle's Waylode $1; pass --replace-suite or --skip-suite"
  done
}

suite_is_present() { # installed by this bundle, whatever was updated since
  [ "$REPLACE_SUITE" = 0 ] && [ "$(cat "$SHARE_DIR/suite" 2>/dev/null || :)" = "$ID" ] || return 1
  for bin in $SUITE_BINS; do [ -x "$BIN_DIR/$bin" ] || return 1; done
}

install_suite() {
  if suite_is_present; then say "the suite is already installed"; return; fi
  version="$(field suite_version)"
  is_version "$version" || die "the bundle carries no suite; install one and pass --skip-suite"
  [ "$(uname -s)" = Linux ] \
    || die "the carried suite runs on Linux; install Waylode here and pass --skip-suite"
  target="$(suite_target)"
  file="waylode-suite-$version-$target.tar.gz"
  release="$BUNDLE/suite/v$version"
  sums="$release/Waylode_${version}_SHA256SUMS.txt"
  [ -f "$release/$file" ] || die "the bundle carries no suite for $target; pack it with --suite"
  check_signature "$sums" "$release/$file"
  mkdir "$TMP_DIR/suite"
  unpack "$release/$file" "$TMP_DIR/suite" z
  for bin in $SUITE_BINS; do [ -f "$TMP_DIR/suite/$bin" ] || die "the suite in the bundle has no $bin"; done
  [ ! -f "$TMP_DIR/suite/$BROKER_BIN" ] || SUITE_BINS="$SUITE_BINS $BROKER_BIN"
  check_installed_suite "$version" "$TMP_DIR/suite"
  # Put beside the real folder and run there first: a binary this machine cannot run
  # must not take the place of one it can.
  (umask 022 && mkdir -p "$BIN_DIR")
  STAGE_BIN="$(mktemp -d "$BIN_DIR/.waylode-stage.XXXXXX")"
  for bin in $SUITE_BINS; do
    cp "$TMP_DIR/suite/$bin" "$STAGE_BIN/$bin"
    chmod 0755 "$STAGE_BIN/$bin"
    [ "$bin" != manvi-proxy-bridge ] || continue # has no --version; it is static, like manvi
    "$STAGE_BIN/$bin" --version >/dev/null 2>"$TMP_DIR/error" </dev/null \
      || die "$bin from the bundle does not run here: $(head -n 1 "$TMP_DIR/error")"
  done
  (umask 022 && mkdir -p "$SHARE_DIR")
  printf 'installing %s\n' "$ID" > "$SHARE_DIR/suite"
  for bin in $SUITE_BINS; do mv -f "$STAGE_BIN/$bin" "$BIN_DIR/$bin"; done
  printf '%s\n' "$ID" > "$SHARE_DIR/suite"
  rm -rf "$STAGE_BIN" "$TMP_DIR/suite"
  STAGE_BIN=""
  say "installed the Waylode suite $version in $BIN_DIR"
}

restore_config() { # the bundle's settings, held to the same short list again
  git config -f "$BUNDLE/repo.config" --name-only --list | awk '!seen[$0]++' > "$TMP_DIR/keys"
  while IFS= read -r key; do
    case "$key" in
      remote.*.url|remote.*.pushurl|remote.*.fetch|branch.*.remote|branch.*.merge|user.name|user.email) ;;
      *) die "refused Git setting: $key" ;;
    esac
    git config -f "$BUNDLE/repo.config" --get-all "$key" > "$TMP_DIR/values"
    while IFS= read -r value; do
      if value="$(portable_value "$key" "$value")"; then git -C "$STAGE_REPO" config --local --add "$key" "$value"; fi
    done < "$TMP_DIR/values"
  done < "$TMP_DIR/keys"
}

settle_dest() { # refuses a destination it could not use, before anything is installed
  if [ -d "$DEST" ]; then
    DEST="$(cd "$DEST" && pwd -P)"
  else
    if [ -e "$DEST" ] || [ -L "$DEST" ]; then die "$DEST exists and is not a folder"; fi
    (umask 022 && mkdir -p "$(dirname "$DEST")")
    DEST="$(cd "$(dirname "$DEST")" && pwd -P)/$(basename "$DEST")"
  fi
  case "$DEST" in *"$NL"*) die "a destination with a line break is not supported" ;; esac
  mark="$DEST/.git/waylode-portable"
  # shellcheck disable=SC2010 # fixed names to pass over, whatever the others are
  if [ -f "$mark/bundle" ] || [ -f "$mark/unfinished" ]; then
    [ "$(cat "$mark/bundle" 2>/dev/null || cat "$mark/unfinished")" = "$ID" ] \
      || die "$DEST was restored from another bundle; choose another --dest"
  elif [ -d "$DEST" ] && ls -A "$DEST" | grep -Fvx -e lost+found -e .waylode-stage | grep -q .; then
    die "$DEST exists and is not empty"
  fi
}

finish_checkout() { # $1 = a repository that has everything but its files
  rm -f "$1/.git/index.lock" # of a run that was killed here
  GIT_LFS_SKIP_SMUDGE=1 quiet_git -C "$1" reset -q --hard "$(field head_oid)"
  mv "$1/.git/waylode-portable/unfinished" "$1/.git/waylode-portable/bundle"
}

restore_repo() {
  if [ -f "$DEST/.git/waylode-portable/bundle" ]; then
    say "$DEST is already restored; left as it is"
    return
  fi
  if [ -f "$DEST/.git/waylode-portable/unfinished" ]; then
    (umask 022; finish_checkout "$DEST")
    say "restored the repository to $DEST"
    return
  fi
  head_ref="$(field head_ref)"
  head_oid="$(field head_oid)"
  object_format="$(field object_format)"
  case "$object_format" in sha1|sha256) ;; *) die "unknown object format: $object_format" ;; esac
  printf '%s\n' "$head_oid" | grep -Eq '^[0-9a-f]{40,64}$' || die "the bundle names no commit"

  # Built beside the destination and renamed, so a stopped run leaves nothing half-made.
  # A folder that exists may be a mount, which cannot be renamed over: its .git is built
  # inside it under a fixed name, so that the next run can clear one that was killed.
  # No `||` after the subshell: that would switch `set -e` off inside it.
  if [ -d "$DEST" ]; then
    STAGE_REPO="$DEST/.waylode-stage"
    rm -rf "$STAGE_REPO"
    mkdir "$STAGE_REPO"
  else
    STAGE_REPO="$(mktemp -d "$DEST.waylode-stage.XXXXXX")"
  fi
  chmod 0755 "$STAGE_REPO"
  (
    umask 022
    git init -q --object-format="$object_format" "$STAGE_REPO"
    quiet_git -C "$STAGE_REPO" fetch -q --update-head-ok --no-tags "$BUNDLE/repo.bundle" \
      '+refs/*:refs/*' '+HEAD:refs/waylode-portable/head'
    [ "$(git -C "$STAGE_REPO" rev-parse refs/waylode-portable/head)" = "$head_oid" ] \
      || die "the bundle's repository is not at the commit it names"
    if [ -n "$head_ref" ]; then
      case "$head_ref" in refs/heads/*) ;; *) die "refused branch: $head_ref" ;; esac
      git check-ref-format "$head_ref" || die "refused branch: $head_ref"
      git -C "$STAGE_REPO" symbolic-ref HEAD "$head_ref"
    else
      git -C "$STAGE_REPO" update-ref --no-deref HEAD "$head_oid"
    fi
    git -C "$STAGE_REPO" update-ref -d refs/waylode-portable/head
    restore_config
    if [ -f "$BUNDLE/repo.exclude" ]; then
      mkdir -p "$STAGE_REPO/.git/info"
      cat "$BUNDLE/repo.exclude" > "$STAGE_REPO/.git/info/exclude"
    fi
    mkdir "$STAGE_REPO/.git/waylode-portable"
    printf '%s\n' "$ID" > "$STAGE_REPO/.git/waylode-portable/unfinished"
    if [ -d "$DEST" ]; then
      mv "$STAGE_REPO/.git" "$DEST/.git"
      rmdir "$STAGE_REPO"
      finish_checkout "$DEST"
    else
      finish_checkout "$STAGE_REPO"
      mv "$STAGE_REPO" "$DEST"
    fi
  )
  STAGE_REPO=""
  say "restored the repository to $DEST"
}

restore_state() {
  [ -f "$BUNDLE/state.tar" ] || return 0
  mark="$DEST/.git/waylode-portable"
  if [ -f "$mark/state" ]; then say "Waylode state is already restored"; return; fi
  wl="$(find_wl "$([ "$SKIP_SUITE" = 1 ] || printf '%s' "$BIN_DIR")")"
  if [ ! -f "$mark/imported" ]; then
    advice="If this host already has tasks you do not need, pass --replace-profile"
    [ ! -f "$mark/importing" ] \
      || advice="An earlier run was stopped in this step, so the tasks here may be its own: if this host had none before, pass --replace-profile"
    : > "$mark/importing"
    status=0
    if [ "$REPLACE_PROFILE" = 1 ]; then
      "$wl" workspace import --archive "$BUNDLE/state.tar" --repo "$DEST" >/dev/null || status=$?
    else
      "$wl" workspace import --archive "$BUNDLE/state.tar" --repo "$DEST" --no-replace >/dev/null || status=$?
    fi
    if [ "$status" != 0 ]; then
      # An import that fails takes back what it wrote; one that is killed cannot.
      if [ "$status" -lt 128 ] && [ "${advice#An}" = "$advice" ]; then rm "$mark/importing"; fi
      die "Waylode's state was not restored. $advice"
    fi
    mv "$mark/importing" "$mark/imported"
  fi
  old_common_git_dir="$(field source_common_git_dir)"
  if [ -n "$old_common_git_dir" ]; then
    "$wl" workspace rebind --old-root "$(field source_root)" --new-root "$DEST" --old-common-git-dir "$old_common_git_dir" >/dev/null \
      || die "could not move Waylode's state to $DEST; run up again to retry"
  else
    "$wl" workspace rebind --old-root "$(field source_root)" --new-root "$DEST" >/dev/null \
      || die "could not move Waylode's state to $DEST; run up again to retry"
  fi
  mv "$mark/imported" "$mark/state"
  say "restored tasks, ledger, terminal history, campaigns and restack records"
}

agent_is_present() { # $1 name, $2 version
  [ ! -x "$BIN_DIR/$1" ] || refuse_linked "$1"
  for found in "$BIN_DIR/$1" "$(find_program "" "$1" 2>/dev/null || :)"; do
    [ -x "$found" ] || continue
    [ "$("$found" --version 2>/dev/null </dev/null | first_version || :)" != "$2" ] || return 0
  done
  return 1
}

plan_agents() { # refuses before anything is installed
  NPM=""
  : > "$TMP_DIR/agents"
  [ "$SKIP_AGENTS" = 0 ] || return 0
  sed -n 's/^agent=//p' "$BUNDLE/manifest" > "$TMP_DIR/wanted"
  while read -r name version; do
    agent_package "$name" >/dev/null || die "the bundle names an unknown agent: $name"
    is_version "$version" || die "the bundle names no exact version of $name"
    if agent_is_present "$name" "$version"; then say "$name $version is already installed"; continue; fi
    NPM="$(take_program "npm is needed to install $name $version; install Node.js, or pass --skip-agents" \
      "Install Node.js outside it, or pass --skip-agents." npm)"
    if { [ -e "$BIN_DIR/$name" ] || [ -L "$BIN_DIR/$name" ]; } \
      && case "$(readlink "$BIN_DIR/$name" 2>/dev/null || :)" in "$AGENTS_DIR"/*) false ;; esac; then
      die "$BIN_DIR/$name was not installed by this script; remove it, or pass --skip-agents"
    fi
    printf '%s %s\n' "$name" "$version" >> "$TMP_DIR/agents"
  done < "$TMP_DIR/wanted"
}

install_agents() { # each version in its own folder, so two bundles never share one
  while read -r name version; do
    home="$AGENTS_DIR/$name/$version"
    (umask 022 && mkdir -p "$home" "$BIN_DIR" \
      && "$NPM" install --prefix "$home" --no-audit --no-fund --loglevel=error "$(agent_package "$name")@$version" </dev/null >/dev/null) \
      || die "could not install $name $version; run up again to retry"
    "$home/node_modules/.bin/$name" --version >/dev/null 2>&1 </dev/null || die "$name $version does not run here"
    ln -sf "$home/node_modules/.bin/$name" "$BIN_DIR/$name"
    say "installed $name $version (sign in to it yourself: sign-ins are not carried)"
  done < "$TMP_DIR/agents"
}

cmd_up() {
  SOURCE="" DEST="" EXPECT="" BIN_DIR="" SKIP_SUITE=0 REPLACE_SUITE=0 ALLOW_UNSIGNED=0 REPLACE_PROFILE=0 SKIP_AGENTS=0 TRUST=0
  while [ $# -gt 0 ]; do
    case "$1" in
      --dest|--expect|--bin-dir)
        if [ $# -lt 2 ] || [ -z "$2" ]; then usage_error "$1 needs a value"; fi
        case "$1" in
          --dest) DEST="$2" ;;
          --expect) EXPECT="$2" ;;
          --bin-dir) BIN_DIR="$2" ;;
        esac
        shift 2
        ;;
      --skip-suite) SKIP_SUITE=1; shift ;;
      --replace-suite) REPLACE_SUITE=1; shift ;;
      --allow-unsigned-suite) ALLOW_UNSIGNED=1; shift ;;
      --replace-profile) REPLACE_PROFILE=1; shift ;;
      --skip-agents) SKIP_AGENTS=1; shift ;;
      --trust) TRUST=1; shift ;;
      -*) usage_error "unknown option for up: $1" ;;
      *) [ -z "$SOURCE" ] || usage_error "up takes one bundle"; SOURCE="$1"; shift ;;
    esac
  done
  [ -n "$DEST" ] || usage_error "up needs --dest <dir>"
  if [ -z "$SOURCE" ]; then
    [ -f "$SCRIPT_DIR/manifest" ] || usage_error "up needs a bundle"
    SOURCE="$SCRIPT_DIR"
  fi
  if [ -n "$EXPECT" ] && [ -d "$SOURCE" ]; then
    die "--expect checks a bundle file; this one is unpacked already, so check the file: sha256sum <file>"
  fi
  if [ "$TRUST" = 1 ] && [ -n "${CLAUDECODE:-}${CLAUDE_CODE_ENTRYPOINT:-}${CODEX_CI:-}${CODEX_THREAD_ID:-}${CURSOR_AGENT:-}${GEMINI_CLI:-}${WAYLODE_AGENT:-}" ]; then
    die "refusing to trust a repository inside an agent session"
  fi
  case "$DEST" in *"$NL") usage_error "--dest must not end in a line break" ;; /*) ;; *) DEST="$(pwd -P)/$DEST" ;; esac
  ABOUT="$DEST"
  settle_path
  need_tools
  if [ -z "$BIN_DIR" ]; then
    BIN_GIVEN=0
    if [ "$(id -u)" = 0 ]; then BIN_DIR=/usr/local/bin; else BIN_DIR="${HOME:?HOME is not set; pass --bin-dir}/.local/bin"; fi
  fi
  case "$BIN_DIR" in /*) ;; *) BIN_DIR="$(pwd -P)/$BIN_DIR" ;; esac

  SHARE_DIR="$(dirname "$BIN_DIR")/share/waylode"
  AGENTS_DIR="$SHARE_DIR/agents"
  for folder in "$BIN_DIR" "$SHARE_DIR"; do
    if [ "$BIN_GIVEN" = 0 ] && in_repository "$folder"; then
      die "$folder is in the repository, so nothing is installed there or used from it. Pass --bin-dir.$ELSEWHERE"
    fi
  done

  TMP_DIR="$(mktemp -d)"
  open_bundle "$SOURCE"
  settle_dest
  plan_agents

  [ "$SKIP_SUITE" = 1 ] || install_suite
  restore_repo
  restore_state
  install_agents

  # A missing index only costs speed, so it does not fail the restore.
  devmap="$BIN_DIR/devmap"
  if [ -x "$devmap" ]; then
    refuse_linked devmap
  else
    devmap="$(find_program "Take that folder off PATH, or install DevCouncil outside it, and run up again." devmap)" \
      || { [ $? = 1 ] || exit 1; }
  fi
  if [ -n "$devmap" ]; then
    say "building the code index, which can take minutes for a large repository"
    (cd "$DEST" && "$devmap" build --manifest >/dev/null 2>"$TMP_DIR/error" </dev/null) \
      || say "the code index was not built: $(head -n 1 "$TMP_DIR/error")"
  fi
  if [ "$TRUST" = 1 ]; then
    mcp="$BIN_DIR/waylode-mcp"
    if [ -x "$mcp" ]; then
      refuse_linked waylode-mcp
    elif [ "$SKIP_SUITE" = 1 ]; then
      mcp="$(take_program "waylode-mcp is not installed" "Install Waylode outside it." waylode-mcp)"
    fi
    "$mcp" trust --yes --folder "$DEST" >/dev/null || die "the environment is ready, but $DEST was not trusted"
  else
    say "approvals are not carried: in your own terminal, run: waylode-mcp trust $DEST"
  fi
  case ":$GIVEN_PATH:" in *":$BIN_DIR:"*) ;; *) say "add $BIN_DIR to PATH" ;; esac
  say "ready: $DEST"
}

command="${1:-}"
[ $# -eq 0 ] || shift
case "$command" in
  pack) cmd_pack "$@" ;;
  check) cmd_check "$@" ;;
  up) cmd_up "$@" ;;
  -h|--help|"") settle_path; sed -n '/^# One file/,/^# your task history/s/^# \{0,1\}//p' "$0" ;;
  *) usage_error "unknown command: $command" ;;
esac
