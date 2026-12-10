#!/bin/sh
# Waylode remote runner: what a folder is, for an approval's change detector (v1).
#
# Sent on stdin to `sh -s -- <path>`; `-` names the login's home folder. Prints
# `path=` (the canonical path), `inode=` and `birth=` (seconds since the epoch
# when the host can say, empty when it cannot). It reads and writes nothing.

main() {
  exec </dev/null
  set -eu
  target=$1
  if [ "$target" = "-" ]; then
    target=$HOME
  fi
  cd -- "$target" || exit 3
  printf 'path=%s\n' "$(pwd -P)"
  # Intentional word splitting of "ls -di ." to extract the leading inode in $1.
  # shellcheck disable=SC2046
  set -- $(ls -di .)
  printf 'inode=%s\n' "$1"
  birth=$(stat -c %W . 2>/dev/null || stat -f %B . 2>/dev/null || true)
  printf 'birth=%s\n' "$birth"
}

main "$@"
