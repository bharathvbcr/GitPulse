#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# Shared POSIX host bootstrap for Waylode headless runners (cloud-init, SSH hosts,
# OCI containers, and VMs).
#
# Installs the version-locked, SHA-256-verified static Linux musl unified suite
# archive (`waylode-suite-<version>-<target>.tar.gz`) for x86_64 and aarch64:
#   - Waylode headless: wl (when present), wayloded, waylode-mcp, waylode-hook, waylode-ptyd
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
#     --waylode-version <tag>  Waylode release tag (default: $WAYLODE_VERSION, else this release)
#     --devmap-version <ref>   DevCouncil git ref for --from-source (default: pinned sidecar-pins.json rev)
#     --manvi-version <ref>    Manvi git ref for --from-source (default: pinned sidecar-pins.json rev)
#     --gpg-key <path>         Release GPG public key for verifying Waylode_<version>_SHA256SUMS.txt.asc
#     --trust-folder <dir>     Seed repository trust via waylode-mcp (host bootstrap only)
#     --from-source            Explicitly opt in to building from source instead of prebuilt archives
#     --skip-waylode           Skip installing Waylode headless binaries
#     --skip-devmap            Skip installing DevCouncil binaries
#     --skip-manvi             Skip installing Manvi binaries

set -eu

FROM_SOURCE="${WAYLODE_FROM_SOURCE:-0}"
BIN_DIR="${WAYLODE_BIN_DIR:-}"
WAYLODE_VERSION="${WAYLODE_VERSION:-v0.2.0-beta.2}"
DEVMAP_VERSION="${DEVMAP_VERSION:-27c90537784459162d8a12a1540f0f12253b1ba6}"
MANVI_VERSION="${MANVI_VERSION:-4bb9a22f394896790346d375c7cb05898b43005b}"
WAYLODE_RELEASE_BASE="${WAYLODE_RELEASE_BASE:-https://github.com/bharathvbcr/WayLode/releases/download}"
WAYLODE_RELEASE_GPG_KEY="${WAYLODE_RELEASE_GPG_KEY:-}"
WAYLODE_REPO_URL="${WAYLODE_REPO_URL:-https://github.com/bharathvbcr/WayLode.git}"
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
    --gpg-key)
      WAYLODE_RELEASE_GPG_KEY="${2:-}"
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
      sed -n '2,31p' "$0"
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
    SUITE_TARGET="x86_64-unknown-linux-musl"
    ;;
  aarch64|arm64)
    SUITE_TARGET="aarch64-unknown-linux-musl"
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

