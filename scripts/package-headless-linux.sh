#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# Package version-locked, SHA-256-verified Linux headless archives for Waylode
# (`wayloded`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`) built with
# `--no-default-features` (no WebKitGTK, GTK 3, or Tauri GUI).
#
# Usage:
#   scripts/package-headless-linux.sh --version v0.1.0 --target x86_64-unknown-linux-gnu [--out-dir dist/headless] [--skip-build]

set -euo pipefail

VERSION=""
TARGET=""
OUT_DIR="dist/headless"
SKIP_BUILD=0

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      VERSION="${2:-}"
      shift 2
      ;;
    --target)
      TARGET="${2:-}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    -h|--help)
      sed -n '5,10p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [ -z "$VERSION" ]; then
  echo "Error: --version is required (e.g. v0.1.0)" >&2
  exit 2
fi

if [ -z "$TARGET" ]; then
  case "$(uname -m)" in
    x86_64|amd64) TARGET="x86_64-unknown-linux-gnu" ;;
    aarch64|arm64) TARGET="aarch64-unknown-linux-gnu" ;;
    *)
      echo "Error: unsupported architecture $(uname -m); pass --target explicitly" >&2
      exit 2
      ;;
  esac
fi

case "$TARGET" in
  x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
  *)
    echo "Error: unsupported Linux target '$TARGET' (expected x86_64-unknown-linux-gnu or aarch64-unknown-linux-gnu)" >&2
    exit 2
    ;;
esac

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BINS=(wayloded waylode-mcp waylode-hook waylode-ptyd waylode-rustc)

if [ "$SKIP_BUILD" -eq 0 ]; then
  cargo build \
    --manifest-path "$REPO_ROOT/src-tauri/Cargo.toml" \
    --locked \
    --release \
    --no-default-features \
    --target "$TARGET" \
    --bin wayloded \
    --bin waylode-mcp \
    --bin waylode-hook \
    --bin waylode-ptyd \
    --bin waylode-rustc
  cargo build \
    --manifest-path "$REPO_ROOT/crates/waylode-cred-broker/Cargo.toml" \
    --locked \
    --release \
    --target "$TARGET" \
    --bin waylode-cred-broker
fi

BIN_DIR="$REPO_ROOT/src-tauri/target/$TARGET/release"
BROKER_BIN="$REPO_ROOT/crates/waylode-cred-broker/target/$TARGET/release/waylode-cred-broker"
SAFE_VERSION="$(printf '%s' "$VERSION" | sed 's/[^A-Za-z0-9._+-]/-/g')"
STAGE_NAME="waylode-headless-${SAFE_VERSION}-${TARGET}"
ARCHIVE_NAME="${STAGE_NAME}.tar.gz"

mkdir -p "$OUT_DIR"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

mkdir -p "$TMP_DIR/$STAGE_NAME"
for bin in "${BINS[@]}"; do
  if [ ! -x "$BIN_DIR/$bin" ]; then
    echo "Error: expected executable $BIN_DIR/$bin" >&2
    exit 1
  fi
  install -m 0755 "$BIN_DIR/$bin" "$TMP_DIR/$STAGE_NAME/$bin"
done
if [ ! -x "$BROKER_BIN" ]; then
  echo "Error: expected executable $BROKER_BIN" >&2
  exit 1
fi
install -m 0755 "$BROKER_BIN" "$TMP_DIR/$STAGE_NAME/waylode-cred-broker"

tar -C "$TMP_DIR" -czf "$OUT_DIR/$ARCHIVE_NAME" "$STAGE_NAME"
(
  cd "$OUT_DIR"
  sha256sum "$ARCHIVE_NAME" > "${ARCHIVE_NAME}.sha256"
)

echo "Packaged: $OUT_DIR/$ARCHIVE_NAME"
cat "$OUT_DIR/${ARCHIVE_NAME}.sha256"
