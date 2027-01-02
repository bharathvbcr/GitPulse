#!/bin/sh
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# Shared POSIX host bootstrap for Waylode headless runners (cloud-init, SSH hosts,
# OCI containers, and VMs).
#
# Installs the version-locked, SHA-256-verified static Linux musl unified suite
# archive (`waylode-suite-<version>-<target>.tar.gz`) for x86_64 and aarch64:
#   - Waylode headless: wl (when present), wayloded, waylode-mcp, waylode-hook, waylode-ptyd, waylode-cred-broker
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
    --bin-dir) BIN_DIR="${2:-}"; shift 2 ;;
    --waylode-version) WAYLODE_VERSION="${2:-}"; shift 2 ;;
    --devmap-version) DEVMAP_VERSION="${2:-}"; shift 2 ;;
    --manvi-version) MANVI_VERSION="${2:-}"; shift 2 ;;
    --gpg-key) WAYLODE_RELEASE_GPG_KEY="${2:-}"; shift 2 ;;
    --trust-folder) TRUST_FOLDER="${2:-}"; shift 2 ;;
    --from-source) FROM_SOURCE=1; shift ;;
    --skip-waylode) SKIP_WAYLODE=1; shift ;;
    --skip-devmap) SKIP_DEVMAP=1; shift ;;
    --skip-manvi) SKIP_MANVI=1; shift ;;
    -h|--help) sed -n '2,31p' "$0"; exit 0 ;;
    *) printf 'bootstrap.sh: unknown argument: %s\n' "$1" >&2; exit 2 ;;
  esac
done

uid="$(id -u 2>/dev/null || printf '1')"
if [ -z "$BIN_DIR" ]; then
  if [ "$uid" = "0" ]; then BIN_DIR="/usr/local/bin"
  else
    [ -n "${HOME:-}" ] || { printf 'bootstrap.sh: HOME is unset; pass --bin-dir\n' >&2; exit 1; }
    BIN_DIR="$HOME/.local/bin"
  fi
fi

arch="$(uname -m)"
case "$arch" in
  x86_64|amd64) SUITE_TARGET="x86_64-unknown-linux-musl" ;;
  aarch64|arm64) SUITE_TARGET="aarch64-unknown-linux-musl" ;;
  *) printf 'bootstrap.sh: unsupported architecture: %s\n' "$arch" >&2; exit 1 ;;
esac

verify_sha256() {
  [ -s "$1" ] || { printf 'bootstrap.sh: checksum file missing or empty: %s\n' "$1" >&2; return 1; }
  if command -v sha256sum >/dev/null 2>&1; then sha256sum -c "$1"
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 -c "$1"
  else printf 'bootstrap.sh: neither sha256sum nor shasum is installed\n' >&2; return 1; fi
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{print tolower($1)}'
  else printf 'bootstrap.sh: neither sha256sum nor shasum is installed\n' >&2; return 1; fi
}

verify_gpg_signature() {
  checksums_path="$1"; sig_url="$2"; sig_path="$3"; gpg_key=""
  if [ -n "$WAYLODE_RELEASE_GPG_KEY" ]; then
    [ -f "$WAYLODE_RELEASE_GPG_KEY" ] || { printf 'bootstrap.sh: release GPG public key not found: %s\n' "$WAYLODE_RELEASE_GPG_KEY" >&2; return 1; }
    command -v gpg >/dev/null 2>&1 || { printf 'bootstrap.sh: release GPG key provided but gpg is not installed\n' >&2; return 1; }
    gpg_key="$WAYLODE_RELEASE_GPG_KEY"
  elif command -v gpg >/dev/null 2>&1 && [ -f "/usr/local/share/waylode/WAYLODE_RELEASE_GPG.asc" ]; then
    gpg_key="/usr/local/share/waylode/WAYLODE_RELEASE_GPG.asc"
  fi
  [ -n "$gpg_key" ] || return 0
  fetch_file "$sig_url" "$sig_path"
  [ -s "$sig_path" ] || { printf 'bootstrap.sh: GPG signature file missing or empty: %s\n' "$sig_path" >&2; return 1; }
  gnupg_home="$TMP_DIR/gnupg"; mkdir -p "$gnupg_home"; chmod 700 "$gnupg_home"
  GNUPGHOME="$gnupg_home" gpg --batch --quiet --import "$gpg_key"
  GNUPGHOME="$gnupg_home" gpg --batch --verify "$sig_path" "$checksums_path"
}

fetch_file() {
  if command -v curl >/dev/null 2>&1; then curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then wget -q -T "$DOWNLOAD_TIMEOUT" -O "$2" "$1"
  else printf 'bootstrap.sh: neither curl nor wget is installed\n' >&2; return 1; fi
}

