#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# Shared POSIX host bootstrap for Waylode headless runners (cloud-init, SSH hosts,
# OCI containers, and VMs).
#
# Installs version-locked, SHA-256-verified prebuilt Linux archives for x86_64
# and aarch64:
#   - Waylode headless: wayloded, waylode-mcp, waylode-hook, waylode-ptyd
#   - DevCouncil:       devmap, dcstore, dcverify, dcgrep
#   - Manvi:            manvi, manvi-proxy-bridge
#
# Source compilation is disabled by default and only runs when --from-source
# (or WAYLODE_FROM_SOURCE=1) is explicitly requested.
#
# Non-interactive repository trust seeding (--trust-folder <dir>) invokes
# `waylode-mcp trust --yes --folder <dir>` only outside agent sessions.
#
# Usage:
#   scripts/cloud/bootstrap.sh [options]
#     --bin-dir <dir>          Install directory (default: /usr/local/bin as root, else $HOME/.local/bin)
#     --waylode-version <tag>  Waylode release tag (default: $WAYLODE_VERSION or v0.1.0)
#     --devmap-version <tag>   DevCouncil release tag (default: $DEVMAP_VERSION or v0.3.2)
#     --manvi-version <tag>    Manvi release tag (default: $MANVI_VERSION or v0.2.0)
#     --trust-folder <dir>     Seed repository trust via waylode-mcp (host bootstrap only)
#     --from-source            Explicitly opt in to building from source instead of prebuilt archives
#     --skip-waylode           Skip installing Waylode headless binaries
#     --skip-devmap            Skip installing DevCouncil binaries
#     --skip-manvi             Skip installing Manvi binary

set -eu

FROM_SOURCE="${WAYLODE_FROM_SOURCE:-0}"
BIN_DIR="${WAYLODE_BIN_DIR:-}"
WAYLODE_VERSION="${WAYLODE_VERSION:-v0.1.0}"
DEVMAP_VERSION="${DEVMAP_VERSION:-v0.3.2}"
MANVI_VERSION="${MANVI_VERSION:-v0.2.0}"
WAYLODE_RELEASE_BASE="${WAYLODE_RELEASE_BASE:-https://github.com/bharathvbcr/GitPulse/releases/download}"
DEVMAP_RELEASE_BASE="${DEVMAP_RELEASE_BASE:-https://github.com/bharathvbcr/DevCouncil/releases/download}"
MANVI_RELEASE_BASE="${MANVI_RELEASE_BASE:-https://github.com/bharathvbcr/Manvi/releases/download}"
WAYLODE_REPO_URL="${WAYLODE_REPO_URL:-https://github.com/bharathvbcr/GitPulse.git}"
DEVMAP_REPO_URL="${DEVMAP_REPO_URL:-https://github.com/bharathvbcr/DevCouncil.git}"
MANVI_REPO_URL="${MANVI_REPO_URL:-https://github.com/bharathvbcr/Manvi.git}"
WAYLODE_SOURCE_DIR="${WAYLODE_SOURCE_DIR:-${WAYLODE_SRC_DIR:-}}"
DEVMAP_SOURCE_DIR="${DEVMAP_SOURCE_DIR:-${DEVMAP_SRC_DIR:-}}"
MANVI_SOURCE_DIR="${MANVI_SOURCE_DIR:-${MANVI_SRC_DIR:-}}"
DOWNLOAD_TIMEOUT="${WAYLODE_DOWNLOAD_TIMEOUT:-120}"
TRUST_FOLDER=""
SKIP_WAYLODE=0
SKIP_DEVMAP=0
SKIP_MANVI=0