verify_gpg_signature() {
  checksums_path="$1"
  sig_url="$2"
  sig_path="$3"
  gpg_key=""
  if [ -n "$WAYLODE_RELEASE_GPG_KEY" ]; then
    if [ ! -f "$WAYLODE_RELEASE_GPG_KEY" ]; then
      printf 'bootstrap.sh: release GPG public key not found: %s\n' "$WAYLODE_RELEASE_GPG_KEY" >&2
      return 1
    fi
    if ! command -v gpg >/dev/null 2>&1; then
      printf 'bootstrap.sh: release GPG key provided but gpg is not installed\n' >&2
      return 1
    fi
    gpg_key="$WAYLODE_RELEASE_GPG_KEY"
  elif command -v gpg >/dev/null 2>&1 && [ -f "/usr/local/share/waylode/WAYLODE_RELEASE_GPG.asc" ]; then
    gpg_key="/usr/local/share/waylode/WAYLODE_RELEASE_GPG.asc"
  fi

  if [ -z "$gpg_key" ]; then
    return 0
  fi

  fetch_file "$sig_url" "$sig_path"
  if [ ! -s "$sig_path" ]; then
    printf 'bootstrap.sh: GPG signature file missing or empty: %s\n' "$sig_path" >&2
    return 1
  fi
  gnupg_home="$TMP_DIR/gnupg"
  mkdir -p "$gnupg_home"
  chmod 700 "$gnupg_home"
  GNUPGHOME="$gnupg_home" gpg --batch --quiet --import "$gpg_key"
  GNUPGHOME="$gnupg_home" gpg --batch --verify "$sig_path" "$checksums_path"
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
  # Build exactly the pinned ref. A ref that cannot be checked out is an error,
  # never a silent build of whatever the default branch holds today.
  if printf '%s\n' "$ref" | grep -Eq '^[0-9a-f]{40}$'; then
    mkdir -p "$clone_dest"
    if ! (
      git -C "$clone_dest" init -q \
        && git -C "$clone_dest" fetch --depth 1 "$repo_url" "$ref" >/dev/null \
        && git -C "$clone_dest" checkout --quiet --detach FETCH_HEAD
    ); then
      rm -rf "$clone_dest"
      printf 'bootstrap.sh: --from-source could not clone %s at the pinned ref %s; refusing to build another revision\n' "$repo_url" "$ref" >&2
      return 1
    fi
  elif ! git clone --depth 1 --branch "$ref" "$repo_url" "$clone_dest" >/dev/null; then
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
      --bin wl \
      --target-dir "$TMP_DIR/target-waylode" \
      --bin wayloded \
      --bin waylode-mcp \
      --bin waylode-hook \
      --bin waylode-ptyd
    cargo build --manifest-path "$waylode_src/crates/waylode-cred-broker/Cargo.toml" --locked --release --target-dir "$TMP_DIR/target-waylode" --bin waylode-cred-broker
    for bin in wl wayloded waylode-mcp waylode-hook waylode-ptyd waylode-cred-broker; do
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
    (cd "$manvi_mod" && CGO_ENABLED=0 go build -trimpath -o "$TMP_DIR/manvi-proxy-bridge" ./cmd/manvi-proxy-bridge)
    install -m 0755 "$TMP_DIR/manvi-proxy-bridge" "$BIN_DIR/manvi-proxy-bridge"
  fi
  printf 'bootstrap.sh: source build completed into %s\n' "$BIN_DIR"
else
  if [ "$SKIP_WAYLODE" = "0" ] || [ "$SKIP_DEVMAP" = "0" ] || [ "$SKIP_MANVI" = "0" ]; then
    VERSION="${WAYLODE_VERSION#v}"
    if [ -z "$VERSION" ]; then
      printf 'bootstrap.sh: invalid --waylode-version: %s\n' "$WAYLODE_VERSION" >&2
      exit 1
    fi
    RELEASE_TAG="v${VERSION}"
    archive="waylode-suite-${VERSION}-${SUITE_TARGET}.tar.gz"
    checksums_asset="Waylode_${VERSION}_SHA256SUMS.txt"

    fetch_file "${WAYLODE_RELEASE_BASE}/${RELEASE_TAG}/${archive}" "$TMP_DIR/${archive}"
    fetch_file "${WAYLODE_RELEASE_BASE}/${RELEASE_TAG}/${checksums_asset}" "$TMP_DIR/${checksums_asset}"
    if [ ! -s "$TMP_DIR/${checksums_asset}" ]; then
      printf 'bootstrap.sh: checksum file missing or empty: %s\n' "$checksums_asset" >&2
      exit 1
    fi

    verify_gpg_signature \
      "$TMP_DIR/${checksums_asset}" \
      "${WAYLODE_RELEASE_BASE}/${RELEASE_TAG}/${checksums_asset}.asc" \
      "$TMP_DIR/${checksums_asset}.asc"

    awk -v target="$archive" '
      NF == 2 {
        name = $2
        sub(/^\*/, "", name)
        if (name == target) {
          print $1 "  " name
        }
      }
    ' "$TMP_DIR/${checksums_asset}" > "$TMP_DIR/${archive}.sha256"
    if [ ! -s "$TMP_DIR/${archive}.sha256" ]; then
      printf 'bootstrap.sh: checksum entry missing for %s in %s\n' "$archive" "$checksums_asset" >&2
      exit 1
    fi
    (cd "$TMP_DIR" && verify_sha256 "${archive}.sha256")

    mkdir -p "$TMP_DIR/suite"
    tar -xzf "$TMP_DIR/${archive}" -C "$TMP_DIR/suite"

    if [ "$SKIP_WAYLODE" = "0" ]; then
      if [ -f "$TMP_DIR/suite/wl" ]; then
        install -m 0755 "$TMP_DIR/suite/wl" "$BIN_DIR/wl"
      fi
      for bin in wayloded waylode-mcp waylode-hook waylode-ptyd waylode-cred-broker; do
        install -m 0755 "$TMP_DIR/suite/${bin}" "$BIN_DIR/${bin}"
      done
    fi

    if [ "$SKIP_DEVMAP" = "0" ]; then
      for bin in devmap dcstore dcverify dcgrep; do
        install -m 0755 "$TMP_DIR/suite/${bin}" "$BIN_DIR/${bin}"
      done
    fi

    if [ "$SKIP_MANVI" = "0" ]; then
      for bin in manvi manvi-proxy-bridge; do
        install -m 0755 "$TMP_DIR/suite/${bin}" "$BIN_DIR/${bin}"
      done
    fi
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
