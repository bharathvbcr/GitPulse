#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Rejects any file in the public GitPulse repository annotated with the
# proprietary Waylode Labs license identifier.
#
#   check-license-boundary.sh [--root <dir>]
#
# Exit 0 when the repository is clean, 1 when a proprietary license annotation
# or license text file is detected, and 2 on invalid arguments.

set -euo pipefail

ROOT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --root)
      shift
      [ $# -gt 0 ] || { echo "check-license-boundary: --root requires a directory" >&2; exit 2; }
      ROOT="$1"
      shift
      ;;
    *)
      echo "check-license-boundary: unknown argument '$1'" >&2
      exit 2
      ;;
  esac
done

if [ -z "$ROOT" ]; then
  ROOT="$(git rev-parse --show-toplevel)"
fi

# Any Waylode proprietary id, including variants such as a -Labs- infix.
PROP_ID="LicenseRef-""Waylode-""([A-Za-z0-9.]+-)*Proprietary"
SPDX_KEY="SPDX-""License-""Identifier"

violations=0

# 1. Refuse any proprietary license text file in LICENSES/.
if [ -d "$ROOT/LICENSES" ]; then
  while IFS= read -r match; do
    [ -n "$match" ] || continue
    echo "FORBIDDEN proprietary license file: ${match#"$ROOT/"}" >&2
    violations=$((violations + 1))
  done < <(find "$ROOT/LICENSES" -maxdepth 2 -type f 2>/dev/null | grep -E "${PROP_ID}[^/]*$" || true)
fi

# 2. Refuse any file declaring the proprietary ID as its license: SPDX headers,
#    REUSE.toml annotations, and the license field of Cargo.toml or package.json.
PATTERN="(${SPDX_KEY}|^[[:space:]]*\"?license\"?)[[:space:]]*[:=][[:space:]]*[\"']?[^\"'\n]*${PROP_ID}"

if git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  # Check tracked files and untracked non-ignored files.
  while IFS= read -r rel; do
    [ -n "$rel" ] || continue
    [ -f "$ROOT/$rel" ] || continue
    if grep -Eq "$PATTERN" "$ROOT/$rel" 2>/dev/null; then
      echo "FORBIDDEN proprietary SPDX annotation in: $rel" >&2
      violations=$((violations + 1))
    fi
  done < <(git -C "$ROOT" ls-files --cached --others --exclude-standard)
else
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    if grep -Eq "$PATTERN" "$file" 2>/dev/null; then
      echo "FORBIDDEN proprietary SPDX annotation in: ${file#"$ROOT/"}" >&2
      violations=$((violations + 1))
    fi
  done < <(find "$ROOT" -type f -not -path '*/.git/*' 2>/dev/null || true)
fi

if [ "$violations" -gt 0 ]; then
  echo "check-license-boundary: found $violations proprietary license violation(s) in public repository." >&2
  exit 1
fi

echo "OK: no proprietary Waylode license annotations or license texts found in public repository."
exit 0