while [ $# -gt 0 ]; do
  case "$1" in
    --bin-dir)
      BIN_DIR="${2:-}"
      shift 2
      ;;
    --waylode-version)
      WAYLODE_VERSION="${2:-}"
      shift 2
      ;;
    --devmap-version)
      DEVMAP_VERSION="${2:-}"
      shift 2
      ;;
    --manvi-version)
      MANVI_VERSION="${2:-}"
      shift 2
      ;;
    --trust-folder)
      TRUST_FOLDER="${2:-}"
      shift 2
      ;;
    --from-source)
      FROM_SOURCE=1
      shift
      ;;
    --skip-waylode)
      SKIP_WAYLODE=1
      shift
      ;;
    --skip-devmap)
      SKIP_DEVMAP=1
      shift
      ;;
    --skip-manvi)
      SKIP_MANVI=1
      shift
      ;;
    -h|--help)
      sed -n '2,28p' "$0"
      exit 0
      ;;
    *)
      printf 'bootstrap.sh: unknown argument: %s\n' "$1" >&2
      exit 2
      ;;
  esac
done

uid="$(id -u 2>/dev/null || printf '1')"
if [ -z "$BIN_DIR" ]; then
  if [ "$uid" = "0" ]; then
    BIN_DIR="/usr/local/bin"
  else
    if [ -z "${HOME:-}" ]; then
      printf 'bootstrap.sh: HOME is unset; pass --bin-dir\n' >&2
      exit 1
    fi
    BIN_DIR="$HOME/.local/bin"
  fi
fi

arch="$(uname -m)"
case "$arch" in
  x86_64|amd64)
    RUST_TRIPLE="x86_64-unknown-linux-gnu"
    RELEASE_ARCH="amd64"
    MANVI_ARCH="amd64"
    ;;
  aarch64|arm64)
    RUST_TRIPLE="aarch64-unknown-linux-gnu"
    RELEASE_ARCH="arm64"
    MANVI_ARCH="arm64"
    ;;
  *)
    printf 'bootstrap.sh: unsupported architecture: %s\n' "$arch" >&2
    exit 1
    ;;
esac

verify_sha256() {
  checksum_file="$1"
  if [ ! -s "$checksum_file" ]; then
    printf 'bootstrap.sh: checksum file missing or empty: %s\n' "$checksum_file" >&2
    return 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$checksum_file"
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -c "$checksum_file"
  else
    printf 'bootstrap.sh: neither sha256sum nor shasum is installed\n' >&2
    return 1
  fi
}

fetch_file() {
  url="$1"
  dest="$2"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" "$url" -o "$dest"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -T "$DOWNLOAD_TIMEOUT" -O "$dest" "$url"
  else
    printf 'bootstrap.sh: neither curl nor wget is installed\n' >&2
    return 1
  fi
}

prepare_source_tree() {
  override_dir="$1"
  repo_url="$2"
  ref="$3"
  clone_dest="$4"
  if [ -n "$override_dir" ]; then
    printf '%s\n' "$override_dir"
    return 0
  fi
  if ! command -v git >/dev/null 2>&1; then
    printf 'bootstrap.sh: --from-source requested but git is not installed\n' >&2
    return 1
  fi
  # Build exactly the pinned ref. A ref that cannot be cloned is an error,
  # never a silent build of whatever the default branch holds today.
  if ! git clone --depth 1 --branch "$ref" "$repo_url" "$clone_dest" >/dev/null; then
    rm -rf "$clone_dest"
    printf 'bootstrap.sh: --from-source could not clone %s at the pinned ref %s; refusing to build another revision\n' "$repo_url" "$ref" >&2
    return 1
  fi
  printf '%s\n' "$clone_dest"
}

mkdir -p "$BIN_DIR"
TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT HUP INT TERM

