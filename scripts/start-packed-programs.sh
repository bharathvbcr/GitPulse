#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Starts the programs of a release's stage folder before they are packed, so
# that one which cannot start stops the release.
#
#   bash scripts/start-packed-programs.sh <folder> <target triple> <program>...
#
# The musl downloads must also run where no musl is installed. The runner has
# one, so starting them does not show that: they must be statically linked.
set -euo pipefail

dir="$1"
target="$2"
shift 2
ext=""
if [[ "$target" == *-windows-* ]]; then ext=".exe"; fi

if [[ "$target" == *-linux-musl ]]; then
  for bin in "$@"; do
    kind="$(file -b "$dir/$bin")"
    echo "$bin: $kind"
    if [[ "$kind" != *static* || "$kind" == *interpreter* ]]; then
      echo "::error::$bin is not statically linked"
      exit 1
    fi
  done
fi

if [[ "$target" == x86_64-apple-darwin ]] && ! arch -x86_64 /usr/bin/true 2>/dev/null; then
  echo "::warning::the x86_64 programs were NOT started: this runner cannot run them (no Rosetta)"
  exit 0
fi

for bin in "$@"; do
  case "$bin" in
    manvi-desktop)
      echo "::notice::$bin was NOT started: it has no version call and starts its broker"
      ;;
    manvi-proxy-bridge)
      # No version call: without arguments it prints its usage and exits 2.
      status=0
      "$dir/$bin$ext" </dev/null || status=$?
      if [[ "$status" != 2 ]]; then
        echo "::error::$bin did not start (status $status)"
        exit 1
      fi
      ;;
    *)
      "$dir/$bin$ext" --version </dev/null
      ;;
  esac
done
