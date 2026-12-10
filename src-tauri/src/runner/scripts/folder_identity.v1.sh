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
  ls_out=$(ls -di .)
  ls_out=${ls_out#"${ls_out%%[! ]*}"}
  printf 'inode=%s\n' "${ls_out%% *}"
  birth=$(stat -c %W . 2>/dev/null || stat -f %B . 2>/dev/null || true)
  printf 'birth=%s\n' "$birth"
}

main "$@"
