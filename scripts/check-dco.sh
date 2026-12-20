#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Verifies that every non-merge commit in a revision range carries a valid
# Developer Certificate of Origin (DCO 1.1) `Signed-off-by:` trailer.
#
#   check-dco.sh [<tip> [<exclude>...]]
#
# Checks every non-merge commit reachable from <tip> (default HEAD) and not
# from any <exclude>; with no <exclude>, checks every commit not held by any
# remote-tracking ref (`--remotes`).
#
# Exit 0 when all commits carry a `Signed-off-by:` trailer, 1 when one or more
# commits are missing it, and 2 when the revision range could not be resolved.

set -euo pipefail

tip=${1:-HEAD}
[ $# -gt 0 ] && shift
exclude=("$@")
[ ${#exclude[@]} -eq 0 ] && exclude=(--remotes)

resolve() {
  git rev-parse --verify --quiet --end-of-options "$1^{commit}" ||
    { echo "check-dco: '$1' is not a commit in this repository" >&2; exit 2; }
}

revs=("$(resolve "$tip")" --not)
for rev in "${exclude[@]}"; do
  if [ "$rev" = "--remotes" ]; then
    revs+=(--remotes)
  else
    revs+=("$(resolve "$rev")")
  fi
done

if ! shas=$(git rev-list --no-merges "${revs[@]}" --); then
  echo "check-dco: could not list commits in range" >&2
  exit 2
fi

missing=0
checked=0
while IFS= read -r sha; do
  [ -n "$sha" ] || continue
  checked=$((checked + 1))
  body=$(git log -1 --format='%B' "$sha")
  if ! printf '%s\n' "$body" | grep -Eq '^[[:space:]]*Signed-off-by:[[:space:]]+[^<>]+<[^<>@[:space:]]+@[^<>[:space:]]+>[[:space:]]*$'; then
    subject=$(git log -1 --format='%h %s' "$sha")
    echo "MISSING Signed-off-by: $subject" >&2
    missing=$((missing + 1))
  fi
done <<<"$shas"

if [ "$missing" -eq 0 ]; then
  echo "OK: all $checked non-merge commit(s) carry a valid DCO 1.1 Signed-off-by trailer."
  exit 0
fi

cat >&2 <<'EOF'

check-dco: one or more commits are missing a DCO 1.1 `Signed-off-by:` trailer.
See DCO.txt and CONTRIBUTING.md for details.

To fix the most recent commit:
  git commit --amend -s --no-edit

To sign off all commits on your branch against main:
  git rebase --signoff main
EOF
exit 1