if [ "$FROM_SOURCE" = "1" ]; then
  if [ "$SKIP_WAYLODE" = "0" ] || [ "$SKIP_DEVMAP" = "0" ]; then
    if ! command -v cargo >/dev/null 2>&1; then
      printf 'bootstrap.sh: --from-source requested but cargo is not installed\n' >&2
      exit 1
    fi
  fi
  if [ "$SKIP_MANVI" = "0" ]; then
    if ! command -v go >/dev/null 2>&1; then
      printf 'bootstrap.sh: --from-source requested for manvi but go is not installed\n' >&2
      exit 1
    fi
  fi

  if [ "$SKIP_WAYLODE" = "0" ]; then
    waylode_src="$(prepare_source_tree "$WAYLODE_SOURCE_DIR" "$WAYLODE_REPO_URL" "$WAYLODE_VERSION" "$TMP_DIR/src-waylode")"
    cargo build \
      --manifest-path "$waylode_src/src-tauri/Cargo.toml" \
      --locked \
      --release \
      --no-default-features \
      --target-dir "$TMP_DIR/target-waylode" \
      --bin wayloded \
      --bin waylode-mcp \
      --bin waylode-hook \
      --bin waylode-ptyd
    for bin in wayloded waylode-mcp waylode-hook waylode-ptyd; do
      install -m 0755 "$TMP_DIR/target-waylode/release/${bin}" "$BIN_DIR/${bin}"
    done
  fi

  if [ "$SKIP_DEVMAP" = "0" ]; then
    devmap_src="$(prepare_source_tree "$DEVMAP_SOURCE_DIR" "$DEVMAP_REPO_URL" "$DEVMAP_VERSION" "$TMP_DIR/src-devcouncil")"
    devmap_manifest="$devmap_src/rust/Cargo.toml"
    if [ ! -f "$devmap_manifest" ] && [ -f "$devmap_src/Cargo.toml" ]; then
      devmap_manifest="$devmap_src/Cargo.toml"
    fi
    cargo build \
      --manifest-path "$devmap_manifest" \
      --locked \
      --release \
      --target-dir "$TMP_DIR/target-devmap" \
      -p devmap-cli --bin devmap \
      -p dc-store --bin dcstore \
      -p dc-verify --bin dcverify \
      -p dc-grep --bin dcgrep
    for bin in devmap dcstore dcverify dcgrep; do
      install -m 0755 "$TMP_DIR/target-devmap/release/${bin}" "$BIN_DIR/${bin}"
    done
  fi

  if [ "$SKIP_MANVI" = "0" ]; then
    manvi_src="$(prepare_source_tree "$MANVI_SOURCE_DIR" "$MANVI_REPO_URL" "$MANVI_VERSION" "$TMP_DIR/src-manvi")"
    manvi_mod="$manvi_src/manvi"
    if [ ! -d "$manvi_mod" ]; then
      manvi_mod="$manvi_src"
    fi
    (cd "$manvi_mod" && CGO_ENABLED=0 go build -trimpath -o "$TMP_DIR/manvi" ./cmd/manvi)
    install -m 0755 "$TMP_DIR/manvi" "$BIN_DIR/manvi"
  fi
  printf 'bootstrap.sh: source build completed into %s\n' "$BIN_DIR"
