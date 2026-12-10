#!/usr/bin/env bash
# System and toolchain setup for the GitPulse dev container.
#
# Mirrors the Linux dependency list in ci.yml and CONTRIBUTING.md, plus the two
# tools `bun run ci:local` requires beyond the language toolchains. Fails on the
# first error: a container that came up with half a toolchain is worse than one
# that refused to build, because the missing half surfaces as a confusing gate
# failure later.
set -euo pipefail

ACTIONLINT_VERSION=1.7.12
SHELLCHECK_VERSION=0.12.0
BUN_VERSION=1.4.2 # same version as packageManager in package.json

sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libwebkit2gtk-4.1-dev \
  libgtk-3-dev \
  build-essential \
  curl \
  wget \
  file \
  libxdo-dev \
  libssl-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev \
  pkg-config \
  unzip

rustup component add clippy rustfmt llvm-tools-preview

# Release archives are pinned by version and sha256, and verified before they
# are unpacked: this script runs unattended at container build time, so it must
# neither track a branch nor execute a downloaded script, and a tampered or
# truncated download has to stop it. The amd64 actionlint and shellcheck sums
# are the ones ci.yml pins. The sums come from each release's published checksum file.
case "$(uname -m)" in
  x86_64 | amd64)
    ACTIONLINT_ARCH=amd64
    ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
    SHELLCHECK_ARCH=x86_64
    SHELLCHECK_SHA256=11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e
    BUN_ARCH=x64
    BUN_SHA256=36368faef7527875d5ffa52e53cd48021741f2a83eb6208a8dd64068d422a913
    ;;
  aarch64 | arm64)
    ACTIONLINT_ARCH=arm64
    ACTIONLINT_SHA256=325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6
    SHELLCHECK_ARCH=aarch64
    SHELLCHECK_SHA256=67c620344c90f87fe229844d537bc45499c9e6bb93efeb136d0ccf05b6f51aed
    BUN_ARCH=aarch64
    BUN_SHA256=54328bbc2d9c8e0c9f892c544d66c57a83b84139e34909e5ee81758f1ac8fda7
    ;;
  *)
    echo "unsupported architecture: $(uname -m)" >&2
    exit 1
    ;;
esac

DOWNLOAD_DIR="$(mktemp -d)"
trap 'rm -rf "$DOWNLOAD_DIR"' EXIT

# fetch_pinned URL SHA256 FILE: download into DOWNLOAD_DIR, refuse a mismatch.
fetch_pinned() {
  curl -fsSL --retry 3 -o "$DOWNLOAD_DIR/$3" "$1"
  echo "$2  $DOWNLOAD_DIR/$3" | sha256sum -c -
}

ACTIONLINT_ARCHIVE="actionlint_${ACTIONLINT_VERSION}_linux_${ACTIONLINT_ARCH}.tar.gz"
fetch_pinned "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/${ACTIONLINT_ARCHIVE}" \
  "$ACTIONLINT_SHA256" "$ACTIONLINT_ARCHIVE"
sudo tar -xzf "$DOWNLOAD_DIR/$ACTIONLINT_ARCHIVE" -C /usr/local/bin actionlint

SHELLCHECK_ARCHIVE="shellcheck-v${SHELLCHECK_VERSION}.linux.${SHELLCHECK_ARCH}.tar.gz"
fetch_pinned "https://github.com/koalaman/shellcheck/releases/download/v${SHELLCHECK_VERSION}/${SHELLCHECK_ARCHIVE}" \
  "$SHELLCHECK_SHA256" "$SHELLCHECK_ARCHIVE"
tar -xzf "$DOWNLOAD_DIR/$SHELLCHECK_ARCHIVE" -C "$DOWNLOAD_DIR" "shellcheck-v${SHELLCHECK_VERSION}/shellcheck"
sudo install -m 0755 "$DOWNLOAD_DIR/shellcheck-v${SHELLCHECK_VERSION}/shellcheck" /usr/local/bin/shellcheck

cargo install cargo-llvm-cov --locked

# Bun installs and runs the package scripts (packageManager in package.json).
# The release zip is pinned by sha256 (an npm global install cannot be).
BUN_ARCHIVE="bun-linux-${BUN_ARCH}.zip"
fetch_pinned "https://github.com/oven-sh/bun/releases/download/bun-v${BUN_VERSION}/${BUN_ARCHIVE}" \
  "$BUN_SHA256" "$BUN_ARCHIVE"
unzip -q -o -j "$DOWNLOAD_DIR/$BUN_ARCHIVE" "bun-linux-${BUN_ARCH}/bun" -d "$DOWNLOAD_DIR/bun"
sudo install -m 0755 "$DOWNLOAD_DIR/bun/bun" /usr/local/bin/bun

# DevMap at the repo's pin (DEVMAP_REV in ci.yml): one installer shared with the
# cloud/SSH bootstrap. --strict so a container without it refuses to come up.
bash "$(dirname "$0")/../scripts/cloud/setup.sh" --strict

echo "GitPulse dev container ready. Run 'bun install --frozen-lockfile' then 'bun run ci:local'."