prepare_source_tree() {
  override_dir="$1"; repo_url="$2"; ref="$3"; clone_dest="$4"
  if [ -n "$override_dir" ]; then printf '%s\n' "$override_dir"; return 0; fi
  command -v git >/dev/null 2>&1 || { printf 'bootstrap.sh: --from-source requested but git is not installed\n' >&2; return 1; }
  if printf '%s\n' "$ref" | grep -Eq '^[0-9a-f]{40}$'; then
    mkdir -p "$clone_dest"
    if ! (git -C "$clone_dest" init -q && git -C "$clone_dest" fetch --depth 1 "$repo_url" "$ref" >/dev/null && git -C "$clone_dest" checkout --quiet --detach FETCH_HEAD); then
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
cleanup() { rm -rf "$TMP_DIR"; }
trap cleanup EXIT HUP INT TERM

if [ "$FROM_SOURCE" = "1" ]; then
  if [ "$SKIP_WAYLODE" = "0" ] || [ "$SKIP_DEVMAP" = "0" ]; then
    command -v cargo >/dev/null 2>&1 || { printf 'bootstrap.sh: --from-source requested but cargo is not installed\n' >&2; exit 1; }
  fi
  if [ "$SKIP_MANVI" = "0" ]; then
    command -v go >/dev/null 2>&1 || { printf 'bootstrap.sh: --from-source requested for manvi but go is not installed\n' >&2; exit 1; }
  fi

  if [ "$SKIP_WAYLODE" = "0" ]; then
    waylode_src="$(prepare_source_tree "$WAYLODE_SOURCE_DIR" "$WAYLODE_REPO_URL" "$WAYLODE_VERSION" "$TMP_DIR/src-waylode")"
    cargo build --manifest-path "$waylode_src/src-tauri/Cargo.toml" --locked --release --no-default-features --target-dir "$TMP_DIR/target-waylode" --bin wl --bin wayloded --bin waylode-mcp --bin waylode-hook --bin waylode-ptyd
    for bin in wl wayloded waylode-mcp waylode-hook waylode-ptyd; do install -m 0755 "$TMP_DIR/target-waylode/release/${bin}" "$BIN_DIR/${bin}"; done
    cargo build --manifest-path "$waylode_src/crates/waylode-cred-broker/Cargo.toml" --locked --release --target-dir "$TMP_DIR/target-cred-broker" --bin waylode-cred-broker
    install -m 0755 "$TMP_DIR/target-cred-broker/release/waylode-cred-broker" "$BIN_DIR/waylode-cred-broker"
  fi

  if [ "$SKIP_DEVMAP" = "0" ]; then
    devmap_src="$(prepare_source_tree "$DEVMAP_SOURCE_DIR" "$DEVMAP_REPO_URL" "$DEVMAP_VERSION" "$TMP_DIR/src-devcouncil")"
    devmap_manifest="$devmap_src/rust/Cargo.toml"
    [ -f "$devmap_manifest" ] || [ ! -f "$devmap_src/Cargo.toml" ] || devmap_manifest="$devmap_src/Cargo.toml"
    cargo build --manifest-path "$devmap_manifest" --locked --release --target-dir "$TMP_DIR/target-devmap" -p devmap-cli --bin devmap -p dc-store --bin dcstore -p dc-verify --bin dcverify -p dc-grep --bin dcgrep
    for bin in devmap dcstore dcverify dcgrep; do install -m 0755 "$TMP_DIR/target-devmap/release/${bin}" "$BIN_DIR/${bin}"; done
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
    [ -n "$VERSION" ] || { printf 'bootstrap.sh: invalid --waylode-version: %s\n' "$WAYLODE_VERSION" >&2; exit 1; }
    RELEASE_TAG="v${VERSION}"
    archive="waylode-suite-${VERSION}-${SUITE_TARGET}.tar.gz"
    checksums_asset="Waylode_${VERSION}_SHA256SUMS.txt"

    fetch_file "${WAYLODE_RELEASE_BASE}/${RELEASE_TAG}/${archive}" "$TMP_DIR/${archive}"
    fetch_file "${WAYLODE_RELEASE_BASE}/${RELEASE_TAG}/${checksums_asset}" "$TMP_DIR/${checksums_asset}"
    [ -s "$TMP_DIR/${checksums_asset}" ] || { printf 'bootstrap.sh: checksum file missing or empty: %s\n' "$checksums_asset" >&2; exit 1; }

    verify_gpg_signature "$TMP_DIR/${checksums_asset}" "${WAYLODE_RELEASE_BASE}/${RELEASE_TAG}/${checksums_asset}.asc" "$TMP_DIR/${checksums_asset}.asc"

    awk -v target="$archive" 'NF==2 { n=$2; sub(/^\*/, "", n); if (n==target) print $1 "  " n }' "$TMP_DIR/${checksums_asset}" > "$TMP_DIR/${archive}.sha256"
    [ -s "$TMP_DIR/${archive}.sha256" ] || { printf 'bootstrap.sh: checksum entry missing for %s in %s\n' "$archive" "$checksums_asset" >&2; exit 1; }
    (cd "$TMP_DIR" && verify_sha256 "${archive}.sha256")

    mkdir -p "$TMP_DIR/suite"
    tar -xzf "$TMP_DIR/${archive}" -C "$TMP_DIR/suite"

    if [ "$SKIP_WAYLODE" = "0" ]; then
      [ -f "$TMP_DIR/suite/wl" ] && install -m 0755 "$TMP_DIR/suite/wl" "$BIN_DIR/wl"
      for bin in wayloded waylode-mcp waylode-hook waylode-ptyd waylode-cred-broker; do install -m 0755 "$TMP_DIR/suite/${bin}" "$BIN_DIR/${bin}"; done
    fi
    if [ "$SKIP_DEVMAP" = "0" ]; then
      for bin in devmap dcstore dcverify dcgrep; do install -m 0755 "$TMP_DIR/suite/${bin}" "$BIN_DIR/${bin}"; done
    fi
    if [ "$SKIP_MANVI" = "0" ]; then
      for bin in manvi manvi-proxy-bridge; do install -m 0755 "$TMP_DIR/suite/${bin}" "$BIN_DIR/${bin}"; done
    fi
  fi
fi

# Emit SHA-256 pin manifest for authorized broker clients (wayloded, waylode-mcp, manvi).
if [ "$SKIP_WAYLODE" = "0" ] || [ "$SKIP_MANVI" = "0" ]; then
  canonical_bin_dir="$(cd "$BIN_DIR" && pwd -P)"
  if [ -n "${WAYLODE_BROKER_PIN_MANIFEST:-}" ]; then pin_manifest="$WAYLODE_BROKER_PIN_MANIFEST"
  else case "$BIN_DIR" in */bin) pin_manifest="${BIN_DIR%/bin}/share/waylode/cred-broker-pins.sha256" ;; *) pin_manifest="${BIN_DIR}/cred-broker-pins.sha256" ;; esac; fi
  pin_tmp="$TMP_DIR/cred-broker-pins.sha256"; pin_count=0
  printf '# Waylode credential broker SHA-256 pin manifest (generated by bootstrap.sh)\n' > "$pin_tmp"
  for pin_bin in wayloded waylode-mcp manvi; do
    if [ -f "$BIN_DIR/$pin_bin" ] && [ -x "$BIN_DIR/$pin_bin" ]; then
      printf '%s  %s/%s\n' "$(sha256_file "$BIN_DIR/$pin_bin")" "$canonical_bin_dir" "$pin_bin" >> "$pin_tmp"
      pin_count=$((pin_count + 1))
    fi
  done
  if [ "$pin_count" -gt 0 ]; then
    pin_dir="${pin_manifest%/*}"; mkdir -p "$pin_dir"
    pin_stage="${pin_dir}/.cred-broker-pins.sha256.tmp.$$"
    install -m 0644 "$pin_tmp" "$pin_stage" && mv -f "$pin_stage" "$pin_manifest"
  fi
fi

if [ -n "$TRUST_FOLDER" ]; then
  if [ -n "${CLAUDECODE:-}" ] || [ -n "${CLAUDE_CODE_ENTRYPOINT:-}" ] || [ -n "${CODEX_CI:-}" ] || [ -n "${CODEX_THREAD_ID:-}" ] || [ -n "${CURSOR_AGENT:-}" ] || [ -n "${GEMINI_CLI:-}" ] || [ -n "${WAYLODE_AGENT:-}" ]; then
    printf 'bootstrap.sh: refusing to seed repository trust inside an agent session\n' >&2; exit 1
  fi
  mcp_bin="$BIN_DIR/waylode-mcp"
  [ -x "$mcp_bin" ] || mcp_bin="$(command -v waylode-mcp 2>/dev/null || true)"
  [ -n "$mcp_bin" ] && [ -x "$mcp_bin" ] || { printf 'bootstrap.sh: waylode-mcp not found for --trust-folder\n' >&2; exit 1; }
  "$mcp_bin" trust --yes --folder "$TRUST_FOLDER"
fi

printf 'bootstrap.sh: installed headless toolchain into %s\n' "$BIN_DIR"