else
  if [ "$SKIP_WAYLODE" = "0" ]; then
    archive="waylode-headless-${WAYLODE_VERSION}-${RUST_TRIPLE}.tar.gz"
    fetch_file "${WAYLODE_RELEASE_BASE}/${WAYLODE_VERSION}/${archive}" "$TMP_DIR/${archive}"
    fetch_file "${WAYLODE_RELEASE_BASE}/${WAYLODE_VERSION}/${archive}.sha256" "$TMP_DIR/${archive}.sha256"
    (cd "$TMP_DIR" && verify_sha256 "${archive}.sha256")
    mkdir -p "$TMP_DIR/waylode"
    tar -xzf "$TMP_DIR/${archive}" -C "$TMP_DIR/waylode" --strip-components=1
    for bin in wayloded waylode-mcp waylode-hook waylode-ptyd; do
      install -m 0755 "$TMP_DIR/waylode/${bin}" "$BIN_DIR/${bin}"
    done
  fi

  if [ "$SKIP_DEVMAP" = "0" ]; then
    archive="devcouncil_${DEVMAP_VERSION}_linux_${RELEASE_ARCH}.tar.gz"
    fetch_file "${DEVMAP_RELEASE_BASE}/${DEVMAP_VERSION}/${archive}" "$TMP_DIR/${archive}"
    fetch_file "${DEVMAP_RELEASE_BASE}/${DEVMAP_VERSION}/${archive}.sha256" "$TMP_DIR/${archive}.sha256"
    (cd "$TMP_DIR" && verify_sha256 "${archive}.sha256")
    mkdir -p "$TMP_DIR/devmap"
    tar -xzf "$TMP_DIR/${archive}" -C "$TMP_DIR/devmap"
    for bin in devmap dcstore dcverify dcgrep; do
      install -m 0755 "$TMP_DIR/devmap/${bin}" "$BIN_DIR/${bin}"
    done
  fi

  if [ "$SKIP_MANVI" = "0" ]; then
    asset="manvi-${MANVI_VERSION}-linux-${MANVI_ARCH}"
    bridge_asset="manvi-proxy-bridge-${MANVI_VERSION}-linux-${MANVI_ARCH}"
    fetch_file "${MANVI_RELEASE_BASE}/${MANVI_VERSION}/${asset}" "$TMP_DIR/${asset}"
    fetch_file "${MANVI_RELEASE_BASE}/${MANVI_VERSION}/${bridge_asset}" "$TMP_DIR/${bridge_asset}"
    fetch_file "${MANVI_RELEASE_BASE}/${MANVI_VERSION}/SHA256SUMS" "$TMP_DIR/MANVI_SHA256SUMS"
    grep -E "[[:space:]](\*)?${asset}\$" "$TMP_DIR/MANVI_SHA256SUMS" > "$TMP_DIR/manvi.sha256" || true
    if [ ! -s "$TMP_DIR/manvi.sha256" ]; then
      printf 'bootstrap.sh: checksum entry missing for %s\n' "$asset" >&2
      exit 1
    fi
    (cd "$TMP_DIR" && verify_sha256 "manvi.sha256")
    install -m 0755 "$TMP_DIR/${asset}" "$BIN_DIR/manvi"
    grep -E "[[:space:]](\*)?${bridge_asset}\$" "$TMP_DIR/MANVI_SHA256SUMS" > "$TMP_DIR/manvi-proxy-bridge.sha256" || true
    if [ ! -s "$TMP_DIR/manvi-proxy-bridge.sha256" ]; then
      printf 'bootstrap.sh: checksum entry missing for %s\n' "$bridge_asset" >&2
      exit 1
    fi
    (cd "$TMP_DIR" && verify_sha256 "manvi-proxy-bridge.sha256")
    install -m 0755 "$TMP_DIR/${bridge_asset}" "$BIN_DIR/manvi-proxy-bridge"
  fi
fi

# Non-interactive repository trust seeding during host bootstrap ONLY.
# Mirrors src-tauri/src/trust_cli.rs: never run inside an agent session.
if [ -n "$TRUST_FOLDER" ]; then
  if [ -n "${CLAUDECODE:-}" ] || [ -n "${CLAUDE_CODE_ENTRYPOINT:-}" ] \
    || [ -n "${CODEX_CI:-}" ] || [ -n "${CODEX_THREAD_ID:-}" ] \
    || [ -n "${CURSOR_AGENT:-}" ] || [ -n "${GEMINI_CLI:-}" ] \
    || [ -n "${WAYLODE_AGENT:-}" ]; then
    printf 'bootstrap.sh: refusing to seed repository trust inside an agent session\n' >&2
    exit 1
  fi
  mcp_bin="$BIN_DIR/waylode-mcp"
  if [ ! -x "$mcp_bin" ]; then
    mcp_bin="$(command -v waylode-mcp 2>/dev/null || true)"
  fi
  if [ -z "$mcp_bin" ] || [ ! -x "$mcp_bin" ]; then
    printf 'bootstrap.sh: waylode-mcp not found for --trust-folder\n' >&2
    exit 1
  fi
  "$mcp_bin" trust --yes --folder "$TRUST_FOLDER"
fi

printf 'bootstrap.sh: installed headless toolchain into %s\n' "$BIN_DIR"
